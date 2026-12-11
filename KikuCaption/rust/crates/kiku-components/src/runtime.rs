//! `kiku-worker --check-model <file>`: whisper.cpp loads the model (no audio) and exits 0 on
//! success. Only the exit code is used; worker output is discarded.

use crate::download::DownloadError;
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRuntimeLoadResult {
    /// `kiku-worker` is not on disk, so the file can only be size/hash checked.
    RuntimeUnavailable,
    /// whisper.cpp loaded the model.
    Loaded,
    /// A load was attempted and failed, including a timeout.
    Failed,
}

#[async_trait]
pub trait ModelRuntimeLoader: Send + Sync {
    async fn try_load(&self, model_path: &Path, cancel: &CancellationToken) -> Result<ModelRuntimeLoadResult, DownloadError>;
}

pub struct NativeModelRuntimeLoader {
    executable: Option<PathBuf>,
    timeout: Duration,
}

impl NativeModelRuntimeLoader {
    pub fn new(executable: Option<PathBuf>, timeout: Duration) -> Self {
        Self { executable, timeout }
    }

    pub fn from_base(base: &Path) -> Self {
        Self::new(kiku_speech::whisper::locate_executable(base), Duration::from_secs(120))
    }
}

#[async_trait]
impl ModelRuntimeLoader for NativeModelRuntimeLoader {
    async fn try_load(&self, model_path: &Path, cancel: &CancellationToken) -> Result<ModelRuntimeLoadResult, DownloadError> {
        let Some(exe) = self.executable.as_ref().filter(|p| p.is_file()) else {
            return Ok(ModelRuntimeLoadResult::RuntimeUnavailable);
        };
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }

        let mut command = tokio::process::Command::new(exe);
        command
            .current_dir(exe.parent().unwrap_or_else(|| Path::new(".")))
            .arg("--check-model")
            .arg(model_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            command.creation_flags(0x0800_0000);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                tracing::warn!(error = %e, "runtime model check could not start");
                return Ok(ModelRuntimeLoadResult::Failed);
            }
        };
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let drain = tokio::spawn(async move {
            if let Some(out) = stdout.as_mut() {
                let mut buf = Vec::new();
                let _ = out.read_to_end(&mut buf).await;
            }
            if let Some(err) = stderr.as_mut() {
                let mut buf = Vec::new();
                let _ = err.read_to_end(&mut buf).await;
            }
        });

        let result = tokio::select! {
            biased;
            status = child.wait() => {
                let code = status.ok().and_then(|s| s.code());
                tracing::info!(code, "runtime model check exit");
                Ok(if code == Some(0) { ModelRuntimeLoadResult::Loaded } else { ModelRuntimeLoadResult::Failed })
            }
            _ = cancel.cancelled() => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                Err(DownloadError::Cancelled)
            }
            _ = tokio::time::sleep(self.timeout) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                tracing::warn!("runtime model check timed out and was killed");
                Ok(ModelRuntimeLoadResult::Failed)
            }
        };
        let _ = drain.await;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_worker_is_unavailable() {
        let loader = NativeModelRuntimeLoader::new(None, Duration::from_secs(1));
        let result = loader.try_load(Path::new("model.bin"), &CancellationToken::new()).await.unwrap();
        assert_eq!(result, ModelRuntimeLoadResult::RuntimeUnavailable);

        let missing = NativeModelRuntimeLoader::new(Some(PathBuf::from("no-such-kiku-worker.exe")), Duration::from_secs(1));
        let result = missing.try_load(Path::new("model.bin"), &CancellationToken::new()).await.unwrap();
        assert_eq!(result, ModelRuntimeLoadResult::RuntimeUnavailable);
    }

    #[tokio::test]
    async fn nonzero_exit_is_failed() {
        let exe = std::env::current_exe().unwrap();
        let loader = NativeModelRuntimeLoader::new(Some(exe), Duration::from_secs(30));
        let result = loader.try_load(Path::new("model.bin"), &CancellationToken::new()).await.unwrap();
        assert_eq!(result, ModelRuntimeLoadResult::Failed);
    }
}
