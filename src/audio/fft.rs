use std::f32::consts::PI;

use super::TARGET_SAMPLE_RATE;

pub const FFT_SIZE: usize = 512;
pub const SPECTRUM_BANDS: usize = 32;
pub const WAVEFORM_POINTS: usize = 64;

/// Compact zero-dependency 512-point Hann-windowed Radix-2 FFT analyzer that extracts
/// 32 logarithmic musical frequency bands (40 Hz – 16 kHz) and a 64-point stereo waveform.
pub struct AudioAnalyzer {
    hann: [f32; FFT_SIZE],
    band_ranges: [(usize, usize); SPECTRUM_BANDS],
    re: [f32; FFT_SIZE],
    im: [f32; FFT_SIZE],
}

impl AudioAnalyzer {
    pub fn new() -> Self {
        let mut hann = [0.0f32; FFT_SIZE];
        for (i, slot) in hann.iter_mut().enumerate() {
            *slot = 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE - 1) as f32).cos());
        }

        // Precompute 32 logarithmic frequency bin ranges spanning 40 Hz .. 16,000 Hz
        let f_min = 40.0f32;
        let f_max = 16_000.0f32;
        let bin_hz = TARGET_SAMPLE_RATE as f32 / FFT_SIZE as f32; // 93.75 Hz per bin
        let max_bin = FFT_SIZE / 2 - 1;

        let mut band_ranges = [(1usize, 1usize); SPECTRUM_BANDS];
        for (b, slot) in band_ranges.iter_mut().enumerate() {
            let t0 = b as f32 / SPECTRUM_BANDS as f32;
            let t1 = (b + 1) as f32 / SPECTRUM_BANDS as f32;
            let hz0 = f_min * (f_max / f_min).powf(t0);
            let hz1 = f_min * (f_max / f_min).powf(t1);

            let lo = ((hz0 / bin_hz).floor() as usize).clamp(1, max_bin);
            let hi = ((hz1 / bin_hz).ceil() as usize).clamp(lo, max_bin);
            *slot = (lo, hi);
        }

        Self {
            hann,
            band_ranges,
            re: [0.0; FFT_SIZE],
            im: [0.0; FFT_SIZE],
        }
    }

    /// Analyzes interleaved stereo i16 PCM frames (e.g., 960 stereo frames = 1920 samples)
    /// and returns `(spectrum_32_u8, waveform_64_i8)`.
    pub fn analyze_interleaved_i16(&mut self, samples: &[i16]) -> (Vec<u8>, Vec<i8>) {
        let frames = samples.len() / 2;

        // 1. Downsampled 64-point mono waveform preview (-127..=127)
        let mut waveform = vec![0i8; WAVEFORM_POINTS];
        if frames > 0 {
            let step = (frames as f32 / WAVEFORM_POINTS as f32).max(1.0);
            for (i, out) in waveform.iter_mut().enumerate() {
                let frame_idx = ((i as f32 * step) as usize).min(frames - 1);
                let l = samples[frame_idx * 2] as f32;
                let r = samples[frame_idx * 2 + 1] as f32;
                let mono = (l + r) * 0.5 / 32768.0;
                *out = (mono.clamp(-1.0, 1.0) * 127.0).round() as i8;
            }
        }

        // 2. Fill 512-point windowed FFT buffer from the latest frames in the chunk
        let start_frame = frames.saturating_sub(FFT_SIZE);
        for i in 0..FFT_SIZE {
            let fi = start_frame + i;
            let mono = if fi < frames {
                let l = samples[fi * 2] as f32;
                let r = samples[fi * 2 + 1] as f32;
                ((l + r) * 0.5 / 32768.0) * self.hann[i]
            } else {
                0.0
            };
            self.re[i] = mono;
            self.im[i] = 0.0;
        }

        fft_in_place(&mut self.re, &mut self.im);

        // 3. Aggregate into 32 perceptual dB-scaled logarithmic spectrum bands (0..=255)
        let norm = 2.0 / (FFT_SIZE as f32 * 0.5); // compensate FFT length & Hann coherent gain
        let mut spectrum = vec![0u8; SPECTRUM_BANDS];
        for (b, &(lo, hi)) in self.band_ranges.iter().enumerate() {
            let mut max_mag = 0.0f32;
            for k in lo..=hi {
                let mag = (self.re[k] * self.re[k] + self.im[k] * self.im[k]).sqrt() * norm;
                if mag > max_mag {
                    max_mag = mag;
                }
            }
            if max_mag <= 1e-5 {
                spectrum[b] = 0;
            } else {
                // Map -58 dB .. 0 dB into 0 .. 255
                let db = 20.0 * max_mag.log10();
                let scaled = ((db + 58.0) / 58.0).clamp(0.0, 1.0);
                spectrum[b] = (scaled.powf(1.15) * 255.0).round() as u8;
            }
        }

        (spectrum, waveform)
    }
}

/// Standard iterative in-place Radix-2 Cooley-Tukey FFT.
fn fft_in_place(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE]) {
    // Bit-reversal permutation
    let mut j = 0usize;
    for i in 1..FFT_SIZE {
        let mut bit = FFT_SIZE >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Butterfly stages
    let mut len = 2usize;
    while len <= FFT_SIZE {
        let half = len >> 1;
        let ang = -2.0 * PI / len as f32;
        let wlen_re = ang.cos();
        let wlen_im = ang.sin();

        let mut start = 0;
        while start < FFT_SIZE {
            let mut w_re = 1.0f32;
            let mut w_im = 0.0f32;
            for k in 0..half {
                let u_idx = start + k;
                let v_idx = u_idx + half;
                let vr = re[v_idx] * w_re - im[v_idx] * w_im;
                let vi = re[v_idx] * w_im + im[v_idx] * w_re;
                re[v_idx] = re[u_idx] - vr;
                im[v_idx] = im[u_idx] - vi;
                re[u_idx] += vr;
                im[u_idx] += vi;

                let next_w_re = w_re * wlen_re - w_im * wlen_im;
                let next_w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_w_re;
                w_im = next_w_im;
            }
            start += len;
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::SAMPLES_PER_CHUNK;

    #[test]
    fn silence_produces_zero_spectrum() {
        let mut analyzer = AudioAnalyzer::new();
        let silence = vec![0i16; SAMPLES_PER_CHUNK];
        let (spec, wave) = analyzer.analyze_interleaved_i16(&silence);
        assert_eq!(spec.len(), SPECTRUM_BANDS);
        assert_eq!(wave.len(), WAVEFORM_POINTS);
        assert!(spec.iter().all(|&b| b == 0));
        assert!(wave.iter().all(|&w| w == 0));
    }

    #[test]
    fn one_khz_sine_peaks_in_mid_band() {
        let mut analyzer = AudioAnalyzer::new();
        let mut samples = vec![0i16; SAMPLES_PER_CHUNK];
        for f in 0..(SAMPLES_PER_CHUNK / 2) {
            let s = ((2.0 * PI * 1000.0 * f as f32 / TARGET_SAMPLE_RATE as f32).sin() * 24000.0)
                as i16;
            samples[f * 2] = s;
            samples[f * 2 + 1] = s;
        }
        let (spec, _) = analyzer.analyze_interleaved_i16(&samples);
        let (peak_band, &peak_val) = spec
            .iter()
            .enumerate()
            .max_by_key(|(_, &v)| v)
            .unwrap();
        // 1000 Hz on log scale [40..16000] is ~53.7% => band ~16-18
        assert!(
            (14..=19).contains(&peak_band),
            "Expected 1 kHz peak around band 16-17, got band {peak_band} (val={peak_val})"
        );
        assert!(peak_val > 180, "Expected strong peak magnitude, got {peak_val}");
    }
}
