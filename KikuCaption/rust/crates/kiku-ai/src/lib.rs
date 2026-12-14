//! The company OpenAI-compatible API: caption translation (durable queue), meeting summaries and
//! segment transcription for the API caption mode.

pub mod chat;
pub mod coordinator;
pub mod summary;
pub mod transcription;
pub mod translation;

pub use coordinator::{build_request, can_generate, confirmed_segments, summary_exists, SummaryContext};

pub use chat::{ApiError, ApiSettings, AuthMode, ChatClient, FnKeySource, KeySource, SharedSettings};
pub use transcription::{error_code, test_asr_api, ApiSegmentTranscriber, AsrTestReport};
pub use translation::{prompt_version_for, TranslationOutcome, TranslationQueue, TranslationRequest, Translator};
