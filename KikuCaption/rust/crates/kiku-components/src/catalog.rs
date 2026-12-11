//! The two GGML files KikuCaption knows how to download. The name, SHA-256 and size are pinned,
//! so a download is accepted only when it is byte-for-byte the expected file.

use kiku_speech::whisper::{self, canonical_size};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelRole {
    /// Real-time recognition (small).
    Realtime,
    /// Post-meeting corrected captions (medium).
    Correction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogEntry {
    pub component_id: String,
    pub size: String,
    pub file_name: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub role: ModelRole,
    pub name_key: String,
}

impl ModelCatalogEntry {
    pub fn small() -> Self {
        Self {
            component_id: "whisper-small".into(),
            size: "small".into(),
            file_name: "ggml-small-q8_0.bin".into(),
            sha256: "49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f".into(),
            size_bytes: 264_464_607,
            role: ModelRole::Realtime,
            name_key: "Models.Small".into(),
        }
    }

    pub fn medium() -> Self {
        Self {
            component_id: "whisper-medium".into(),
            size: "medium".into(),
            file_name: "ggml-medium-q8_0.bin".into(),
            sha256: "42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502".into(),
            size_bytes: 823_369_779,
            role: ModelRole::Correction,
            name_key: "Models.Medium".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelCatalog {
    /// `models/whisper-cpp`, or `None` when the directory is not known yet.
    pub model_directory: Option<PathBuf>,
}

impl ModelCatalog {
    pub fn new(model_directory: Option<PathBuf>) -> Self {
        Self { model_directory }
    }

    pub fn entries(&self) -> [ModelCatalogEntry; 2] {
        [ModelCatalogEntry::small(), ModelCatalogEntry::medium()]
    }

    /// Maps `small`, `whisper-medium`, a cache directory name, … to a catalog entry.
    pub fn find(model: &str) -> Option<ModelCatalogEntry> {
        if model.trim().is_empty() {
            return None;
        }
        let stripped = model.replace("whisper-", "");
        match canonical_size(&stripped).as_str() {
            "small" => Some(ModelCatalogEntry::small()),
            "medium" => Some(ModelCatalogEntry::medium()),
            _ => None,
        }
    }

    pub fn download_path(&self, entry: &ModelCatalogEntry) -> Option<PathBuf> {
        self.model_directory.as_ref().filter(|d| !d.as_os_str().is_empty()).map(|d| d.join(&entry.file_name))
    }

    /// Any quantization the worker accepts (`q8_0` first), or `None` when nothing is on disk.
    pub fn installed_path(&self, entry: &ModelCatalogEntry) -> Option<PathBuf> {
        whisper::resolve_model(self.model_directory.as_deref(), &entry.size)
    }
}

/// `<base>/models/whisper-cpp` when one exists nearby, otherwise that path under `base`.
pub fn model_directory(base: &Path) -> PathBuf {
    whisper::default_model_directory(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_accepts_ids_names_and_paths() {
        assert_eq!(ModelCatalog::find("small").unwrap().component_id, "whisper-small");
        assert_eq!(ModelCatalog::find("whisper-medium").unwrap().size, "medium");
        assert_eq!(ModelCatalog::find(r"X:\cache\faster-whisper-small").unwrap().size, "small");
        assert!(ModelCatalog::find("large").is_none());
        assert!(ModelCatalog::find("").is_none());
    }

    #[test]
    fn installed_path_prefers_q8() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = ModelCatalog::new(Some(dir.path().to_path_buf()));
        let entry = ModelCatalogEntry::small();
        assert!(catalog.installed_path(&entry).is_none());
        let plain = dir.path().join("ggml-small.bin");
        std::fs::write(&plain, b"x").unwrap();
        assert_eq!(catalog.installed_path(&entry).unwrap(), plain);
        let q8 = dir.path().join("ggml-small-q8_0.bin");
        std::fs::write(&q8, b"y").unwrap();
        assert_eq!(catalog.installed_path(&entry).unwrap(), q8);
        assert_eq!(catalog.download_path(&entry).unwrap(), q8);
    }
}
