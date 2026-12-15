//! Port of the NeMo-CTC frontend sherpa-onnx 2.0.4 uses (kaldi-native-fbank 1.23.3):
//! 25 ms / 10 ms frames, snip_edges=false (reflect), no dither, no DC removal, per-frame
//! preemphasis 0.97, periodic Hann over 400 samples, 512-point power spectrum, 80 librosa
//! (Slaney scale + Slaney norm) mel bins over 0..8000 Hz, log(x + 2^-24), per-feature
//! mean/std (population variance, + 1e-5 on std). Samples are in [-1, 1].
use realfft::RealFftPlanner;

const SHIFT: usize = 160;
const LEN: usize = 400;
const NFFT: usize = 512;
pub const DIM: usize = 80;

fn mel(f: f64) -> f64 {
    let (min_log_hz, lin) = (1000.0, 200.0 / 3.0);
    let min_log_mel = min_log_hz / lin;
    let step = (6.4f64).ln() / 27.0;
    if f >= min_log_hz { min_log_mel + (f / min_log_hz).ln() / step } else { f / lin }
}
fn inv_mel(m: f64) -> f64 {
    let (min_log_hz, lin) = (1000.0, 200.0 / 3.0);
    let min_log_mel = min_log_hz / lin;
    let step = (6.4f64).ln() / 27.0;
    if m >= min_log_mel { min_log_hz * (step * (m - min_log_mel)).exp() } else { m * lin }
}

pub struct Fbank {
    window: Vec<f32>,
    banks: Vec<(usize, Vec<f32>)>,
    planner: std::sync::Mutex<RealFftPlanner<f32>>,
}

impl Fbank {
    pub fn new() -> Self {
        // knf computes in float; mirror that.
        let window = (0..LEN)
            .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / LEN as f64).cos()) as f32)
            .collect();
        let (lo, hi) = (mel(0.0) as f32, mel(8000.0) as f32);
        let delta = (hi - lo) / (DIM as f32 + 1.0);
        let width = 16000.0f32 / NFFT as f32;
        let mut banks = Vec::with_capacity(DIM);
        for b in 0..DIM {
            let l = inv_mel((lo + b as f32 * delta) as f64) as f32;
            let c = inv_mel((lo + (b + 1) as f32 * delta) as f64) as f32;
            let r = inv_mel((lo + (b + 2) as f32 * delta) as f64) as f32;
            let mut first = None;
            let mut w = Vec::new();
            for i in 0..=NFFT / 2 {
                let hz = width * i as f32;
                if hz > l && hz < r {
                    let mut v = if hz <= c { (hz - l) / (c - l) } else { (r - hz) / (r - c) };
                    v *= 2.0 / (r - l);
                    if first.is_none() { first = Some(i); }
                    w.push(v);
                }
            }
            banks.push((first.unwrap_or(0), w));
        }
        Self { window, banks, planner: std::sync::Mutex::new(RealFftPlanner::new()) }
    }

    /// Returns (num_frames, row-major [num_frames * 80]).
    pub fn compute(&self, x: &[f32]) -> (usize, Vec<f32>) {
        let n = x.len() as i64;
        let t = ((x.len() + SHIFT / 2) / SHIFT) as usize;
        let fft = self.planner.lock().unwrap().plan_fft_forward(NFFT);
        let mut buf = fft.make_input_vec();
        let mut spec = fft.make_output_vec();
        let mut feats = vec![0f32; t * DIM];
        let mut power = vec![0f32; NFFT / 2 + 1];
        for f in 0..t {
            let start = (SHIFT * f + SHIFT / 2) as i64 - (LEN / 2) as i64;
            for s in 0..LEN {
                let mut k = start + s as i64;
                while k < 0 || k >= n {
                    if k < 0 { k = -k - 1; } else { k = 2 * n - 1 - k; }
                }
                buf[s] = x[k as usize];
            }
            for s in (1..LEN).rev() { buf[s] -= 0.97 * buf[s - 1]; }
            buf[0] -= 0.97 * buf[0];
            for s in 0..LEN { buf[s] *= self.window[s]; }
            for v in &mut buf[LEN..] { *v = 0.0; }
            fft.process(&mut buf, &mut spec).unwrap();
            for (p, c) in power.iter_mut().zip(&spec) { *p = c.re * c.re + c.im * c.im; }
            let row = &mut feats[f * DIM..(f + 1) * DIM];
            for (b, (first, w)) in self.banks.iter().enumerate() {
                let e: f32 = w.iter().zip(&power[*first..]).map(|(a, b)| a * b).sum();
                row[b] = (e + f32::EPSILON / 2.0).ln();
            }
        }
        // per_feature normalisation, population variance (sherpa math.cc NemoNormalizePerFeature)
        if t > 0 {
            for d in 0..DIM {
                let mean = (0..t).map(|i| feats[i * DIM + d]).sum::<f32>() / t as f32;
                let var = (0..t).map(|i| { let z = feats[i * DIM + d] - mean; z * z }).sum::<f32>() / t as f32;
                let inv = 1.0 / (var.sqrt() + 1e-5);
                for i in 0..t { let v = &mut feats[i * DIM + d]; *v = (*v - mean) * inv; }
            }
        }
        (t, feats)
    }
}
