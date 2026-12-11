//! Streams an HTTPS file into the download cache and publishes it only after SHA-256 verification.
//! A failure deletes the `*.partial` file, so an incomplete download is never mistaken for done.

use crate::http::{RawHttpTransport, RawResponse};
use crate::progress::InstallProgress;
use crate::security::{is_allowed_url, is_valid_sha256, sanitize_url};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

const CHUNK: usize = 81_920;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadResult {
    pub file_path: PathBuf,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct DownloadSpec {
    pub url: String,
    pub expected_sha256: String,
    pub expected_size_bytes: Option<u64>,
    pub destination: PathBuf,
    pub max_bytes: u64,
    pub allow_insecure_http: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("{message}")]
    Validation { code: &'static str, message: String },
    #[error("{message}")]
    Redirect { code: &'static str, message: String },
    #[error("HTTP {0}")]
    Status(u16),
    #[error("{0}")]
    Transport(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("cancelled")]
    Cancelled,
}

impl DownloadError {
    fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::Validation { code, message: message.into() }
    }
}

pub struct SecureDownloader {
    transport: Arc<dyn RawHttpTransport>,
    max_redirects: u32,
}

impl SecureDownloader {
    pub fn new(transport: Arc<dyn RawHttpTransport>, max_redirects: u32) -> Self {
        Self { transport, max_redirects }
    }

    pub async fn download(
        &self,
        spec: &DownloadSpec,
        progress: &(dyn Fn(InstallProgress) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<DownloadResult, DownloadError> {
        if !is_allowed_url(&spec.url, spec.allow_insecure_http) {
            return Err(DownloadError::invalid("url", "Download URL must be an HTTPS URL."));
        }
        if !is_valid_sha256(&spec.expected_sha256) {
            return Err(DownloadError::invalid("sha256", "A valid expected SHA-256 is required."));
        }
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }

        if spec.destination.is_file() {
            let existing = sha256_file(&spec.destination, cancel).await?;
            if existing.eq_ignore_ascii_case(&spec.expected_sha256) {
                let size = tokio::fs::metadata(&spec.destination).await?.len();
                tracing::info!(url = %sanitize_url(&spec.url), "cache hit; reusing verified file");
                return Ok(DownloadResult { file_path: spec.destination.clone(), size_bytes: size, sha256: spec.expected_sha256.clone() });
            }
        }

        if let Some(parent) = spec.destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let partial = partial_path(&spec.destination);
        let _ = tokio::fs::remove_file(&partial).await;

        let outcome = self.stream_verified(spec, &partial, progress, cancel).await;
        if outcome.is_err() {
            let _ = tokio::fs::remove_file(&partial).await;
        }
        outcome
    }

    async fn stream_verified(
        &self,
        spec: &DownloadSpec,
        partial: &Path,
        progress: &(dyn Fn(InstallProgress) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<DownloadResult, DownloadError> {
        let mut response = follow_redirects(
            self.transport.as_ref(),
            &spec.url,
            spec.allow_insecure_http,
            self.max_redirects,
            cancel,
        )
        .await?;
        if !(200..300).contains(&response.status) {
            return Err(DownloadError::Status(response.status));
        }
        if let Some(declared) = response.content_length {
            if declared > spec.max_bytes {
                return Err(DownloadError::invalid("size", "Download exceeds the maximum allowed size."));
            }
            if let Some(expected) = spec.expected_size_bytes
                && declared != expected
            {
                return Err(DownloadError::invalid("length", "Server Content-Length does not match the manifest size."));
            }
        }

        let total = response.content_length.or(spec.expected_size_bytes).filter(|n| *n > 0);
        let mut file = tokio::fs::File::create_new(partial).await?;
        let mut hasher = Sha256::new();
        let mut completed = 0u64;
        loop {
            let Some(chunk) = response.body.next_chunk(cancel).await? else { break };
            completed = completed.saturating_add(chunk.len() as u64);
            if completed > spec.max_bytes {
                return Err(DownloadError::invalid("size", "Download exceeds the maximum allowed size."));
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
            progress(InstallProgress::new("Download.Downloading", completed, total));
        }
        file.flush().await?;
        drop(file);

        let actual = hex_lower(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(&spec.expected_sha256) {
            return Err(DownloadError::invalid("sha256", "Downloaded file failed SHA-256 verification."));
        }
        let final_size = tokio::fs::metadata(partial).await?.len();
        if let Some(expected) = spec.expected_size_bytes
            && final_size != expected
        {
            return Err(DownloadError::invalid("length", "Downloaded size does not match the manifest size."));
        }

        let _ = tokio::fs::remove_file(&spec.destination).await;
        tokio::fs::rename(partial, &spec.destination).await?;
        tracing::info!(url = %sanitize_url(&spec.url), "downloaded and verified");
        Ok(DownloadResult { file_path: spec.destination.clone(), size_bytes: final_size, sha256: spec.expected_sha256.clone() })
    }
}

pub(crate) async fn follow_redirects(
    transport: &dyn RawHttpTransport,
    url: &str,
    allow_insecure_http: bool,
    max_redirects: u32,
    cancel: &CancellationToken,
) -> Result<RawResponse, DownloadError> {
    if !is_allowed_url(url, allow_insecure_http) {
        return Err(DownloadError::Redirect { code: "scheme", message: "Initial URL is not an allowed (HTTPS) URL.".into() });
    }
    let mut current = url::Url::parse(url).map_err(|_| DownloadError::Redirect {
        code: "scheme",
        message: "Initial URL is not an allowed (HTTPS) URL.".into(),
    })?;
    let mut hop = 0u32;
    loop {
        let response = transport.send_get(current.as_str(), cancel).await?;
        if !is_redirect(response.status) {
            return Ok(response);
        }
        let Some(location) = response.location.clone() else { return Ok(response) };
        if hop >= max_redirects {
            return Err(DownloadError::Redirect {
                code: "redirect-limit",
                message: format!("Exceeded the maximum of {max_redirects} redirects."),
            });
        }
        let next = current.join(&location).map_err(|_| DownloadError::Redirect {
            code: "scheme",
            message: "Redirect target is not an allowed (HTTPS) URL.".into(),
        })?;
        if current.scheme() == "https" && next.scheme() == "http" {
            return Err(DownloadError::Redirect { code: "downgrade", message: "Refusing an HTTPS→HTTP redirect downgrade.".into() });
        }
        if !is_allowed_url(next.as_str(), allow_insecure_http) {
            return Err(DownloadError::Redirect { code: "scheme", message: "Redirect target is not an allowed (HTTPS) URL.".into() });
        }
        tracing::info!(from = %sanitize_url(current.as_str()), to = %sanitize_url(next.as_str()), "following redirect");
        current = next;
        hop += 1;
    }
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn partial_path(destination: &Path) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(".partial");
    PathBuf::from(name)
}

async fn sha256_file(path: &Path, cancel: &CancellationToken) -> Result<String, DownloadError> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Scripted, ScriptedTransport};
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;

    fn sha(bytes: &[u8]) -> String {
        hex_lower(&Sha256::digest(bytes))
    }

    fn spec(dir: &Path, name: &str, body: &[u8], expected_size: Option<u64>, max: u64) -> DownloadSpec {
        DownloadSpec {
            url: "https://example.com/file.bin".into(),
            expected_sha256: sha(body),
            expected_size_bytes: expected_size,
            destination: dir.join(name),
            max_bytes: max,
            allow_insecure_http: false,
        }
    }

    #[tokio::test]
    async fn valid_download_is_published_without_a_partial() {
        let dir = tempfile::tempdir().unwrap();
        let body = b"hello component".to_vec();
        let transport = Arc::new(ScriptedTransport::bytes(body.clone()));
        let downloader = SecureDownloader::new(transport.clone(), 5);
        let spec = spec(dir.path(), "file.bin", &body, Some(body.len() as u64), 1_000_000);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let result = downloader
            .download(&spec, &move |p| sink.lock().unwrap().push(p.completed_bytes), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result.sha256, sha(&body));
        assert_eq!(result.size_bytes, body.len() as u64);
        assert!(result.file_path.is_file());
        assert!(!partial_path(&spec.destination).exists());
        assert_eq!(std::fs::read(&result.file_path).unwrap(), body);
        assert!(!seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn wrong_sha_removes_the_partial() {
        let dir = tempfile::tempdir().unwrap();
        let body = vec![1, 2, 3, 4];
        let downloader = SecureDownloader::new(Arc::new(ScriptedTransport::bytes(body.clone())), 5);
        let mut spec = spec(dir.path(), "file.bin", &body, Some(body.len() as u64), 1_000_000);
        spec.expected_sha256 = "a".repeat(64);
        let err = downloader.download(&spec, &|_| {}, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, DownloadError::Validation { code: "sha256", .. }));
        assert!(!spec.destination.exists());
        assert!(!partial_path(&spec.destination).exists());
    }

    #[tokio::test]
    async fn declared_size_over_the_cap_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let body = vec![0u8; 5000];
        let downloader = SecureDownloader::new(Arc::new(ScriptedTransport::bytes(body.clone())), 5);
        let spec = spec(dir.path(), "file.bin", &body, None, 1024);
        let err = downloader.download(&spec, &|_| {}, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, DownloadError::Validation { code: "size", .. }));
        assert!(!spec.destination.exists());
    }

    #[tokio::test]
    async fn content_length_must_match_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let body = vec![0u8; 100];
        let downloader = SecureDownloader::new(Arc::new(ScriptedTransport::bytes(body.clone())), 5);
        let spec = spec(dir.path(), "file.bin", &body, Some(999), 1_000_000);
        let err = downloader.download(&spec, &|_| {}, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, DownloadError::Validation { code: "length", .. }));
        assert!(!spec.destination.exists());
    }

    #[tokio::test]
    async fn plain_http_is_rejected_before_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let transport = Arc::new(ScriptedTransport::bytes(vec![1]));
        let downloader = SecureDownloader::new(transport.clone(), 5);
        let mut spec = spec(dir.path(), "file.bin", &[1], None, 1_000_000);
        spec.url = "http://example.com/file.bin".into();
        spec.expected_sha256 = "0".repeat(64);
        let err = downloader.download(&spec, &|_| {}, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, DownloadError::Validation { code: "url", .. }));
        assert_eq!(transport.hits.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn cancellation_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let transport = Arc::new(ScriptedTransport::new(vec![Scripted {
            status: 200,
            content_length: None,
            location: None,
            body: vec![0; 512],
            cancel_after_first: true,
        }]));
        let downloader = SecureDownloader::new(transport, 5);
        let spec = DownloadSpec {
            url: "https://example.com/file.bin".into(),
            expected_sha256: "0".repeat(64),
            expected_size_bytes: None,
            destination: dir.path().join("file.bin"),
            max_bytes: 1_000_000,
            allow_insecure_http: false,
        };
        let err = downloader.download(&spec, &|_| {}, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, DownloadError::Cancelled));
        assert!(!spec.destination.exists());
        assert!(!partial_path(&spec.destination).exists());
    }

    #[tokio::test]
    async fn a_matching_cache_file_is_not_downloaded_again() {
        let dir = tempfile::tempdir().unwrap();
        let body = b"cached".to_vec();
        let spec = spec(dir.path(), "file.bin", &body, Some(body.len() as u64), 1_000_000);
        std::fs::write(&spec.destination, &body).unwrap();
        let transport = Arc::new(ScriptedTransport::bytes(body));
        let downloader = SecureDownloader::new(transport.clone(), 5);
        let result = downloader.download(&spec, &|_| {}, &CancellationToken::new()).await.unwrap();
        assert_eq!(result.file_path, spec.destination);
        assert_eq!(transport.hits.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn https_to_http_downgrade_is_refused() {
        let transport = Arc::new(ScriptedTransport::new(vec![Scripted {
            status: 302,
            content_length: None,
            location: Some("http://example.com/file.bin".into()),
            body: Vec::new(),
            cancel_after_first: false,
        }]));
        let err = follow_redirects(transport.as_ref(), "https://example.com/start", false, 5, &CancellationToken::new()).await;
        assert!(matches!(err, Err(DownloadError::Redirect { code: "downgrade", .. })));
    }

    #[tokio::test]
    async fn redirect_limit_is_enforced() {
        let transport = Arc::new(ScriptedTransport::new(vec![
            Scripted { status: 302, content_length: None, location: Some("https://example.com/b".into()), body: Vec::new(), cancel_after_first: false },
            Scripted { status: 302, content_length: None, location: Some("https://example.com/c".into()), body: Vec::new(), cancel_after_first: false },
        ]));
        let err = follow_redirects(transport.as_ref(), "https://example.com/a", false, 1, &CancellationToken::new()).await;
        assert!(matches!(err, Err(DownloadError::Redirect { code: "redirect-limit", .. })));
    }
}
