//! The company OpenAI-compatible API: caption translation (durable queue) and meeting summaries.

pub mod chat;
pub mod summary;
pub mod translation;

pub use chat::{ApiError, ApiSettings, AuthMode, ChatClient, KeySource, SharedSettings};
pub use translation::{TranslationOutcome, TranslationQueue, TranslationRequest, Translator};
