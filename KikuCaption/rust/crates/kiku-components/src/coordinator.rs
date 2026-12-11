//! One-click GGML install: HTTPS, pinned size and SHA-256, then `kiku-worker --check-model`.
//! Logs carry model ids only, never the URL.

use crate::catalog::{ModelCatalog, ModelCatalogEntry};
use crate::download::{DownloadError, DownloadSpec, SecureDownloader};
use crate::progress::{InstallProgress, PHASE_DOWNLOADING, PHASE_VERIFYING};
use crate::runtime::{ModelRuntimeLoadResult, ModelRuntimeLoader};
use crate::security::is_allowed_url;
use crate::usage::ModelUsageRegistry;
use serde::Serialize;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Files smaller than this are treated as absent (a partial or a placeholder).
pub const DEFAULT_MIN_MODEL_BYTES: u64 = 10_000_000;

#[derive(Debug, Clone)]
pub struct ModelDownloadOptions {
    pub enabled: bool,
    pub base_url: String,
    pub max_redirects: u32,
}

impl Default for ModelDownloadOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            base_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/".into(),
            max_redirects: 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInstallStatus {
    pub installed: bool,
    pub size_bytes: u64,
    pub path: Option<String>,
    pub verification_level: VerificationLevel,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum VerificationLevel {
    None,
    StructureVerified,
    RuntimeVerified,
    Failed,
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
    runtime: Arc<dyn ModelRuntimeLoader>,
    usage: Arc<ModelUsageRegistry>,
    options: ModelDownloadOptions,
    min_model_bytes: u64,
}

impl ModelDownloadCoordinator {
    pub fn new(
        catalog: ModelCatalog,
        downloader: SecureDownloader,
        runtime: Arc<dyn ModelRuntimeLoader>,
        usage: Arc<ModelUsageRegistry>,
        options: ModelDownloadOptions,
    ) -> Self {
        Self { catalog, downloader, runtime, usage, options, min_model_bytes: DEFAULT_MIN_MODEL_BYTES }
    }

    pub fn with_min_bytes(mut self, min_model_bytes: u64) -> Self {
        self.min_model_bytes = min_model_bytes;
        self
    }

    pub fn remote_configured(&self) -> bool {
        self.options.enabled && is_allowed_url(&self.options.base_url, false)
    }

    /// Presence and size only. No network, and no worker process.
    pub fn status(&self, entry: &ModelCatalogEntry) -> ModelInstallStatus {
        let Some(path) = self.catalog.installed_path(entry) else {
            return ModelInstallStatus {
                installed: false,
                size_bytes: 0,
                path: self.catalog.download_path(entry).map(|p| p.display().to_string()),
                verification_level: VerificationLevel::None,
                version: None,
            };
        };
        let size = match std::fs::metadata(&path) {
            Ok(meta) => meta.len(),
            Err(_) => {
                return ModelInstallStatus {
                    installed: false,
                    size_bytes: 0,
                    path: Some(path.display().to_string()),
                    verification_level: VerificationLevel::None,
                    version: None,
                };
            }
        };
        if size < self.min_model_bytes {
            return ModelInstallStatus {
                installed: false,
                size_bytes: size,
                path: Some(path.display().to_string()),
                verification_level: VerificationLevel::None,
                version: None,
            };
        }
        let pinned = path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(entry.file_name.as_str())) && size == entry.size_bytes;
        let version = path.file_stem().map(|s| s.to_string_lossy().into_owned());
        ModelInstallStatus {
            installed: true,
            size_bytes: size,
            path: Some(path.display().to_string()),
            verification_level: if pinned { VerificationLevel::RuntimeVerified } else { VerificationLevel::StructureVerified },
            version,
        }
    }

    pub async fn install(
        &self,
        entry: &ModelCatalogEntry,
        progress: &(dyn Fn(InstallProgress) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<(), InstallError> {
        if !self.remote_configured() {
            return Err(InstallError::failed("no-source", "Model download is disabled or has no HTTPS source."));
        }
        let destination = self.catalog.download_path(entry).ok_or_else(|| InstallError::failed("no-model-dir", "The model directory is unknown."))?;
        if self.usage.is_in_use(&entry.component_id) {
            return Err(InstallError::failed("in-use", "The model is in use; stop recognition first."));
        }

        let url = format!("{}/{}", self.options.base_url.trim_end_matches('/'), entry.file_name);
        tracing::info!(id = %entry.component_id, "downloading model");
        progress(InstallProgress::new(PHASE_DOWNLOADING, 0, Some(entry.size_bytes)));
        let spec = DownloadSpec {
            url,
            expected_sha256: entry.sha256.clone(),
            expected_size_bytes: Some(entry.size_bytes),
            destination: destination.clone(),
            max_bytes: entry.size_bytes,
            allow_insecure_http: false,
        };
        let forward = |p: InstallProgress| progress(InstallProgress::new(PHASE_DOWNLOADING, p.completed_bytes, p.total_bytes));
        if let Err(error) = self.downloader.download(&spec, &forward, cancel).await {
            return Err(map_download(error));
        }

        progress(InstallProgress::new(PHASE_VERIFYING, entry.size_bytes, Some(entry.size_bytes)));
        match self.runtime.try_load(&destination, cancel).await {
            Ok(ModelRuntimeLoadResult::Failed) => {
                let _ = std::fs::remove_file(&destination);
                Err(InstallError::failed("runtime-load", "whisper.cpp could not load the downloaded model."))
            }
            Ok(ModelRuntimeLoadResult::Loaded | ModelRuntimeLoadResult::RuntimeUnavailable) => {
                tracing::info!(id = %entry.component_id, "model installed");
                Ok(())
            }
            Err(DownloadError::Cancelled) => Err(InstallError::Cancelled),
            Err(other) => Err(map_download(other)),
        }
    }
}

fn map_download(error: DownloadError) -> InstallError {
    match error {
        DownloadError::Cancelled => InstallError::Cancelled,
        DownloadError::Validation { code, .. } => InstallError::failed(code, "The downloaded model failed validation."),
        DownloadError::Redirect { code, message } => InstallError::failed(code, message),
        DownloadError::Status(_) | DownloadError::Transport(_) => InstallError::failed("network", "The model could not be downloaded."),
        DownloadError::Io(_) => InstallError::failed("io", "The model could not be written to disk."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::hex_lower;
    use crate::http::ScriptedTransport;
    use async_trait::async_trait;
    use sha2::{Digest, Sha256};

    struct ScriptedLoader {
        result: ModelRuntimeLoadResult,
    }

    #[async_trait]
    impl ModelRuntimeLoader for ScriptedLoader {
        async fn try_load(&self, _: &std::path::Path, _: &CancellationToken) -> Result<ModelRuntimeLoadResult, DownloadError> {
            Ok(self.result)
        }
    }

    fn entry_for(body: &[u8], file_name: &str) -> ModelCatalogEntry {
        ModelCatalogEntry {
            component_id: "whisper-small".into(),
            size: "small".into(),
            file_name: file_name.into(),
            sha256: hex_lower(&Sha256::digest(body)),
            size_bytes: body.len() as u64,
            role: crate::catalog::ModelRole::Realtime,
            name_key: "Models.Small".into(),
        }
    }

    fn coordinator(dir: &std::path::Path, body: Vec<u8>, loader: ModelRuntimeLoadResult) -> (ModelDownloadCoordinator, ModelCatalogEntry) {
        let entry = entry_for(&body, "ggml-small-q8_0.bin");
        let catalog = ModelCatalog::new(Some(dir.to_path_buf()));
        let downloader = SecureDownloader::new(Arc::new(ScriptedTransport::bytes(body)), 5);
        let coordinator = ModelDownloadCoordinator::new(
            catalog,
            downloader,
            Arc::new(ScriptedLoader { result: loader }),
            Arc::new(ModelUsageRegistry::new()),
            ModelDownloadOptions::default(),
        )
        .with_min_bytes(1);
        (coordinator, entry)
    }

    #[tokio::test]
    async fn install_verifies_then_loads() {
        let dir = tempfile::tempdir().unwrap();
        let (coordinator, entry) = coordinator(dir.path(), b"ggml".to_vec(), ModelRuntimeLoadResult::Loaded);
        assert!(!coordinator.status(&entry).installed);
        coordinator.install(&entry, &|_| {}, &CancellationToken::new()).await.unwrap();
        let status = coordinator.status(&entry);
        assert!(status.installed);
        assert_eq!(status.verification_level, VerificationLevel::RuntimeVerified);
        assert!(dir.path().join("ggml-small-q8_0.bin").is_file());
    }

    #[tokio::test]
    async fn a_failed_load_deletes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let (coordinator, entry) = coordinator(dir.path(), b"ggml".to_vec(), ModelRuntimeLoadResult::Failed);
        let err = coordinator.install(&entry, &|_| {}, &CancellationToken::new()).await.unwrap_err();
        assert_eq!(err.code(), "runtime-load");
        assert!(!dir.path().join("ggml-small-q8_0.bin").exists());
    }

    #[tokio::test]
    async fn in_use_and_disabled_source_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let usage = Arc::new(ModelUsageRegistry::new());
        let _lease = usage.acquire("whisper-small");
        let entry = ModelCatalogEntry::small();
        let coordinator = ModelDownloadCoordinator::new(
            ModelCatalog::new(Some(dir.path().to_path_buf())),
            SecureDownloader::new(Arc::new(ScriptedTransport::bytes(vec![1])), 5),
            Arc::new(ScriptedLoader { result: ModelRuntimeLoadResult::Loaded }),
            usage,
            ModelDownloadOptions::default(),
        );
        assert_eq!(coordinator.install(&entry, &|_| {}, &CancellationToken::new()).await.unwrap_err().code(), "in-use");

        let disabled = ModelDownloadCoordinator::new(
            ModelCatalog::new(Some(dir.path().to_path_buf())),
            SecureDownloader::new(Arc::new(ScriptedTransport::bytes(vec![1])), 5),
            Arc::new(ScriptedLoader { result: ModelRuntimeLoadResult::Loaded }),
            Arc::new(ModelUsageRegistry::new()),
            ModelDownloadOptions { enabled: false, ..ModelDownloadOptions::default() },
        );
        assert!(!disabled.remote_configured());
        assert_eq!(disabled.install(&entry, &|_| {}, &CancellationToken::new()).await.unwrap_err().code(), "no-source");
    }

    #[test]
    fn a_foreign_ggml_file_is_present_but_not_runtime_verified() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ggml-small.bin"), vec![1u8; 32]).unwrap();
        let coordinator = ModelDownloadCoordinator::new(
            ModelCatalog::new(Some(dir.path().to_path_buf())),
            SecureDownloader::new(Arc::new(ScriptedTransport::bytes(vec![1])), 5),
            Arc::new(ScriptedLoader { result: ModelRuntimeLoadResult::Loaded }),
            Arc::new(ModelUsageRegistry::new()),
            ModelDownloadOptions::default(),
        )
        .with_min_bytes(1);
        let status = coordinator.status(&ModelCatalogEntry::small());
        assert!(status.installed);
        assert_eq!(status.verification_level, VerificationLevel::StructureVerified);
    }
}
