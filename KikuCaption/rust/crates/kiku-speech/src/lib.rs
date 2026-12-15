//! Speech recognition for the two caption modes:
//!
//! * Local CTC ([`LocalVadPipeline`]: Silero VAD segments, one decode per closed segment, live
//!   partials of the segment that is still open).
//! * LLM API ([`SegmentedApiPipeline`]: the same VAD cuts, one request each, finals in order).
//!
//! [`CaptionEngine`] starts either one. [`transcribe_file_pcm`] transcribes whole files (WAV
//! recognition, post-meeting correction). Speaker labels come from [`SpeakerClusterer`]. The
//! models themselves live behind the traits in [`engines`] (implemented in `kiku-sherpa` and
//! `kiku-ai`).

pub mod api;
pub mod captions;
pub mod correction;
pub mod engines;
pub mod file;
pub mod local;
pub mod options;
pub mod pipeline;
pub mod prewarm;
pub mod speaker;

pub use api::{ApiCaptionSession, ApiPipelineOptions, SegmentedApiPipeline};
pub use captions::{CaptionEngine, RunningCaptions};
pub use correction::{
    read_pcm16_mono, CorrectionEngine, CorrectionError, CorrectionRequest, CorrectionResult, FfmpegMeetingAudioExtractor,
    MeetingAudioExtractor, PostMeetingCorrection,
};
pub use engines::{
    f32_to_i16, i16_to_f32, OfflineTranscriber, SegmentTranscriber, SpeakerEmbedder, SpeechSegment, TranscribeContext,
    VadFactory, VoiceActivityDetector,
};
pub use file::{transcribe_file_pcm, FileBackend, FileCaption, FileProgress};
pub use local::TranscriberLoader;
pub use options::{CaptionMode, SpeechOptions, SpeechOptionsProvider};
pub use pipeline::{
    CaptionEvent, CaptionMetrics, CaptionPipelineState, CaptionSession, FinalizeReason, LocalVadOptions, LocalVadPipeline,
};
pub use prewarm::SpeechRecognizerPrewarmer;
pub use speaker::{SpeakerClusterer, SpeakerConfig, MIN_SPEAKER_SEGMENT};

/// Sample rate of every buffer handed to a recognizer (mono, signed 16-bit).
pub const SAMPLE_RATE: u32 = 16_000;

/// A recognition failure with a stable machine-readable code (`model_not_found`, `cancelled`,
/// HTTP / engine codes, ...) and a user-facing message.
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
