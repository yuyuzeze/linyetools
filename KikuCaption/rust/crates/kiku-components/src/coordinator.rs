//! One-click component install: every file of a catalog entry over HTTPS, each with its pinned
//! size and SHA-256. Files already on disk with the right hash are kept, so a retry after a failure
//! or a cancellation only fetches what is missing. Logs carry component ids only, never the URL.

use crate::catalog::{ComponentKind, ModelCatalog, ModelCatalogEntry};
use crate::download::{DownloadError, DownloadSpec, SecureDownloader};
use crate::progress::{InstallProgress, PHASE_DOWNLOADING, PHASE_VERIFYING};
use crate::usage::ModelUsageRegistry;
use serde::Serialize;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct ModelDownloadOptions {
    pub enabled: bool,
    pub max_redirects: u32,
}

impl Default for ModelDownloadOptions {
    fn default() -> Self {
        Self { enabled: true, max_redirects: 5 }
    }
}

/// What the environment page shows for one catalog entry (`model_status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInstallStatus {
    pub component_id: String,
    pub kind: ComponentKind,
    pub name_key: String,
    pub installed: bool,
    /// Bytes of the entry's files currently on disk.
    pub size_bytes: u64,
    /// Download size of the whole entry.
    pub total_bytes: u64,
    /// The install directory (or the single file).
    pub path: Option<String>,
    pub verification_level: VerificationLevel,
    /// The local recognition language of a recognition model.
    pub language: Option<String>,
    /// Dictionary hotwords bias this recognition model's decoding.
    pub supports_hotwords: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum VerificationLevel {
    /// Not (completely) on disk.
    None,
    /// Every file is present, but at least one differs in size from the catalog (placed by hand).
    StructureVerified,
    /// Every file is present with its pinned size (hashes were checked when downloading).
    Verified,
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("{message}")]
    Failed { code: String, message: String },
    #[error("cancelled")]
    Cancelled,
}

impl InstallError {
    pub fn code(&self) -> &str {
        match self {
            Self::Failed { code, .. } => code,
            Self::Cancelled => "cancelled",
        }
    }

    fn failed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Failed { code: code.into(), message: message.into() }
    }
}

pub struct ModelDownloadCoordinator {
    catalog: ModelCatalog,
    downloader: SecureDownloader,
    usage: Arc<ModelUsageRegistry>,
    options: ModelDownloadOptions,
}

impl ModelDownloadCoordinator {
    pub fn new(catalog: ModelCatalog, downloader: SecureDownloader, usage: Arc<ModelUsageRegistry>, options: ModelDownloadOptions) -> Self {
        Self { catalog, downloader, usage, options }
    }

    pub fn catalog(&self) -> &ModelCatalog {
        &self.catalog
    }

    pub fn remote_configured(&self) -> bool {
        self.options.enabled
    }

    /// Presence and size only: no network and no hashing.
    pub fn status(&self, entry: &ModelCatalogEntry) -> ModelInstallStatus {
        let mut on_disk = 0u64;
        let mut all_present = true;
        let mut all_pinned = true;
        for file in &entry.files {
            match self.catalog.file_path(entry, file).and_then(|p| std::fs::metadata(p).ok()).filter(|m| m.is_file() && m.len() > 0) {
                Some(meta) => {
                    on_disk += meta.len();
                    all_pinned &= meta.len() == file.size_bytes;
                }
                None => all_present = false,
            }
        }
        let path = match entry.files.as_slice() {
            [single] => self.catalog.file_path(entry, single),
            _ => self.catalog.install_dir(entry),
        };
        let verification_level = match (all_present, all_pinned) {
            (false, _) => VerificationLevel::None,
            (true, false) => VerificationLevel::StructureVerified,
            (true, true) => VerificationLevel::Verified,
        };
        ModelInstallStatus {
            component_id: entry.component_id.clone(),
            kind: entry.kind,
            name_key: entry.name_key.clone(),
            installed: all_present,
            size_bytes: on_disk,
            total_bytes: entry.total_bytes(),
            path: path.map(|p| p.display().to_string()),
            verification_level,
            language: entry.language.clone(),
            // Every local recognition model decodes dictionary hotwords (see `LocalModelType`).
            supports_hotwords: entry.model_type.is_some(),
        }
    }

    /// Status of every catalog entry, in catalog order.
    pub fn statuses(&self) -> Vec<ModelInstallStatus> {
        ModelCatalog::entries().iter().map(|e| self.status(e)).collect()
    }

    /// Installs the entry with this catalog id.
    pub async fn install_by_id(
        &self,
        component_id: &str,
        progress: &(dyn Fn(InstallProgress) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), InstallError> {
        let entry = ModelCatalog::find(component_id).ok_or_else(|| InstallError::failed("unknown-component", "Unknown component id."))?;
        self.install(&entry, progress, cancel).await
    }

    /// Downloads every file in order. Progress covers the whole entry (all files together).
    pub async fn install(
        &self,
        entry: &ModelCatalogEntry,
        progress: &(dyn Fn(InstallProgress) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), InstallError> {
        if !self.remote_configured() {
            return Err(InstallError::failed("no-source", "Component download is disabled."));
        }
        if self.catalog.install_dir(entry).is_none() {
            return Err(InstallError::failed("no-model-dir", "The model directory is unknown."));
        }
        if self.usage.is_in_use(&entry.component_id) {
            return Err(InstallError::failed("in-use", "The model is in use; stop recognition first."));
        }

        let total = entry.total_bytes();
        tracing::info!(id = %entry.component_id, files = entry.files.len(), "downloading component");
        progress(InstallProgress::new(PHASE_DOWNLOADING, 0, Some(total)));
        let mut done = 0u64;
        for file in &entry.files {
            let destination = self.catalog.file_path(entry, file).ok_or_else(|| InstallError::failed("no-model-dir", "The model directory is unknown."))?;
            let spec = DownloadSpec {
                url: file.url.clone(),
                expected_sha256: file.sha256.clone(),
                expected_size_bytes: Some(file.size_bytes),
                destination,
                max_bytes: file.size_bytes,
                allow_insecure_http: false,
            };
            let before = done;
            let forward = move |p: InstallProgress| progress(InstallProgress::new(PHASE_DOWNLOADING, before + p.completed_bytes, Some(total)));
            self.downloader.download(&spec, &forward, cancel).await.map_err(map_download)?;
            done += file.size_bytes;
        }
        progress(InstallProgress::new(PHASE_VERIFYING, total, Some(total)));
        tracing::info!(id = %entry.component_id, "component installed");
        Ok(())
    }
}

fn map_download(error: DownloadError) -> InstallError {
    match error {
        DownloadError::Cancelled => InstallError::Cancelled,
        DownloadError::Validation { code, .. } => InstallError::failed(code, "The downloaded file failed validation."),
        DownloadError::Redirect { code, message } => InstallError::failed(code, message),
        DownloadError::Status(_) | DownloadError::Transport(_) => InstallError::failed("network", "The file could not be downloaded."),
        DownloadError::Io(_) => InstallError::failed("io", "The file could not be written to disk."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ComponentFile;
    use crate::download::hex_lower;
    use crate::http::{Scripted, ScriptedTransport};
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;

    fn file(name: &str, body: &[u8]) -> ComponentFile {
        ComponentFile {
            name: name.into(),
            url: format!("https://example.com/{name}"),
            sha256: hex_lower(&Sha256::digest(body)),
            size_bytes: body.len() as u64,
        }
    }

    fn two_file_entry(a: &[u8], b: &[u8]) -> ModelCatalogEntry {
        ModelCatalogEntry {
            component_id: "test-model".into(),
            kind: ComponentKind::LocalAsrModel,
            name_key: "Models.Test".into(),
            install_dir: "test-model".into(),
            model_type: Some(crate::catalog::LocalModelType::NemoCtc),
            language: Some("ja".into()),
            files: vec![file("model.onnx", a), file("tokens.txt", b)],
        }
    }

    fn ok(body: &[u8]) -> Scripted {
        Scripted { status: 200, content_length: Some(body.len() as u64), location: None, body: body.to_vec(), cancel_after_first: false }
    }

    fn coordinator(dir: &std::path::Path, responses: Vec<Scripted>, usage: Arc<ModelUsageRegistry>, options: ModelDownloadOptions) -> ModelDownloadCoordinator {
        ModelDownloadCoordinator::new(
            ModelCatalog::new(Some(dir.to_path_buf())),
            SecureDownloader::new(Arc::new(ScriptedTransport::new(responses)), 5),
            usage,
            options,
        )
    }

    #[tokio::test]
    async fn installs_every_file_with_whole_entry_progress() {
        let dir = tempfile::tempdir().unwrap();
        let entry = two_file_entry(b"onnx-bytes", b"tok");
        let c = coordinator(dir.path(), vec![ok(b"onnx-bytes"), ok(b"tok")], Arc::new(ModelUsageRegistry::new()), ModelDownloadOptions::default());
        assert_eq!(c.status(&entry).verification_level, VerificationLevel::None);

        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        c.install(&entry, &move |p| sink.lock().unwrap().push(p), &CancellationToken::new()).await.unwrap();

        let status = c.status(&entry);
        assert!(status.installed);
        assert_eq!(status.verification_level, VerificationLevel::Verified);
        assert_eq!((status.size_bytes, status.total_bytes), (13, 13));
        assert_eq!(status.path.as_deref(), Some(dir.path().join("test-model").display().to_string().as_str()));
        assert_eq!(std::fs::read(dir.path().join("test-model").join("tokens.txt")).unwrap(), b"tok");

        let seen = seen.lock().unwrap();
        assert!(seen.iter().all(|p| p.total_bytes == Some(13)));
        assert!(seen.windows(2).all(|w| w[0].completed_bytes <= w[1].completed_bytes));
        assert_eq!(seen.last().unwrap().phase_key, PHASE_VERIFYING);
        assert!(seen.iter().any(|p| p.phase_key == PHASE_DOWNLOADING && p.completed_bytes == 13));
    }

    #[tokio::test]
    async fn a_bad_second_file_leaves_the_entry_not_installed_and_a_retry_reuses_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let entry = two_file_entry(b"onnx-bytes", b"tok");
        let usage = Arc::new(ModelUsageRegistry::new());
        let c = coordinator(dir.path(), vec![ok(b"onnx-bytes"), ok(b"XYZ")], usage.clone(), ModelDownloadOptions::default());
        let err = c.install(&entry, &|_| {}, &CancellationToken::new()).await.unwrap_err();
        assert_eq!(err.code(), "sha256");
        assert!(!c.status(&entry).installed);
        assert!(dir.path().join("test-model").join("model.onnx").is_file());

        // Only the missing file is fetched again: the transport has a single response.
        let retry = coordinator(dir.path(), vec![ok(b"tok")], usage, ModelDownloadOptions::default());
        retry.install(&entry, &|_| {}, &CancellationToken::new()).await.unwrap();
        assert!(retry.status(&entry).installed);
    }

    #[tokio::test]
    async fn in_use_disabled_and_unknown_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let usage = Arc::new(ModelUsageRegistry::new());
        let _lease = usage.acquire(crate::catalog::SILERO_VAD);
        let c = coordinator(dir.path(), vec![ok(b"x")], usage, ModelDownloadOptions::default());
        let cancel = CancellationToken::new();
        assert_eq!(c.install_by_id("silero-vad", &|_| {}, &cancel).await.unwrap_err().code(), "in-use");
        assert_eq!(c.install_by_id("whisper-small", &|_| {}, &cancel).await.unwrap_err().code(), "unknown-component");

        let disabled = coordinator(dir.path(), vec![ok(b"x")], Arc::new(ModelUsageRegistry::new()), ModelDownloadOptions { enabled: false, ..Default::default() });
        assert!(!disabled.remote_configured());
        assert_eq!(disabled.install_by_id("silero-vad", &|_| {}, &cancel).await.unwrap_err().code(), "no-source");

        let nowhere = ModelDownloadCoordinator::new(
            ModelCatalog::new(None),
            SecureDownloader::new(Arc::new(ScriptedTransport::new(vec![ok(b"x")])), 5),
            Arc::new(ModelUsageRegistry::new()),
            ModelDownloadOptions::default(),
        );
        assert_eq!(nowhere.install_by_id("silero-vad", &|_| {}, &cancel).await.unwrap_err().code(), "no-model-dir");
    }

    #[test]
    fn statuses_cover_the_catalog_and_hand_placed_files_are_structure_verified() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("silero_vad.onnx"), vec![1u8; 32]).unwrap();
        let c = coordinator(dir.path(), Vec::new(), Arc::new(ModelUsageRegistry::new()), ModelDownloadOptions::default());
        let all = c.statuses();
        let ids: Vec<&str> = all.iter().map(|s| s.component_id.as_str()).collect();
        assert_eq!(ids, ["parakeet-tdt_ctc-0.6b-ja", "parakeet-tdt-0.6b-v3", "x-asr-zh-en", "silero-vad", "speaker-campplus"]);
        let vad = &all[3];
        assert!(vad.installed);
        assert_eq!(vad.verification_level, VerificationLevel::StructureVerified);
        assert_eq!(vad.path.as_deref(), Some(dir.path().join("silero_vad.onnx").display().to_string().as_str()));
        assert!(!all[0].installed && !all[4].installed);
        assert_eq!(all[0].total_bytes, 655_542_604 + 28_557);
        let languages: Vec<Option<&str>> = all.iter().map(|s| s.language.as_deref()).collect();
        assert_eq!(languages, [Some("ja"), Some("en"), Some("zh"), None, None]);
        assert!(all[..3].iter().all(|s| s.supports_hotwords) && !vad.supports_hotwords);
    }
}
