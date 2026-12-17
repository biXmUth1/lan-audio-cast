use std::f32::consts::PI;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

use super::{FRAMES_PER_CHUNK, TARGET_SAMPLE_RATE};

pub const CHIRP_PULSE_COUNT: usize = 3;
pub const CHIRP_PULSE_DURATION_MS: u32 = 18;
pub const CHIRP_PULSE_FRAMES: usize =
    (TARGET_SAMPLE_RATE as usize * CHIRP_PULSE_DURATION_MS as usize) / 1000; // 864
pub const CHIRP_SPACING_MS: u32 = 220;
pub const CHIRP_SPACING_FRAMES: usize =
    (TARGET_SAMPLE_RATE as usize * CHIRP_SPACING_MS as usize) / 1000; // 10,560
pub const CHIRP_F0_HZ: f32 = 1_800.0;
pub const CHIRP_F1_HZ: f32 = 6_200.0;
pub const CHIRP_LEAD_FRAMES: usize = (TARGET_SAMPLE_RATE as usize * 120) / 1000; // 5,760 frames (120ms)

#[derive(Debug, Clone)]
pub struct ChirpScheduleEvent {
    pub request_id: u64,
    pub chirp_ts_us: [i64; CHIRP_PULSE_COUNT],
    pub sample_rate: u32,
    pub duration_ms: u32,
    pub f0_hz: u32,
    pub f1_hz: u32,
}

#[derive(Debug)]
struct ActiveChirpSequence {
    request_id: u64,
    elapsed_frames: usize,
    total_frames: usize,
    schedule_sent: bool,
}

/// Deterministic Hann-windowed logarithmic sine sweep template used both by host injection
/// and unit-tested against matched-filter detection.
pub fn generate_chirp_template() -> Vec<f32> {
    let n = CHIRP_PULSE_FRAMES;
    let k = (CHIRP_F1_HZ / CHIRP_F0_HZ).ln();
    let total_t = n as f32 / TARGET_SAMPLE_RATE as f32;

    (0..n)
        .map(|i| {
            let t = i as f32 / TARGET_SAMPLE_RATE as f32;
            let frac = i as f32 / (n.saturating_sub(1).max(1)) as f32;
            let hann = 0.5 * (1.0 - (2.0 * PI * frac).cos());
            let phase = 2.0 * PI * CHIRP_F0_HZ * total_t * ((k * frac).exp() - 1.0) / k;
            let _ = t;
            phase.sin() * hann * 0.45
        })
        .collect()
}

#[derive(Debug)]
pub struct ChirpController {
    template: Vec<f32>,
    next_id: AtomicU64,
    active: Mutex<Option<ActiveChirpSequence>>,
}

pub type SharedChirpController = Arc<ChirpController>;

impl ChirpController {
    pub fn new() -> SharedChirpController {
        Arc::new(Self {
            template: generate_chirp_template(),
            next_id: AtomicU64::new(1),
            active: Mutex::new(None),
        })
    }

    /// Arms a 3-pulse chirp calibration sequence and returns its `request_id`.
    /// If one is already running, rejects with `None` to prevent overlapping sweeps.
    pub fn request_chirp(&self) -> Option<u64> {
        let mut slot = self.active.lock().ok()?;
        if slot.is_some() {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let total_frames = CHIRP_LEAD_FRAMES
            + (CHIRP_PULSE_COUNT - 1) * CHIRP_SPACING_FRAMES
            + CHIRP_PULSE_FRAMES;
        *slot = Some(ActiveChirpSequence {
            request_id: id,
            elapsed_frames: 0,
            total_frames,
            schedule_sent: false,
        });
        Some(id)
    }

    /// Mixes any pending acoustic calibration chirp into `samples` (`FRAMES_PER_CHUNK` interleaved i16 stereo)
    /// and returns a `ChirpScheduleEvent` once the chunk starting the sequence has a concrete `chunk_ts_us`.
    pub fn mix_into_chunk(
        &self,
        samples: &mut [i16],
        chunk_ts_us: i64,
    ) -> Option<ChirpScheduleEvent> {
        let mut slot = self.active.lock().ok()?;
        let seq = slot.as_mut()?;

        let mut emitted: Option<ChirpScheduleEvent> = None;
        if !seq.schedule_sent {
            let lead_us = (CHIRP_LEAD_FRAMES as i64 * 1_000_000) / TARGET_SAMPLE_RATE as i64;
            let spacing_us = (CHIRP_SPACING_FRAMES as i64 * 1_000_000) / TARGET_SAMPLE_RATE as i64;
            let t0 = chunk_ts_us + lead_us;
            emitted = Some(ChirpScheduleEvent {
                request_id: seq.request_id,
                chirp_ts_us: [t0, t0 + spacing_us, t0 + spacing_us * 2],
                sample_rate: TARGET_SAMPLE_RATE,
                duration_ms: CHIRP_PULSE_DURATION_MS,
                f0_hz: CHIRP_F0_HZ as u32,
                f1_hz: CHIRP_F1_HZ as u32,
            });
            seq.schedule_sent = true;
        }

        let frames = (samples.len() / 2).min(FRAMES_PER_CHUNK);
        for f in 0..frames {
            let global_f = seq.elapsed_frames + f;
            // Gently duck host program audio during active chirp window so SNR >= 18 dB
            if global_f >= CHIRP_LEAD_FRAMES.saturating_sub(480) && global_f < seq.total_frames {
                let mut chirp_val = 0.0f32;
                if global_f >= CHIRP_LEAD_FRAMES {
                    let rel = global_f - CHIRP_LEAD_FRAMES;
                    let pulse_idx = rel / CHIRP_SPACING_FRAMES;
                    let in_pulse = rel % CHIRP_SPACING_FRAMES;
                    if pulse_idx < CHIRP_PULSE_COUNT && in_pulse < self.template.len() {
                        chirp_val = self.template[in_pulse];
                    }
                }
                let l = (samples[f * 2] as f32 / 32768.0) * 0.18 + chirp_val;
                let r = (samples[f * 2 + 1] as f32 / 32768.0) * 0.18 + chirp_val;
                samples[f * 2] = (l.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                samples[f * 2 + 1] = (r.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            }
        }

        seq.elapsed_frames += frames;
        if seq.elapsed_frames >= seq.total_frames {
            *slot = None;
        }
        emitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::SAMPLES_PER_CHUNK;

    #[test]
    fn chirp_template_is_windowed_and_bounded() {
        let tpl = generate_chirp_template();
        assert_eq!(tpl.len(), CHIRP_PULSE_FRAMES);
        assert!(tpl.first().unwrap().abs() < 1e-4);
        assert!(tpl.last().unwrap().abs() < 1e-4);
        let peak = tpl.iter().copied().map(f32::abs).fold(0.0f32, f32::max);
        assert!((0.40..=0.46).contains(&peak));
    }

    #[test]
    fn chirp_scheduler_emits_three_exact_timestamps_and_clears() {
        let ctrl = ChirpController::new();
        let req_id = ctrl.request_chirp().expect("should arm");
        assert!(ctrl.request_chirp().is_none(), "reject overlapping request");

        let mut schedule = None;
        let mut total_energy = 0.0f64;
        for chunk_idx in 0..70 {
            let mut buf = vec![0i16; SAMPLES_PER_CHUNK];
            let ts = 1_000_000 + chunk_idx as i64 * 10_000;
            if let Some(ev) = ctrl.mix_into_chunk(&mut buf, ts) {
                assert_eq!(ev.request_id, req_id);
                schedule = Some(ev);
            }
            for &s in &buf {
                total_energy += (s as f64 / 32768.0).powi(2);
            }
        }

        let sched = schedule.expect("schedule event must be emitted on first chunk");
        assert_eq!(sched.chirp_ts_us[0], 1_000_000 + 120_000);
        assert_eq!(sched.chirp_ts_us[1] - sched.chirp_ts_us[0], 220_000);
        assert_eq!(sched.chirp_ts_us[2] - sched.chirp_ts_us[1], 220_000);
        assert!(total_energy > 50.0, "chirp must inject audible sweep energy");
        assert!(ctrl.request_chirp().is_some(), "should re-arm after completion");
    }
}
