pub mod capture;
pub mod devices;
pub mod policy;

use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, OnceLock,
};
use std::time::Instant;

pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u16 = 2;
pub const FRAME_DURATION_MS: u64 = 20;
pub const FRAMES_PER_CHUNK: usize = (TARGET_SAMPLE_RATE as usize * FRAME_DURATION_MS as usize) / 1000; // 960
pub const SAMPLES_PER_CHUNK: usize = FRAMES_PER_CHUNK * TARGET_CHANNELS as usize; // 1920
#[allow(dead_code)]
pub const BYTES_PER_CHUNK: usize = SAMPLES_PER_CHUNK * std::mem::size_of::<i16>(); // 3840

pub const DEFAULT_SYNC_DELAY_MS: u32 = 280;
pub const MIN_SYNC_DELAY_MS: u32 = 120;
pub const MAX_SYNC_DELAY_MS: u32 = 800;

/// Single process-wide monotonic origin used to timestamp all audio frames and NTP sync pings.
pub fn server_epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Returns current monotonic server time in microseconds since process start.
pub fn server_now_us() -> i64 {
    Instant::now()
        .saturating_duration_since(server_epoch())
        .as_micros() as i64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Render,
    Capture,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub is_default: bool,
    pub is_virtual_sink: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct AudioLevels {
    pub left_rms: f32,
    pub right_rms: f32,
    pub left_peak: f32,
    pub right_peak: f32,
}

/// Shared lock-free controls read by the real-time audio capture thread.
#[derive(Debug)]
pub struct AudioControls {
    /// Gain stored as fixed-point (1000 = 1.0x, 0..=2000).
    gain_milli: AtomicU32,
    muted: AtomicBool,
}

impl Default for AudioControls {
    fn default() -> Self {
        Self {
            gain_milli: AtomicU32::new(1000),
            muted: AtomicBool::new(false),
        }
    }
}

impl AudioControls {
    pub fn set_gain(&self, gain: f32) {
        let clamped = gain.clamp(0.0, 2.0);
        self.gain_milli
            .store((clamped * 1000.0).round() as u32, Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        self.gain_milli.load(Ordering::Relaxed) as f32 / 1000.0
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }
}

/// Detects whether a Windows render endpoint looks like a virtual silent sink.
pub fn is_likely_virtual_sink(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "virtual speakers for audiorelay",
        "audiorelay",
        "voicemeeter",
        "vb-audio",
        "cable input",
        "virtual audio cable",
        "virtual cable",
        "steam streaming speakers",
        "blackhole",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

/// Picks the best default virtual sink from a list of devices if one exists.
pub fn preferred_virtual_sink(devices: &[AudioDeviceInfo]) -> Option<String> {
    // Prefer AudioRelay virtual speakers first, then any other virtual render sink.
    if let Some(d) = devices.iter().find(|d| {
        d.kind == DeviceKind::Render
            && d.name.to_ascii_lowercase().contains("virtual speakers for audiorelay")
    }) {
        return Some(d.id.clone());
    }
    devices
        .iter()
        .find(|d| d.kind == DeviceKind::Render && d.is_virtual_sink)
        .map(|d| d.id.clone())
}

pub type SharedAudioControls = Arc<AudioControls>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_virtual_sinks() {
        assert!(is_likely_virtual_sink("Virtual Speakers for AudioRelay"));
        assert!(is_likely_virtual_sink("Voicemeeter Input (VB-Audio Voicemeeter VAIO)"));
        assert!(is_likely_virtual_sink("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(!is_likely_virtual_sink("Speakers (Realtek(R) Audio)"));
        assert!(!is_likely_virtual_sink("Headphones (USB Audio Device)"));
    }

    #[test]
    fn preferred_sink_picks_audiorelay_first() {
        let devices = vec![
            AudioDeviceInfo {
                id: "realtek".into(),
                name: "Speakers (Realtek High Definition Audio)".into(),
                kind: DeviceKind::Render,
                is_default: true,
                is_virtual_sink: false,
            },
            AudioDeviceInfo {
                id: "voicemeeter".into(),
                name: "VoiceMeeter Input (VB-Audio Voicemeeter VAIO)".into(),
                kind: DeviceKind::Render,
                is_default: false,
                is_virtual_sink: true,
            },
            AudioDeviceInfo {
                id: "audiorelay".into(),
                name: "Speakers (Virtual Speakers for AudioRelay)".into(),
                kind: DeviceKind::Render,
                is_default: false,
                is_virtual_sink: true,
            },
        ];

        assert_eq!(preferred_virtual_sink(&devices).as_deref(), Some("audiorelay"));
    }
}
