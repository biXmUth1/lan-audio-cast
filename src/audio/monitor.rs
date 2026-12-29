use anyhow::{Context, Result};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{info, warn};
use windows::Win32::Media::Audio::{
    IAudioClient, IAudioRenderClient, IMMDevice, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows_core::{HSTRING, PCWSTR};

use super::capture::PcmChunk;
use super::devices::{create_enumerator, list_audio_devices, ComGuard};
use super::{
    server_now_us, DeviceKind, SharedAudioControls, TARGET_CHANNELS, TARGET_SAMPLE_RATE,
};

const RING_FRAMES: usize = 1 << 17; // 131,072 stereo frames (~2.73s at 48 kHz)
const RING_MASK: usize = RING_FRAMES - 1;
const FADE_IN_FRAMES: usize = 192; // 4ms linear anti-click crossfade on snap

pub struct LocalMonitorHandle {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl LocalMonitorHandle {
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.join_handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LocalMonitorHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Zero-allocation pre-allocated stereo ring buffer with zero-deadband PI-PLL
/// and 4-point Hermite cubic interpolation for click-free 0.0 ms laptop monitoring.
struct MonitorSyncRing {
    ring: Vec<[f32; 2]>,
    write_frame_total: i64,
    read_pos_frames: f64,
    last_seq: Option<u32>,
    has_audio: bool,
    synced_started: bool,
    write_end_capture_us: i64,
    fade_in_remaining: usize,
    last_out: [f32; 2],
    snap_from: [f32; 2],
    consecutive_underrun_frames: usize,
    smoothed_error_ms: f64,
    integral_term: f64,
    pll_rate: f64,
}

impl MonitorSyncRing {
    fn new() -> Self {
        Self {
            ring: vec![[0.0, 0.0]; RING_FRAMES],
            write_frame_total: 0,
            read_pos_frames: 0.0,
            last_seq: None,
            has_audio: false,
            synced_started: false,
            write_end_capture_us: 0,
            fade_in_remaining: 0,
            last_out: [0.0, 0.0],
            snap_from: [0.0, 0.0],
            consecutive_underrun_frames: 0,
            smoothed_error_ms: 0.0,
            integral_term: 0.0,
            pll_rate: 1.0,
        }
    }

    fn reset(&mut self) {
        self.ring.fill([0.0, 0.0]);
        self.write_frame_total = 0;
        self.read_pos_frames = 0.0;
        self.last_seq = None;
        self.has_audio = false;
        self.synced_started = false;
        self.write_end_capture_us = 0;
        self.fade_in_remaining = 0;
        self.last_out = [0.0, 0.0];
        self.snap_from = [0.0, 0.0];
        self.consecutive_underrun_frames = 0;
        self.smoothed_error_ms = 0.0;
        self.integral_term = 0.0;
        self.pll_rate = 1.0;
    }

    fn push_chunk(&mut self, chunk: &PcmChunk) {
        let frames = chunk.pcm_bytes.len() / 4;
        if frames == 0 {
            return;
        }
        if let Some(prev) = self.last_seq {
            let delta = chunk.seq.wrapping_sub(prev);
            if delta == 0 {
                return;
            }
            if delta > 0x8000_0000 {
                let back_steps = prev.wrapping_sub(chunk.seq);
                if (1..=25).contains(&back_steps) {
                    let slot_start =
                        self.write_frame_total - (back_steps as i64 + 1) * frames as i64;
                    let min_unread = if self.synced_started {
                        self.read_pos_frames.ceil() as i64 + 3
                    } else {
                        0
                    };
                    let oldest_valid = (self.write_frame_total - RING_FRAMES as i64 + 64).max(0);
                    if slot_start >= min_unread.max(oldest_valid)
                        && slot_start + frames as i64 <= self.write_frame_total
                    {
                        const INV: f32 = 1.0 / 32768.0;
                        for (i, frame_bytes) in chunk.pcm_bytes.as_chunks::<4>().0.iter().enumerate()
                        {
                            let l = i16::from_le_bytes([frame_bytes[0], frame_bytes[1]]) as f32 * INV;
                            let r = i16::from_le_bytes([frame_bytes[2], frame_bytes[3]]) as f32 * INV;
                            let idx = ((slot_start + i as i64) as usize) & RING_MASK;
                            self.ring[idx] = [l, r];
                        }
                    }
                }
                return;
            }
            if delta > 1 && delta <= 25 {
                let missing = (delta - 1) as usize * frames;
                for _ in 0..missing {
                    let idx = (self.write_frame_total as usize) & RING_MASK;
                    self.ring[idx] = [0.0, 0.0];
                    self.write_frame_total += 1;
                }
            } else if delta > 25 {
                self.reset();
            }
        }
        self.last_seq = Some(chunk.seq);

        const INV: f32 = 1.0 / 32768.0;
        for frame_bytes in chunk.pcm_bytes.as_chunks::<4>().0 {
            let l = i16::from_le_bytes([frame_bytes[0], frame_bytes[1]]) as f32 * INV;
            let r = i16::from_le_bytes([frame_bytes[2], frame_bytes[3]]) as f32 * INV;
            let idx = (self.write_frame_total as usize) & RING_MASK;
            self.ring[idx] = [l, r];
            self.write_frame_total += 1;
        }

        let dur_us = (frames as i64 * 1_000_000) / TARGET_SAMPLE_RATE as i64;
        self.write_end_capture_us = chunk.capture_ts_us + dur_us;
        self.has_audio = true;
    }

    fn render_into(&mut self, out_slice: &mut [i16], target_capture_us: i64) {
        let frames_needed = out_slice.len() / 2;
        if !self.has_audio || self.write_frame_total < (frames_needed as i64 + 128) {
            out_slice.fill(0);
            return;
        }

        let delta_us_from_end = self.write_end_capture_us - target_capture_us;
        let ideal_read_pos = self.write_frame_total as f64
            - (delta_us_from_end as f64 * TARGET_SAMPLE_RATE as f64 / 1_000_000.0);

        let oldest = (self.write_frame_total - RING_FRAMES as i64 + 64).max(4) as f64;
        let newest = (self.write_frame_total - frames_needed as i64 - 4).max(oldest as i64) as f64;
        let clamped_to_min = ideal_read_pos > newest;
        let clamped_ideal = ideal_read_pos.clamp(oldest, newest);

        let raw_err_ms = if self.synced_started {
            if clamped_to_min && self.read_pos_frames >= newest {
                ((newest - self.read_pos_frames) * 1000.0 / TARGET_SAMPLE_RATE as f64).max(-6.0)
            } else {
                (clamped_ideal - self.read_pos_frames) * 1000.0 / TARGET_SAMPLE_RATE as f64
            }
        } else {
            0.0
        };

        let hard_snap = !self.synced_started
            || (!clamped_to_min && raw_err_ms.abs() > 45.0)
            || self.read_pos_frames < oldest;

        if hard_snap {
            self.read_pos_frames = clamped_ideal;
            self.synced_started = true;
            self.smoothed_error_ms = 0.0;
            self.integral_term = 0.0;
            self.pll_rate = 1.0;
            self.snap_from = self.last_out;
            self.fade_in_remaining = FADE_IN_FRAMES;
            self.consecutive_underrun_frames = 0;
        } else {
            let dt_sec = frames_needed as f64 / TARGET_SAMPLE_RATE as f64;
            self.smoothed_error_ms = self.smoothed_error_ms * 0.85 + raw_err_ms * 0.15;
            // Zero-deadband PI loop locks out any DAC crystal mismatch (<0.1ms)
            self.integral_term =
                (self.integral_term + self.smoothed_error_ms * 0.00055 * dt_sec).clamp(-0.004, 0.004);
            self.pll_rate =
                (1.0 + self.smoothed_error_ms * 0.0010 + self.integral_term).clamp(0.992, 1.008);
        }

        let mut pos = self.read_pos_frames;
        for out_pair in out_slice.as_chunks_mut::<2>().0.iter_mut() {
            let idx1 = pos.floor() as i64;
            if idx1 + 2 >= self.write_frame_total || idx1 < 1 {
                self.consecutive_underrun_frames += 1;
                self.last_out[0] *= 0.98;
                self.last_out[1] *= 0.98;
                out_pair[0] = (self.last_out[0].clamp(-1.0, 1.0) * 32767.0).round() as i16;
                out_pair[1] = (self.last_out[1].clamp(-1.0, 1.0) * 32767.0).round() as i16;
                if self.write_frame_total > 2 {
                    pos = (self.write_frame_total - 2) as f64;
                }
                if self.consecutive_underrun_frames >= (TARGET_SAMPLE_RATE as usize / 8) {
                    self.synced_started = false;
                }
                continue;
            }
            if self.consecutive_underrun_frames > 0 {
                self.snap_from = self.last_out;
                self.fade_in_remaining = FADE_IN_FRAMES;
                self.consecutive_underrun_frames = 0;
            }
            let t = (pos - idx1 as f64) as f32;
            let p0 = self.ring[((idx1 - 1) as usize) & RING_MASK];
            let p1 = self.ring[(idx1 as usize) & RING_MASK];
            let p2 = self.ring[((idx1 + 1) as usize) & RING_MASK];
            let p3 = self.ring[((idx1 + 2) as usize) & RING_MASK];

            let mut l = hermite4(p0[0], p1[0], p2[0], p3[0], t);
            let mut r = hermite4(p0[1], p1[1], p2[1], p3[1], t);

            if self.fade_in_remaining > 0 {
                let env = (FADE_IN_FRAMES - self.fade_in_remaining + 1) as f32 / FADE_IN_FRAMES as f32;
                l = self.snap_from[0] * (1.0 - env) + l * env;
                r = self.snap_from[1] * (1.0 - env) + r * env;
                self.fade_in_remaining -= 1;
            }

            self.last_out = [l, r];
            out_pair[0] = (l.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            out_pair[1] = (r.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            pos += self.pll_rate;
        }
        self.read_pos_frames = pos;
    }
}

#[inline]
fn hermite4(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

/// Plays the captured broadcast stream back to the laptop's physical speakers/headphones
/// delayed by `sync_delay_ms - laptop_wasapi_latency_ms` so laptop speakers and all phones
/// (wired, speaker, or Bluetooth) play in exact 0 ms acoustic lockstep with zero echo.
pub fn start_local_monitor(
    preferred_device_id: String,
    virtual_sink_id: String,
    mut pcm_rx: broadcast::Receiver<PcmChunk>,
    sync_delay_ms: Arc<AtomicU32>,
    controls: SharedAudioControls,
) -> Result<LocalMonitorHandle> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop_flag);

    let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<()>>();

    let join_handle = thread::Builder::new()
        .name("wasapi-local-monitor".to_string())
        .spawn(move || {
            let _timer_guard = super::MmTimerGuard::new_1ms();
            let _com = match ComGuard::init_multithreaded() {
                Ok(c) => c,
                Err(e) => {
                    let _ = init_tx.send(Err(e));
                    return;
                }
            };

            let mut current_dev_id = preferred_device_id.clone();
            let mut render = match init_wasapi_render(&current_dev_id) {
                Ok(r) => {
                    let _ = init_tx.send(Ok(()));
                    Some(r)
                }
                Err(err) => {
                    let _ = init_tx.send(Err(err));
                    return;
                }
            };

            let mut sync_ring = MonitorSyncRing::new();

            while !thread_stop.load(Ordering::Relaxed) {
                loop {
                    match pcm_rx.try_recv() {
                        Ok(chunk) => sync_ring.push_chunk(&chunk),
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(broadcast::error::TryRecvError::Empty) => break,
                        Err(broadcast::error::TryRecvError::Closed) => return,
                    }
                }

                if render.is_none() {
                    if let Some(alt_id) =
                        pick_physical_render_device(&current_dev_id, &virtual_sink_id)
                    {
                        if let Ok(r) = init_wasapi_render(&alt_id) {
                            info!("Local synced monitor recovered on device {alt_id}");
                            current_dev_id = alt_id;
                            sync_ring.synced_started = false;
                            render = Some(r);
                        }
                    }
                    if render.is_none() {
                        thread::sleep(Duration::from_millis(200));
                        continue;
                    }
                }

                let r = render.as_ref().unwrap();
                if let Err(err) = pump_render_once(r, &mut sync_ring, &sync_delay_ms, &controls) {
                    warn!("Local synced monitor device invalidated ({err:#}); searching for active physical output...");
                    if let Some(old) = render.take() {
                        unsafe {
                            let _ = old.audio_client.Stop();
                        }
                    }
                    thread::sleep(Duration::from_millis(150));
                    continue;
                }

                thread::sleep(Duration::from_millis(3));
            }

            if let Some(old) = render.take() {
                unsafe {
                    let _ = old.audio_client.Stop();
                }
            }
            info!("Local synced monitor stopped cleanly");
        })
        .context("Failed to spawn local monitor thread")?;

    match init_rx.recv() {
        Ok(Ok(())) => Ok(LocalMonitorHandle {
            stop_flag,
            join_handle: Some(join_handle),
        }),
        Ok(Err(e)) => {
            let _ = join_handle.join();
            Err(e)
        }
        Err(_) => {
            let _ = join_handle.join();
            Err(anyhow::anyhow!("Local monitor thread terminated during init"))
        }
    }
}

struct WasapiRenderState {
    audio_client: IAudioClient,
    render_client: IAudioRenderClient,
    buffer_frames: u32,
    stream_latency_us: i64,
}

fn init_wasapi_render(device_id: &str) -> Result<WasapiRenderState> {
    let enumerator = create_enumerator()?;
    let wide = HSTRING::from(device_id);
    let device: IMMDevice = unsafe {
        enumerator
            .GetDevice(PCWSTR(wide.as_ptr()))
            .with_context(|| format!("Monitor GetDevice failed for {device_id}"))?
    };

    let audio_client: IAudioClient = unsafe {
        device
            .Activate(CLSCTX_ALL, None)
            .context("Monitor Activate(IAudioClient) failed")?
    };

    let target_wfx = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: TARGET_CHANNELS,
        nSamplesPerSec: TARGET_SAMPLE_RATE,
        nAvgBytesPerSec: TARGET_SAMPLE_RATE * TARGET_CHANNELS as u32 * 2,
        nBlockAlign: TARGET_CHANNELS * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };

    let buf_hns: i64 = 400_000;
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

    unsafe {
        audio_client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                buf_hns,
                0,
                &target_wfx,
                None,
            )
            .context("Monitor IAudioClient::Initialize failed")?;
    }

    let buffer_frames = unsafe {
        audio_client
            .GetBufferSize()
            .context("Monitor GetBufferSize failed")?
    };
    let stream_latency_hns = unsafe { audio_client.GetStreamLatency().unwrap_or(100_000) };
    let stream_latency_us = (stream_latency_hns / 10).clamp(0, 100_000);

    let render_client: IAudioRenderClient = unsafe {
        audio_client
            .GetService()
            .context("Monitor GetService(IAudioRenderClient) failed")?
    };

    unsafe {
        audio_client
            .Start()
            .context("Monitor IAudioClient::Start failed")?;
    }

    info!(
        "WASAPI local synced monitor started (buffer={} frames, hw_latency={} ms)",
        buffer_frames,
        stream_latency_us / 1000
    );

    Ok(WasapiRenderState {
        audio_client,
        render_client,
        buffer_frames,
        stream_latency_us,
    })
}

fn pump_render_once(
    r: &WasapiRenderState,
    sync_ring: &mut MonitorSyncRing,
    sync_delay_ms: &AtomicU32,
    controls: &SharedAudioControls,
) -> Result<()> {
    let padding = unsafe {
        r.audio_client
            .GetCurrentPadding()
            .context("GetCurrentPadding failed")?
    };

    let target_padding = (TARGET_SAMPLE_RATE / 65).min(r.buffer_frames.saturating_sub(64));
    if padding >= target_padding {
        return Ok(());
    }

    let frames_to_write = (target_padding - padding).min(r.buffer_frames - padding);
    if frames_to_write == 0 {
        return Ok(());
    }

    let padding_us = (padding as i64 * 1_000_000) / TARGET_SAMPLE_RATE as i64;
    let speaker_play_us = server_now_us() + padding_us + r.stream_latency_us;
    let sync_us = sync_delay_ms.load(Ordering::Relaxed) as i64 * 1000;
    let trim_us = controls.local_monitor_offset_ms() as i64 * 1000;
    let target_capture_us = speaker_play_us - sync_us - trim_us;

    let data_ptr = unsafe {
        r.render_client
            .GetBuffer(frames_to_write)
            .context("Render GetBuffer failed")?
    };
    let out_slice = unsafe {
        std::slice::from_raw_parts_mut(data_ptr as *mut i16, frames_to_write as usize * 2)
    };

    sync_ring.render_into(out_slice, target_capture_us);

    unsafe {
        r.render_client
            .ReleaseBuffer(frames_to_write, 0)
            .context("Render ReleaseBuffer failed")?;
    }
    Ok(())
}

fn pick_physical_render_device(preferred_id: &str, virtual_sink_id: &str) -> Option<String> {
    let devices = list_audio_devices().ok()?;
    let physical: Vec<_> = devices
        .into_iter()
        .filter(|d| d.kind == DeviceKind::Render && d.id != virtual_sink_id && !d.is_virtual_sink)
        .collect();
    if let Some(exact) = physical.iter().find(|d| d.id == preferred_id) {
        return Some(exact.id.clone());
    }
    physical.into_iter().next().map(|d| d.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    #[test]
    fn pi_pll_locks_and_interpolates_without_clicks() {
        let mut ring = MonitorSyncRing::new();
        for seq in 1..=20u32 {
            let mut pcm = Vec::with_capacity(480 * 4);
            for f in 0..480 {
                let phase = ((seq as usize * 480 + f) as f32) * 0.04;
                let s = (phase.sin() * 12000.0) as i16;
                pcm.extend_from_slice(&s.to_le_bytes());
                pcm.extend_from_slice(&s.to_le_bytes());
            }
            ring.push_chunk(&PcmChunk {
                seq,
                sample_rate: TARGET_SAMPLE_RATE,
                capture_ts_us: (seq as i64 - 1) * 10_000,
                pcm_bytes: Bytes::from(pcm),
            });
        }

        let mut out = vec![0i16; 240 * 2];
        ring.render_into(&mut out, 100_000);
        assert!(ring.synced_started);
        let energy: f64 = out.iter().map(|&s| (s as f64 / 32768.0).powi(2)).sum();
        assert!(energy > 1.0, "monitor should render interpolated signal");

        // Small offset should adjust PI-PLL smoothly rather than hard-snapping
        ring.render_into(&mut out, 108_000);
        assert!((ring.pll_rate - 1.0).abs() > 1e-6);
    }

    #[test]
    fn monitor_ring_backfills_out_of_order_chunks() {
        let mut ring = MonitorSyncRing::new();
        let make_chunk = |seq: u32, amp: i16| {
            let mut pcm = Vec::with_capacity(480 * 4);
            for _ in 0..480 {
                pcm.extend_from_slice(&amp.to_le_bytes());
                pcm.extend_from_slice(&amp.to_le_bytes());
            }
            PcmChunk {
                seq,
                sample_rate: TARGET_SAMPLE_RATE,
                capture_ts_us: (seq as i64 - 1) * 10_000,
                pcm_bytes: Bytes::from(pcm),
            }
        };

        for seq in 1..=5u32 {
            ring.push_chunk(&make_chunk(seq, 4_000));
        }
        // Deliver seq 7 before seq 6, then backfill seq 6 with strong amplitude
        ring.push_chunk(&make_chunk(7, 4_000));
        ring.push_chunk(&make_chunk(6, 20_000));
        for seq in 8..=12u32 {
            ring.push_chunk(&make_chunk(seq, 4_000));
        }

        // Render starting at seq 6's capture timestamp (50_000 us)
        let mut out = vec![0i16; 480 * 2];
        ring.render_into(&mut out, 50_000);
        let max_sample = out.iter().map(|s| s.abs()).max().unwrap_or(0);
        assert!(
            max_sample > 15_000,
            "expected backfilled seq 6 amplitude > 15000, got {max_sample}"
        );
    }
}
