use anyhow::{anyhow, Context, Result};
use bytes::{BufMut, Bytes, BytesMut};
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tracing::{error, info, warn};
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, IAudioClient, IMMDevice, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVE_FORMAT_PCM,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{CoTaskMemFree, CLSCTX_ALL};
use windows_core::{HSTRING, PCWSTR};

use super::chirp::ChirpScheduleEvent;
use super::delay::TapeDelayLine;
use super::devices::{
    create_enumerator, get_default_render_device_id, get_device_name, ComGuard,
};
use super::fft::AudioAnalyzer;
use super::{
    server_epoch, AudioLevels, AudioVizFrame, DeviceKind, SharedAudioControls, FRAME_DURATION_MS,
    SAMPLES_PER_CHUNK, TARGET_CHANNELS, TARGET_SAMPLE_RATE,
};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
const CHUNK_DURATION_US_I64: i64 = (FRAME_DURATION_MS * 1_000) as i64;
const CHUNK_DURATION_US: f64 = CHUNK_DURATION_US_I64 as f64;
const CLOCK_DISCIPLINE_ALPHA: f64 = 0.002;
const CLOCK_MAX_CORRECTION_US: f64 = 50.0;
const CLOCK_REANCHOR_DRIFT_US: f64 = 40_000.0;

/// Sample-clocked timestamp generator for 480-frame (10 ms) capture chunks.
///
/// Advances by an exact 10,000 µs step per chunk and gently disciplines toward the
/// wall-clock estimate (`alpha = 0.002`, clamped to `±50 µs`/chunk) so polling wakeup
/// jitter cannot deform inter-chunk deltas while long-term crystal drift (e.g. 50 ppm)
/// is smoothly tracked. Re-anchors directly when `|drift| > 40,000 µs` or after `reset()`.
#[derive(Debug, Clone)]
struct SampleClockStamper {
    cursor_us: Option<f64>,
    last_emitted_us: Option<i64>,
}

impl SampleClockStamper {
    fn new() -> Self {
        Self {
            cursor_us: None,
            last_emitted_us: None,
        }
    }

    /// Clears the sample-clock anchor so the next chunk re-anchors to `wall_est_us`
    /// (called on device switch, WASAPI invalidation, or runaway queue trim) while
    /// preserving strict monotonicity against previously emitted timestamps.
    fn reset(&mut self) {
        self.cursor_us = None;
    }

    fn next_ts_us(&mut self, wall_est_us: i64) -> i64 {
        let candidate_us = match self.cursor_us {
            None => wall_est_us as f64,
            Some(prev_us) => {
                let predicted = prev_us + CHUNK_DURATION_US;
                let drift = wall_est_us as f64 - predicted;
                if drift.abs() > CLOCK_REANCHOR_DRIFT_US {
                    wall_est_us as f64
                } else {
                    let corr = (drift * CLOCK_DISCIPLINE_ALPHA)
                        .clamp(-CLOCK_MAX_CORRECTION_US, CLOCK_MAX_CORRECTION_US);
                    predicted + corr
                }
            }
        };

        let mut emitted = candidate_us.round() as i64;
        if let Some(last) = self.last_emitted_us {
            if emitted <= last {
                emitted = last + 1;
                self.cursor_us = Some(emitted as f64);
                self.last_emitted_us = Some(emitted);
                return emitted;
            }
        }

        self.cursor_us = Some(candidate_us);
        self.last_emitted_us = Some(emitted);
        emitted
    }
}

#[derive(Debug, Clone)]
pub struct PcmChunk {
    pub seq: u32,
    pub sample_rate: u32,
    /// Monotonic server capture timestamp in microseconds since `server_epoch()`.
    pub capture_ts_us: i64,
    /// Interleaved 16-bit signed LE PCM bytes (3840 bytes = 20ms at 48kHz stereo).
    pub pcm_bytes: Bytes,
}

pub struct CaptureHandle {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl CaptureHandle {
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug, Clone)]
pub enum CaptureMode {
    Fixed {
        device_id: String,
        kind: DeviceKind,
    },
    /// Automatically follows Windows' active default playback endpoint so switching
    /// between laptop headphones, speakers, or Bluetooth seamlessly keeps streaming.
    FollowDefaultRender,
}

#[derive(Debug, Clone, Copy)]
enum NativeFormat {
    Pcm16 { sample_rate: u32, channels: u16 },
    Float32 { sample_rate: u32, channels: u16 },
}

#[allow(clippy::too_many_arguments)]
pub fn start_capture<F, V, D, E, C>(
    mode: CaptureMode,
    controls: SharedAudioControls,
    seq_counter: Arc<AtomicU32>,
    mut on_chunk: F,
    mut on_viz: V,
    mut on_device_changed: D,
    mut on_ended: E,
    mut on_chirp: C,
) -> Result<CaptureHandle>
where
    F: FnMut(PcmChunk) + Send + 'static,
    V: FnMut(AudioVizFrame) + Send + 'static,
    D: FnMut(String, String) + Send + 'static,
    E: FnMut() + Send + 'static,
    C: FnMut(ChirpScheduleEvent) + Send + 'static,
{
    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop_flag);

    // Wait for initial device open result before returning so caller immediately gets startup errors.
    let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<(String, String)>>();

    let join_handle = thread::Builder::new()
        .name("wasapi-capture".to_string())
        .spawn(move || {
            let _com = match ComGuard::init_multithreaded() {
                Ok(c) => c,
                Err(e) => {
                    let _ = init_tx.send(Err(e));
                    return;
                }
            };

            let initial_open = open_capture_target(&mode);
            match initial_open {
                Ok(active) => {
                    let _ = init_tx.send(Ok((active.device_id.clone(), active.device_name.clone())));
                    capture_loop(
                        mode,
                        active,
                        controls,
                        seq_counter,
                        Arc::clone(&thread_stop),
                        &mut on_chunk,
                        &mut on_viz,
                        &mut on_device_changed,
                        &mut on_chirp,
                    );
                    if !stop_flag_was_requested(&thread_stop) {
                        on_ended();
                    }
                }
                Err(err) => {
                    let _ = init_tx.send(Err(err));
                }
            }
        })
        .context("Failed to spawn WASAPI capture thread")?;

    match init_rx.recv() {
        Ok(Ok((_id, _name))) => Ok(CaptureHandle {
            stop_flag,
            join_handle: Some(join_handle),
        }),
        Ok(Err(err)) => {
            let _ = join_handle.join();
            Err(err)
        }
        Err(_) => {
            let _ = join_handle.join();
            Err(anyhow!("WASAPI capture thread terminated unexpectedly during init"))
        }
    }
}

fn stop_flag_was_requested(flag: &AtomicBool) -> bool {
    flag.load(Ordering::SeqCst)
}

struct ActiveWasapi {
    device_id: String,
    device_name: String,
    audio_client: IAudioClient,
    capture_client: IAudioCaptureClient,
    native_fmt: NativeFormat,
}

impl ActiveWasapi {
    fn stop_quietly(self) {
        unsafe {
            let _ = self.audio_client.Stop();
        }
    }
}

fn open_capture_target(mode: &CaptureMode) -> Result<ActiveWasapi> {
    match mode {
        CaptureMode::Fixed { device_id, kind } => init_wasapi_device(device_id, *kind),
        CaptureMode::FollowDefaultRender => {
            let default_id = get_default_render_device_id()?
                .ok_or_else(|| anyhow!("No active Windows default playback device found"))?;
            init_wasapi_device(&default_id, DeviceKind::Render)
        }
    }
}

fn init_wasapi_device(device_id: &str, device_kind: DeviceKind) -> Result<ActiveWasapi> {
    let enumerator = create_enumerator()?;

    let wide_id = HSTRING::from(device_id);
    let device: IMMDevice = unsafe {
        enumerator
            .GetDevice(PCWSTR(wide_id.as_ptr()))
            .with_context(|| format!("Failed to open audio device {device_id}"))?
    };
    let device_name = get_device_name(&device).unwrap_or_else(|_| device_id.to_string());

    let audio_client: IAudioClient = unsafe {
        device
            .Activate(CLSCTX_ALL, None)
            .context("IMMDevice::Activate(IAudioClient) failed")?
    };

    let loopback_flag = match device_kind {
        DeviceKind::Render => AUDCLNT_STREAMFLAGS_LOOPBACK,
        DeviceKind::Capture => 0,
    };

    // Preferred target format: 48 kHz, 2 channels, 16-bit PCM
    let target_wfx = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: TARGET_CHANNELS,
        nSamplesPerSec: TARGET_SAMPLE_RATE,
        nAvgBytesPerSec: TARGET_SAMPLE_RATE * TARGET_CHANNELS as u32 * 2,
        nBlockAlign: TARGET_CHANNELS * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };

    // 40ms shared-mode ring buffer in 100-nanosecond units (tighter latency)
    let buffer_duration_hns: i64 = 400_000;

    let autoconvert_flags = loopback_flag
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

    let init_autoconvert = unsafe {
        audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            autoconvert_flags,
            buffer_duration_hns,
            0,
            &target_wfx,
            None,
        )
    };

    let native_fmt = if init_autoconvert.is_ok() {
        info!(
            "WASAPI capture initialized on '{}' with AUTOCONVERTPCM (48kHz stereo i16)",
            device_name
        );
        NativeFormat::Pcm16 {
            sample_rate: TARGET_SAMPLE_RATE,
            channels: TARGET_CHANNELS,
        }
    } else {
        warn!(
            "WASAPI AUTOCONVERTPCM declined ({:?}); falling back to native device mix format",
            init_autoconvert.err()
        );
        let mix_ptr = unsafe { audio_client.GetMixFormat().context("GetMixFormat failed")? };
        let parsed = unsafe { parse_wave_format(mix_ptr) };
        let init_fallback = unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                loopback_flag,
                buffer_duration_hns,
                0,
                mix_ptr,
                None,
            )
        };
        unsafe { CoTaskMemFree(Some(mix_ptr as *const _)) };
        init_fallback.context("IAudioClient::Initialize fallback failed")?;
        let fmt = parsed?;
        info!("WASAPI fallback initialized on '{}' with {:?}", device_name, fmt);
        fmt
    };

    let capture_client: IAudioCaptureClient = unsafe {
        audio_client
            .GetService()
            .context("IAudioClient::GetService(IAudioCaptureClient) failed")?
    };

    unsafe {
        audio_client
            .Start()
            .context("IAudioClient::Start failed")?;
    }

    Ok(ActiveWasapi {
        device_id: device_id.to_string(),
        device_name,
        audio_client,
        capture_client,
        native_fmt,
    })
}

unsafe fn parse_wave_format(ptr: *const WAVEFORMATEX) -> Result<NativeFormat> {
    let wfx = *ptr;
    let sample_rate = wfx.nSamplesPerSec;
    let channels = wfx.nChannels;
    let bits = wfx.wBitsPerSample;

    let tag = wfx.wFormatTag;
    let is_float = if tag == WAVE_FORMAT_IEEE_FLOAT {
        true
    } else if tag == WAVE_FORMAT_PCM as u16 {
        false
    } else if tag as u32 == WAVE_FORMAT_EXTENSIBLE {
        let ext = *(ptr as *const WAVEFORMATEXTENSIBLE);
        let sub = ext.SubFormat;
        if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            true
        } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
            false
        } else {
            return Err(anyhow!("Unsupported WAVEFORMATEXTENSIBLE subtype: {:?}", sub));
        }
    } else {
        return Err(anyhow!("Unsupported WAVEFORMATEX tag: {}", tag));
    };

    if is_float && bits == 32 {
        Ok(NativeFormat::Float32 {
            sample_rate,
            channels,
        })
    } else if !is_float && bits == 16 {
        Ok(NativeFormat::Pcm16 {
            sample_rate,
            channels,
        })
    } else {
        Err(anyhow!(
            "Unsupported bit depth {} (float={}) on audio device",
            bits,
            is_float
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_loop<F, V, D, C>(
    mode: CaptureMode,
    initial: ActiveWasapi,
    controls: SharedAudioControls,
    seq_counter: Arc<AtomicU32>,
    stop_flag: Arc<AtomicBool>,
    on_chunk: &mut F,
    on_viz: &mut V,
    on_device_changed: &mut D,
    on_chirp: &mut C,
) where
    F: FnMut(PcmChunk),
    V: FnMut(AudioVizFrame),
    D: FnMut(String, String),
    C: FnMut(ChirpScheduleEvent),
{
    let _timer_guard = super::MmTimerGuard::new_1ms();
    let mut active: Option<ActiveWasapi> = Some(initial);
    let mut queue: VecDeque<i16> = VecDeque::with_capacity(SAMPLES_PER_CHUNK * 16);
    let mut scratch_stereo = Vec::<i16>::with_capacity(SAMPLES_PER_CHUNK * 4);
    let mut resampler = StreamResampler::new(TARGET_SAMPLE_RATE);
    let mut delay_line = TapeDelayLine::new();
    let mut analyzer = AudioAnalyzer::new();

    let tick = Duration::from_millis(FRAME_DURATION_MS);
    let mut last_wasapi_samples_at = Instant::now();
    let mut last_chunk_emitted_at = Instant::now();
    let mut clock_stamper = SampleClockStamper::new();
    let mut last_sample_pair: [i16; 2] = [0, 0];
    let mut last_default_poll = Instant::now();
    let mut last_reopen_attempt = Instant::now() - Duration::from_secs(1);
    let mut consecutive_reopen_failures: u32 = 0;
    let mut viz_decimator: u32 = 0;

    let mut emit_chunk = |frame_samples: &mut [i16], capture_ts_us: i64| {
        // 1. Tap pre-delay laptop input energy
        let input_rms = compute_mono_rms(frame_samples);

        // 2. Run Analog Tape-Glide Master Delay (0..=5000 ms, Hermite cubic varispeed)
        let target_delay_ms = controls.target_delay_ms();
        let glide_speed = controls.glide_speed();
        let delay_tel =
            delay_line.process_interleaved_i16(frame_samples, target_delay_ms, glide_speed);
        controls.store_delay_telemetry(delay_tel.current_delay_ms, delay_tel.tape_rate);

        // 3. Apply Master Gain / Mute & measure post-delay stereo VU levels
        let gain = controls.gain();
        let muted = controls.is_muted();
        let levels = apply_gain_and_measure(frame_samples, gain, muted);

        if let Some(chirp_ev) = controls
            .chirp
            .mix_into_chunk(frame_samples, capture_ts_us)
        {
            on_chirp(chirp_ev);
        }

        let mut buf = BytesMut::with_capacity(SAMPLES_PER_CHUNK * 2);
        for &sample in frame_samples.iter() {
            buf.put_i16_le(sample);
        }

        let seq = seq_counter.fetch_add(1, Ordering::Relaxed);

        on_chunk(PcmChunk {
            seq,
            sample_rate: TARGET_SAMPLE_RATE,
            capture_ts_us,
            pcm_bytes: buf.freeze(),
        });

        // 4. Smart Idle: compute 32-band FFT + 64-pt waveform at ~50 Hz (every 2nd 10ms frame)
        viz_decimator = viz_decimator.wrapping_add(1);
        if controls.is_window_visible() && (viz_decimator & 1 == 0) {
            let (spectrum, waveform) = analyzer.analyze_interleaved_i16(frame_samples);
            on_viz(AudioVizFrame {
                left_rms: levels.left_rms,
                right_rms: levels.right_rms,
                left_peak: levels.left_peak,
                right_peak: levels.right_peak,
                input_rms: if muted { 0.0 } else { input_rms },
                spectrum,
                waveform,
                current_delay_ms: delay_tel.current_delay_ms,
                target_delay_ms,
                tape_rate: delay_tel.tape_rate,
            });
        }
    };

    while !stop_flag.load(Ordering::Relaxed) {
        let now_loop = Instant::now();

        // 1. In FollowDefaultRender mode, detect Windows default output switches (Headphones <-> Speakers)
        if matches!(mode, CaptureMode::FollowDefaultRender)
            && now_loop.duration_since(last_default_poll) >= Duration::from_millis(250)
        {
            last_default_poll = now_loop;
            if let Ok(Some(cur_def_id)) = get_default_render_device_id() {
                let needs_switch = active
                    .as_ref()
                    .map(|a| a.device_id != cur_def_id)
                    .unwrap_or(true);
                if needs_switch {
                    info!("Windows default playback device changed — hot-switching WASAPI loopback...");
                    if let Some(old) = active.take() {
                        old.stop_quietly();
                    }
                    queue.clear();
                    resampler.reset();
                    clock_stamper.reset();
                    last_sample_pair = [0, 0];
                    last_reopen_attempt = now_loop - Duration::from_secs(1);
                }
            }
        }

        // 2. Re-open WASAPI device if invalidated or hot-switched (emitting continuous silence chunks while transitioning)
        if active.is_none()
            && now_loop.duration_since(last_reopen_attempt) >= Duration::from_millis(200)
        {
            last_reopen_attempt = now_loop;
            match open_capture_target(&mode) {
                Ok(reopened) => {
                    info!(
                        "WASAPI capture seamlessly resumed on '{}'",
                        reopened.device_name
                    );
                    consecutive_reopen_failures = 0;
                    on_device_changed(reopened.device_id.clone(), reopened.device_name.clone());
                    active = Some(reopened);
                }
                Err(err) => {
                    consecutive_reopen_failures += 1;
                    warn!(
                        "WASAPI reopen attempt {} failed ({err:#}); retrying...",
                        consecutive_reopen_failures
                    );
                    if matches!(mode, CaptureMode::Fixed { .. }) && consecutive_reopen_failures >= 10 {
                        error!("Fixed audio capture device permanently unavailable; stopping capture");
                        break;
                    }
                }
            }
        }

        // 3. Drain available WASAPI packets into normalized 48kHz stereo i16 queue
        if let Some(ref cur) = active {
            if let Err(err) = drain_wasapi_packets(
                &cur.capture_client,
                cur.native_fmt,
                &mut resampler,
                &mut scratch_stereo,
            ) {
                warn!(
                    "WASAPI capture invalidated on '{}' ({err:#}); hot-reconnecting...",
                    cur.device_name
                );
                if let Some(old) = active.take() {
                    old.stop_quietly();
                }
                queue.clear();
                resampler.reset();
                clock_stamper.reset();
                last_sample_pair = [0, 0];
                last_reopen_attempt = Instant::now() - Duration::from_secs(1);
            }
        }

        let drain_now = Instant::now();
        if !scratch_stereo.is_empty() {
            last_wasapi_samples_at = drain_now;
            queue.extend(scratch_stereo.drain(..));
        }

        // Runaway safety cap (120 ms) with click-free 64-frame crossfade if OS stalls
        if trim_capture_queue_smooth(&mut queue, SAMPLES_PER_CHUNK * 12, SAMPLES_PER_CHUNK * 3) {
            clock_stamper.reset();
        }

        // 4. Sample-driven framing: emit contiguous 10ms chunks strictly when WASAPI delivers
        // >= SAMPLES_PER_CHUNK samples — never zero-padding partial chunks mid-stream!
        let drain_now_us = drain_now
            .saturating_duration_since(server_epoch())
            .as_micros() as i64;
        let mut emitted_any = false;
        while queue.len() >= SAMPLES_PER_CHUNK && !stop_flag.load(Ordering::Relaxed) {
            let queued_frames_before = (queue.len() / 2) as u64;
            let queued_age_us = (queued_frames_before * 1_000_000) / TARGET_SAMPLE_RATE as u64;

            let mut frame_samples = vec![0i16; SAMPLES_PER_CHUNK];
            for slot in frame_samples.iter_mut() {
                if let Some(s) = queue.pop_front() {
                    *slot = s;
                }
            }
            last_sample_pair = [
                frame_samples[SAMPLES_PER_CHUNK - 2],
                frame_samples[SAMPLES_PER_CHUNK - 1],
            ];

            let wall_est_us = (drain_now_us - queued_age_us as i64).max(1);
            let capture_ts_us = clock_stamper.next_ts_us(wall_est_us);
            last_chunk_emitted_at = drain_now;

            emit_chunk(&mut frame_samples, capture_ts_us);
            emitted_any = true;
        }

        // 5. Idle / silent WASAPI loopback keepalive: only synthesize 10ms silence after
        // >= 28ms of genuine WASAPI inactivity (e.g. nothing playing on Windows or device swap).
        if !emitted_any {
            let now = Instant::now();
            if now.duration_since(last_wasapi_samples_at) >= Duration::from_millis(28)
                && now.duration_since(last_chunk_emitted_at) >= tick
            {
                let mut frame_samples = vec![0i16; SAMPLES_PER_CHUNK];
                let available = queue.len().min(SAMPLES_PER_CHUNK) & !1;
                for slot in frame_samples.iter_mut().take(available) {
                    if let Some(s) = queue.pop_front() {
                        *slot = s;
                    }
                }
                let fade_start = if available >= 2 {
                    [frame_samples[available - 2], frame_samples[available - 1]]
                } else {
                    last_sample_pair
                };
                if fade_start[0] != 0 || fade_start[1] != 0 {
                    let start_frame = available / 2;
                    let rem_frames = (SAMPLES_PER_CHUNK / 2).saturating_sub(start_frame);
                    let fade_frames = rem_frames.min(64);
                    for f in 0..fade_frames {
                        let env = 1.0f32 - ((f + 1) as f32 / (fade_frames + 1) as f32);
                        let idx = (start_frame + f) * 2;
                        frame_samples[idx] = (fade_start[0] as f32 * env).round() as i16;
                        frame_samples[idx + 1] = (fade_start[1] as f32 * env).round() as i16;
                    }
                }
                last_sample_pair = [0, 0];

                let now_us = now
                    .saturating_duration_since(server_epoch())
                    .as_micros() as i64;
                let wall_est_us = (now_us - CHUNK_DURATION_US_I64).max(1);
                let capture_ts_us = clock_stamper.next_ts_us(wall_est_us);
                last_chunk_emitted_at = now;

                emit_chunk(&mut frame_samples, capture_ts_us);
            } else {
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    controls.store_delay_telemetry(controls.target_delay_ms() as f32, 1.0);
    if let Some(old) = active.take() {
        old.stop_quietly();
    }
    info!("WASAPI capture loop stopped cleanly");
}

/// Drops runaway stereo sample backlog on an even stereo frame boundary while crossfading
/// the first 64 stereo frames after the cut from the pre-cut boundary sample (zero clicks).
fn trim_capture_queue_smooth(
    queue: &mut VecDeque<i16>,
    max_buffered: usize,
    target_keep: usize,
) -> bool {
    if queue.len() <= max_buffered {
        return false;
    }
    let keep = target_keep & !1;
    let drop_count = queue.len().saturating_sub(keep) & !1;
    if drop_count < 2 {
        return false;
    }
    let prev_l = queue[drop_count - 2] as f32;
    let prev_r = queue[drop_count - 1] as f32;
    queue.drain(..drop_count);

    let fade_frames = (queue.len() / 2).min(64);
    for f in 0..fade_frames {
        let env = (f + 1) as f32 / (fade_frames + 1) as f32;
        let l_idx = f * 2;
        let r_idx = l_idx + 1;
        let new_l = queue[l_idx] as f32;
        let new_r = queue[r_idx] as f32;
        queue[l_idx] = (prev_l * (1.0 - env) + new_l * env)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        queue[r_idx] = (prev_r * (1.0 - env) + new_r * env)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
    }
    true
}

fn compute_mono_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    for &s in samples {
        let v = s as f64 / 32768.0;
        sum_sq += v * v;
    }
    (sum_sq / samples.len() as f64).sqrt().clamp(0.0, 1.0) as f32
}

fn drain_wasapi_packets(
    capture_client: &IAudioCaptureClient,
    native_fmt: NativeFormat,
    resampler: &mut StreamResampler,
    out_stereo_48k: &mut Vec<i16>,
) -> Result<()> {
    loop {
        let packet_len = unsafe {
            capture_client
                .GetNextPacketSize()
                .context("GetNextPacketSize failed")?
        };
        if packet_len == 0 {
            break;
        }

        let mut data_ptr = std::ptr::null_mut();
        let mut num_frames: u32 = 0;
        let mut flags: u32 = 0;

        unsafe {
            capture_client
                .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                .context("GetBuffer failed")?;
        }

        let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();

        if num_frames > 0 {
            match native_fmt {
                NativeFormat::Pcm16 {
                    sample_rate,
                    channels,
                } => {
                    if is_silent {
                        resampler.process_silence(num_frames as usize, sample_rate, out_stereo_48k);
                    } else {
                        let total_samples = num_frames as usize * channels as usize;
                        let slice =
                            unsafe { std::slice::from_raw_parts(data_ptr as *const i16, total_samples) };
                        resampler.process_pcm16(slice, channels, sample_rate, out_stereo_48k);
                    }
                }
                NativeFormat::Float32 {
                    sample_rate,
                    channels,
                } => {
                    if is_silent {
                        resampler.process_silence(num_frames as usize, sample_rate, out_stereo_48k);
                    } else {
                        let total_samples = num_frames as usize * channels as usize;
                        let slice =
                            unsafe { std::slice::from_raw_parts(data_ptr as *const f32, total_samples) };
                        resampler.process_f32(slice, channels, sample_rate, out_stereo_48k);
                    }
                }
            }
        }

        unsafe {
            capture_client
                .ReleaseBuffer(num_frames)
                .context("ReleaseBuffer failed")?;
        }
    }
    Ok(())
}

/// Stateful streaming resampler with exact rational phase tracking (`phase_int + phase_num / dst_rate`)
/// preserving inter-packet boundary samples so non-48kHz WASAPI fallback devices (e.g. 44.1 / 88.2 / 96 kHz)
/// have zero long-term floating-point drift and zero packet-boundary clicks.
pub struct StreamResampler {
    src_rate: u32,
    dst_rate: u32,
    phase_int: i64,
    phase_num: u64,
    prev_frame: Option<[f32; 2]>,
    scratch: Vec<[f32; 2]>,
}

impl StreamResampler {
    pub fn new(dst_rate: u32) -> Self {
        Self {
            src_rate: dst_rate,
            dst_rate: dst_rate.max(1),
            phase_int: 0,
            phase_num: 0,
            prev_frame: None,
            scratch: Vec::with_capacity(1024),
        }
    }

    pub fn reset(&mut self) {
        self.phase_int = 0;
        self.phase_num = 0;
        self.prev_frame = None;
        self.scratch.clear();
    }

    fn ensure_rate(&mut self, src_rate: u32) {
        let clean_rate = if src_rate == 0 { self.dst_rate } else { src_rate };
        if self.src_rate != clean_rate {
            self.reset();
            self.src_rate = clean_rate;
        }
    }

    #[inline]
    fn advance_phase(&mut self) {
        self.phase_num += self.src_rate as u64;
        let dst = self.dst_rate as u64;
        let carry = self.phase_num / dst;
        self.phase_num %= dst;
        self.phase_int += carry as i64;
    }

    pub fn process_silence(&mut self, in_frames: usize, src_rate: u32, out: &mut Vec<i16>) {
        if in_frames == 0 {
            return;
        }
        self.ensure_rate(src_rate);
        if self.src_rate == self.dst_rate {
            out.resize(out.len() + in_frames * 2, 0);
            self.prev_frame = Some([0.0, 0.0]);
            self.phase_int = 0;
            self.phase_num = 0;
            return;
        }
        self.scratch.clear();
        self.scratch.resize(in_frames, [0.0, 0.0]);
        self.resample_scratch(out);
    }

    pub fn process_pcm16(
        &mut self,
        input: &[i16],
        channels: u16,
        src_rate: u32,
        out: &mut Vec<i16>,
    ) {
        let ch = channels.max(1) as usize;
        let in_frames = input.len() / ch;
        if in_frames == 0 {
            return;
        }
        self.ensure_rate(src_rate);
        if ch == 2 && self.src_rate == self.dst_rate {
            out.extend_from_slice(&input[..in_frames * 2]);
            let last_l = input[(in_frames - 1) * 2] as f32;
            let last_r = input[(in_frames - 1) * 2 + 1] as f32;
            self.prev_frame = Some([last_l, last_r]);
            self.phase_int = 0;
            self.phase_num = 0;
            return;
        }
        self.scratch.clear();
        self.scratch.reserve(in_frames);
        for f in 0..in_frames {
            let base = f * ch;
            let l = input[base] as f32;
            let r = if ch >= 2 { input[base + 1] as f32 } else { l };
            self.scratch.push([l, r]);
        }
        if self.src_rate == self.dst_rate {
            out.reserve(in_frames * 2);
            for &[l, r] in &self.scratch {
                out.push(l as i16);
                out.push(r as i16);
            }
            self.prev_frame = self.scratch.last().copied();
            self.phase_int = 0;
            self.phase_num = 0;
            return;
        }
        self.resample_scratch(out);
    }

    pub fn process_f32(
        &mut self,
        input: &[f32],
        channels: u16,
        src_rate: u32,
        out: &mut Vec<i16>,
    ) {
        let ch = channels.max(1) as usize;
        let in_frames = input.len() / ch;
        if in_frames == 0 {
            return;
        }
        self.ensure_rate(src_rate);
        self.scratch.clear();
        self.scratch.reserve(in_frames);
        for f in 0..in_frames {
            let base = f * ch;
            let l = input[base].clamp(-1.0, 1.0) * 32767.0;
            let r = if ch >= 2 {
                input[base + 1].clamp(-1.0, 1.0) * 32767.0
            } else {
                l
            };
            self.scratch.push([l, r]);
        }
        if self.src_rate == self.dst_rate {
            out.reserve(in_frames * 2);
            for &[l, r] in &self.scratch {
                out.push(l.round().clamp(-32768.0, 32767.0) as i16);
                out.push(r.round().clamp(-32768.0, 32767.0) as i16);
            }
            self.prev_frame = self.scratch.last().copied();
            self.phase_int = 0;
            self.phase_num = 0;
            return;
        }
        self.resample_scratch(out);
    }

    fn resample_scratch(&mut self, out: &mut Vec<i16>) {
        let in_frames = self.scratch.len();
        if in_frames == 0 {
            return;
        }
        if self.prev_frame.is_none() && self.phase_int < 0 {
            self.phase_int = 0;
            self.phase_num = 0;
        }
        let est_out = ((in_frames as u64 * self.dst_rate as u64) / self.src_rate.max(1) as u64
            + 2) as usize
            * 2;
        out.reserve(est_out);

        let max_idx = (in_frames - 1) as i64;
        let inv_dst = 1.0f32 / self.dst_rate as f32;
        while self.phase_int < max_idx || (self.phase_int == max_idx && self.phase_num == 0) {
            let frac = self.phase_num as f32 * inv_dst;
            let (p0, p1) = if self.phase_int < 0 {
                let prev = self.prev_frame.unwrap_or(self.scratch[0]);
                (prev, self.scratch[0])
            } else {
                let idx0 = self.phase_int as usize;
                let idx1 = (idx0 + 1).min(in_frames - 1);
                (self.scratch[idx0], self.scratch[idx1])
            };

            let l = (p0[0] + (p1[0] - p0[0]) * frac)
                .round()
                .clamp(-32768.0, 32767.0) as i16;
            let r = (p0[1] + (p1[1] - p0[1]) * frac)
                .round()
                .clamp(-32768.0, 32767.0) as i16;
            out.push(l);
            out.push(r);
            self.advance_phase();
        }

        self.prev_frame = self.scratch.last().copied();
        self.phase_int -= in_frames as i64;
    }

    /// Flushes any held sub-sample tail at end-of-stream using the last input frame.
    #[cfg(test)]
    pub fn flush(&mut self, out: &mut Vec<i16>) {
        if self.src_rate == self.dst_rate {
            return;
        }
        let Some(prev) = self.prev_frame else {
            return;
        };
        let l = prev[0].round().clamp(-32768.0, 32767.0) as i16;
        let r = prev[1].round().clamp(-32768.0, 32767.0) as i16;
        while self.phase_int < 0 {
            out.push(l);
            out.push(r);
            self.advance_phase();
        }
    }
}

#[cfg(test)]
fn convert_f32_to_stereo_48k(
    input: &[f32],
    channels: u16,
    src_rate: u32,
    out: &mut Vec<i16>,
) {
    let mut resampler = StreamResampler::new(TARGET_SAMPLE_RATE);
    resampler.process_f32(input, channels, src_rate, out);
    resampler.flush(out);
}

/// Applies gain & mute in place and computes stereo RMS and peak levels in 0.0..=1.0.
pub fn apply_gain_and_measure(samples: &mut [i16], gain: f32, muted: bool) -> AudioLevels {
    if muted || gain <= 0.0001 {
        samples.fill(0);
        return AudioLevels::default();
    }

    let mut sum_sq_l = 0.0f64;
    let mut sum_sq_r = 0.0f64;
    let mut peak_l = 0.0f32;
    let mut peak_r = 0.0f32;

    let frames = samples.len() / 2;
    for chunk in samples.as_chunks_mut::<2>().0 {
        let l = (chunk[0] as f32 / 32768.0) * gain;
        let r = (chunk[1] as f32 / 32768.0) * gain;

        // Soft clip above 0.95 to avoid harsh digital clipping at high gain
        let l_out = soft_clip(l);
        let r_out = soft_clip(r);

        chunk[0] = (l_out * 32767.0).round() as i16;
        chunk[1] = (r_out * 32767.0).round() as i16;

        let al = l_out.abs();
        let ar = r_out.abs();
        if al > peak_l {
            peak_l = al;
        }
        if ar > peak_r {
            peak_r = ar;
        }
        sum_sq_l += (l_out as f64) * (l_out as f64);
        sum_sq_r += (r_out as f64) * (r_out as f64);
    }

    let denom = frames.max(1) as f64;
    AudioLevels {
        left_rms: (sum_sq_l / denom).sqrt().clamp(0.0, 1.0) as f32,
        right_rms: (sum_sq_r / denom).sqrt().clamp(0.0, 1.0) as f32,
        left_peak: peak_l.clamp(0.0, 1.0),
        right_peak: peak_r.clamp(0.0, 1.0),
    }
}

#[inline]
fn soft_clip(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.95 {
        x
    } else {
        x.signum() * (0.95 + 0.05 * ((a - 0.95) / 0.05).tanh())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_zeroes_samples_and_levels() {
        let mut buf = vec![16000i16, -16000i16, 16000i16, -16000i16];
        let levels = apply_gain_and_measure(&mut buf, 1.0, true);
        assert!(buf.iter().all(|&s| s == 0));
        assert_eq!(levels.left_peak, 0.0);
        assert_eq!(levels.right_peak, 0.0);
    }

    #[test]
    fn gain_scales_and_soft_clips() {
        let mut buf = vec![16384i16, -16384i16, 32000i16, -32000i16];
        let levels = apply_gain_and_measure(&mut buf, 2.0, false);
        assert!(levels.left_peak > 0.7 && levels.left_peak <= 1.0);
        assert!(levels.right_peak > 0.7 && levels.right_peak <= 1.0);
        assert!(buf[2] > 28000);
        assert!(buf[3] < -28000);
    }

    #[test]
    fn converts_mono_f32_44100_to_stereo_48000() {
        let input = vec![0.5f32; 441]; // 10ms mono at 44.1kHz
        let mut out = Vec::new();
        convert_f32_to_stereo_48k(&input, 1, 44_100, &mut out);
        // Expected ~480 stereo frames = 960 samples
        assert_eq!(out.len(), 960);
        assert!((out[0] - 16384).abs() <= 2);
        assert_eq!(out[0], out[1]);
    }

    #[test]
    fn stateful_resampler_matches_contiguous_44100_to_48000_across_small_packets() {
        let total_in_frames = 44_100usize;
        let mut full_stereo = Vec::with_capacity(total_in_frames * 2);
        for i in 0..total_in_frames {
            let t = i as f32 / 44_100.0;
            let l = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.6;
            let r = (2.0 * std::f32::consts::PI * 660.0 * t).sin() * 0.6;
            full_stereo.push(l);
            full_stereo.push(r);
        }

        let mut single_shot = StreamResampler::new(TARGET_SAMPLE_RATE);
        let mut expected = Vec::new();
        single_shot.process_f32(&full_stereo, 2, 44_100, &mut expected);
        single_shot.flush(&mut expected);

        // Stream the exact same 1-second audio in realistic irregular 132-frame (~3ms) WASAPI packets
        let mut streaming = StreamResampler::new(TARGET_SAMPLE_RATE);
        let mut streamed = Vec::new();
        for chunk in full_stereo.chunks(132 * 2) {
            streaming.process_f32(chunk, 2, 44_100, &mut streamed);
        }
        streaming.flush(&mut streamed);

        assert_eq!(
            streamed.len(),
            expected.len(),
            "streaming 132-frame chunks must not lose fractional frames"
        );
        let out_frames = streamed.len() / 2;
        assert!(
            (out_frames as i64 - 48_000).abs() <= 1,
            "expected ~48000 output frames, got {out_frames}"
        );
        let max_diff = streamed
            .iter()
            .zip(expected.iter())
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 1,
            "streaming resampler diverged from contiguous reference by {max_diff} LSB"
        );
    }

    #[test]
    fn trim_capture_queue_smooth_preserves_stereo_alignment_and_crossfades() {
        let mut q: VecDeque<i16> = VecDeque::new();
        // Fill 14 chunks: first 11 chunks at +20_000 / -20_000, last 3 chunks at -20_000 / +20_000
        for _ in 0..(SAMPLES_PER_CHUNK * 11 / 2) {
            q.push_back(20_000);
            q.push_back(-20_000);
        }
        for _ in 0..(SAMPLES_PER_CHUNK * 3 / 2) {
            q.push_back(-20_000);
            q.push_back(20_000);
        }

        assert!(trim_capture_queue_smooth(
            &mut q,
            SAMPLES_PER_CHUNK * 12,
            SAMPLES_PER_CHUNK * 3
        ));
        assert_eq!(q.len(), SAMPLES_PER_CHUNK * 3);
        assert_eq!(q.len() % 2, 0);

        // First post-cut sample must crossfade smoothly from +20_000 toward -20_000 (not jump 40_000 in 1 sample)
        let first_step = (q[0] as i32 - 20_000).abs();
        assert!(
            first_step < 1_000,
            "expected smooth crossfade at splice boundary, got step {first_step}"
        );
        // After 64 crossfade frames, signal reaches the post-cut value
        assert_eq!(q[64 * 2], -20_000);
        assert_eq!(q[64 * 2 + 1], 20_000);
    }

    #[test]
    fn soft_clip_is_monotonic_and_c1_continuous_across_knee() {
        // Linear unity region for |x| <= 0.95
        for &x in &[-0.95f32, -0.5, 0.0, 0.5, 0.95] {
            assert_eq!(soft_clip(x), x);
        }

        // Strict monotonicity through both -0.95 and +0.95 knees (no foldback cliff),
        // up to 4x knee-width past the knee where f32 tanh approaches 1.0 within ~1 ULP
        let mut prev = f32::NEG_INFINITY;
        for i in -2300..=2300 {
            let x = i as f32 * 0.0005; // [-1.15, +1.15]
            let y = soft_clip(x);
            assert!(
                y > prev,
                "soft_clip must be strictly increasing at x={x}: prev={prev}, y={y}"
            );
            assert!(y.abs() <= 1.0, "soft_clip out of [-1, 1] at x={x}: {y}");
            assert!(
                (soft_clip(-x) + y).abs() < 1e-6,
                "soft_clip must be odd-symmetric at x={x}"
            );
            prev = y;
        }

        // Non-decreasing saturation out to extreme overdrive
        let mut prev_hi = soft_clip(-5.0);
        for i in -499..=500 {
            let x = i as f32 * 0.01;
            let y = soft_clip(x);
            assert!(y >= prev_hi && y.abs() <= 1.0);
            prev_hi = y;
        }

        // C0 continuity and C1 derivative continuity (slope == 1.0) across ±0.95
        let h = 1e-3f32;
        for &knee in &[0.95f32, -0.95f32] {
            let y_knee = soft_clip(knee);
            let y_minus = soft_clip(knee - h);
            let y_plus = soft_clip(knee + h);

            assert!(
                (y_plus - y_knee).abs() < 1.1 * h && (y_knee - y_minus).abs() < 1.1 * h,
                "C0 discontinuity at knee={knee}: y_minus={y_minus}, y_knee={y_knee}, y_plus={y_plus}"
            );

            let d_left = (y_knee - y_minus) / h;
            let d_right = (y_plus - y_knee) / h;
            assert!(
                (d_left - 1.0).abs() < 1e-3 && (d_right - 1.0).abs() < 1e-3,
                "C1 derivative mismatch at knee={knee}: d_left={d_left}, d_right={d_right}"
            );
            assert!(
                (d_right - d_left).abs() < 1e-3,
                "slope jump at knee={knee}: d_left={d_left}, d_right={d_right}"
            );
        }
    }

    #[test]
    fn sample_clock_stamper_handles_jitter_idle_resume_and_crystal_drift() {
        // 1. +-3.5 ms polling jitter: delta_ts stays strictly within 10_000 +- 50 us
        let mut stamper = SampleClockStamper::new();
        let base_us: i64 = 1_000_000;
        let mut prev_ts = stamper.next_ts_us(base_us + 3_500);
        let jitter_pattern: [i64; 10] = [
            -3_500, 3_500, -2_800, 3_100, -1_200, 2_900, -3_400, 1_800, -3_500, 3_500,
        ];
        for i in 1..=500i64 {
            let jitter = jitter_pattern[(i as usize) % jitter_pattern.len()];
            let wall_est = base_us + i * CHUNK_DURATION_US_I64 + jitter;
            let ts = stamper.next_ts_us(wall_est);
            let delta = ts - prev_ts;
            assert!(
                (9_950..=10_050).contains(&delta),
                "jitter chunk {i}: delta_ts={delta} us outside 10_000 +- 50 us"
            );
            prev_ts = ts;
        }
        let ideal_end = base_us + 500 * CHUNK_DURATION_US_I64;
        assert!(
            (prev_ts - ideal_end).abs() < 5_000,
            "stamper drifted too far under zero-mean jitter: prev_ts={prev_ts}, ideal={ideal_end}"
        );

        // 2. Idle silence keepalive -> active WASAPI resume stays contiguous (no +1 us clamp)
        // Simulate 28 ms silence gap before idle keepalive kicks in (wall_est = now - 10 ms -> +18 ms ahead)
        let mut wall_now = ideal_end + 28_000;
        for i in 0..20 {
            let idle_wall_est = wall_now - CHUNK_DURATION_US_I64;
            let ts = stamper.next_ts_us(idle_wall_est);
            let delta = ts - prev_ts;
            assert!(
                (9_950..=10_050).contains(&delta),
                "idle chunk {i}: delta_ts={delta} us outside 10_000 +- 50 us"
            );
            prev_ts = ts;
            wall_now += 10_500; // typical 2 ms sleep polling cadence during silence
        }
        // Active WASAPI resumes immediately (5 ms after last idle chunk, with queued_age = 10 ms)
        wall_now += 5_000;
        for i in 0..30i64 {
            let active_wall_est = wall_now + i * CHUNK_DURATION_US_I64 - CHUNK_DURATION_US_I64;
            let ts = stamper.next_ts_us(active_wall_est);
            let delta = ts - prev_ts;
            assert!(
                (9_950..=10_050).contains(&delta),
                "post-idle active chunk {i}: delta_ts={delta} us outside 10_000 +- 50 us"
            );
            prev_ts = ts;
        }

        // 3. +-50 ppm crystal drift tracking over 60 seconds (6,000 chunks)
        for &ppm in &[50.0f64, -50.0f64] {
            let mut drift_stamper = SampleClockStamper::new();
            let step_us = CHUNK_DURATION_US * (1.0 + ppm * 1e-6); // 10_000.5 or 9_999.5 us
            let mut last_ts = drift_stamper.next_ts_us(base_us);
            let mut last_wall = base_us;
            for i in 1..=6_000i64 {
                last_wall = base_us + (i as f64 * step_us).round() as i64;
                let ts = drift_stamper.next_ts_us(last_wall);
                let delta = ts - last_ts;
                assert!(
                    (9_950..=10_050).contains(&delta),
                    "{ppm} ppm chunk {i}: delta_ts={delta} us outside 10_000 +- 50 us"
                );
                last_ts = ts;
            }
            // Theoretical steady-state lag is (0.5 us) / 0.002 = 250 us
            let final_err = (last_ts - last_wall).abs();
            assert!(
                final_err < 400,
                "{ppm} ppm drift did not lock cleanly: final_err={final_err} us"
            );
        }

        // 4. Re-anchor on |drift| > 40_000 us and on explicit reset()
        let stall_wall = prev_ts + 120_000;
        let reanchored = stamper.next_ts_us(stall_wall);
        assert_eq!(reanchored, stall_wall);

        stamper.reset();
        let after_reset_ahead = stamper.next_ts_us(reanchored + 85_000);
        assert_eq!(after_reset_ahead, reanchored + 85_000);

        // Even if reset() is followed by an older wall estimate, output remains strictly monotonic
        stamper.reset();
        let after_reset_behind = stamper.next_ts_us(after_reset_ahead - 5_000);
        assert_eq!(after_reset_behind, after_reset_ahead + 1);
    }
}
