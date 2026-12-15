//! The NeMo CTC frontend of sherpa-onnx 2.0.4 (kaldi-native-fbank 1.23.3), reimplemented:
//!
//! * 25 ms frames every 10 ms, `snip_edges = false` (`(n + 80) / 160` frames, edges reflected);
//! * no dither, no DC removal, per-frame pre-emphasis 0.97, periodic Hann over 400 samples;
//! * 512-point power spectrum, 80 librosa mel bins (Slaney scale and Slaney norm) over 0..8000 Hz;
//! * `ln(x + f32::EPSILON / 2)` (NeMo's additive guard);
//! * `per_feature` normalisation: population variance, `1e-5` added to the standard deviation.
//!
//! Sources: `offline-recognizer-ctc-impl.h` (NeMo branch), `offline-stream.cc` (log guard),
//! `math.cc` (`NemoNormalizePerFeature`), knf `feature-window.cc` / `mel-computations.cc`.
//! Samples are floats in `[-1, 1]`.

use realfft::{RealFftPlanner, RealToComplex};
use std::sync::Arc;

const SHIFT: usize = 160;
const LEN: usize = 400;
const NFFT: usize = 512;
/// Feature dimension (mel bins).
pub const DIM: usize = 80;

// knf's float Slaney mel scale (mel-computations.h).
fn mel_slaney(hz: f32) -> f32 {
    if hz <= 1000.0 { hz * 3.0 / 200.0 } else { 15.0 + 14.545_079 * (hz / 1000.0).ln() }
}

fn inv_mel_slaney(mel: f32) -> f32 {
    if mel <= 15.0 { 200.0 / 3.0 * mel } else { 1000.0 * ((mel - 15.0) * 0.068_751_78).exp() }
}

/// A reusable feature extractor (immutable, `Send + Sync`).
pub struct Fbank {
    window: Vec<f32>,
    banks: Vec<(usize, Vec<f32>)>,
    fft: Arc<dyn RealToComplex<f32>>,
}

impl Default for Fbank {
    fn default() -> Self {
        Self::new()
    }
}

impl Fbank {
    pub fn new() -> Self {
        let window = (0..LEN)
            .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / LEN as f64).cos()) as f32)
            .collect();
        let (lo, hi) = (mel_slaney(0.0), mel_slaney(8000.0));
        let delta = (hi - lo) / (DIM as f32 + 1.0);
        let width = 16_000.0f32 / NFFT as f32;
        let banks = (0..DIM)
            .map(|b| {
                let l = inv_mel_slaney(lo + b as f32 * delta);
                let c = inv_mel_slaney(lo + (b + 1) as f32 * delta);
                let r = inv_mel_slaney(lo + (b + 2) as f32 * delta);
                let mut first = None;
                let mut weights = Vec::new();
                for i in 0..=NFFT / 2 {
                    let hz = width * i as f32;
                    if hz > l && hz < r {
                        let w = if hz <= c { (hz - l) / (c - l) } else { (r - hz) / (r - c) };
                        first.get_or_insert(i);
                        weights.push(w * 2.0 / (r - l));
                    }
                }
                (first.unwrap_or(0), weights)
            })
            .collect();
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(NFFT);
        Self { window, banks, fft }
    }

    /// Number of frames for `num_samples` samples (`snip_edges = false`).
    pub fn num_frames(num_samples: usize) -> usize {
        (num_samples + SHIFT / 2) / SHIFT
    }

    /// Normalised features, row-major `[frames, DIM]`. Empty input gives no frames.
    pub fn compute(&self, samples: &[f32]) -> Vec<f32> {
        let frames = Self::num_frames(samples.len());
        let mut feats = vec![0f32; frames * DIM];
        if frames == 0 {
            return feats;
        }
        let n = samples.len() as i64;
        let mut buf = self.fft.make_input_vec();
        let mut spec = self.fft.make_output_vec();
        let mut scratch = self.fft.make_scratch_vec();
        let mut power = vec![0f32; NFFT / 2 + 1];
        for f in 0..frames {
            let start = (SHIFT * f + SHIFT / 2) as i64 - (LEN / 2) as i64;
            for (s, slot) in buf[..LEN].iter_mut().enumerate() {
                let mut k = start + s as i64;
                while k < 0 || k >= n {
                    k = if k < 0 { -k - 1 } else { 2 * n - 1 - k };
                }
                *slot = samples[k as usize];
            }
            for s in (1..LEN).rev() {
                buf[s] -= 0.97 * buf[s - 1];
            }
            buf[0] -= 0.97 * buf[0];
            for (v, w) in buf[..LEN].iter_mut().zip(&self.window) {
                *v *= w;
            }
            buf[LEN..].fill(0.0);
            // Sizes come from the plan itself, so this cannot fail.
            self.fft.process_with_scratch(&mut buf, &mut spec, &mut scratch).expect("fft sizes match the plan");
            for (p, c) in power.iter_mut().zip(&spec) {
                *p = c.re * c.re + c.im * c.im;
            }
            let row = &mut feats[f * DIM..(f + 1) * DIM];
            for (out, (first, weights)) in row.iter_mut().zip(&self.banks) {
                let energy: f32 = weights.iter().zip(&power[*first..]).map(|(a, b)| a * b).sum();
                *out = (energy + f32::EPSILON / 2.0).ln();
            }
        }
        normalize_per_feature(&mut feats, frames);
        feats
    }
}

fn normalize_per_feature(feats: &mut [f32], frames: usize) {
    for d in 0..DIM {
        let mean = (0..frames).map(|i| feats[i * DIM + d]).sum::<f32>() / frames as f32;
        let var = (0..frames)
            .map(|i| {
                let z = feats[i * DIM + d] - mean;
                z * z
            })
            .sum::<f32>()
            / frames as f32;
        let inv = 1.0 / (var.sqrt() + 1e-5);
        for i in 0..frames {
            let v = &mut feats[i * DIM + d];
            *v = (*v - mean) * inv;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same signal as `tests/fixtures/make_fixtures.py::synth`.
    fn synth() -> Vec<f32> {
        let mut state: u64 = 12345;
        (0..9600)
            .map(|i| {
                state = (state * 1_103_515_245 + 12_345) & 0x7FFF_FFFF;
                if i < 1600 {
                    return 0.0;
                }
                let t = i as f64 / 16_000.0;
                let noise = state as f64 / 0x7FFF_FFFF as f64 * 2.0 - 1.0;
                (0.3 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()
                    + 0.2 * (2.0 * std::f64::consts::PI * 1234.5 * t).sin()
                    + 0.05 * noise) as f32
            })
            .collect()
    }

    #[test]
    fn matches_kaldi_native_fbank_golden() {
        let bytes = include_bytes!("../tests/fixtures/fbank_synth.bin");
        let golden: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        let ours = Fbank::new().compute(&synth());
        assert_eq!(ours.len(), golden.len());
        let worst = ours.iter().zip(&golden).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(worst < 1e-4, "max abs diff {worst}");
    }

    #[test]
    fn frame_count_rounds_like_snip_edges_false() {
        assert_eq!(Fbank::num_frames(0), 0);
        assert_eq!(Fbank::num_frames(79), 0);
        assert_eq!(Fbank::num_frames(80), 1);
        assert_eq!(Fbank::num_frames(16_000), 100);
        assert!(Fbank::new().compute(&[]).is_empty());
    }

    #[test]
    fn short_input_reflects_without_panicking() {
        let f = Fbank::new().compute(&[0.1, -0.2, 0.3, 0.0, 0.5, -0.5, 0.25, 0.1].repeat(12));
        assert_eq!(f.len(), DIM * Fbank::num_frames(96));
        assert!(f.iter().all(|v| v.is_finite()));
    }
}
