//! Meeting persistence: the SQLite store, readable exports (txt/srt/json), crash recovery, safe
//! deletion and the live session recorder. On-disk formats match the .NET version so existing
//! meetings keep working after the upgrade.

mod deletion;
mod disk;
pub mod materials;
pub mod meta;
mod export;
mod paths;
mod recorder;
mod recovery;
mod repo;
mod search;
pub mod speakers;

pub use deletion::{delete_session, purge_quarantine};
pub use disk::{free_bytes, free_gb, has_at_least_gb};
pub use export::{write_atomic, Exporter, DATA_FORMAT_VERSION};
pub use paths::{build_directory_name, build_session_directory, ensure_within_root, StorageOptions};
pub use recorder::{RecorderEvent, SessionRecorder};
pub use recovery::{recover, RecoveryResult};
pub use repo::{TranscriptStore, SCHEMA_VERSION};
pub use search::{
    SearchHit, SearchPage, SearchSessionRef, SideDoc, KIND_CAPTION, KIND_MINUTES, KIND_SPEAKER, KIND_TRANSLATION,
    SEARCH_PAGE,
};
pub use speakers::{load_speaker_names, save_speaker_names};

/// A storage failure with a stable code and a user-facing (Chinese) message.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("{message}")]
    Coded {
        code: &'static str,
        message: String,
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl StorageError {
    pub fn new(
        code: &'static str,
        message: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::Coded { code, message: message.into(), source: Some(Box::new(source)) }
    }

    pub fn msg(code: &'static str, message: impl Into<String>) -> Self {
        Self::Coded { code, message: message.into(), source: None }
    }

    pub(crate) fn corrupt(detail: String) -> Self {
        Self::msg("corrupt_row", format!("数据库记录无法解析：{detail}"))
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Coded { code, .. } => code,
            Self::Sqlite(_) => "sqlite",
            Self::Io(_) => "io",
        }
    }
}
