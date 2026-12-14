//! 16 kHz mono s16 WAV loading. Anything else is rejected with an ffmpeg hint: the
//! recognizer never resamples, so a stereo or 48 kHz file must be converted first.

use crate::error::CliError;
use kiku_speech::read_pcm16_mono;
use std::path::Path;

const FFMPEG_HINT: &str = "需要 16 kHz、单声道、signed 16-bit PCM 的 WAV。其他格式请先转换，例如：\n  \
     ffmpeg -i INPUT -ar 16000 -ac 1 -c:a pcm_s16le OUTPUT.wav";

pub(crate) fn load_wav(path: &Path) -> Result<Vec<i16>, CliError> {
    if !path.is_file() {
        return Err(CliError::new(format!("找不到音频文件：{}", path.display())));
    }
    read_pcm16_mono(path).map_err(|err| CliError::new(format!("{err}\n{FFMPEG_HINT}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_does_not_suggest_a_successful_read() {
        let err = load_wav(Path::new("no-such-clip.wav")).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("找不到音频文件"), "{text}");
        assert!(!text.contains("ffmpeg"), "{text}");
    }

    #[test]
    fn a_non_pcm_wav_mentions_ffmpeg() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stereo.wav");
        // Canonical 44-byte header, stereo 16 kHz s16, no samples.
        let mut bytes = vec![0u8; 44];
        bytes[0..4].copy_from_slice(b"RIFF");
        bytes[4..8].copy_from_slice(&36u32.to_le_bytes());
        bytes[8..12].copy_from_slice(b"WAVE");
        bytes[12..16].copy_from_slice(b"fmt ");
        bytes[16..20].copy_from_slice(&16u32.to_le_bytes());
        bytes[20..22].copy_from_slice(&1u16.to_le_bytes());
        bytes[22..24].copy_from_slice(&2u16.to_le_bytes());
        bytes[24..28].copy_from_slice(&16_000u32.to_le_bytes());
        bytes[34..36].copy_from_slice(&16u16.to_le_bytes());
        bytes[36..40].copy_from_slice(b"data");
        std::fs::write(&path, bytes).unwrap();
        let text = load_wav(&path).unwrap_err().to_string();
        assert!(text.contains("ffmpeg"), "{text}");
        assert!(text.contains("16000"), "{text}");
        assert!(text.contains("pcm_s16le"), "{text}");
    }
}
