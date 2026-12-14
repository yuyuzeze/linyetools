//! Speech recognition, client side. The models run in separate worker processes (`kiku-worker`
//! for whisper.cpp, `speech.exe` for speech.cpp) spoken to over JSON Lines; this crate launches
//! them, turns audio into recognition requests, stabilizes the candidates into captions and runs the
//! realtime caption pipeline.

pub mod correction;
pub mod engines;
pub mod options;
pub mod pipeline;
pub mod prewarm;
pub mod process;
pub mod protocol;
pub mod speech_cpp;
pub mod stabilization;
pub mod whisper;

use async_trait::async_trait;
use kiku_core::TranscriptUpdate;

pub use engines::{i16_to_f32, OfflineTranscriber, SegmentTranscriber, SpeakerEmbedder, SpeechSegment, TranscribeContext, VadFactory, VoiceActivityDetector};
pub use correction::{CorrectionError, CorrectionRequest, CorrectionResult, FfmpegMeetingAudioExtractor, MeetingAudioExtractor, PostMeetingCorrection};
pub use options::{ModelPurpose, SpeechEngine, SpeechOptions, SpeechOptionsProvider};
pub use pipeline::{CaptionEvent, CaptionMetrics, CaptionPipelineState, RealtimeCaptionPipeline};
pub use prewarm::SpeechRecognizerPrewarmer;
pub use stabilization::{FinalizeReason, ProgressiveCaptionOptions};

/// Sample rate of every buffer handed to a recognizer (mono, signed 16-bit).
pub const SAMPLE_RATE: u32 = 16_000;
pub(crate) const BYTES_PER_SECOND: usize = SAMPLE_RATE as usize * 2;

/// A recognition failure with a stable machine-readable code (`timeout`, `worker_exited`, the
/// worker's own error codes, ...) and a user-facing message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SpeechError {
    pub code: String,
    pub message: String,
}

impl SpeechError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

/// One speech backend. A recognizer is initialized once (model load) and then serves one
/// recognition request at a time.
#[async_trait]
pub trait SpeechRecognizer: Send {
    async fn initialize(&mut self, options: &SpeechOptions) -> Result<(), SpeechError>;

    /// Recognizes one complete 16 kHz mono buffer and returns its updates (partials and final
    /// candidates, times relative to the buffer start). After a worker error or exit every later
    /// call fails with that same error.
    async fn recognize(&mut self, pcm: &[i16]) -> Result<Vec<TranscriptUpdate>, SpeechError>;

    /// Stops the worker process (graceful first, then killed). Idempotent.
    async fn shutdown(&mut self);
}

/// Concatenated text of the final candidates of one recognition.
pub fn final_text(updates: &[TranscriptUpdate]) -> String {
    updates
        .iter()
        .filter(|u| u.kind == kiku_core::TranscriptUpdateKind::FinalCandidate)
        .map(|u| u.text.as_str())
        .collect()
}

pub(crate) fn pcm_to_le_bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
}

pub(crate) fn seconds(v: f64) -> std::time::Duration {
    std::time::Duration::from_secs_f64(if v.is_finite() && v > 0.0 { v } else { 0.0 })
}
