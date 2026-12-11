//! WAV in and out. Writing is always 16 kHz mono 16-bit (the recognition format). Reading accepts
//! any PCM/float WAV and converts it to 16 kHz mono i16 (downmix, then resample).

use crate::{AudioError, SAMPLE_RATE};
use std::path::Path;

pub struct WavWriter {
    inner: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
}

impl WavWriter {
    /// Refuses to overwrite an existing file.
    pub fn create(path: &Path) -> Result<Self, AudioError> {
        if path.exists() {
            return Err(AudioError::Io(format!("目标文件已存在，拒绝覆盖：{}", path.display())));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| AudioError::Io(e.to_string()))?;
        }
        let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let inner = hound::WavWriter::create(path, spec).map_err(|e| AudioError::Io(e.to_string()))?;
        Ok(Self { inner })
    }

    pub fn write(&mut self, pcm: &[i16]) -> Result<(), AudioError> {
        let mut w = self.inner.get_i16_writer(pcm.len() as u32);
        for s in pcm {
            w.write_sample(*s);
        }
        w.flush().map_err(|e| AudioError::Io(e.to_string()))
    }

    /// Finalizes the header lengths.
    pub fn finish(self) -> Result<(), AudioError> {
        self.inner.finalize().map_err(|e| AudioError::Io(e.to_string()))
    }
}

/// Reads a whole WAV file as 16 kHz mono i16.
pub fn read_16k_mono(path: &Path) -> Result<Vec<i16>, AudioError> {
    let mut r = hound::WavReader::open(path).map_err(|e| AudioError::Io(format!("无法读取 WAV：{e}")))?;
    let spec = r.spec();
    let channels = spec.channels.max(1) as usize;
    let floats: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, _) => r.samples::<f32>().collect::<Result<_, _>>(),
        (hound::SampleFormat::Int, bits) => {
            let scale = (1i64 << (bits - 1)) as f32;
            r.samples::<i32>().map(|s| s.map(|v| v as f32 / scale)).collect::<Result<_, _>>()
        }
    }
    .map_err(|e| AudioError::Io(format!("WAV 数据损坏：{e}")))?;
    let mono: Vec<f32> = floats.chunks(channels).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect();
    Ok(resample(&mono, spec.sample_rate, SAMPLE_RATE).into_iter().map(to_i16).collect())
}

/// Inverse of the reader's `/ 2^(bits-1)` scaling, so 16-bit input round-trips exactly.
fn to_i16(v: f32) -> i16 {
    (v * 32768.0).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

/// Integer down-ratios average each group (a cheap anti-alias filter); anything else is linear.
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    if from > to && from.is_multiple_of(to) {
        let k = (from / to) as usize;
        return input.chunks(k).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect();
    }
    let ratio = from as f64 / to as f64;
    let n = ((input.len() as f64) / ratio).floor() as usize;
    (0..n)
        .map(|i| {
            let pos = i as f64 * ratio;
            let j = pos as usize;
            let frac = (pos - j as f64) as f32;
            let a = input[j];
            let b = *input.get(j + 1).unwrap_or(&a);
            a + (b - a) * frac
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_back_and_converts_stereo_48k() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.wav");
        let mut w = WavWriter::create(&p).unwrap();
        w.write(&[0, 1000, -1000, i16::MAX]).unwrap();
        w.finish().unwrap();
        assert!(WavWriter::create(&p).is_err());
        assert_eq!(read_16k_mono(&p).unwrap(), vec![0, 1000, -1000, i16::MAX]);

        let p2 = dir.path().join("b.wav");
        let spec = hound::WavSpec { channels: 2, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut hw = hound::WavWriter::create(&p2, spec).unwrap();
        for _ in 0..4800 {
            hw.write_sample(16384i16).unwrap();
            hw.write_sample(0i16).unwrap();
        }
        hw.finalize().unwrap();
        let out = read_16k_mono(&p2).unwrap();
        assert_eq!(out.len(), 1600);
        assert!(out.iter().all(|s| (*s - 8192).abs() <= 1), "{:?}", &out[..4]);
    }
}
