//! A second recognition pass after recording has stopped, built on [`transcribe_file_pcm`]
//! (local CTC model or the ASR API, optional speaker labels). It never changes SQLite or the live
//! transcript; the only outputs are `corrected-transcript.json`, `.txt` and `.srt`.

use crate::engines::VadFactory;
use crate::file::{transcribe_file_pcm, FileBackend, FileCaption, FileProgress};
use crate::speaker::SpeakerConfig;
use crate::{SpeechError, SAMPLE_RATE};
use async_trait::async_trait;
use kiku_core::id_n;
use kiku_core::time::{now_local, to_iso};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct CorrectionRequest {
    pub session_id: Uuid,
    pub media_path: PathBuf,
    pub output_directory: PathBuf,
    pub language: String,
    /// Recorded in the JSON export: the local model id or the API model name.
    pub model: String,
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

    /// Extracts the recording's audio, transcribes it with [`transcribe_file_pcm`] and writes the
    /// corrected exports. One run at a time per service.
    pub async fn run(
        &self,
        request: &CorrectionRequest,
        engine: CorrectionEngine,
        cancel: &CancellationToken,
        progress: FileProgress,
    ) -> Result<CorrectionResult, CorrectionError> {
        let _guard = self.gate.lock().await;
        if cancel.is_cancelled() {
            return Err(CorrectionError::Cancelled);
        }
        std::fs::create_dir_all(&request.output_directory).map_err(|e| CorrectionError::Message(e.to_string()))?;
        let temp = request.output_directory.join(format!(".correction-{}.wav", id_n(&request.session_id)));
        let outcome = self.run_inner(request, engine, &temp, cancel, progress).await;
        let _ = std::fs::remove_file(&temp);
        outcome
    }

    async fn run_inner(
        &self,
        request: &CorrectionRequest,
        engine: CorrectionEngine,
        temp: &Path,
        cancel: &CancellationToken,
        progress: FileProgress,
    ) -> Result<CorrectionResult, CorrectionError> {
        self.extractor.extract(&request.media_path, temp, cancel).await?;
        let pcm = read_pcm16_mono(temp)?;
        let _ = std::fs::remove_file(temp);
        let captions =
            match transcribe_file_pcm(&pcm, engine.vad, engine.backend, engine.speakers, cancel.clone(), progress).await {
                Ok(captions) => captions,
                Err(_) if cancel.is_cancelled() => return Err(CorrectionError::Cancelled),
                Err(e) => return Err(e.into()),
            };
        export(request, &captions)
    }
}

/// What transcribes the recording.
#[derive(Clone)]
pub struct CorrectionEngine {
    pub vad: VadFactory,
    pub backend: FileBackend,
    pub speakers: Option<SpeakerConfig>,
}

/// Writes `corrected-transcript.json`, `.txt` and `.srt` (speaker labels included when present).
pub fn export(request: &CorrectionRequest, captions: &[FileCaption]) -> Result<CorrectionResult, CorrectionError> {
    let json_path = request.output_directory.join("corrected-transcript.json");
    let text_path = request.output_directory.join("corrected-transcript.txt");
    let srt_path = request.output_directory.join("corrected-transcript.srt");
    let doc = JsonDoc {
        session_id: id_n(&request.session_id),
        language: request.language.clone(),
        model: request.model.clone(),
        created_at: to_iso(&now_local()),
        segments: captions
            .iter()
            .enumerate()
            .map(|(i, c)| JsonSeg {
                sequence_number: i + 1,
                start: round3(c.start),
                end: round3(c.end),
                text: c.text.clone(),
                speaker: c.speaker.clone(),
            })
            .collect(),
    };
    let json = serde_json::to_string_pretty(&doc).map_err(|e| CorrectionError::Message(e.to_string()))?;
    let mut txt = String::new();
    let mut srt = String::new();
    for (i, caption) in captions.iter().enumerate() {
        let (txt_label, srt_label) = match caption.speaker.as_deref() {
            Some(s) => (format!("[{s}] "), format!("{s}: ")),
            None => (String::new(), String::new()),
        };
        txt.push_str(&format!("[{}] {txt_label}{}\n", clock(caption.start), caption.text));
        srt.push_str(&format!(
            "{}\r\n{} --> {}\r\n{srt_label}{}\r\n\r\n",
            i + 1,
            srt_time(caption.start),
            srt_time(caption.end),
            caption.text
        ));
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
    model: String,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    speaker: Option<String>,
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

/// Reads a 16 kHz mono PCM s16le WAV. Other layouts are rejected so a stereo file cannot be read
/// as captions.
pub fn read_pcm16_mono(path: &Path) -> Result<Vec<i16>, CorrectionError> {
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
    use crate::api::tests::ThresholdVad;
    use crate::OfflineTranscriber;
    use std::sync::Arc;

    struct CopyExtractor;

    #[async_trait]
    impl MeetingAudioExtractor for CopyExtractor {
        async fn extract(&self, media: &Path, wav: &Path, _: &CancellationToken) -> Result<(), CorrectionError> {
            std::fs::copy(media, wav).map_err(|e| CorrectionError::Message(e.to_string()))?;
            Ok(())
        }
    }

    struct Fixed;
    impl OfflineTranscriber for Fixed {
        fn transcribe(&self, _: &[f32]) -> Result<String, SpeechError> {
            Ok("  こんにちは  ".into())
        }
    }

    fn request(dir: &Path, media: PathBuf) -> CorrectionRequest {
        CorrectionRequest {
            session_id: Uuid::nil(),
            media_path: media,
            output_directory: dir.to_path_buf(),
            language: "ja".into(),
            model: "parakeet-tdt_ctc-0.6b-ja".into(),
        }
    }

    #[tokio::test]
    async fn correction_transcribes_the_recording_and_deletes_the_temp_wav() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("source.wav");
        let mut pcm = vec![0i16; 8_000];
        pcm.extend(std::iter::repeat_n(500, 16_000));
        pcm.extend(std::iter::repeat_n(0, 8_000));
        write_test_wav(&wav, &pcm).unwrap();
        let service = PostMeetingCorrection::new(CopyExtractor);
        let engine = CorrectionEngine { vad: ThresholdVad::factory(), backend: FileBackend::Local(Arc::new(Fixed)), speakers: None };
        let request = request(dir.path(), wav);
        let result = service.run(&request, engine, &CancellationToken::new(), Arc::new(|_| {})).await.unwrap();
        assert_eq!(result.segment_count, 1);
        assert_eq!(std::fs::read_to_string(&result.text_path).unwrap(), "[00:00:00] こんにちは\n");
        let srt = std::fs::read_to_string(&result.srt_path).unwrap();
        assert_eq!(srt, "1\r\n00:00:00,500 --> 00:00:01,500\r\nこんにちは\r\n\r\n");
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result.json_path).unwrap()).unwrap();
        assert_eq!(json["model"], "parakeet-tdt_ctc-0.6b-ja");
        assert_eq!(json["segments"][0]["text"], "こんにちは");
        assert!(json["segments"][0].get("speaker").is_none());
        assert!(!dir.path().join(format!(".correction-{}.wav", id_n(&Uuid::nil()))).exists());
    }

    #[test]
    fn exports_include_speaker_labels() {
        let dir = tempfile::tempdir().unwrap();
        let caption = |s: u64, text: &str, speaker: Option<&str>| FileCaption {
            start: Duration::from_secs(s),
            end: Duration::from_secs(s + 2),
            text: text.into(),
            speaker: speaker.map(str::to_string),
        };
        let captions = [caption(1, "はい", Some("S1")), caption(65, "どうも", Some("S2")), caption(70, "x", None)];
        let result = export(&request(dir.path(), PathBuf::new()), &captions).unwrap();
        assert_eq!(result.segment_count, 3);
        assert_eq!(
            std::fs::read_to_string(&result.text_path).unwrap(),
            "[00:00:01] [S1] はい\n[00:01:05] [S2] どうも\n[00:01:10] x\n"
        );
        let srt = std::fs::read_to_string(&result.srt_path).unwrap();
        assert!(srt.starts_with("1\r\n00:00:01,000 --> 00:00:03,000\r\nS1: はい\r\n\r\n2\r\n"));
        assert!(srt.ends_with("00:01:10,000 --> 00:01:12,000\r\nx\r\n\r\n"));
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result.json_path).unwrap()).unwrap();
        assert_eq!(json["segments"][1]["speaker"], "S2");
        assert_eq!(json["segments"][1]["sequenceNumber"], 2);
        assert_eq!(json["segments"][1]["start"], 65.0);
    }

    #[tokio::test]
    async fn cancellation_is_reported_as_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("source.wav");
        write_test_wav(&wav, &[500; 32_000]).unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let engine = CorrectionEngine { vad: ThresholdVad::factory(), backend: FileBackend::Local(Arc::new(Fixed)), speakers: None };
        let err = PostMeetingCorrection::new(CopyExtractor)
            .run(&request(dir.path(), wav), engine, &cancel, Arc::new(|_| {}))
            .await
            .unwrap_err();
        assert!(matches!(err, CorrectionError::Cancelled));
    }

    #[test]
    fn wav_reader_rejects_non_wav_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("a.wav");
        write_test_wav(&wav, &[1, -2, 3]).unwrap();
        assert_eq!(read_pcm16_mono(&wav).unwrap(), vec![1, -2, 3]);
        std::fs::write(&wav, b"not a wav file at all, definitely not one........").unwrap();
        assert!(read_pcm16_mono(&wav).is_err());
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
