//! A minimal OpenAI-compatible Chat Completions client shared by translation and summaries.
//!
//! The endpoint is the full request URL (no vendor URL shape is assumed); `api-version` is appended
//! only when configured; HTTPS is enforced; the response body is size-capped; failures map to
//! de-identified [`TranslationErrorCode`]s. The API key is read per request and never logged.

use kiku_core::TranslationErrorCode;
use serde_json::json;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthMode {
    /// `Authorization: Bearer <key>`.
    #[default]
    Bearer,
    /// A configurable header, e.g. `api-key: <key>`.
    ApiKeyHeader,
    /// No client auth (a gateway handles it).
    None,
}

impl AuthMode {
    /// Case-insensitive; unknown values fall back to Bearer like the .NET `Enum.TryParse` path.
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "apikeyheader" => Self::ApiKeyHeader,
            "none" => Self::None,
            _ => Self::Bearer,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bearer => "Bearer",
            Self::ApiKeyHeader => "ApiKeyHeader",
            Self::None => "None",
        }
    }
}

/// Live, editable API settings (the settings page changes them; requests read them each time).
#[derive(Debug, Clone)]
pub struct ApiSettings {
    pub enabled: bool,
    pub endpoint: String,
    pub model: String,
    pub api_version: String,
    pub auth_mode: AuthMode,
    pub header_name: String,
    /// Empty = system proxy.
    pub proxy: String,
    pub timeout_seconds: i32,
    pub max_retries: i32,
    pub max_input_characters: usize,
    pub source_language: String,
    pub target_language: String,
    pub max_queue_length: usize,
    pub max_concurrency: usize,
}

impl Default for ApiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: String::new(),
            model: String::new(),
            api_version: String::new(),
            auth_mode: AuthMode::Bearer,
            header_name: "Authorization".into(),
            proxy: String::new(),
            timeout_seconds: 30,
            max_retries: 3,
            max_input_characters: 4000,
            source_language: "ja".into(),
            target_language: "zh".into(),
            max_queue_length: 100,
            // Two in-flight requests overlap the API round trip of the next final caption.
            // The effective value is still clamped to 1..=8.
            max_concurrency: 2,
        }
    }
}

impl ApiSettings {
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_seconds.clamp(1, 300) as u64)
    }
    pub fn effective_max_retries(&self) -> u32 {
        self.max_retries.clamp(0, 10) as u32
    }
    pub fn effective_concurrency(&self) -> usize {
        self.max_concurrency.clamp(1, 8)
    }
    pub fn effective_queue_length(&self) -> usize {
        self.max_queue_length.clamp(1, 100_000)
    }
}

pub type SharedSettings = Arc<RwLock<ApiSettings>>;

/// Supplies the API key on demand (the DPAPI store in the app, a constant in tests).
pub trait KeySource: Send + Sync {
    fn api_key(&self) -> Result<String, String>;
}

impl KeySource for kiku_config::SecretStore {
    fn api_key(&self) -> Result<String, String> {
        if !self.has_api_key() {
            return Err("未配置 API Key。".into());
        }
        self.read_api_key().map_err(|_| "读取 API Key 失败（密文可能损坏）。".to_string())
    }
}

/// A failed call: a de-identified code, a short message (never key/body), an optional server
/// retry delay, and for error responses a sanitized `error.code/type/param` detail.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct ApiError {
    pub code: TranslationErrorCode,
    pub message: String,
    pub retry_after: Option<Duration>,
    pub safe_detail: Option<String>,
}

impl ApiError {
    pub fn new(code: TranslationErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), retry_after: None, safe_detail: None }
    }
}

pub fn classify_status(status: u16) -> TranslationErrorCode {
    match status {
        400 => TranslationErrorCode::BadRequest,
        401 | 403 => TranslationErrorCode::Auth,
        404 => TranslationErrorCode::InvalidConfig,
        408 => TranslationErrorCode::Timeout,
        429 => TranslationErrorCode::RateLimited,
        500..=599 => TranslationErrorCode::ServiceUnavailable,
        _ => TranslationErrorCode::Unknown,
    }
}

/// Exponential backoff (1 s base, doubling, capped) plus 0–50 % jitter; a server Retry-After wins
/// when longer (bounded by the cap).
pub fn backoff_delay(attempt: u32, retry_after: Option<Duration>, jitter01: f64, base: Duration, max: Duration) -> Duration {
    let exp = (base.as_secs_f64() * 2f64.powi(attempt.saturating_sub(1) as i32)).min(max.as_secs_f64());
    let computed = Duration::from_secs_f64(exp + jitter01.clamp(0.0, 1.0) * exp * 0.5);
    match retry_after {
        Some(ra) if !ra.is_zero() => ra.min(max).max(computed),
        _ => computed,
    }
}

pub struct ChatRequest<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub user: &'a str,
    pub max_tokens: u32,
    pub timeout: Duration,
    pub max_response_bytes: usize,
}

pub struct ChatClient {
    settings: SharedSettings,
    keys: Arc<dyn KeySource>,
    /// Rebuilt only when the proxy setting changes.
    http: Mutex<Option<(String, reqwest::Client)>>,
}

impl ChatClient {
    pub fn new(settings: SharedSettings, keys: Arc<dyn KeySource>) -> Self {
        Self { settings, keys, http: Mutex::new(None) }
    }

    pub fn settings(&self) -> &SharedSettings {
        &self.settings
    }

    fn client(&self, proxy: &str) -> Result<reqwest::Client, ApiError> {
        let mut guard = self.http.lock().unwrap();
        if let Some((p, c)) = guard.as_ref()
            && p == proxy
        {
            return Ok(c.clone());
        }
        let mut b = reqwest::Client::builder().connect_timeout(Duration::from_secs(15));
        if let Ok(url) = reqwest::Url::parse(proxy.trim()) {
            let p = reqwest::Proxy::all(url).map_err(|_| ApiError::new(TranslationErrorCode::InvalidConfig, "代理地址无效。"))?;
            b = b.proxy(p);
        }
        let c = b.build().map_err(|_| ApiError::new(TranslationErrorCode::InvalidConfig, "HTTP 客户端初始化失败。"))?;
        *guard = Some((proxy.to_string(), c.clone()));
        Ok(c)
    }

    /// Validates the live endpoint: absolute and HTTPS.
    pub fn validated_endpoint(&self) -> Result<reqwest::Url, ApiError> {
        let s = self.settings.read().unwrap();
        let url = reqwest::Url::parse(s.endpoint.trim())
            .map_err(|_| ApiError::new(TranslationErrorCode::InvalidConfig, "API Endpoint 未配置或无效。"))?;
        if url.scheme() != "https" {
            return Err(ApiError::new(TranslationErrorCode::InvalidConfig, "API Endpoint 必须使用 HTTPS。"));
        }
        Ok(url)
    }

    /// One non-streaming call. Returns `choices[0].message.content` (untrimmed). When
    /// `lenient_envelope` is set, a non-JSON body is returned as content (summary behaviour).
    pub async fn complete(&self, req: &ChatRequest<'_>, lenient_envelope: bool) -> Result<String, ApiError> {
        let mut url = self.validated_endpoint()?;
        let s = self.settings.read().unwrap().clone();
        if !s.api_version.trim().is_empty() {
            url.query_pairs_mut().append_pair("api-version", s.api_version.trim());
        }
        let body = json!({
            "model": req.model,
            "messages": [
                { "role": "system", "content": req.system },
                { "role": "user", "content": req.user },
            ],
            "temperature": 0.2,
            "top_p": 0.9,
            "max_tokens": req.max_tokens,
            "stream": false,
        });
        let mut rb = self
            .client(&s.proxy)?
            .post(url)
            .timeout(req.timeout)
            .header(reqwest::header::CONTENT_TYPE, "application/json; charset=utf-8")
            .body(body.to_string());
        match s.auth_mode {
            AuthMode::None => {}
            AuthMode::Bearer => rb = rb.bearer_auth(self.key()?),
            AuthMode::ApiKeyHeader => {
                let name = if s.header_name.trim().is_empty() { "api-key" } else { s.header_name.trim() };
                rb = rb.header(name, self.key()?);
            }
        }
        let resp = rb.send().await.map_err(|e| {
            if e.is_timeout() {
                ApiError::new(TranslationErrorCode::Timeout, "请求超时。")
            } else {
                ApiError::new(TranslationErrorCode::Network, "网络错误。")
            }
        })?;
        let status = resp.status();
        if !status.is_success() {
            let code = classify_status(status.as_u16());
            let retry_after = (code == TranslationErrorCode::RateLimited).then(|| parse_retry_after(resp.headers())).flatten();
            let detail = read_capped(resp, req.max_response_bytes).await.ok().and_then(|b| safe_error_detail(&b));
            tracing::warn!(status = status.as_u16(), code = %code, detail = detail.as_deref().unwrap_or("n/a"), "chat API error");
            return Err(ApiError {
                code,
                message: format!("服务返回 HTTP {}。", status.as_u16()),
                retry_after,
                safe_detail: detail,
            });
        }
        let text = read_capped(resp, req.max_response_bytes).await?;
        extract_content(&text, lenient_envelope)
    }

    fn key(&self) -> Result<String, ApiError> {
        self.keys.api_key().map_err(|m| ApiError::new(TranslationErrorCode::InvalidConfig, m))
    }
}

async fn read_capped(mut resp: reqwest::Response, cap: usize) -> Result<String, ApiError> {
    let too_large = || ApiError::new(TranslationErrorCode::InvalidResponse, "响应过大。");
    if resp.content_length().is_some_and(|n| n as usize > cap) {
        return Err(too_large());
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        if e.is_timeout() {
            ApiError::new(TranslationErrorCode::Timeout, "请求超时。")
        } else {
            ApiError::new(TranslationErrorCode::Network, "网络错误。")
        }
    })? {
        buf.extend_from_slice(&chunk);
        if buf.len() > cap {
            return Err(too_large());
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn extract_content(body: &str, lenient: bool) -> Result<String, ApiError> {
    let invalid = |m: &str| ApiError::new(TranslationErrorCode::InvalidResponse, m);
    let v: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(_) if lenient => return Ok(body.to_string()),
        Err(_) => return Err(invalid("响应不是有效 JSON。")),
    };
    v.pointer("/choices/0/message/content")
        .and_then(|c| c.as_str())
        .map(str::to_string)
        .ok_or_else(|| invalid("响应结构无效。"))
}

fn parse_retry_after(h: &reqwest::header::HeaderMap) -> Option<Duration> {
    let v = h.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = v.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let date = chrono::DateTime::parse_from_rfc2822(v).ok()?;
    let wait = date.with_timezone(&chrono::Utc) - chrono::Utc::now();
    Some(wait.to_std().unwrap_or(Duration::ZERO))
}

/// `code=…,type=…,param=…` from an `{"error":{…}}` body, each value reduced to `[A-Za-z0-9._-]`
/// and 80 chars, so nothing user-supplied or secret leaks into logs.
pub fn safe_error_detail(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let err = v.get("error")?.as_object()?;
    let parts: Vec<String> = ["code", "type", "param"]
        .iter()
        .filter_map(|name| {
            let s = err.get(*name)?.as_str()?;
            let clean: String = s.chars().filter(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-')).take(80).collect();
            (!clean.is_empty()).then(|| format!("{name}={clean}"))
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_classification_and_backoff() {
        assert_eq!(classify_status(429), TranslationErrorCode::RateLimited);
        assert_eq!(classify_status(503), TranslationErrorCode::ServiceUnavailable);
        assert_eq!(classify_status(404), TranslationErrorCode::InvalidConfig);
        let base = Duration::from_secs(1);
        let max = Duration::from_secs(60);
        assert_eq!(backoff_delay(1, None, 0.0, base, max), Duration::from_secs(1));
        assert_eq!(backoff_delay(3, None, 0.0, base, max), Duration::from_secs(4));
        assert_eq!(backoff_delay(3, None, 1.0, base, max), Duration::from_secs(6));
        assert_eq!(backoff_delay(10, None, 0.0, base, max), max);
        assert_eq!(backoff_delay(1, Some(Duration::from_secs(9)), 0.0, base, max), Duration::from_secs(9));
        assert_eq!(backoff_delay(1, Some(Duration::from_secs(900)), 0.0, base, max), max);
    }

    #[test]
    fn content_extraction_and_safe_detail() {
        assert_eq!(extract_content(r#"{"choices":[{"message":{"content":" hi "}}]}"#, false).unwrap(), " hi ");
        assert!(extract_content("nope", false).is_err());
        assert_eq!(extract_content("plain", true).unwrap(), "plain");
        assert!(extract_content(r#"{"choices":[]}"#, true).is_err());
        assert_eq!(
            safe_error_detail(r#"{"error":{"code":"rate limit!","type":"tokens","param":null,"message":"secret"}}"#).as_deref(),
            Some("code=ratelimit,type=tokens")
        );
        assert_eq!(safe_error_detail("x"), None);
    }

    #[test]
    fn auth_mode_parsing() {
        assert_eq!(AuthMode::parse("apikeyheader"), AuthMode::ApiKeyHeader);
        assert_eq!(AuthMode::parse("NONE"), AuthMode::None);
        assert_eq!(AuthMode::parse("weird"), AuthMode::Bearer);
    }
}
