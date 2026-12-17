//! Cloud APIs per provider profile: caption translation (durable queue), meeting summaries,
//! segment transcription for the API caption mode (several protocols, including Azure AI Speech),
//! streaming recognition (Bailian realtime ASR, [`realtime_asr`]) and text-to-speech.

pub mod azure;
pub mod chat;
pub mod coordinator;
pub mod glossary;
pub mod materials;
pub mod multipart;
pub mod minutes;
pub mod providers;
pub mod realtime_asr;
pub mod summary;
pub mod template;
pub mod transcription;
pub mod translation;
pub mod tts;

pub use coordinator::{build_request, can_generate, confirmed_segments, summary_exists, SummaryContext};

pub use chat::{test_chat, validate_wss, ApiError, ApiSettings, AuthMode, ChatClient, FnKeySource, KeySource, SharedSettings};
pub use providers::{endpoint_url, probe_settings, provider_auth, provider_endpoint_url, realtime_url, settings_for, Endpoint};
pub use realtime_asr::{test_realtime_asr, RealtimeAsr, RealtimeAsrTestReport};
pub use tts::{test_tts, SynthesizedAudio, TtsClient};
pub use transcription::{error_code, test_asr_api, ApiSegmentTranscriber, AsrTestReport};
pub use glossary::Glossary;
pub use translation::{prompt_version_for, GlossaryProvider, TranslationOutcome, TranslationQueue, TranslationRequest, Translator};
