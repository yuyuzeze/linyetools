//! The downloadable components (sherpa-onnx models). Every entry has a stable id and one or more
//! files, each with a pinned HTTPS URL, SHA-256 and size, so a download is accepted only when it
//! is byte-for-byte the expected file. Files are plain downloads: nothing needs to be extracted.
//!
//! Layout under the model directory (`<app>/models/sherpa`):
//!
//! ```text
//! parakeet-tdt_ctc-0.6b-ja-int8/model.int8.onnx
//! parakeet-tdt_ctc-0.6b-ja-int8/tokens.txt
//! silero_vad.onnx
//! speaker/3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx
//! ```

use serde::Serialize;
use std::path::{Path, PathBuf};

/// Catalog id of the Japanese Parakeet TDT-CTC 0.6B model (CTC branch, int8).
pub const PARAKEET_JA: &str = "parakeet-tdt_ctc-0.6b-ja";
/// Catalog id of the Silero VAD model.
pub const SILERO_VAD: &str = "silero-vad";
/// Catalog id of the 3D-Speaker CAM++ speaker-embedding model.
pub const SPEAKER_CAMPPLUS: &str = "speaker-campplus";

/// Hugging Face export of `nvidia/parakeet-tdt_ctc-0.6b-ja` by k2-fsa, pinned to one commit.
const PARAKEET_JA_BASE: &str = "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8/resolve/bef18eb066808c90bd0f5df5be685767b0732de8";
const SHERPA_RELEASES: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ComponentKind {
    /// A local CTC recognition model (`LocalCtc` caption mode).
    LocalAsrModel,
    /// Voice activity detection (`LlmApi` caption mode).
    VadModel,
    /// Speaker embeddings for speaker labels.
    SpeakerModel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentFile {
    /// File name inside the entry's install directory.
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

impl ComponentFile {
    fn new(name: &str, url: String, sha256: &str, size_bytes: u64) -> Self {
        Self { name: name.into(), url, sha256: sha256.into(), size_bytes }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogEntry {
    pub component_id: String,
    pub kind: ComponentKind,
    /// UI string key for the display name.
    pub name_key: String,
    /// Directory relative to the model directory ("" = the model directory itself).
    pub install_dir: String,
    /// sherpa-onnx model type, for recognition models (`nemo_ctc`).
    pub model_type: Option<String>,
    pub files: Vec<ComponentFile>,
}

impl ModelCatalogEntry {
    pub fn parakeet_ja() -> Self {
        Self {
            component_id: PARAKEET_JA.into(),
            kind: ComponentKind::LocalAsrModel,
            name_key: "Models.ParakeetJa".into(),
            install_dir: "parakeet-tdt_ctc-0.6b-ja-int8".into(),
            model_type: Some("nemo_ctc".into()),
            files: vec![
                ComponentFile::new(
                    "model.int8.onnx",
                    format!("{PARAKEET_JA_BASE}/model.int8.onnx"),
                    "3addd00ef5bd1742078389e540b77394e4a508bdf2f4c9ad1b4a76d93e76598e",
                    655_542_604,
                ),
                ComponentFile::new(
                    "tokens.txt",
                    format!("{PARAKEET_JA_BASE}/tokens.txt"),
                    "732f64c53909f2620c713f4106b487d92e6f54a6915b3cd3d1dbd32f9f4f392a",
                    28_557,
                ),
            ],
        }
    }

    pub fn silero_vad() -> Self {
        Self {
            component_id: SILERO_VAD.into(),
            kind: ComponentKind::VadModel,
            name_key: "Models.SileroVad".into(),
            install_dir: String::new(),
            model_type: None,
            files: vec![ComponentFile::new(
                "silero_vad.onnx",
                format!("{SHERPA_RELEASES}/asr-models/silero_vad.onnx"),
                "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
                643_854,
            )],
        }
    }

    pub fn speaker_campplus() -> Self {
        Self {
            component_id: SPEAKER_CAMPPLUS.into(),
            kind: ComponentKind::SpeakerModel,
            name_key: "Models.SpeakerCampplus".into(),
            install_dir: "speaker".into(),
            model_type: None,
            files: vec![ComponentFile::new(
                "3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx",
                // "recongition" is the release tag's actual spelling.
                format!("{SHERPA_RELEASES}/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx"),
                "e6af4d4c444f3dab01d991bb9b7d5af98eb979e329f6c8880a19d5553561ed25",
                28_281_139,
            )],
        }
    }

    /// Sum of all file sizes (the download size).
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size_bytes).sum()
    }

    pub fn file(&self, name: &str) -> Option<&ComponentFile> {
        self.files.iter().find(|f| f.name == name)
    }
}

#[derive(Debug, Clone)]
pub struct ModelCatalog {
    /// `<app>/models/sherpa` (or the configured override), `None` when not known yet.
    pub model_directory: Option<PathBuf>,
}

impl ModelCatalog {
    pub fn new(model_directory: Option<PathBuf>) -> Self {
        Self { model_directory }
    }

    /// Every known component, local recognition models first.
    pub fn entries() -> Vec<ModelCatalogEntry> {
        vec![ModelCatalogEntry::parakeet_ja(), ModelCatalogEntry::silero_vad(), ModelCatalogEntry::speaker_campplus()]
    }

    /// The entries of one kind (e.g. the choices for the local model selector).
    pub fn entries_of(kind: ComponentKind) -> Vec<ModelCatalogEntry> {
        Self::entries().into_iter().filter(|e| e.kind == kind).collect()
    }

    /// Looks an entry up by its catalog id (case-insensitive, surrounding spaces ignored).
    pub fn find(component_id: &str) -> Option<ModelCatalogEntry> {
        let id = component_id.trim();
        Self::entries().into_iter().find(|e| e.component_id.eq_ignore_ascii_case(id))
    }

    /// The directory the entry's files go into.
    pub fn install_dir(&self, entry: &ModelCatalogEntry) -> Option<PathBuf> {
        let base = self.model_directory.as_ref().filter(|d| !d.as_os_str().is_empty())?;
        Some(if entry.install_dir.is_empty() { base.clone() } else { base.join(&entry.install_dir) })
    }

    /// Where one file of the entry is (or will be) stored.
    pub fn file_path(&self, entry: &ModelCatalogEntry, file: &ComponentFile) -> Option<PathBuf> {
        self.install_dir(entry).map(|d| d.join(&file.name))
    }

    /// Paths of all files when every one of them is present and non-empty, in catalog order.
    /// This is what a recognizer loads; it is a presence check only (hashes are verified when
    /// downloading).
    pub fn installed_files(&self, entry: &ModelCatalogEntry) -> Option<Vec<PathBuf>> {
        entry
            .files
            .iter()
            .map(|f| self.file_path(entry, f).filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0)))
            .collect()
    }

    pub fn is_installed(&self, entry: &ModelCatalogEntry) -> bool {
        self.installed_files(entry).is_some()
    }

    /// Path of one named file of an installed entry (e.g. `tokens.txt`).
    pub fn installed_file(&self, entry: &ModelCatalogEntry, name: &str) -> Option<PathBuf> {
        let file = entry.file(name)?;
        self.installed_files(entry)?;
        self.file_path(entry, file)
    }
}

/// `<base>/models/sherpa`, or `configured` when set (a relative path is resolved against `base`).
pub fn model_directory(base: &Path, configured: Option<&str>) -> PathBuf {
    match configured.map(str::trim).filter(|s| !s.is_empty()) {
        Some(dir) => base.join(dir),
        None => base.join("models").join("sherpa"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{is_allowed_url, is_safe_relative_install_path, is_valid_sha256};

    #[test]
    fn catalog_ids_are_stable_and_every_file_is_pinned() {
        let ids: Vec<String> = ModelCatalog::entries().into_iter().map(|e| e.component_id).collect();
        assert_eq!(ids, [PARAKEET_JA, SILERO_VAD, SPEAKER_CAMPPLUS]);
        for entry in ModelCatalog::entries() {
            assert!(entry.install_dir.is_empty() || is_safe_relative_install_path(&entry.install_dir), "{}", entry.install_dir);
            for file in &entry.files {
                assert!(is_allowed_url(&file.url, false), "{}", file.url);
                assert!(is_valid_sha256(&file.sha256), "{}", file.name);
                assert!(file.size_bytes > 0);
                assert!(is_safe_relative_install_path(&file.name), "{}", file.name);
            }
        }
        assert_eq!(ModelCatalogEntry::parakeet_ja().total_bytes(), 655_542_604 + 28_557);
    }

    #[test]
    fn find_is_by_id_and_kind_filters() {
        assert_eq!(ModelCatalog::find(" Parakeet-TDT_CTC-0.6b-ja ").unwrap().kind, ComponentKind::LocalAsrModel);
        assert_eq!(ModelCatalog::find("silero-vad").unwrap().files[0].name, "silero_vad.onnx");
        assert!(ModelCatalog::find("whisper-small").is_none());
        assert!(ModelCatalog::find("").is_none());
        let local: Vec<String> = ModelCatalog::entries_of(ComponentKind::LocalAsrModel).into_iter().map(|e| e.component_id).collect();
        assert_eq!(local, [PARAKEET_JA]);
    }

    #[test]
    fn paths_follow_the_documented_layout() {
        let base = Path::new("C:/app");
        let dir = model_directory(base, None);
        assert_eq!(dir, base.join("models").join("sherpa"));
        assert_eq!(model_directory(base, Some("  ")), dir);
        assert_eq!(model_directory(base, Some("D:/m")), Path::new("D:/m"));
        let catalog = ModelCatalog::new(Some(dir.clone()));
        let parakeet = ModelCatalogEntry::parakeet_ja();
        assert_eq!(catalog.file_path(&parakeet, &parakeet.files[1]).unwrap(), dir.join("parakeet-tdt_ctc-0.6b-ja-int8").join("tokens.txt"));
        let vad = ModelCatalogEntry::silero_vad();
        assert_eq!(catalog.file_path(&vad, &vad.files[0]).unwrap(), dir.join("silero_vad.onnx"));
        let spk = ModelCatalogEntry::speaker_campplus();
        assert_eq!(catalog.install_dir(&spk).unwrap(), dir.join("speaker"));
        assert!(ModelCatalog::new(None).install_dir(&vad).is_none());
    }

    #[test]
    fn installed_needs_every_file_present_and_non_empty() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = ModelCatalog::new(Some(dir.path().to_path_buf()));
        let entry = ModelCatalogEntry::parakeet_ja();
        let folder = dir.path().join(&entry.install_dir);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("model.int8.onnx"), b"onnx").unwrap();
        assert!(!catalog.is_installed(&entry));
        std::fs::write(folder.join("tokens.txt"), b"").unwrap();
        assert!(!catalog.is_installed(&entry));
        std::fs::write(folder.join("tokens.txt"), b"<blk> 0").unwrap();
        let files = catalog.installed_files(&entry).unwrap();
        assert_eq!(files, [folder.join("model.int8.onnx"), folder.join("tokens.txt")]);
        assert_eq!(catalog.installed_file(&entry, "tokens.txt").unwrap(), folder.join("tokens.txt"));
        assert!(catalog.installed_file(&entry, "nope.txt").is_none());
    }
}
