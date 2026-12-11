//! Deletes one meeting: its folder is first moved to a quarantine name, then the database rows go,
//! and the folder is restored if the database delete fails.

use crate::paths::normalize;
use crate::{ensure_within_root, StorageError, StorageOptions, TranscriptStore};
use uuid::Uuid;

pub fn delete_session(store: &TranscriptStore, options: &StorageOptions, session_id: Uuid) -> Result<(), StorageError> {
    let stored = store
        .get_session(session_id)?
        .ok_or_else(|| StorageError::msg("session_not_found", "找不到要删除的会议。它可能已经被删除。"))?;
    let root = options.resolve_output_root();
    let original = normalize(std::path::Path::new(&stored.session.output_directory));
    ensure_within_root(&root, &original)?;
    let trim = |p: &std::path::Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    if trim(&original) == trim(&root) {
        return Err(StorageError::msg("unsafe_delete_path", "拒绝删除会议输出根目录。"));
    }

    let mut quarantine = None;
    if original.is_dir() {
        let q = root.join(format!(".deleting-{}-{}", kiku_core::id_n(&session_id), Uuid::new_v4().simple()));
        ensure_within_root(&root, &q)?;
        std::fs::rename(&original, &q)?;
        quarantine = Some(q);
    }
    if let Err(e) = store.delete_session(session_id) {
        if let Some(q) = &quarantine {
            if q.is_dir() && !original.exists() {
                let _ = std::fs::rename(q, &original);
            }
        }
        return Err(e);
    }
    if let Some(q) = quarantine {
        if let Err(e) = std::fs::remove_dir_all(&q) {
            // The meeting is gone from history; the hidden folder is retried on a later run.
            tracing::warn!(error = %e, "session rows deleted but quarantined files need cleanup");
        }
    }
    Ok(())
}

/// Removes `.deleting-*` folders left behind by an interrupted delete.
pub fn purge_quarantine(options: &StorageOptions) {
    let Ok(entries) = std::fs::read_dir(options.resolve_output_root()) else { return };
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().starts_with(".deleting-") && e.path().is_dir() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}
