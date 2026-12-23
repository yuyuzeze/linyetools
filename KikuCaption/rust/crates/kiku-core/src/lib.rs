//! KikuCaption domain model shared by every crate.

pub mod diagnostics;
pub mod fragment;
pub mod hotwords;
pub mod lang;
pub mod materials;
pub mod model;
pub mod session;
pub mod time;

pub use lang::{
    detect_language, effective_recognition_language, is_auto_language, language_name, language_tag, local_language, resolve_voice_target,
    same_language, segment_language, ui_target_language, voice_meeting_language, LOCAL_LANGUAGES, VOICE_TARGET_LANGUAGES,
};

pub use model::*;
