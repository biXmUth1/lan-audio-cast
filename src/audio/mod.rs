pub mod capture;
pub mod chirp;
pub mod delay;
pub mod devices;
pub mod fft;
pub mod monitor;
pub mod policy;

use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, Ordering},
    Arc, OnceLock,
};
use std::time::Instant;

use self::chirp::{ChirpController, SharedChirpController};
use self::delay::{GlideSpeed, MAX_MASTER_DELAY_MS};

pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u16 = 2;
pub const FRAME_DURATION_MS: u64 = 10;
pub const FRAMES_PER_CHUNK: usize =
    (TARGET_SAMPLE_RATE as usize * FRAME_DURATION_MS as usize) / 1000; // 480
pub const SAMPLES_PER_CHUNK: usize = FRAMES_PER_CHUNK * TARGET_CHANNELS as usize; // 960
#[allow(dead_code)]
pub const BYTES_PER_CHUNK: usize = SAMPLES_PER_CHUNK * std::mem::size_of::<i16>(); // 1920

pub const DEFAULT_SYNC_DELAY_MS: u32 = 80;
pub const MIN_SYNC_DELAY_MS: u32 = 25;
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

#[cfg(windows)]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(u_period: u32) -> u32;
    fn timeEndPeriod(u_period: u32) -> u32;
}

/// RAII guard that requests 1 ms Windows multimedia timer resolution so audio
/// threads wake accurately instead of stalling on the default 15.6 ms OS tick.
pub struct MmTimerGuard {
    #[cfg(windows)]
    active: bool,
}

impl MmTimerGuard {
    pub fn new_1ms() -> Self {
        #[cfg(windows)]
        {
            let active = unsafe { timeBeginPeriod(1) == 0 };
            Self { active }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }
}

impl Drop for MmTimerGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.active {
            unsafe {
                let _ = timeEndPeriod(1);
            }
        }
    }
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

/// Real-time 50 Hz visual frame pushed to the native desktop window (skipped when hidden to tray).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioVizFrame {
    pub left_rms: f32,
    pub right_rms: f32,
    pub left_peak: f32,
    pub right_peak: f32,
    /// Pre-delay laptop input RMS energy (spawns traveling delay-wave pulses on the left side).
    pub input_rms: f32,
    /// 32 logarithmic musical spectrum bands (0..=255).
    pub spectrum: Vec<u8>,
    /// 64 downsampled stereo-summed waveform points (-127..=127).
    pub waveform: Vec<i8>,
    /// Actual instantaneous tape-head delay in milliseconds while gliding.
    pub current_delay_ms: f32,
    /// Target master delay set by the user in milliseconds.
    pub target_delay_ms: u32,
    /// Instantaneous analog tape playback speed (1.0 = normal, <1.0 = slowing, >1.0 = catching up).
    pub tape_rate: f32,
}

impl Default for AudioVizFrame {
    fn default() -> Self {
        Self {
            left_rms: 0.0,
            right_rms: 0.0,
            left_peak: 0.0,
            right_peak: 0.0,
            input_rms: 0.0,
            spectrum: vec![0; fft::SPECTRUM_BANDS],
            waveform: vec![0; fft::WAVEFORM_POINTS],
            current_delay_ms: 0.0,
            target_delay_ms: 0,
            tape_rate: 1.0,
        }
    }
}

/// Shared lock-free controls read and updated by the real-time audio capture thread.
#[derive(Debug)]
pub struct AudioControls {
    /// Gain stored as fixed-point (1000 = 1.0x, 0..=2000).
    gain_milli: AtomicU32,
    muted: AtomicBool,
    /// Target master tape-glide delay in milliseconds (0..=5000).
    target_delay_ms: AtomicU32,
    /// Tape glide speed (0 = Fast, 1 = Classic, 2 = Slow).
    glide_speed: AtomicU8,
    /// Live instantaneous delay head readback in 0.1 ms increments.
    current_delay_tenth_ms: AtomicU32,
    /// Live instantaneous tape playback rate in 0.001x increments (1000 = 1.000x).
    current_rate_milli: AtomicU32,
    /// Whether the desktop UI window is currently visible (when false, FFT/viz work is skipped).
    window_visible: AtomicBool,
    /// Optional fine-tune offset (ms) for synced local laptop speaker monitor (-150..=150).
    local_monitor_offset_ms: AtomicI32,
    /// Shared acoustic chirp injector for automated 2s speaker/air calibration.
    pub chirp: SharedChirpController,
}

impl Default for AudioControls {
    fn default() -> Self {
        Self {
            gain_milli: AtomicU32::new(1000),
            muted: AtomicBool::new(false),
            target_delay_ms: AtomicU32::new(0),
            glide_speed: AtomicU8::new(GlideSpeed::Classic.to_u8()),
            current_delay_tenth_ms: AtomicU32::new(0),
            current_rate_milli: AtomicU32::new(1000),
            window_visible: AtomicBool::new(true),
            local_monitor_offset_ms: AtomicI32::new(0),
            chirp: ChirpController::new(),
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

    pub fn set_target_delay_ms(&self, ms: u32) {
        self.target_delay_ms
            .store(ms.min(MAX_MASTER_DELAY_MS), Ordering::Relaxed);
    }

    pub fn target_delay_ms(&self) -> u32 {
        self.target_delay_ms.load(Ordering::Relaxed)
    }

    pub fn set_glide_speed(&self, speed: GlideSpeed) {
        self.glide_speed.store(speed.to_u8(), Ordering::Relaxed);
    }

    pub fn glide_speed(&self) -> GlideSpeed {
        GlideSpeed::from_u8(self.glide_speed.load(Ordering::Relaxed))
    }

    pub fn store_delay_telemetry(&self, current_ms: f32, tape_rate: f32) {
        let tenth = (current_ms.max(0.0) * 10.0).round() as u32;
        let milli = (tape_rate.clamp(0.2, 2.5) * 1000.0).round() as u32;
        self.current_delay_tenth_ms.store(tenth, Ordering::Relaxed);
        self.current_rate_milli.store(milli, Ordering::Relaxed);
    }

    pub fn current_delay_ms(&self) -> f32 {
        self.current_delay_tenth_ms.load(Ordering::Relaxed) as f32 / 10.0
    }

    pub fn current_tape_rate(&self) -> f32 {
        self.current_rate_milli.load(Ordering::Relaxed) as f32 / 1000.0
    }

    pub fn set_window_visible(&self, visible: bool) {
        self.window_visible.store(visible, Ordering::Relaxed);
    }

    pub fn is_window_visible(&self) -> bool {
        self.window_visible.load(Ordering::Relaxed)
    }

    #[allow(dead_code)]
    pub fn set_local_monitor_offset_ms(&self, ms: i32) {
        self.local_monitor_offset_ms
            .store(ms.clamp(-150, 150), Ordering::Relaxed);
    }

    pub fn local_monitor_offset_ms(&self) -> i32 {
        self.local_monitor_offset_ms.load(Ordering::Relaxed)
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
    if let Some(d) = devices.iter().find(|d| {
        d.kind == DeviceKind::Render
            && d.name
                .to_ascii_lowercase()
                .contains("virtual speakers for audiorelay")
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
        assert!(is_likely_virtual_sink(
            "Voicemeeter Input (VB-Audio Voicemeeter VAIO)"
        ));
        assert!(is_likely_virtual_sink(
            "CABLE Input (VB-Audio Virtual Cable)"
        ));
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

        assert_eq!(
            preferred_virtual_sink(&devices).as_deref(),
            Some("audiorelay")
        );
    }
}
