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
    let mut active: Option<ActiveWasapi> = Some(initial);
    let mut queue: VecDeque<i16> = VecDeque::with_capacity(SAMPLES_PER_CHUNK * 6);
    let mut scratch_stereo = Vec::<i16>::with_capacity(SAMPLES_PER_CHUNK * 4);
    let mut resampler = StreamResampler::new(TARGET_SAMPLE_RATE);
    let mut delay_line = TapeDelayLine::new();
    let mut analyzer = AudioAnalyzer::new();

    let tick = Duration::from_millis(FRAME_DURATION_MS);
    let mut next_deadline = Instant::now() + tick;
    let mut last_default_poll = Instant::now();
    let mut last_reopen_attempt = Instant::now() - Duration::from_secs(1);
    let mut consecutive_reopen_failures: u32 = 0;
    let mut viz_decimator: u32 = 0;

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
                last_reopen_attempt = Instant::now() - Duration::from_secs(1);
            }
        }

        if !scratch_stereo.is_empty() {
            queue.extend(scratch_stereo.drain(..));
        }

        // Tight latency cap: keep <= 30ms (3 x 10ms chunks) queued so laptop & mobile stay tightly aligned.
        let max_buffered = SAMPLES_PER_CHUNK * 3;
        if queue.len() > max_buffered {
            let excess = queue.len() - SAMPLES_PER_CHUNK;
            let drop_count = excess & !1;
            queue.drain(..drop_count);
        }

        let now = Instant::now();
        if now >= next_deadline {
            // Account for audio age already sitting in queue so capture_ts_us matches real acoustic capture instant
            let queued_frames_before = (queue.len() / 2) as u64;
            let queued_age_us = (queued_frames_before * 1_000_000) / TARGET_SAMPLE_RATE as u64;

            let mut frame_samples = vec![0i16; SAMPLES_PER_CHUNK];
            let available = queue.len().min(SAMPLES_PER_CHUNK);
            for slot in frame_samples.iter_mut().take(available) {
                if let Some(s) = queue.pop_front() {
                    *slot = s;
                }
            }

            // 1. Tap pre-delay laptop input energy
            let input_rms = compute_mono_rms(&frame_samples);

            // 2. Run Analog Tape-Glide Master Delay (0..=5000 ms, Hermite cubic varispeed)
            let target_delay_ms = controls.target_delay_ms();
            let glide_speed = controls.glide_speed();
            let delay_tel =
                delay_line.process_interleaved_i16(&mut frame_samples, target_delay_ms, glide_speed);
            controls.store_delay_telemetry(delay_tel.current_delay_ms, delay_tel.tape_rate);

            // 3. Apply Master Gain / Mute & measure post-delay stereo VU levels
            let gain = controls.gain();
            let muted = controls.is_muted();
            let levels = apply_gain_and_measure(&mut frame_samples, gain, muted);

            let now_us = now
                .saturating_duration_since(server_epoch())
                .as_micros() as i64;
            let capture_ts_us = (now_us - queued_age_us as i64).max(0);

            if let Some(chirp_ev) = controls
                .chirp
                .mix_into_chunk(&mut frame_samples, capture_ts_us)
            {
                on_chirp(chirp_ev);
            }

            let mut buf = BytesMut::with_capacity(SAMPLES_PER_CHUNK * 2);
            for &sample in &frame_samples {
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
                let (spectrum, waveform) = analyzer.analyze_interleaved_i16(&frame_samples);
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

            next_deadline += tick;
            if next_deadline + tick * 3 < Instant::now() {
                next_deadline = Instant::now() + tick;
            }
        } else {
            let remaining = next_deadline.saturating_duration_since(now);
            thread::sleep(remaining.min(Duration::from_millis(2)));
        }
    }

    controls.store_delay_telemetry(controls.target_delay_ms() as f32, 1.0);
    if let Some(old) = active.take() {
        old.stop_quietly();
    }
    info!("WASAPI capture loop stopped cleanly");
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
    if x.abs() <= 0.95 {
        x
    } else {
        x.tanh()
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
}
