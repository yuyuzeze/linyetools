//! Downloadable components: a pinned catalog of sherpa-onnx models (local recognition, VAD,
//! speaker embeddings), an HTTPS downloader that verifies every file before it publishes it, and
//! environment probes (FFmpeg, the sherpa-onnx runtime, installed models). Nothing here loads a
//! model or starts a recognition session.

mod catalog;
mod coordinator;
mod download;
mod http;
mod probes;
mod progress;
mod security;
mod usage;

pub use catalog::{
    model_directory, ComponentFile, ComponentKind, LocalModelType, ModelCatalog, ModelCatalogEntry, PARAKEET_EN, PARAKEET_JA,
    SILERO_VAD, SPEAKER_CAMPPLUS, XASR_ZH,
};
pub use coordinator::{InstallError, ModelDownloadCoordinator, ModelDownloadOptions, ModelInstallStatus, VerificationLevel};
pub use download::{DownloadError, DownloadResult, DownloadSpec, SecureDownloader};
pub use http::{ChunkReader, RawHttpTransport, RawResponse, ReqwestTransport};
pub use probes::{
    check_environment, classify_tool, probe_sherpa_runtime, run_version, sherpa_runtime_dir, version_token, EnvironmentFacts,
    SherpaRuntimeProbe, ToolRun, SHERPA_RUNTIME_FILES,
};
pub use progress::{InstallProgress, PHASE_DOWNLOADING, PHASE_VERIFYING};
pub use security::{is_allowed_url, is_contained_within, is_safe_relative_install_path, is_valid_sha256, sanitize_url};
pub use usage::{ModelLease, ModelUsageRegistry};
