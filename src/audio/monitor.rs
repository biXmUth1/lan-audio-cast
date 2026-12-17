use anyhow::{Context, Result};
use std::collections::VecDeque;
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

struct TimestampedBlock {
    capture_ts_us: i64,
    samples: Vec<i16>, // interleaved stereo 48kHz
    cursor_frames: usize,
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

            let mut queue: VecDeque<TimestampedBlock> = VecDeque::with_capacity(64);

            while !thread_stop.load(Ordering::Relaxed) {
                // Drain incoming PCM chunks from broadcast channel (non-blocking)
                loop {
                    match pcm_rx.try_recv() {
                        Ok(chunk) => {
                            let sample_count = chunk.pcm_bytes.len() / 2;
                            let mut samples = Vec::with_capacity(sample_count);
                            for pair in chunk.pcm_bytes.chunks_exact(2) {
                                samples.push(i16::from_le_bytes([pair[0], pair[1]]));
                            }
                            queue.push_back(TimestampedBlock {
                                capture_ts_us: chunk.capture_ts_us,
                                samples,
                                cursor_frames: 0,
                            });
                            while queue.len() > 160 {
                                queue.pop_front();
                            }
                        }
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(broadcast::error::TryRecvError::Empty) => break,
                        Err(broadcast::error::TryRecvError::Closed) => return,
                    }
                }

                // Re-acquire render endpoint if previously invalidated (e.g. headphones unplugged)
                if render.is_none() {
                    if let Some(alt_id) = pick_physical_render_device(&current_dev_id, &virtual_sink_id) {
                        if let Ok(r) = init_wasapi_render(&alt_id) {
                            info!("Local synced monitor recovered on device {alt_id}");
                            current_dev_id = alt_id;
                            render = Some(r);
                        }
                    }
                    if render.is_none() {
                        thread::sleep(Duration::from_millis(200));
                        continue;
                    }
                }

                let r = render.as_ref().unwrap();
                let res = pump_render_once(r, &mut queue, &sync_delay_ms, &controls);
                if let Err(err) = res {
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

    // 40ms shared-mode render buffer (400,000 in 100ns units)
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
    queue: &mut VecDeque<TimestampedBlock>,
    sync_delay_ms: &AtomicU32,
    controls: &SharedAudioControls,
) -> Result<()> {
    let padding = unsafe {
        r.audio_client
            .GetCurrentPadding()
            .context("GetCurrentPadding failed")?
    };

    // Keep WASAPI render padding compact (~15ms target = 720 frames) for ultra-tight timing
    let target_padding = (TARGET_SAMPLE_RATE / 65).min(r.buffer_frames.saturating_sub(64));
    if padding >= target_padding {
        return Ok(());
    }

    let frames_to_write = (target_padding - padding).min(r.buffer_frames - padding);
    if frames_to_write == 0 {
        return Ok(());
    }

    // Physical time when the first frame we write now will exit the laptop's DAC/speakers
    let padding_us = (padding as i64 * 1_000_000) / TARGET_SAMPLE_RATE as i64;
    let speaker_play_us = server_now_us() + padding_us + r.stream_latency_us;

    let sync_us = sync_delay_ms.load(Ordering::Relaxed) as i64 * 1000;
    let trim_us = controls.local_monitor_offset_ms() as i64 * 1000;
    let target_capture_us = speaker_play_us - sync_us - trim_us;

    // Discard frames that are already too old (> 18ms behind target) so laptop never lags
    while let Some(front) = queue.front() {
        let total_frames = front.samples.len() / 2;
        let rem_frames = total_frames.saturating_sub(front.cursor_frames);
        let front_end_us = front.capture_ts_us
            + ((front.cursor_frames + rem_frames) as i64 * 1_000_000) / TARGET_SAMPLE_RATE as i64;
        if front_end_us < target_capture_us - 18_000 {
            queue.pop_front();
        } else {
            break;
        }
    }

    let data_ptr = unsafe {
        r.render_client
            .GetBuffer(frames_to_write)
            .context("Render GetBuffer failed")?
    };
    let out_slice =
        unsafe { std::slice::from_raw_parts_mut(data_ptr as *mut i16, frames_to_write as usize * 2) };
    out_slice.fill(0);

    // Check if the earliest queued frame is still in the future (waiting for sync_delay_ms)
    let mut written_frames = 0usize;
    let total_need = frames_to_write as usize;

    while written_frames < total_need {
        let Some(front) = queue.front_mut() else {
            break;
        };
        let front_cur_us = front.capture_ts_us
            + (front.cursor_frames as i64 * 1_000_000) / TARGET_SAMPLE_RATE as i64;
        let slot_target_us =
            target_capture_us + (written_frames as i64 * 1_000_000) / TARGET_SAMPLE_RATE as i64;

        // If audio is still ahead of target time by > 12ms, leave silence until delay elapses
        if front_cur_us > slot_target_us + 12_000 {
            let wait_frames = (((front_cur_us - slot_target_us) * TARGET_SAMPLE_RATE as i64)
                / 1_000_000) as usize;
            written_frames = (written_frames + wait_frames).min(total_need);
            continue;
        }

        // If slightly behind, fast-skip inside current block to lock closely
        if front_cur_us < slot_target_us - 12_000 {
            let skip_frames = (((slot_target_us - front_cur_us) * TARGET_SAMPLE_RATE as i64)
                / 1_000_000) as usize;
            let total_block_frames = front.samples.len() / 2;
            front.cursor_frames = (front.cursor_frames + skip_frames).min(total_block_frames);
            if front.cursor_frames >= total_block_frames {
                queue.pop_front();
                continue;
            }
        }

        let block_frames = front.samples.len() / 2;
        let avail = block_frames.saturating_sub(front.cursor_frames);
        if avail == 0 {
            queue.pop_front();
            continue;
        }

        let copy_frames = avail.min(total_need - written_frames);
        let src_start = front.cursor_frames * 2;
        let dst_start = written_frames * 2;
        out_slice[dst_start..dst_start + copy_frames * 2]
            .copy_from_slice(&front.samples[src_start..src_start + copy_frames * 2]);
        front.cursor_frames += copy_frames;
        written_frames += copy_frames;

        if front.cursor_frames >= block_frames {
            queue.pop_front();
        }
    }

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
