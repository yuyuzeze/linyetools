//! KikuCaption domain model shared by every crate.

pub mod diagnostics;
pub mod hotwords;
pub mod lang;
pub mod model;
pub mod replace;
pub mod session;
pub mod time;

pub use lang::{
    detect_language, effective_recognition_language, is_auto_language, language_tag, same_language, segment_language,
    ui_target_language,
};

pub use model::*;
