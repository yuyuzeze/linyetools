//! Audio helpers: WAV decoding (TTS replies), a WAV header found at the start of a streamed PCM
//! chunk (some live-translation deltas carry one), little-endian PCM bytes → samples, and linear
//! resampling (offline and streaming).

use crate::VoiceError;

/// Decodes a complete WAV file to mono i16 and its sample rate. Stereo is averaged; 24/32-bit
/// integer and float samples are converted.
pub fn decode_wav(bytes: &[u8]) -> Result<(Vec<i16>, u32), VoiceError> {
    let bad = |_| VoiceError::Unsupported("语音合成返回的 WAV 无法解码。".into());
    let reader = hound::WavReader::new(std::io::Cursor::new(bytes)).map_err(bad)?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    // Samples as i32 at 16-bit scale.
    let interleaved: Vec<i32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .into_samples::<f32>()
            .map(|s| s.map(|v| (v * 32767.0).round().clamp(-32768.0, 32767.0) as i32))
            .collect::<Result<_, _>>()
            .map_err(bad)?,
        hound::SampleFormat::Int => {
            let bits = spec.bits_per_sample.clamp(8, 32) as i32;
            reader
                .into_samples::<i32>()
                .map(|s| s.map(|v| if bits >= 16 { v >> (bits - 16) } else { v << (16 - bits) }))
                .collect::<Result<_, _>>()
                .map_err(bad)?
        }
    };
    let mono = interleaved
        .chunks(channels)
        .map(|frame| (frame.iter().sum::<i32>() / frame.len() as i32).clamp(-32768, 32767) as i16)
        .collect();
    Ok((mono, spec.sample_rate))
}

/// The format of a WAV header at the start of `bytes` and where its sample data begins. Works on
/// a truncated stream (only the header must be present; the `data` size is ignored).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavHeader {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub data_offset: usize,
}

pub fn parse_wav_header(bytes: &[u8]) -> Option<WavHeader> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    let mut fmt: Option<(u32, u16, u16)> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let body = pos + 8;
        if id == b"fmt " {
            if body + 16 > bytes.len() {
                return None;
            }
            let channels = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]);
            let rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().ok()?);
            let bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
            fmt = Some((rate, channels, bits));
        } else if id == b"data" {
            let (sample_rate, channels, bits_per_sample) = fmt?;
            return Some(WavHeader { sample_rate, channels, bits_per_sample, data_offset: body });
        }
        // Chunks are word-aligned. A streamed header may give 0xFFFFFFFF sizes for `data` only.
        pos = body.checked_add(size + (size & 1))?;
    }
    None
}

/// Turns streamed little-endian 16-bit PCM bytes into samples, carrying an odd trailing byte to
/// the next chunk. A WAV header on the first chunk is detected and skipped, and its rate and
/// channel count are used from then on.
#[derive(Debug, Clone)]
pub struct PcmStream {
    carry: Option<u8>,
    first: bool,
    pub sample_rate: u32,
    pub channels: u16,
}

impl PcmStream {
    pub fn new(default_rate: u32) -> Self {
        Self { carry: None, first: true, sample_rate: default_rate, channels: 1 }
    }

    /// Mono samples at [`PcmStream::sample_rate`].
    pub fn push(&mut self, mut bytes: &[u8]) -> Vec<i16> {
        if self.first {
            self.first = false;
            if let Some(h) = parse_wav_header(bytes) {
                self.sample_rate = h.sample_rate.max(1);
                self.channels = h.channels.max(1);
                bytes = &bytes[h.data_offset.min(bytes.len())..];
            }
        } else if bytes.starts_with(b"RIFF")
            && let Some(h) = parse_wav_header(bytes)
        {
            // Some servers wrap every delta; never play a header as noise.
            bytes = &bytes[h.data_offset.min(bytes.len())..];
        }
        let mut owned;
        let data: &[u8] = match self.carry.take() {
            Some(b) => {
                owned = Vec::with_capacity(bytes.len() + 1);
                owned.push(b);
                owned.extend_from_slice(bytes);
                &owned
            }
            None => bytes,
        };
        let (pairs, rest) = data.as_chunks::<2>();
        if let [b] = rest {
            self.carry = Some(*b);
        }
        let samples = pairs.iter().map(|p| i16::from_le_bytes(*p));
        if self.channels <= 1 {
            samples.collect()
        } else {
            let all: Vec<i16> = samples.collect();
            let c = self.channels as usize;
            all.chunks(c).map(|f| (f.iter().map(|&s| s as i32).sum::<i32>() / f.len() as i32) as i16).collect()
        }
    }
}

/// Linear resampling of a whole buffer.
pub fn resample_linear(input: &[i16], from: u32, to: u32) -> Vec<i16> {
    if from == to || input.is_empty() || from == 0 || to == 0 {
        return input.to_vec();
    }
    let mut r = Resampler::new(from, to);
    let mut out = r.process(input);
    out.extend(r.flush());
    out
}

/// A streaming linear resampler (continuous across chunks).
#[derive(Debug, Clone)]
pub struct Resampler {
    from: u32,
    to: u32,
    /// Position of the next output sample, in input samples, relative to `prev`.
    pos: f64,
    prev: Option<i16>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self { from: from.max(1), to: to.max(1), pos: 0.0, prev: None }
    }

    pub fn process(&mut self, input: &[i16]) -> Vec<i16> {
        if self.from == self.to {
            return input.to_vec();
        }
        let step = self.from as f64 / self.to as f64;
        let mut out = Vec::with_capacity(input.len() * self.to as usize / self.from as usize + 2);
        // Sample i of the virtual stream [prev, input...] is at index i; prev is index 0.
        let at = |i: usize| -> i16 {
            match self.prev {
                Some(p) if i == 0 => p,
                Some(_) => input[i - 1],
                None => input[i],
            }
        };
        let len = input.len() + usize::from(self.prev.is_some());
        if len == 0 {
            return out;
        }
        while self.pos + 1.0 < len as f64 {
            let i = self.pos.floor() as usize;
            let frac = self.pos - i as f64;
            let a = at(i) as f64;
            let b = at(i + 1) as f64;
            out.push((a + (b - a) * frac).round() as i16);
            self.pos += step;
        }
        // Keep the last sample as the new origin.
        self.pos -= (len - 1) as f64;
        self.prev = Some(at(len - 1));
        out
    }

    /// Emits the final sample position, if one is pending.
    pub fn flush(&mut self) -> Vec<i16> {
        match self.prev.take() {
            Some(p) if self.pos <= 0.0 + f64::EPSILON => {
                self.pos = 0.0;
                vec![p]
            }
            _ => Vec::new(),
        }
    }
}

/// A minimal mono 16-bit WAV (tests and the test tone).
pub fn encode_wav(samples: &[i16], rate: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    let data_len = (samples.len() * 2) as u32;
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_mono_and_stereo_wav() {
        let wav = encode_wav(&[0, 1000, -1000, 32767], 24_000);
        let (s, rate) = decode_wav(&wav).unwrap();
        assert_eq!(rate, 24_000);
        assert_eq!(s, vec![0, 1000, -1000, 32767]);

        let mut buf = std::io::Cursor::new(Vec::new());
        let spec = hound::WavSpec { channels: 2, sample_rate: 22_050, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::new(&mut buf, spec).unwrap();
        for v in [1000i16, 3000, -2000, -4000] {
            w.write_sample(v).unwrap();
        }
        w.finalize().unwrap();
        let (s, rate) = decode_wav(buf.get_ref()).unwrap();
        assert_eq!(rate, 22_050);
        assert_eq!(s, vec![2000, -3000]);

        assert!(decode_wav(b"ID3\x04 not a wav").is_err());
    }

    #[test]
    fn finds_the_header_of_a_streamed_chunk() {
        let mut wav = encode_wav(&[1, 2, 3], 24_000);
        // A streamed header with an unknown data size, and an extra LIST chunk before data.
        let h = parse_wav_header(&wav).unwrap();
        assert_eq!(h, WavHeader { sample_rate: 24_000, channels: 1, bits_per_sample: 16, data_offset: 44 });
        wav[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_wav_header(&wav).unwrap().data_offset, 44);

        let mut with_list = wav[..36].to_vec();
        with_list.extend_from_slice(b"LIST");
        with_list.extend_from_slice(&3u32.to_le_bytes());
        with_list.extend_from_slice(b"abc\0");
        with_list.extend_from_slice(&wav[36..]);
        assert_eq!(parse_wav_header(&with_list).unwrap().data_offset, 56);

        assert!(parse_wav_header(b"\x01\x02\x03\x04").is_none());
        assert!(parse_wav_header(&wav[..20]).is_none());
    }

    #[test]
    fn pcm_stream_skips_a_header_and_carries_odd_bytes() {
        let mut p = PcmStream::new(24_000);
        let wav = encode_wav(&[], 16_000);
        let mut first = wav.clone();
        first.extend_from_slice(&[0x01, 0x00, 0x02]); // sample 1, half of sample 2
        assert_eq!(p.push(&first), vec![1]);
        assert_eq!(p.sample_rate, 16_000);
        assert_eq!(p.push(&[0x00, 0x03, 0x00]), vec![2, 3]);
        // Raw PCM without header keeps the default rate.
        let mut raw = PcmStream::new(24_000);
        assert_eq!(raw.push(&[0xFF, 0x7F, 0x00, 0x80]), vec![i16::MAX, i16::MIN]);
        assert_eq!(raw.sample_rate, 24_000);
        // A later delta wrapped in its own header is not played as noise.
        let mut again = wav;
        again.extend_from_slice(&[0x05, 0x00]);
        assert_eq!(raw.push(&again), vec![5]);
    }

    #[test]
    fn resampling_keeps_duration_and_continuity() {
        let input: Vec<i16> = (0..1600).map(|i| (i * 10) as i16).collect();
        let up = resample_linear(&input, 16_000, 24_000);
        assert!((up.len() as i64 - 2400).abs() <= 2, "{}", up.len());
        // A ramp stays a ramp.
        assert!(up.windows(2).all(|w| w[1] >= w[0]));
        assert_eq!(up[0], 0);
        assert_eq!(resample_linear(&input, 24_000, 24_000), input);

        // Streaming in chunks gives the same result as one call.
        let mut r = Resampler::new(16_000, 24_000);
        let mut streamed = Vec::new();
        for c in input.chunks(37) {
            streamed.extend(r.process(c));
        }
        let mut whole = Resampler::new(16_000, 24_000);
        assert_eq!(streamed, whole.process(&input));

        let down = resample_linear(&input, 24_000, 16_000);
        assert!((down.len() as i64 - 1067).abs() <= 2, "{}", down.len());
    }
}
