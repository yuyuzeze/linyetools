//! Startup crash recovery: re-export every session that never completed and mark it Recovered.

use crate::{Exporter, StorageError, TranscriptStore};
use kiku_core::stored_state;
use kiku_core::time::now_local;
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecoveryResult {
    pub recovered: usize,
    pub failed: usize,
    pub notes: Vec<String>,
}

/// Fails only if the database itself cannot be opened; per-session failures are counted.
pub fn recover(store: &TranscriptStore, exporter: &Exporter) -> Result<RecoveryResult, StorageError> {
    store.initialize()?;
    let mut result = RecoveryResult::default();
    for stored in store.get_incomplete_sessions()? {
        let id = stored.session.id;
        let dir = Path::new(&stored.session.output_directory);
        let attempt = || -> Result<(), StorageError> {
            if !stored.session.output_directory.trim().is_empty() {
                std::fs::create_dir_all(dir)?;
                remove_stale_temp_files(dir);
                backup_corrupt_json(dir);
            }
            exporter.export(store, id, dir)?;
            store.set_session_state(id, stored_state::RECOVERED, Some(stored.session.ended_at.unwrap_or_else(now_local)))
        };
        let key = kiku_core::id_n(&id);
        match attempt() {
            Ok(()) => {
                result.recovered += 1;
                result.notes.push(format!("已恢复会话 {key}（{} 段字幕）。", stored.segment_count));
                tracing::info!(session = %key, segments = stored.segment_count, "recovered session");
            }
            Err(e) => {
                result.failed += 1;
                result.notes.push(format!("会话 {key} 恢复失败：{e}"));
                tracing::error!(session = %key, error = %e, "recovery failed");
            }
        }
    }
    Ok(result)
}

fn remove_stale_temp_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("tmp")) && p.is_file() {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn backup_corrupt_json(dir: &Path) {
    for name in ["transcript.json", "session.json"] {
        let path = dir.join(name);
        let Ok(bytes) = std::fs::read(&path) else { continue };
        if serde_json::from_slice::<serde_json::Value>(&bytes).is_ok() {
            continue;
        }
        let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
        let backup = dir.join(format!("{name}.corrupt-{stamp}.bak"));
        if backup.exists() {
            continue;
        }
        match std::fs::rename(&path, &backup) {
            Ok(()) => tracing::warn!(file = name, "backed up corrupt file"),
            Err(e) => tracing::warn!(file = name, error = %e, "could not back up corrupt file"),
        }
    }
}
