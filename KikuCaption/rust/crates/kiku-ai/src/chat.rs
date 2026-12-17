//! A minimal OpenAI-compatible Chat Completions client shared by translation, summaries and API
//! transcription (text or multimodal content parts).
//!
//! The endpoint is the full request URL (no vendor URL shape is assumed); `api-version` is appended
//! only when configured; HTTPS is enforced; the response body is size-capped; failures map to
//! de-identified [`TranslationErrorCode`]s. The API key is read per request and never logged.

pub use kiku_config::api::{AsrProtocol, ChatDialect, TtsProtocol};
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
    /// Chat body flavour (OpenAI's current models need `max_completion_tokens`).
    pub dialect: ChatDialect,
    /// How the speech-recognition feature sends audio (`endpoint` is that protocol's URL).
    pub asr_protocol: AsrProtocol,
    /// How the TTS feature synthesizes (`endpoint` is that protocol's URL).
    pub tts_protocol: TtsProtocol,
    /// TTS voice.
    pub voice: String,
    /// Set when the provider cannot serve this feature (e.g. an exact chat URL used for TTS);
    /// requests fail with this message as `InvalidConfig` before anything is sent.
    pub config_error: Option<String>,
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
            dialect: ChatDialect::Classic,
            asr_protocol: AsrProtocol::ChatAudio,
            tts_protocol: TtsProtocol::OpenAiSpeech,
            voice: String::new(),
            config_error: None,
        }
    }
}

impl ApiSettings {
    /// Translation requests. Capped at 5 minutes, matching the translation settings UI.
    pub fn timeout(&self) -> Duration {
        clamped_timeout(self.timeout_seconds, 300)
    }

    /// ASR segment requests. `AsrApiTimeoutSeconds` is allowed up to 10 minutes.
    pub fn asr_timeout(&self) -> Duration {
        clamped_timeout(self.timeout_seconds, 600)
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

fn clamped_timeout(seconds: i32, max: i32) -> Duration {
    Duration::from_secs(seconds.clamp(1, max) as u64)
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

/// A [`KeySource`] backed by a closure, e.g. the ASR key in the app:
/// `FnKeySource::new(move || secrets.read_asr_api_key().map_err(|_| "…".into()))`.
/// The closure is called once per request; it must not log the key.
pub struct FnKeySource<F>(F);

impl<F> FnKeySource<F>
where
    F: Fn() -> Result<String, String> + Send + Sync,
{
    pub fn new(read: F) -> Self {
        Self(read)
    }
}

impl<F> KeySource for FnKeySource<F>
where
    F: Fn() -> Result<String, String> + Send + Sync,
{
    fn api_key(&self) -> Result<String, String> {
        (self.0)()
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

/// Runs `op` (given the 0-based attempt number) and retries retryable failures up to
/// `max_retries` times with [`backoff_delay`] (random jitter). Non-retryable errors return at once.
pub async fn with_retries<T, F, Fut>(max_retries: u32, base: Duration, max: Duration, what: &str, mut op: F) -> Result<T, ApiError>
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = Result<T, ApiError>>,
{
    let mut attempt = 0u32;
    loop {
        match op(attempt).await {
            Err(e) if e.code.is_retryable() && attempt < max_retries => {
                attempt += 1;
                let delay = backoff_delay(attempt, e.retry_after, rand::random::<f64>(), base, max);
                tracing::warn!(code = %e.code, attempt, delay_ms = delay.as_millis() as u64, what, "{what} request failed; retrying");
                tokio::time::sleep(delay).await;
            }
            other => return other,
        }
    }
}

/// One element of a multimodal user message.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContentPart<'a> {
    Text(&'a str),
    /// `{"type":"input_audio","input_audio":{"data":<base64>,"format":<format>}}`.
    InputAudio { base64: &'a str, format: &'a str },
}

/// The user message: a plain string (translation, summaries) or content parts (audio).
#[derive(Debug, Clone, PartialEq)]
pub enum UserContent<'a> {
    Text(&'a str),
    Parts(Vec<ContentPart<'a>>),
}

impl UserContent<'_> {
    fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Text(t) => json!(t),
            Self::Parts(parts) => parts
                .iter()
                .map(|p| match p {
                    ContentPart::Text(t) => json!({ "type": "text", "text": t }),
                    ContentPart::InputAudio { base64, format } => {
                        json!({ "type": "input_audio", "input_audio": { "data": base64, "format": format } })
                    }
                })
                .collect(),
        }
    }
}

pub struct ChatRequest<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub user: UserContent<'a>,
    pub max_tokens: u32,
    pub temperature: f64,
    /// Omitted from the body when `None`.
    pub top_p: Option<f64>,
    pub timeout: Duration,
    pub max_response_bytes: usize,
}

impl<'a> ChatRequest<'a> {
    /// A text request with the translation/summary sampling (temperature 0.2, top_p 0.9).
    pub fn text(model: &'a str, system: &'a str, user: &'a str, max_tokens: u32, timeout: Duration, max_response_bytes: usize) -> Self {
        Self {
            model,
            system,
            user: UserContent::Text(user),
            max_tokens,
            temperature: 0.2,
            top_p: Some(0.9),
            timeout,
            max_response_bytes,
        }
    }

    /// The JSON request body (non-streaming) in the classic dialect.
    pub fn body(&self) -> serde_json::Value {
        self.body_for(ChatDialect::Classic)
    }

    /// The JSON request body for a dialect. [`ChatDialect::OpenAi`] sends
    /// `max_completion_tokens` and leaves sampling at the model default.
    pub fn body_for(&self, dialect: ChatDialect) -> serde_json::Value {
        let mut body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": self.system },
                { "role": "user", "content": self.user.to_json() },
            ],
            "stream": false,
        });
        match dialect {
            ChatDialect::Classic => {
                body["temperature"] = json!(self.temperature);
                body["max_tokens"] = json!(self.max_tokens);
                if let Some(p) = self.top_p {
                    body["top_p"] = json!(p);
                }
            }
            ChatDialect::OpenAi => body["max_completion_tokens"] = json!(self.max_tokens),
        }
        body
    }

    /// [`Self::body_for`] plus `enable_thinking: false` when this is Qwen on DashScope's
    /// OpenAI-compatible endpoint and the field is not already set. Plain OpenAI (the
    /// [`ChatDialect::OpenAi`] body) does not get the field.
    pub fn minutes_body(&self, dialect: ChatDialect, endpoint: &str) -> serde_json::Value {
        let mut body = self.body_for(dialect);
        if qwen_dashscope_compatible(endpoint, self.model, dialect) && body.get("enable_thinking").is_none() {
            body["enable_thinking"] = json!(false);
        }
        body
    }
}

/// Qwen on DashScope compatible-mode accepts `enable_thinking`. Other hosts, and OpenAI's own
/// dialect, do not.
pub fn qwen_dashscope_compatible(endpoint: &str, model: &str, dialect: ChatDialect) -> bool {
    if dialect == ChatDialect::OpenAi {
        return false;
    }
    let endpoint = endpoint.to_ascii_lowercase();
    let model = model.to_ascii_lowercase();
    let bailian = endpoint.contains("dashscope") || endpoint.contains(".maas.aliyuncs.com");
    bailian && endpoint.contains("compatible-mode") && model.contains("qwen")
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
        if let Some(message) = &s.config_error {
            return Err(ApiError::new(TranslationErrorCode::InvalidConfig, message.clone()));
        }
        validate_https(&s.endpoint)
    }

    /// One non-streaming call. Returns `choices[0].message.content` (untrimmed). When
    /// `lenient_envelope` is set, a non-JSON body is returned as content (summary behaviour).
    pub async fn complete(&self, req: &ChatRequest<'_>, lenient_envelope: bool) -> Result<String, ApiError> {
        let dialect = self.settings.read().unwrap().dialect;
        self.complete_value(&req.body_for(dialect), req.timeout, req.max_response_bytes, lenient_envelope).await
    }

    /// Posts a prepared chat body (e.g. a vendor-specific shape) to the chat endpoint, with
    /// `api-version` when configured, and returns `choices[0].message.content`.
    pub async fn complete_value(
        &self,
        body: &serde_json::Value,
        timeout: Duration,
        max_response_bytes: usize,
        lenient_envelope: bool,
    ) -> Result<String, ApiError> {
        let mut url = self.validated_endpoint()?;
        let api_version = self.settings.read().unwrap().api_version.trim().to_string();
        if !api_version.is_empty() {
            url.query_pairs_mut().append_pair("api-version", &api_version);
        }
        let reply = self
            .send(url, "application/json; charset=utf-8", body.to_string().into_bytes(), timeout, max_response_bytes)
            .await?;
        extract_content(&String::from_utf8_lossy(&reply.body), lenient_envelope)
    }

    /// POSTs `body` to the live endpoint (no `api-version`), e.g. multipart audio or TTS JSON.
    pub async fn post_endpoint(&self, content_type: &str, body: Vec<u8>, timeout: Duration, cap: usize) -> Result<Reply, ApiError> {
        let url = self.validated_endpoint()?;
        self.send(url, content_type, body, timeout, cap).await
    }

    /// [`Self::post_endpoint`] with extra query pairs and headers (Azure Speech: `language=…`,
    /// `X-Microsoft-OutputFormat`, `User-Agent`).
    pub async fn post_endpoint_with(
        &self,
        content_type: &str,
        body: Vec<u8>,
        timeout: Duration,
        cap: usize,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<Reply, ApiError> {
        let mut url = self.validated_endpoint()?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        self.send_with(url, content_type, body, timeout, cap, headers).await
    }

    /// One authenticated POST with the provider's proxy; non-2xx maps to a de-identified error.
    pub async fn send(&self, url: reqwest::Url, content_type: &str, body: Vec<u8>, timeout: Duration, cap: usize) -> Result<Reply, ApiError> {
        self.send_with(url, content_type, body, timeout, cap, &[]).await
    }

    async fn send_with(
        &self,
        url: reqwest::Url,
        content_type: &str,
        body: Vec<u8>,
        timeout: Duration,
        cap: usize,
        headers: &[(&str, &str)],
    ) -> Result<Reply, ApiError> {
        let s = self.settings.read().unwrap().clone();
        let mut rb = self
            .client(&s.proxy)?
            .post(url)
            .timeout(timeout)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body);
        for (name, value) in headers {
            rb = rb.header(*name, *value);
        }
        let rb = self.authorize(rb, &s)?;
        let resp = rb.send().await.map_err(map_send_error)?;
        Self::reply(resp, cap).await
    }

    /// An authenticated GET (connection test: `{base}/models`). 404 / 405 count as reachable.
    pub async fn probe(&self, url: reqwest::Url, timeout: Duration) -> Result<u16, ApiError> {
        let s = self.settings.read().unwrap().clone();
        let rb = self.client(&s.proxy)?.get(url).timeout(timeout);
        let resp = self.authorize(rb, &s)?.send().await.map_err(map_send_error)?;
        let status = resp.status().as_u16();
        if matches!(status, 404 | 405) {
            return Ok(status);
        }
        Self::reply(resp, 256 * 1024).await.map(|_| status)
    }

    /// Downloads a pre-signed result URL (DashScope TTS audio) **without** the API key, through
    /// the same proxy. HTTPS only.
    pub async fn download(&self, url: &str, timeout: Duration, cap: usize) -> Result<Reply, ApiError> {
        let url = validate_https(url)?;
        let proxy = self.settings.read().unwrap().proxy.clone();
        let resp = self.client(&proxy)?.get(url).timeout(timeout).send().await.map_err(map_send_error)?;
        Self::reply(resp, cap).await
    }

    async fn reply(resp: reqwest::Response, cap: usize) -> Result<Reply, ApiError> {
        let status = resp.status();
        if !status.is_success() {
            let code = classify_status(status.as_u16());
            let retry_after = (code == TranslationErrorCode::RateLimited).then(|| parse_retry_after(resp.headers())).flatten();
            let detail = read_capped(resp, cap.min(256 * 1024))
                .await
                .ok()
                .and_then(|b| safe_error_detail(&String::from_utf8_lossy(&b)));
            tracing::warn!(status = status.as_u16(), code = %code, detail = detail.as_deref().unwrap_or("n/a"), "API error");
            return Err(ApiError {
                code,
                message: format!("服务返回 HTTP {}。", status.as_u16()),
                retry_after,
                safe_detail: detail,
            });
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = read_capped(resp, cap).await?;
        Ok(Reply { body, content_type })
    }

    fn authorize(&self, mut rb: reqwest::RequestBuilder, s: &ApiSettings) -> Result<reqwest::RequestBuilder, ApiError> {
        match s.auth_mode {
            AuthMode::None => {}
            AuthMode::Bearer => rb = rb.bearer_auth(self.key()?),
            AuthMode::ApiKeyHeader => {
                let name = if s.header_name.trim().is_empty() { "api-key" } else { s.header_name.trim() };
                rb = rb.header(name, self.key()?);
            }
        }
        Ok(rb)
    }

    fn key(&self) -> Result<String, ApiError> {
        self.keys.api_key().map_err(|m| ApiError::new(TranslationErrorCode::InvalidConfig, m))
    }
}

/// A successful response body (size-capped) and its content type.
#[derive(Debug, Clone)]
pub struct Reply {
    pub body: Vec<u8>,
    pub content_type: Option<String>,
}

fn map_send_error(e: reqwest::Error) -> ApiError {
    if e.is_timeout() {
        ApiError::new(TranslationErrorCode::Timeout, "请求超时。")
    } else {
        ApiError::new(TranslationErrorCode::Network, "网络错误。")
    }
}

/// An absolute HTTPS URL.
pub fn validate_https(url: &str) -> Result<reqwest::Url, ApiError> {
    let url = reqwest::Url::parse(url.trim()).map_err(|_| ApiError::new(TranslationErrorCode::InvalidConfig, "API Endpoint 未配置或无效。"))?;
    if url.scheme() != "https" {
        return Err(ApiError::new(TranslationErrorCode::InvalidConfig, "API Endpoint 必须使用 HTTPS。"));
    }
    Ok(url)
}

/// An absolute secure WebSocket URL (`wss://`, realtime APIs).
pub fn validate_wss(url: &str) -> Result<reqwest::Url, ApiError> {
    let url = reqwest::Url::parse(url.trim()).map_err(|_| ApiError::new(TranslationErrorCode::InvalidConfig, "实时 API 地址未配置或无效。"))?;
    if url.scheme() != "wss" {
        return Err(ApiError::new(TranslationErrorCode::InvalidConfig, "实时 API 地址必须使用 WSS（加密 WebSocket）。"));
    }
    Ok(url)
}

/// A one-line connection test for a text model: a fixed prompt, no meeting data.
pub async fn test_chat(client: &ChatClient, model: &str) -> Result<String, ApiError> {
    if model.trim().is_empty() {
        return Err(ApiError::new(TranslationErrorCode::InvalidConfig, "Model 未配置。"));
    }
    client.validated_endpoint()?;
    let timeout = client.settings().read().unwrap().timeout();
    let req = ChatRequest::text(model.trim(), "You are a connection test. Reply with exactly: OK", "ping", 16, timeout, 64 * 1024);
    let reply = client.complete(&req, false).await?;
    Ok(reply.trim().to_string())
}

async fn read_capped(mut resp: reqwest::Response, cap: usize) -> Result<Vec<u8>, ApiError> {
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
    Ok(buf)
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
    fn wss_is_required_for_realtime() {
        assert!(validate_wss("wss://dashscope.aliyuncs.com/api-ws/v1/realtime?model=m").is_ok());
        assert!(validate_wss("ws://x.example").is_err());
        assert!(validate_wss("https://x.example").is_err());
        assert!(validate_wss("").is_err());
    }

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
    fn text_request_body_is_unchanged() {
        let req = ChatRequest::text("m", "sys", "hello", 100, Duration::from_secs(5), 1024);
        assert_eq!(
            req.body(),
            json!({
                "model": "m",
                "messages": [{ "role": "system", "content": "sys" }, { "role": "user", "content": "hello" }],
                "temperature": 0.2, "top_p": 0.9, "max_tokens": 100, "stream": false,
            })
        );
    }

    #[test]
    fn content_parts_body() {
        let req = ChatRequest {
            user: UserContent::Parts(vec![ContentPart::Text("do it"), ContentPart::InputAudio { base64: "QUJD", format: "wav" }]),
            temperature: 0.0,
            top_p: None,
            ..ChatRequest::text("m", "sys", "", 10, Duration::from_secs(5), 1024)
        };
        let body = req.body();
        assert_eq!(body["temperature"], json!(0.0));
        assert!(body.get("top_p").is_none());
        assert_eq!(
            body["messages"][1]["content"],
            json!([
                { "type": "text", "text": "do it" },
                { "type": "input_audio", "input_audio": { "data": "QUJD", "format": "wav" } },
            ])
        );
    }

    #[test]
    fn openai_dialect_uses_max_completion_tokens_without_sampling() {
        let req = ChatRequest::text("gpt-5.4-mini", "sys", "hello", 100, Duration::from_secs(5), 1024);
        let body = req.body_for(ChatDialect::OpenAi);
        assert_eq!(body["max_completion_tokens"], 100);
        assert!(body.get("max_tokens").is_none() && body.get("temperature").is_none() && body.get("top_p").is_none());
        assert_eq!(body["messages"][1]["content"], "hello");
        assert!(req.minutes_body(ChatDialect::OpenAi, "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions").get("enable_thinking").is_none());
    }

    #[test]
    fn minutes_disable_thinking_only_for_qwen_on_dashscope() {
        let qwen = ChatRequest::text("qwen-flash", "sys", "hello", 100, Duration::from_secs(5), 1024);
        let body = qwen.minutes_body(ChatDialect::Classic, "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions");
        assert_eq!(body["enable_thinking"], json!(false));
        assert_eq!(body["max_tokens"], 100);
        let intl = qwen.minutes_body(ChatDialect::Classic, "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions");
        assert_eq!(intl["enable_thinking"], json!(false));
        let maas = qwen.minutes_body(ChatDialect::Classic, "https://ws1.cn-beijing.maas.aliyuncs.com/compatible-mode/v1/chat/completions");
        assert_eq!(maas["enable_thinking"], json!(false));
        assert!(qwen.minutes_body(ChatDialect::Classic, "https://api.openai.com/v1/chat/completions").get("enable_thinking").is_none());
        assert!(qwen.minutes_body(ChatDialect::OpenAi, "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions").get("enable_thinking").is_none());
        let other = ChatRequest::text("gpt-4o-mini", "sys", "hello", 100, Duration::from_secs(5), 1024);
        assert!(other.minutes_body(ChatDialect::Classic, "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions").get("enable_thinking").is_none());
        assert!(qwen.body().get("enable_thinking").is_none(), "non-minutes chat stays unchanged");
    }

    #[tokio::test]
    async fn config_error_and_https_are_checked_before_sending() {
        let settings = ApiSettings { endpoint: "https://x.example/v1/chat/completions".into(), config_error: Some("不支持".into()), ..ApiSettings::default() };
        let client = ChatClient::new(Arc::new(RwLock::new(settings)), Arc::new(FnKeySource::new(|| Ok("k".to_string()))));
        assert_eq!(client.validated_endpoint().unwrap_err().message, "不支持");
        assert_eq!(test_chat(&client, "m").await.unwrap_err().code, TranslationErrorCode::InvalidConfig);
        assert!(validate_https("http://x.example").is_err());
        assert!(validate_https("https://x.example/a").is_ok());
        assert!(client.download("http://oss.example/a.wav", Duration::from_secs(1), 10).await.is_err());
    }

    #[test]
    fn fn_key_source_calls_the_closure() {
        let k = FnKeySource::new(|| Ok("k".to_string()));
        assert_eq!(k.api_key().unwrap(), "k");
        let missing = FnKeySource::new(|| Err("none".to_string()));
        assert_eq!(missing.api_key().unwrap_err(), "none");
    }

    #[tokio::test]
    async fn retries_only_retryable_errors() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let ms = Duration::from_millis(1);
        let calls = AtomicU32::new(0);
        let r: Result<u32, ApiError> = with_retries(2, ms, ms, "test", |attempt| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                if attempt < 2 { Err(ApiError::new(TranslationErrorCode::ServiceUnavailable, "x")) } else { Ok(attempt) }
            }
        })
        .await;
        assert_eq!(r.unwrap(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        calls.store(0, Ordering::SeqCst);
        let r: Result<(), ApiError> = with_retries(2, ms, ms, "test", |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err(ApiError::new(TranslationErrorCode::RateLimited, "x")) }
        })
        .await;
        assert_eq!(r.unwrap_err().code, TranslationErrorCode::RateLimited);
        assert_eq!(calls.load(Ordering::SeqCst), 3, "1 try + 2 retries");

        calls.store(0, Ordering::SeqCst);
        let r: Result<(), ApiError> = with_retries(5, ms, ms, "test", |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err(ApiError::new(TranslationErrorCode::Auth, "x")) }
        })
        .await;
        assert_eq!(r.unwrap_err().code, TranslationErrorCode::Auth);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn asr_timeout_reaches_ten_minutes() {
        let at = |seconds| ApiSettings { timeout_seconds: seconds, ..ApiSettings::default() };
        assert_eq!(at(60).timeout(), Duration::from_secs(60));
        assert_eq!(at(60).asr_timeout(), Duration::from_secs(60));
        assert_eq!(at(600).timeout(), Duration::from_secs(300));
        assert_eq!(at(600).asr_timeout(), Duration::from_secs(600));
        assert_eq!(at(900).asr_timeout(), Duration::from_secs(600));
        assert_eq!(at(0).asr_timeout(), Duration::from_secs(1));
    }

    #[test]
    fn auth_mode_parsing() {
        assert_eq!(AuthMode::parse("apikeyheader"), AuthMode::ApiKeyHeader);
        assert_eq!(AuthMode::parse("NONE"), AuthMode::None);
        assert_eq!(AuthMode::parse("weird"), AuthMode::Bearer);
    }
}
