//! Model files: a pinned GGML catalog, an HTTPS downloader that verifies before it publishes,
//! and a runtime load check that asks `kiku-worker --check-model` whether whisper.cpp accepts
//! the file. Nothing here starts a recognition session.

mod catalog;
mod coordinator;
mod download;
mod http;
mod probes;
mod progress;
mod runtime;
mod security;
mod usage;

pub use catalog::{model_directory, ModelCatalog, ModelCatalogEntry, ModelRole};
pub use coordinator::{InstallError, ModelDownloadCoordinator, ModelDownloadOptions, ModelInstallStatus, VerificationLevel};
pub use download::{DownloadError, DownloadResult, DownloadSpec, SecureDownloader};
pub use http::{ChunkReader, RawHttpTransport, RawResponse, ReqwestTransport};
pub use probes::{check_environment, classify_tool, run_version, version_token, EnvironmentFacts, ToolRun};
pub use progress::{InstallProgress, PHASE_DOWNLOADING, PHASE_VERIFYING};
pub use runtime::{ModelRuntimeLoadResult, ModelRuntimeLoader, NativeModelRuntimeLoader};
pub use security::{is_allowed_url, is_contained_within, is_safe_relative_install_path, is_valid_sha256, sanitize_url};
pub use usage::{ModelLease, ModelUsageRegistry};
