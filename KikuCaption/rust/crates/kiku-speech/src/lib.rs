//! Speech recognition for the two caption modes:
//!
//! * Local CTC ([`LocalVadPipeline`]: Silero VAD segments, one decode per closed segment, live
//!   partials of the segment that is still open).
//! * Cloud API, segmented ([`SegmentedApiPipeline`]: the same VAD cuts, one request each, finals
//!   in order).
//! * Cloud API, streaming ([`StreamingApiPipeline`]: one realtime connection, live partials,
//!   sentences cut from the confirmed text).
//!
//! [`CaptionEngine`] starts any of them. [`transcribe_file_pcm`] transcribes whole files (the audio
//! page and the CLI). Speaker labels come from [`SpeakerClusterer`]. The models themselves live
//! behind the traits in [`engines`] (implemented in `kiku-sherpa` and `kiku-ai`).

pub mod api;
pub mod captions;
pub mod engines;
pub mod file;
pub mod local;
pub mod options;
pub mod pipeline;
pub mod prewarm;
pub mod sentence;
pub mod speaker;
pub mod split;
pub mod stream;
pub mod wav;

pub use api::{ApiCaptionSession, ApiPipelineOptions, SegmentedApiPipeline};
pub use captions::{CaptionEngine, RunningCaptions};
pub use engines::{
    f32_to_i16, i16_to_f32, OfflineTranscriber, ReplacingTranscriber, SegmentTranscriber, SpeakerEmbedder, SpeechSegment, TranscribeContext,
    VadFactory, VoiceActivityDetector,
};
pub use file::{transcribe_file_pcm, FileBackend, FileCaption, FileProgress};
pub use local::TranscriberLoader;
pub use options::{CaptionMode, SpeechOptions, SpeechOptionsProvider};
pub use pipeline::{
    CaptionEvent, CaptionMetrics, CaptionPipelineState, CaptionSession, FinalizeReason, LocalVadOptions, LocalVadPipeline,
};
pub use prewarm::SpeechRecognizerPrewarmer;
pub use split::{split_long_speech, split_long_speech_switchable, SplitOptions, SplittingVad};
pub use stream::{
    is_permanent_stream_error, StreamCaptionSession, StreamCommand, StreamConnection, StreamEvent, StreamOptions, StreamingApiPipeline,
    StreamingRecognizer,
};
pub use speaker::{
    ClusterNote, SpeakerClusterer, SpeakerConfig, SpeakerNotify, CENTROID_NOTABLE_COSINE, MIN_SPEAKER_SEGMENT,
};
pub use wav::{read_pcm16_mono, write_test_wav};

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
