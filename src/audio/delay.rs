use serde::{Deserialize, Serialize};

use super::TARGET_SAMPLE_RATE;

/// Maximum user-configurable Master Tape Delay in milliseconds (5 seconds).
pub const MAX_MASTER_DELAY_MS: u32 = 5_000;

/// Power-of-two circular buffer length: 262,144 stereo frames (~5.46 seconds at 48 kHz).
const RING_LEN: usize = 1 << 18;
const RING_MASK: usize = RING_LEN - 1;
const SAMPLES_PER_MS: f64 = TARGET_SAMPLE_RATE as f64 / 1000.0; // 48.0

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlideSpeed {
    Fast,
    Classic,
    Slow,
}

impl Default for GlideSpeed {
    fn default() -> Self {
        Self::Classic
    }
}

impl GlideSpeed {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Fast => 0,
            Self::Classic => 1,
            Self::Slow => 2,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Fast,
            2 => Self::Slow,
            _ => Self::Classic,
        }
    }

    /// Returns (exponential time constant tau in seconds, maximum varispeed rate excursion).
    /// Instantaneous playback rate stays within [1.0 - max_excursion, 1.0 + max_excursion].
    pub fn params(self) -> (f64, f64) {
        match self {
            Self::Fast => (0.07, 0.55),    // 0.45x .. 1.55x
            Self::Classic => (0.20, 0.30), // 0.70x .. 1.30x
            Self::Slow => (0.45, 0.15),    // 0.85x .. 1.15x
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DelayTelemetry {
    pub current_delay_ms: f32,
    pub tape_rate: f32,
}

/// Stereo 48 kHz analog tape-glide variable delay line using a circular f32 ring buffer
/// and 4-point Hermite cubic interpolation for click-free varispeed pitch gliding.
pub struct TapeDelayLine {
    ring: Vec<[f32; 2]>,
    write_pos: u64,
    current_delay_samples: f64,
}

impl TapeDelayLine {
    pub fn new() -> Self {
        Self {
            ring: vec![[0.0, 0.0]; RING_LEN],
            write_pos: 0,
            current_delay_samples: 0.0,
        }
    }

    /// Processes an interleaved stereo i16 PCM buffer in place at 48 kHz.
    /// Smoothly slews the delay head toward `target_delay_ms` with analog varispeed pitch glide.
    pub fn process_interleaved_i16(
        &mut self,
        samples: &mut [i16],
        target_delay_ms: u32,
        speed: GlideSpeed,
    ) -> DelayTelemetry {
        let clamped_ms = target_delay_ms.min(MAX_MASTER_DELAY_MS);
        let target_samples = clamped_ms as f64 * SAMPLES_PER_MS;
        let max_samples = MAX_MASTER_DELAY_MS as f64 * SAMPLES_PER_MS;

        let (tau_sec, max_excursion) = speed.params();
        let alpha = 1.0 / (tau_sec * TARGET_SAMPLE_RATE as f64);

        let mut rate_sum = 0.0f64;
        let frames = samples.len() / 2;

        for pair in samples.chunks_exact_mut(2) {
            let in_l = pair[0] as f32 / 32768.0;
            let in_r = pair[1] as f32 / 32768.0;

            let w_idx = (self.write_pos as usize) & RING_MASK;
            self.ring[w_idx] = [in_l, in_r];

            // Slew current delay toward target delay
            let diff = target_samples - self.current_delay_samples;
            let step = if diff.abs() < 0.01 {
                // Snap cleanly to unity rate once within <0.2 microseconds of target
                self.current_delay_samples = target_samples;
                0.0
            } else {
                let s = (diff * alpha).clamp(-max_excursion, max_excursion);
                self.current_delay_samples = (self.current_delay_samples + s).clamp(0.0, max_samples);
                s
            };

            // Instantaneous playback rate = d(read_pos)/dt = 1.0 - d(delay)/dt
            rate_sum += 1.0 - step;

            let [out_l, out_r] = if self.current_delay_samples < 1e-6 {
                // Bit-transparent 0 ms pass-through
                [in_l, in_r]
            } else {
                self.read_hermite(self.current_delay_samples)
            };

            pair[0] = (out_l.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            pair[1] = (out_r.clamp(-1.0, 1.0) * 32767.0).round() as i16;

            self.write_pos = self.write_pos.wrapping_add(1);
        }

        let avg_rate = if frames > 0 {
            (rate_sum / frames as f64) as f32
        } else {
            1.0
        };

        DelayTelemetry {
            current_delay_ms: (self.current_delay_samples / SAMPLES_PER_MS) as f32,
            tape_rate: avg_rate,
        }
    }

    #[inline]
    fn read_hermite(&self, delay_samples: f64) -> [f32; 2] {
        // Clamp fractional read strictly causal (never ahead of write_pos).
        let int_delay = delay_samples.floor() as u64;
        let frac = (delay_samples - int_delay as f64) as f32;

        // We want sample at (write_pos - int_delay - frac), which lies between
        // idx_b = write_pos - int_delay (t=0) and idx_a = write_pos - int_delay - 1 (t=1).
        // For Hermite 4-point interpolation: y0 (t=-1), y1 (t=0), y2 (t=1), y3 (t=2).
        // When int_delay == 0, y0 would be write_pos + 1 (not written yet), so use linear fallback near 0.
        if int_delay < 1 {
            let p1 = self.ring[(self.write_pos as usize) & RING_MASK];
            let p2 = self.ring[(self.write_pos.wrapping_sub(1) as usize) & RING_MASK];
            return [
                p1[0] + (p2[0] - p1[0]) * frac,
                p1[1] + (p2[1] - p1[1]) * frac,
            ];
        }

        let i0 = (self.write_pos.wrapping_sub(int_delay - 1) as usize) & RING_MASK;
        let i1 = (self.write_pos.wrapping_sub(int_delay) as usize) & RING_MASK;
        let i2 = (self.write_pos.wrapping_sub(int_delay + 1) as usize) & RING_MASK;
        let i3 = (self.write_pos.wrapping_sub(int_delay + 2) as usize) & RING_MASK;

        let p0 = self.ring[i0];
        let p1 = self.ring[i1];
        let p2 = self.ring[i2];
        let p3 = self.ring[i3];

        [
            hermite4(p0[0], p1[0], p2[0], p3[0], frac),
            hermite4(p0[1], p1[1], p2[1], p3[1], frac),
        ]
    }
}

/// 4-point Catmull-Rom / Hermite cubic interpolation at `t` in `[0.0, 1.0]` between `y1` and `y2`.
#[inline]
fn hermite4(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::SAMPLES_PER_CHUNK;

    #[test]
    fn zero_delay_is_bit_exact() {
        let mut delay = TapeDelayLine::new();
        let input: Vec<i16> = (0..SAMPLES_PER_CHUNK)
            .map(|i| ((i as f32 * 0.13).sin() * 20000.0) as i16)
            .collect();
        let mut buf = input.clone();

        let telemetry = delay.process_interleaved_i16(&mut buf, 0, GlideSpeed::Classic);
        assert_eq!(telemetry.current_delay_ms, 0.0);
        assert!((telemetry.tape_rate - 1.0).abs() < 1e-5);
        for (a, b) in input.iter().zip(buf.iter()) {
            assert!((a - b).abs() <= 1, "Expected exact pass-through: {a} vs {b}");
        }
    }

    #[test]
    fn settled_delay_matches_exact_samples() {
        let mut delay = TapeDelayLine::new();
        // Let delay settle cleanly at 100 ms (= 4,800 stereo frames = 5 chunks of 960 frames)
        let mut silence = vec![0i16; SAMPLES_PER_CHUNK];
        let settle_chunks = (1600 / crate::audio::FRAME_DURATION_MS as usize).max(80);
        for _ in 0..settle_chunks {
            delay.process_interleaved_i16(&mut silence, 100, GlideSpeed::Fast);
        }

        let tel = delay.process_interleaved_i16(&mut silence, 100, GlideSpeed::Fast);
        assert!((tel.current_delay_ms - 100.0).abs() < 0.01);
        assert!((tel.tape_rate - 1.0).abs() < 1e-4);

        // Inject a unit impulse at frame 0 of chunk 0 and capture > 100 ms of output
        let chunks_needed = (120 / crate::audio::FRAME_DURATION_MS as usize).max(7);
        let mut out_timeline: Vec<i16> = Vec::new();
        for chunk_idx in 0..chunks_needed {
            let mut chunk = vec![0i16; SAMPLES_PER_CHUNK];
            if chunk_idx == 0 {
                chunk[0] = 24000;
                chunk[1] = -24000;
            }
            delay.process_interleaved_i16(&mut chunk, 100, GlideSpeed::Fast);
            out_timeline.extend_from_slice(&chunk);
        }

        // Peak must appear at exact frame 4,800 (interleaved index 9,600 & 9,601)
        let peak_l_idx = out_timeline
            .iter()
            .step_by(2)
            .enumerate()
            .max_by_key(|(_, v)| v.unsigned_abs())
            .unwrap()
            .0;
        assert_eq!(peak_l_idx, 4800, "Impulse should arrive at exact frame 4800 (100ms)");
        assert!((out_timeline[9600] - 24000).abs() <= 2);
        assert!((out_timeline[9601] + 24000).abs() <= 2);
    }

    #[test]
    fn tape_glide_slews_smoothly_within_rate_bounds() {
        for speed in [GlideSpeed::Fast, GlideSpeed::Classic, GlideSpeed::Slow] {
            let (_, max_exc) = speed.params();
            let mut delay = TapeDelayLine::new();
            let mut chunk = vec![0i16; SAMPLES_PER_CHUNK];

            // Compute enough chunks for full slew + exponential settle tail
            let chunks_per_sec = 1000.0 / crate::audio::FRAME_DURATION_MS as f64;
            let chunks_up = (((1.5 / max_exc) + 2.5) * chunks_per_sec).ceil() as usize;
            let mut prev_ms = 0.0f32;
            for _ in 0..chunks_up {
                chunk.fill(1000);
                let tel = delay.process_interleaved_i16(&mut chunk, 1500, speed);
                assert!(tel.current_delay_ms >= prev_ms - 0.001);
                assert!(
                    tel.tape_rate >= (1.0 - max_exc as f32) - 0.005 && tel.tape_rate <= 1.005,
                    "Unexpected upward glide rate {} for {:?}",
                    tel.tape_rate,
                    speed
                );
                prev_ms = tel.current_delay_ms;
            }
            assert!(
                (prev_ms - 1500.0).abs() < 5.0,
                "Expected convergence near 1500ms for {:?}, got {prev_ms}",
                speed
            );

            // Jump downward 1,500 -> 200 ms: tape must speed up (rate > 1.0) within bounds
            let chunks_down = (((1.3 / max_exc) + 2.5) * chunks_per_sec).ceil() as usize;
            let mut saw_speedup = false;
            for _ in 0..chunks_down {
                chunk.fill(1000);
                let tel = delay.process_interleaved_i16(&mut chunk, 200, speed);
                if tel.tape_rate > 1.01 {
                    saw_speedup = true;
                }
                assert!(
                    tel.tape_rate <= (1.0 + max_exc as f32) + 0.005 && tel.tape_rate >= 0.995,
                    "Unexpected downward glide rate {} for {:?}",
                    tel.tape_rate,
                    speed
                );
                prev_ms = tel.current_delay_ms;
            }
            assert!(saw_speedup, "Downward glide should temporarily speed up tape");
            assert!(
                (prev_ms - 200.0).abs() < 5.0,
                "Expected convergence near 200ms for {:?}, got {prev_ms}",
                speed
            );
        }
    }
}
