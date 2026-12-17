use anyhow::{Context, Result};
use bytes::Bytes;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};

use crate::audio::capture::PcmChunk;
use crate::audio::{TARGET_CHANNELS, TARGET_SAMPLE_RATE};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Checks once whether `ffmpeg` is accessible on PATH.
pub fn is_ffmpeg_available() -> bool {
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

pub struct Mp3EncoderHandle {
    stop_tx: watch::Sender<bool>,
}

impl Mp3EncoderHandle {
    pub fn stop(&self) {
        let _ = self.stop_tx.send(true);
    }
}

impl Drop for Mp3EncoderHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawns a single shared FFmpeg process encoding 48kHz stereo i16 PCM into 192kbps CBR MP3
/// and broadcasting encoded chunks to all connected Pocket-Mode HTTP listeners.
pub fn spawn_mp3_encoder(
    pcm_tx: broadcast::Sender<PcmChunk>,
    mp3_tx: broadcast::Sender<Bytes>,
) -> Mp3EncoderHandle {
    let (stop_tx, stop_rx) = watch::channel(false);

    tokio::spawn(async move {
        let mut stop_rx = stop_rx;
        loop {
            if *stop_rx.borrow() {
                break;
            }
            match run_ffmpeg_once(&pcm_tx, &mp3_tx, &mut stop_rx).await {
                Ok(()) => {
                    // Clean shutdown requested
                    break;
                }
                Err(err) => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    warn!("FFmpeg MP3 encoder exited unexpectedly: {err:#}; restarting in 1s");
                    tokio::select! {
                        _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                        _ = stop_rx.changed() => { break; }
                    }
                }
            }
        }
        info!("Shared FFmpeg MP3 encoder stopped");
    });

    Mp3EncoderHandle { stop_tx }
}

async fn run_ffmpeg_once(
    pcm_tx: &broadcast::Sender<PcmChunk>,
    mp3_tx: &broadcast::Sender<Bytes>,
    stop_rx: &mut watch::Receiver<bool>,
) -> Result<()> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "s16le",
        "-ar",
        &TARGET_SAMPLE_RATE.to_string(),
        "-ac",
        &TARGET_CHANNELS.to_string(),
        "-i",
        "pipe:0",
        "-c:a",
        "libmp3lame",
        "-b:a",
        "192k",
        "-reservoir",
        "0",
        "-flush_packets",
        "1",
        "-f",
        "mp3",
        "pipe:1",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().context("Failed to spawn ffmpeg subprocess")?;
    let mut stdin = child.stdin.take().context("Missing ffmpeg stdin")?;
    let mut stdout = child.stdout.take().context("Missing ffmpeg stdout")?;

    info!("Shared FFmpeg MP3 encoder started (192kbps CBR, low-buffer flush)");

    let mut pcm_rx = pcm_tx.subscribe();
    let mut writer_stop = stop_rx.clone();

    let writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = writer_stop.changed() => {
                    if *writer_stop.borrow() {
                        break;
                    }
                }
                recv = pcm_rx.recv() => {
                    match recv {
                        Ok(chunk) => {
                            if stdin.write_all(&chunk.pcm_bytes).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            debug!("FFmpeg writer lagged by {skipped} PCM chunks");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
        let _ = stdin.shutdown().await;
    });

    let mut read_buf = vec![0u8; 4096];
    let result = loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break Ok(());
                }
            }
            read_res = stdout.read(&mut read_buf) => {
                match read_res {
                    Ok(0) => {
                        if *stop_rx.borrow() {
                            break Ok(());
                        } else {
                            break Err(anyhow::anyhow!("ffmpeg stdout reached EOF"));
                        }
                    }
                    Ok(n) => {
                        let _ = mp3_tx.send(Bytes::copy_from_slice(&read_buf[..n]));
                    }
                    Err(e) => break Err(anyhow::anyhow!("ffmpeg stdout read error: {e}")),
                }
            }
        }
    };

    writer_task.abort();
    let _ = child.kill().await;
    let _ = child.wait().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::BYTES_PER_CHUNK;

    #[tokio::test]
    async fn ffmpeg_encodes_pcm_to_valid_mp3_stream() {
        if !is_ffmpeg_available() {
            eprintln!("Skipping FFmpeg test: ffmpeg not found on PATH");
            return;
        }

        let (pcm_tx, _) = broadcast::channel::<PcmChunk>(64);
        let (mp3_tx, mut mp3_rx) = broadcast::channel::<Bytes>(64);

        let encoder = spawn_mp3_encoder(pcm_tx.clone(), mp3_tx);

        // Give ffmpeg a moment to spawn, then feed 30 chunks (600ms) of PCM audio
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        let silent_pcm = Bytes::from(vec![0u8; BYTES_PER_CHUNK]);
        for seq in 0..30u32 {
            let _ = pcm_tx.send(PcmChunk {
                seq,
                sample_rate: TARGET_SAMPLE_RATE,
                capture_ts_us: (seq as i64) * 20_000,
                pcm_bytes: silent_pcm.clone(),
            });
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let mut received = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while received.len() < 128 && tokio::time::Instant::now() < deadline {
            if let Ok(Ok(chunk)) =
                tokio::time::timeout(std::time::Duration::from_millis(250), mp3_rx.recv()).await
            {
                received.extend_from_slice(&chunk);
            }
        }

        encoder.stop();
        assert!(
            received.len() >= 128,
            "Expected >=128 bytes of MP3 data, got {}",
            received.len()
        );
        // Valid MP3 stream begins with ID3 tag ("ID3") or MPEG frame sync (0xFF 0xE0..0xFF)
        let is_id3 = received.starts_with(b"ID3");
        let has_sync = received.windows(2).any(|w| w[0] == 0xFF && (w[1] & 0xE0) == 0xE0);
        assert!(is_id3 || has_sync, "Output does not look like valid MP3");
    }
}
