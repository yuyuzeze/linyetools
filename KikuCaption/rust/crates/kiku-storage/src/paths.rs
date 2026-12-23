use crate::StorageError;
use kiku_core::{id_n, MeetingSession};
use std::path::{Component, Path, PathBuf};

/// Storage configuration.
#[derive(Debug, Clone)]
pub struct StorageOptions {
    /// Output root; relative paths resolve against `base_directory`.
    pub output_directory: String,
    pub base_directory: PathBuf,
    /// Refuse to start (and stop intake) below this much free disk.
    pub minimum_free_space_gb: f64,
    /// Quiet time after the last final before readable files are re-exported.
    pub export_debounce_ms: u64,
    /// Bounded persistence queue (back-pressure, never a silent drop).
    pub queue_capacity: usize,
}

impl Default for StorageOptions {
    fn default() -> Self {
        Self {
            output_directory: "Meetings".into(),
            base_directory: std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| PathBuf::from(".")),
            minimum_free_space_gb: 2.0,
            export_debounce_ms: 1000,
            queue_capacity: 256,
        }
    }
}

impl StorageOptions {
    pub fn resolve_output_root(&self) -> PathBuf {
        let p = Path::new(&self.output_directory);
        let joined = if p.is_absolute() { p.to_path_buf() } else { self.base_directory.join(p) };
        normalize(&joined)
    }

    /// One database for all sessions, under the output root.
    pub fn resolve_database_path(&self) -> PathBuf {
        self.resolve_output_root().join("kikucaption.db")
    }
}

/// `yyyy-MM-dd_HHmmss_<id N>`, in local time.
pub fn build_directory_name(session: &MeetingSession) -> String {
    let local = session.started_at.with_timezone(&chrono::Local);
    format!("{}_{}", local.format("%Y-%m-%d_%H%M%S"), id_n(&session.id))
}

pub fn build_session_directory(output_root: &Path, session: &MeetingSession) -> Result<PathBuf, StorageError> {
    let root = normalize(output_root);
    let candidate = normalize(&root.join(build_directory_name(session)));
    ensure_within_root(&root, &candidate)?;
    Ok(candidate)
}

/// Fails unless `candidate` is `root` or inside it (case-insensitive, after resolving `..`).
pub fn ensure_within_root(root: &Path, candidate: &Path) -> Result<(), StorageError> {
    let root = normalize(root);
    let candidate = normalize(candidate);
    let r = root.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    let c = candidate.to_string_lossy().to_lowercase();
    let inside = c == r || c.starts_with(&format!("{r}\\")) || c.starts_with(&format!("{r}/"));
    if inside {
        Ok(())
    } else {
        Err(StorageError::msg("path_traversal", "输出路径不在允许的输出根目录内。"))
    }
}

/// Lexical normalisation (like `Path.GetFullPath`): absolute against the current directory, with
/// `.` and `..` resolved, without touching the filesystem.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn traversal_is_rejected() {
        let root = Path::new(r"C:\data\Meetings");
        assert!(ensure_within_root(root, Path::new(r"C:\data\Meetings\a")).is_ok());
        assert!(ensure_within_root(root, Path::new(r"c:\DATA\meetings\a\b")).is_ok());
        assert!(ensure_within_root(root, Path::new(r"C:\data\Meetings\..\x")).is_err());
        assert!(ensure_within_root(root, Path::new(r"C:\data\MeetingsEvil")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn traversal_is_rejected() {
        let root = Path::new("/data/Meetings");
        assert!(ensure_within_root(root, Path::new("/data/Meetings/a")).is_ok());
        assert!(ensure_within_root(root, Path::new("/data/Meetings/")).is_ok());
        assert!(ensure_within_root(root, Path::new("/DATA/meetings/a/b")).is_ok(), "case-insensitive like APFS defaults");
        assert!(ensure_within_root(root, Path::new("/data/Meetings/../x")).is_err());
        assert!(ensure_within_root(root, Path::new("/data/MeetingsEvil")).is_err());
        assert!(ensure_within_root(root, Path::new("/other")).is_err());
    }
}
