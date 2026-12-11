//! One GET per hop. Redirects are followed by [`crate::download::SecureDownloader`], not by the client.

use crate::download::DownloadError;
use async_trait::async_trait;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub struct RawResponse {
    pub status: u16,
    pub content_length: Option<u64>,
    pub location: Option<String>,
    pub body: Box<dyn ChunkReader>,
}

#[async_trait]
pub trait ChunkReader: Send {
    async fn next_chunk(&mut self, cancel: &CancellationToken) -> Result<Option<Vec<u8>>, DownloadError>;
}

/// A single non-redirecting GET. Production clients are built with automatic redirects off.
#[async_trait]
pub trait RawHttpTransport: Send + Sync {
    async fn send_get(&self, url: &str, cancel: &CancellationToken) -> Result<RawResponse, DownloadError>;
}

pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, DownloadError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(30))
            .user_agent(concat!("KikuCaption/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| DownloadError::Transport(e.to_string()))?;
        Ok(Self { client })
    }
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        Self::new().expect("reqwest client")
    }
}

struct ReqwestBody {
    response: reqwest::Response,
}

#[async_trait]
impl ChunkReader for ReqwestBody {
    async fn next_chunk(&mut self, cancel: &CancellationToken) -> Result<Option<Vec<u8>>, DownloadError> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(DownloadError::Cancelled),
            chunk = self.response.chunk() => match chunk {
                Ok(Some(bytes)) => Ok(Some(bytes.to_vec())),
                Ok(None) => Ok(None),
                Err(_) if cancel.is_cancelled() => Err(DownloadError::Cancelled),
                Err(e) => Err(DownloadError::Transport(e.to_string())),
            },
        }
    }
}

#[async_trait]
impl RawHttpTransport for ReqwestTransport {
    async fn send_get(&self, url: &str, cancel: &CancellationToken) -> Result<RawResponse, DownloadError> {
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let response = self.client.get(url).send().await.map_err(|e| {
            if cancel.is_cancelled() {
                DownloadError::Cancelled
            } else {
                DownloadError::Transport(e.to_string())
            }
        })?;
        let status = response.status().as_u16();
        let content_length = response.content_length();
        let location = response.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
        Ok(RawResponse { status, content_length, location, body: Box::new(ReqwestBody { response }) })
    }
}

#[cfg(test)]
pub(crate) struct MemoryBody {
    data: std::vec::IntoIter<Vec<u8>>,
    fail_after: Option<usize>,
    sent: usize,
}

#[cfg(test)]
#[async_trait]
impl ChunkReader for MemoryBody {
    async fn next_chunk(&mut self, cancel: &CancellationToken) -> Result<Option<Vec<u8>>, DownloadError> {
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        if self.fail_after == Some(self.sent) {
            return Err(DownloadError::Cancelled);
        }
        self.sent += 1;
        Ok(self.data.next())
    }
}

/// Test double: each GET consumes the next scripted response.
#[cfg(test)]
pub(crate) struct ScriptedTransport {
    steps: Mutex<std::collections::VecDeque<Scripted>>,
    pub hits: AtomicUsize,
}

#[cfg(test)]
pub(crate) struct Scripted {
    pub status: u16,
    pub content_length: Option<u64>,
    pub location: Option<String>,
    pub body: Vec<u8>,
    /// Yield one chunk, then cancel. Used to prove a partial file is not published.
    pub cancel_after_first: bool,
}

#[cfg(test)]
impl ScriptedTransport {
    pub(crate) fn new(steps: Vec<Scripted>) -> Self {
        Self { steps: Mutex::new(steps.into()), hits: AtomicUsize::new(0) }
    }

    pub(crate) fn bytes(body: Vec<u8>) -> Self {
        let len = body.len() as u64;
        Self::new(vec![Scripted { status: 200, content_length: Some(len), location: None, body, cancel_after_first: false }])
    }
}

#[cfg(test)]
#[async_trait]
impl RawHttpTransport for ScriptedTransport {
    async fn send_get(&self, _url: &str, cancel: &CancellationToken) -> Result<RawResponse, DownloadError> {
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        self.hits.fetch_add(1, Ordering::Relaxed);
        let step = self.steps.lock().unwrap_or_else(|p| p.into_inner()).pop_front().expect("unexpected extra request");
        let chunks = if step.cancel_after_first {
            vec![step.body]
        } else if step.body.is_empty() {
            Vec::new()
        } else {
            vec![step.body.clone()]
        };
        Ok(RawResponse {
            status: step.status,
            content_length: step.content_length,
            location: step.location,
            body: Box::new(MemoryBody {
                data: chunks.into_iter(),
                fail_after: step.cancel_after_first.then_some(1),
                sent: 0,
            }),
        })
    }
}
