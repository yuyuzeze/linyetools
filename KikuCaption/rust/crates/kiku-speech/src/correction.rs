//! A second recognition pass after recording has stopped. It never changes SQLite or the live
//! transcript; the only outputs are `corrected-transcript.json`, `.txt` and `.srt`.

use crate::{SpeechError, SpeechOptions, SpeechRecognizer, SAMPLE_RATE};
use async_trait::async_trait;
use kiku_core::time::{now_local, to_iso};
use kiku_core::{id_n, TranscriptUpdateKind};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const CHUNK_SAMPLES: usize = SAMPLE_RATE as usize * 10;

#[derive(Debug, Clone)]
pub struct CorrectionRequest {
    pub session_id: Uuid,
    pub media_path: PathBuf,
    pub output_directory: PathBuf,
    pub language: String,
    /// Absolute GGML path. The worker loads this file and does not download anything.
    pub model_path: PathBuf,
    pub base: SpeechOptions,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CorrectedCaption {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionResult {
    pub segment_count: usize,
    pub json_path: PathBuf,
    pub text_path: PathBuf,
    pub srt_path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum CorrectionError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Speech(#[from] SpeechError),
    #[error("cancelled")]
    Cancelled,
}

#[async_trait]
pub trait MeetingAudioExtractor: Send + Sync {
    async fn extract(&self, media: &Path, wav: &Path, cancel: &CancellationToken) -> Result<(), CorrectionError>;
}

/// `ffmpeg -vn -ac 1 -ar 16000 -c:a pcm_s16le`, without a shell.
pub struct FfmpegMeetingAudioExtractor {
    pub ffmpeg: PathBuf,
}

#[async_trait]
impl MeetingAudioExtractor for FfmpegMeetingAudioExtractor {
    async fn extract(&self, media: &Path, wav: &Path, cancel: &CancellationToken) -> Result<(), CorrectionError> {
        if !self.ffmpeg.is_file() {
            return Err(CorrectionError::Message("FFmpeg is unavailable.".into()));
        }
        if !media.is_file() {
            return Err(CorrectionError::Message("Meeting recording was not found.".into()));
        }
        if cancel.is_cancelled() {
            return Err(CorrectionError::Cancelled);
        }
        let mut command = Command::new(&self.ffmpeg);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flash from the GUI app
        let mut child = command
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(media)
            .args(["-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
            .arg(wav)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| CorrectionError::Message(format!("FFmpeg audio extraction failed: {e}")))?;
        let mut stderr = child.stderr.take();
        let status = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(CorrectionError::Cancelled);
            }
            status = child.wait() => status.map_err(|e| CorrectionError::Message(e.to_string()))?,
        };
        let mut err = String::new();
        if let Some(pipe) = stderr.as_mut() {
            let _ = pipe.read_to_string(&mut err).await;
        }
        if !status.success() || !wav.is_file() {
            return Err(CorrectionError::Message(format!("FFmpeg audio extraction failed (exit {}): {}", status.code().unwrap_or(-1), err.trim())));
        }
        Ok(())
    }
}

pub struct PostMeetingCorrection<E> {
    extractor: E,
    gate: Mutex<()>,
}

impl<E: MeetingAudioExtractor> PostMeetingCorrection<E> {
    pub fn new(extractor: E) -> Self {
        Self { extractor, gate: Mutex::new(()) }
    }

    pub async fn run(
        &self,
        recognizer: &mut dyn SpeechRecognizer,
        request: &CorrectionRequest,
        cancel: &CancellationToken,
    ) -> Result<CorrectionResult, CorrectionError> {
        let _guard = self.gate.lock().await;
        if cancel.is_cancelled() {
            return Err(CorrectionError::Cancelled);
        }
        if !request.model_path.is_file() {
            return Err(CorrectionError::Message("The local whisper.cpp medium model (ggml-medium*.bin) is not installed.".into()));
        }
        std::fs::create_dir_all(&request.output_directory).map_err(|e| CorrectionError::Message(e.to_string()))?;
        let temp = request.output_directory.join(format!(".correction-{}.wav", id_n(&request.session_id)));
        let outcome = self.run_inner(recognizer, request, &temp, cancel).await;
        let _ = std::fs::remove_file(&temp);
        outcome
    }

    async fn run_inner(
        &self,
        recognizer: &mut dyn SpeechRecognizer,
        request: &CorrectionRequest,
        temp: &Path,
        cancel: &CancellationToken,
    ) -> Result<CorrectionResult, CorrectionError> {
        self.extractor.extract(&request.media_path, temp, cancel).await?;
        let pcm = read_pcm16_mono(temp)?;
        let mut options = request.base.clone();
        options.model = request.model_path.display().to_string();
        options.device = "cpu".into();
        options.compute_type = "int8".into();
        options.beam_size = options.beam_size.max(2);
        options.language = request.language.clone();
        options.initialize_timeout = Duration::from_secs(15 * 60);
        recognizer.initialize(&options).await?;

        let mut captions = Vec::new();
        let mut offset = Duration::ZERO;
        for chunk in pcm.chunks(CHUNK_SAMPLES) {
            if cancel.is_cancelled() {
                recognizer.shutdown().await;
                return Err(CorrectionError::Cancelled);
            }
            let updates = recognizer.recognize(chunk).await?;
            for update in updates {
                if update.kind != TranscriptUpdateKind::FinalCandidate || update.text.trim().is_empty() {
                    continue;
                }
                let start = offset + update.start;
                let end = offset + update.end;
                captions.push(CorrectedCaption {
                    start,
                    end: if end < start { start } else { end },
                    text: update.text.trim().to_string(),
                    confidence: update.confidence,
                });
            }
            offset += Duration::from_secs_f64(chunk.len() as f64 / f64::from(SAMPLE_RATE));
        }
        recognizer.shutdown().await;
        export(request, &captions)
    }
}

pub fn export(request: &CorrectionRequest, captions: &[CorrectedCaption]) -> Result<CorrectionResult, CorrectionError> {
    let json_path = request.output_directory.join("corrected-transcript.json");
    let text_path = request.output_directory.join("corrected-transcript.txt");
    let srt_path = request.output_directory.join("corrected-transcript.srt");
    let doc = JsonDoc {
        session_id: id_n(&request.session_id),
        language: request.language.clone(),
        model: "medium",
        compute_type: "int8",
        created_at: to_iso(&now_local()),
        segments: captions
            .iter()
            .enumerate()
            .map(|(i, c)| JsonSeg {
                sequence_number: i + 1,
                start: round3(c.start),
                end: round3(c.end),
                text: c.text.clone(),
                confidence: c.confidence,
            })
            .collect(),
    };
    let json = serde_json::to_string_pretty(&doc).map_err(|e| CorrectionError::Message(e.to_string()))?;
    let mut txt = String::new();
    let mut srt = String::new();
    for (i, caption) in captions.iter().enumerate() {
        txt.push('[');
        txt.push_str(&clock(caption.start));
        txt.push_str("] ");
        txt.push_str(&caption.text);
        txt.push('\n');
        srt.push_str(&format!("{}\r\n{} --> {}\r\n{}\r\n\r\n", i + 1, srt_time(caption.start), srt_time(caption.end), caption.text));
    }
    write_atomic(&json_path, json.as_bytes())?;
    write_atomic(&text_path, txt.as_bytes())?;
    write_atomic(&srt_path, srt.as_bytes())?;
    Ok(CorrectionResult { segment_count: captions.len(), json_path, text_path, srt_path })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonDoc {
    session_id: String,
    language: String,
    model: &'static str,
    compute_type: &'static str,
    created_at: String,
    segments: Vec<JsonSeg>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonSeg {
    sequence_number: usize,
    start: f64,
    end: f64,
    text: String,
    confidence: Option<f64>,
}

fn round3(value: Duration) -> f64 {
    (value.as_secs_f64() * 1000.0).round() / 1000.0
}

fn clock(value: Duration) -> String {
    let total = value.as_secs();
    format!("{:02}:{:02}:{:02}", total / 3600, (total % 3600) / 60, total % 60)
}

fn srt_time(value: Duration) -> String {
    format!("{},{:03}", clock(value), value.subsec_millis())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), CorrectionError> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| CorrectionError::Message(e.to_string()))?;
    std::fs::rename(&tmp, path).map_err(|e| CorrectionError::Message(e.to_string()))
}

/// 16 kHz mono PCM s16le. Other layouts are rejected so a stereo file cannot be read as captions.
fn read_pcm16_mono(path: &Path) -> Result<Vec<i16>, CorrectionError> {
    let bytes = std::fs::read(path).map_err(|e| CorrectionError::Message(e.to_string()))?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(CorrectionError::Message("Correction audio is not a WAV file.".into()));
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
        return Err(CorrectionError::Message("Correction audio must be 16 kHz mono PCM.".into()));
    }
    let data = data.ok_or_else(|| CorrectionError::Message("WAV data chunk is missing.".into()))?;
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
    use kiku_core::TranscriptUpdate;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CopyExtractor;

    #[async_trait]
    impl MeetingAudioExtractor for CopyExtractor {
        async fn extract(&self, media: &Path, wav: &Path, _: &CancellationToken) -> Result<(), CorrectionError> {
            tokio::fs::copy(media, wav).await.map_err(|e| CorrectionError::Message(e.to_string()))?;
            Ok(())
        }
    }

    struct FakeRecognizer {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl SpeechRecognizer for FakeRecognizer {
        async fn initialize(&mut self, options: &SpeechOptions) -> Result<(), SpeechError> {
            assert!(options.model.contains("ggml-medium"));
            assert_eq!(options.compute_type, "int8");
            assert!(options.beam_size >= 2);
            Ok(())
        }
        async fn recognize(&mut self, pcm: &[i16]) -> Result<Vec<TranscriptUpdate>, SpeechError> {
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            if n > 0 {
                return Ok(vec![]);
            }
            let _ = pcm;
            Ok(vec![
                TranscriptUpdate {
                    session_id: Uuid::nil(),
                    kind: TranscriptUpdateKind::Partial,
                    start: Duration::from_millis(100),
                    end: Duration::from_millis(200),
                    text: "ignore".into(),
                    confidence: None,
                    sequence: 1,
                },
                TranscriptUpdate {
                    session_id: Uuid::nil(),
                    kind: TranscriptUpdateKind::FinalCandidate,
                    start: Duration::from_millis(500),
                    end: Duration::from_millis(1500),
                    text: "  こんにちは  ".into(),
                    confidence: Some(0.5),
                    sequence: 2,
                },
            ])
        }
        async fn shutdown(&mut self) {}
    }

    #[tokio::test]
    async fn correction_exports_finals_only_and_deletes_the_temp_wav() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("source.wav");
        write_test_wav(&wav, &[0, 1, -1, 2]).unwrap();
        let model = dir.path().join("ggml-medium-q8_0.bin");
        std::fs::write(&model, b"model").unwrap();
        let service = PostMeetingCorrection::new(CopyExtractor);
        let request = CorrectionRequest {
            session_id: Uuid::nil(),
            media_path: wav,
            output_directory: dir.path().to_path_buf(),
            language: "ja".into(),
            model_path: model,
            base: SpeechOptions { beam_size: 1, ..SpeechOptions::default() },
        };
        let mut recognizer = FakeRecognizer { calls: AtomicUsize::new(0) };
        let result = service.run(&mut recognizer, &request, &CancellationToken::new()).await.unwrap();
        assert_eq!(result.segment_count, 1);
        let text = std::fs::read_to_string(&result.text_path).unwrap();
        assert_eq!(text, "[00:00:00] こんにちは\n");
        let srt = std::fs::read_to_string(&result.srt_path).unwrap();
        assert!(srt.contains("00:00:00,500 --> 00:00:01,500"));
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result.json_path).unwrap()).unwrap();
        assert_eq!(json["model"], "medium");
        assert_eq!(json["segments"][0]["text"], "こんにちは");
        assert!(!dir.path().join(format!(".correction-{}.wav", id_n(&Uuid::nil()))).exists());
    }

    #[test]
    fn missing_ffmpeg_does_not_spawn() {
        let err = futures_lite_block(FfmpegMeetingAudioExtractor { ffmpeg: PathBuf::from("missing-ffmpeg.exe") }.extract(
            Path::new("no-media.mp4"),
            Path::new("out.wav"),
            &CancellationToken::new(),
        ));
        assert!(err.unwrap_err().to_string().contains("FFmpeg"));
    }

    fn futures_lite_block<F: std::future::Future>(fut: F) -> F::Output {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(fut)
    }
}
