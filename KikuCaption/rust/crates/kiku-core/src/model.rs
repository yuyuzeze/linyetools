//! Domain records. Enum names match the .NET enum names because they are stored as text.

use crate::time::Instant;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => stringify!($variant)),+ }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
        }

        impl FromStr for $name {
            type Err = UnknownVariant;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $(stringify!($variant) => Ok($name::$variant),)+
                    _ => Err(UnknownVariant(format!("{}::{}", stringify!($name), s))),
                }
            }
        }
    };
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("unknown enum value {0}")]
pub struct UnknownVariant(pub String);

text_enum!(
    /// Lifecycle status of a transcript segment.
    TranscriptStatus { Partial, Final, Translated, TranslationFailed }
);

text_enum!(
    /// Lifecycle of a persisted translation job.
    TranslationJobState { Pending, InProgress, Succeeded, RetryScheduled, FailedPermanent, Cancelled }
);

impl TranslationJobState {
    /// Pending, InProgress and RetryScheduled: at most one such job per segment.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Pending | Self::InProgress | Self::RetryScheduled)
    }
}

text_enum!(
    /// De-identified classification of a translation failure; only this code is ever stored.
    TranslationErrorCode {
        None, Timeout, RateLimited, ServiceUnavailable, Network, Auth, BadRequest,
        InvalidConfig, InvalidResponse, InputTooLong, Cancelled, Unknown
    }
);

impl TranslationErrorCode {
    pub fn is_retryable(self) -> bool {
        matches!(self, Self::Timeout | Self::RateLimited | Self::ServiceUnavailable | Self::Network)
    }
}

text_enum!(
    /// Kind of a streaming recognition update.
    TranscriptUpdateKind { Partial, FinalCandidate }
);

text_enum!(
    /// The meeting-session lifecycle.
    SessionState { Idle, Preflight, Starting, Running, Stopping, Completed, Faulted, Recovering }
);

text_enum!(
    /// How realtime captions are produced. `LocalCtc`: a local CTC model (sherpa-onnx) with
    /// progressive re-recognition of the current utterance. `LlmApi`: local VAD segments, each
    /// transcribed once by a multimodal LLM API.
    CaptionMode { LocalCtc, LlmApi }
);

// `text_enum!` cannot carry a `#[default]` variant attribute.
#[allow(clippy::derivable_impls)]
impl Default for CaptionMode {
    fn default() -> Self {
        Self::LocalCtc
    }
}

impl CaptionMode {
    /// Parses a stored value; anything unknown falls back to the default instead of failing.
    pub fn parse_or_default(s: &str) -> Self {
        s.trim().parse().unwrap_or_default()
    }
}

/// Well-known values of `MeetingSession.State` in the database (a free-text column).
pub mod stored_state {
    pub const RUNNING: &str = "Running";
    pub const COMPLETED: &str = "Completed";
    pub const RECOVERED: &str = "Recovered";
    pub const STOPPED_DISK_FULL: &str = "StoppedDiskFull";
}

/// How a local recognition model of the catalog is loaded. Every type decodes dictionary
/// hotwords: NeMo CTC through `kiku-ctc` prefix beam search, the transducers through sherpa-onnx
/// modified beam search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum LocalModelType {
    /// NeMo CTC (`model.int8.onnx`): sherpa greedy, or `kiku-ctc` prefix beam search with hotwords.
    NemoCtc,
    /// NeMo transducer (`encoder`/`decoder`/`joiner`): greedy, or modified beam search with hotwords.
    NemoTransducer,
    /// icefall / k2 transducer (Zipformer): greedy, or modified beam search with hotwords.
    Transducer,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeetingSession {
    pub id: Uuid,
    pub started_at: Instant,
    pub ended_at: Option<Instant>,
    /// "ja" or "zh".
    pub recognition_language: String,
    pub output_directory: String,
    pub recording_path: Option<String>,
    /// Translation direction snapshotted at meeting start; `None` for legacy sessions.
    pub translation_enabled: Option<bool>,
    pub translation_source: Option<String>,
    pub translation_target: Option<String>,
    pub translation_model: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptSegment {
    pub id: Uuid,
    pub session_id: Uuid,
    pub start: Duration,
    pub end: Duration,
    pub language: String,
    pub text: String,
    pub translation: Option<String>,
    pub status: TranscriptStatus,
    pub confidence: Option<f64>,
    /// Speaker label from local voiceprint clustering ("S1", "S2", ...); `None` when unknown.
    pub speaker: Option<String>,
    pub created_at: Instant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TranslationJob {
    pub id: Uuid,
    pub session_id: Uuid,
    pub segment_id: Uuid,
    pub state: TranslationJobState,
    pub attempt_count: i32,
    pub source_language: String,
    pub target_language: String,
    pub prompt_version: i32,
    /// Empty on legacy (pre-v4) jobs.
    pub model: String,
    pub next_attempt_at: Option<Instant>,
    pub last_error_code: Option<String>,
    pub created_at: Instant,
    pub updated_at: Instant,
}

/// A session row plus persistence-only fields.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSession {
    pub session: MeetingSession,
    pub state: String,
    pub segment_count: i64,
}

/// A segment row plus its stable per-session sequence number.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSegment {
    pub segment: TranscriptSegment,
    pub sequence_number: i64,
}

/// Translation direction snapshotted when a meeting starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTranslationOptions {
    pub source_language: String,
    pub target_language: String,
    pub enabled: bool,
    pub model: String,
    pub prompt_version: i32,
}

impl SessionTranslationOptions {
    pub fn is_same_language(&self) -> bool {
        self.source_language.eq_ignore_ascii_case(&self.target_language)
    }

    /// The user enabled translation and the direction is not same-language.
    pub fn effective_enabled(&self) -> bool {
        self.enabled && !self.is_same_language()
    }
}

/// A streaming recognition update (partial or final candidate).
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptUpdate {
    pub session_id: Uuid,
    pub kind: TranscriptUpdateKind,
    pub start: Duration,
    pub end: Duration,
    pub text: String,
    pub confidence: Option<f64>,
    pub sequence: i64,
}

/// GUID "N" format (32 lowercase hex digits), used for every id in the database and files.
pub fn id_n(id: &Uuid) -> String {
    id.simple().to_string()
}

pub fn parse_id(s: &str) -> Option<Uuid> {
    Uuid::parse_str(s).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_text_round_trip() {
        for s in TranslationJobState::ALL {
            assert_eq!(s.as_str().parse::<TranslationJobState>().unwrap(), *s);
        }
        assert!("Nope".parse::<TranscriptStatus>().is_err());
        assert!(TranslationErrorCode::RateLimited.is_retryable());
        assert!(!TranslationErrorCode::Auth.is_retryable());
    }

    #[test]
    fn caption_mode_defaults_to_local_and_tolerates_unknown_text() {
        assert_eq!(CaptionMode::default(), CaptionMode::LocalCtc);
        assert_eq!(CaptionMode::parse_or_default("LlmApi"), CaptionMode::LlmApi);
        assert_eq!(CaptionMode::parse_or_default("Whisper"), CaptionMode::LocalCtc);
        assert_eq!(serde_json::to_string(&CaptionMode::LlmApi).unwrap(), "\"LlmApi\"");
    }

    #[test]
    fn same_language_disables_translation() {
        let o = SessionTranslationOptions {
            source_language: "ja".into(),
            target_language: "JA".into(),
            enabled: true,
            model: "m".into(),
            prompt_version: 2,
        };
        assert!(o.is_same_language());
        assert!(!o.effective_enabled());
    }

    #[test]
    fn guid_n_format() {
        let id = Uuid::parse_str("0f8fad5b-d9cb-469f-a165-70867728950e").unwrap();
        assert_eq!(id_n(&id), "0f8fad5bd9cb469fa16570867728950e");
        assert_eq!(parse_id("0f8fad5bd9cb469fa16570867728950e"), Some(id));
    }
}
