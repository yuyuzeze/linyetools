//! 16 kHz mono PCM WAV. Used by the CLI and the app smoke test. Other layouts are rejected so a
//! stereo file cannot be decoded as captions.

use crate::SAMPLE_RATE;
use std::path::Path;

/// Reads a 16 kHz mono PCM s16le WAV.
pub fn read_pcm16_mono(path: &Path) -> Result<Vec<i16>, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("Audio is not a WAV file.".into());
    }
    let mut offset = 12usize;
    let mut channels = 0u16;
    let mut rate = 0u32;
    let mut bits = 0u16;
    let mut data = None;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start.saturating_add(size).min(bytes.len());
        if id == b"fmt " && end >= start + 16 {
            channels = u16::from_le_bytes(bytes[start + 2..start + 4].try_into().unwrap());
            rate = u32::from_le_bytes(bytes[start + 4..start + 8].try_into().unwrap());
            bits = u16::from_le_bytes(bytes[start + 14..start + 16].try_into().unwrap());
        } else if id == b"data" {
            data = Some(&bytes[start..end]);
            break;
        }
        offset = end + (size % 2);
    }
    if channels != 1 || rate != SAMPLE_RATE || bits != 16 {
        return Err("Audio must be 16 kHz mono PCM.".into());
    }
    let data = data.ok_or_else(|| "WAV data chunk is missing.".to_string())?;
    Ok(data.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect())
}

/// Builds a tiny canonical WAV so tests can round-trip the reader without FFmpeg.
pub fn write_test_wav(path: &Path, samples: &[i16]) -> std::io::Result<()> {
    let data_bytes = samples.len() * 2;
    let mut bytes = Vec::with_capacity(44 + data_bytes);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_reject_non_wav() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("a.wav");
        write_test_wav(&wav, &[1, -2, 3]).unwrap();
        assert_eq!(read_pcm16_mono(&wav).unwrap(), vec![1, -2, 3]);
        std::fs::write(&wav, b"not a wav").unwrap();
        assert!(read_pcm16_mono(&wav).is_err());
    }
}
