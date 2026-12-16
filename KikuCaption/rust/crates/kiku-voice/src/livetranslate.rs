//! DashScope live translation over WebSocket (`wss://{host}/api-ws/v1/realtime?model=…`,
//! `Authorization: Bearer <key>`), one connection per utterance.
//!
//! Two dialects (help.aliyun.com/zh/model-studio/qwen3-5-livetranslate-flash-realtime,
//! live-translator-client-events, live-translator-server-events; read 2026-12-16):
//!
//! * **3.5 manual** (`qwen3.5-livetranslate-flash-realtime`): `session.update` with
//!   `turn_detection: null`; audio via `input_audio_buffer.append`; on release
//!   `input_audio_buffer.commit` → the server answers on its own (`response.*`) → after
//!   `response.done`, `session.finish` → `session.finished`. Text arrives as snapshots
//!   (`response.audio_transcript.text` with `text` + provisional `stash`, then `.done` with
//!   `transcript`); the source as `conversation.item.input_audio_transcription.text/.completed`.
//! * **3.8 finish** (`qwen3.8-livetranslate-flash-realtime`): `session.update` with the nested
//!   `audio.{input,output}` shape and the server's own turn detection; on release `session.finish`
//!   flushes and ends with `session.finished`. Text arrives as `*.delta` events.
//!
//! Translated speech is `response.audio.delta` (base64 PCM16 mono 24 kHz); the docs' example of a
//! first delta starts with a RIFF header, so a WAV header is detected and skipped.
//!
//! Connection failures before any output (close 1007 "rate limit", HTTP 429/5xx, network) are
//! retried with backoff, replaying the audio sent so far. Only error codes are logged — never
//! audio, text or the key.

use crate::engine::{join_text, AudioIn, EngineEvent, EngineOutcome, VoiceEngine};
use crate::wav::{resample_linear, PcmStream};
use crate::{VoiceError, OUTPUT_RATE};
use async_trait::async_trait;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use kiku_ai::KeySource;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};

/// The ASR model the 3.5 dialect names for its source transcript.
pub const SOURCE_ASR_MODEL: &str = "qwen3-asr-flash-realtime";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
/// After release: give up when the server sends nothing for this long.
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// After `response.done` (3.5): wait this long for `session.finished`, then close anyway.
const FINISH_GRACE: Duration = Duration::from_secs(3);
/// Audio is sent in ~100 ms messages.
const APPEND_SAMPLES: usize = 1600;
const MAX_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// qwen3.5: manual commit (`turn_detection: null`).
    Manual,
    /// qwen3.8: `session.finish` flushes.
    Finish,
}

impl Dialect {
    /// 3.8 models use the finish dialect; everything else (3.5 and snapshots) the manual one.
    pub fn for_model(model: &str) -> Self {
        let m = model.to_ascii_lowercase();
        if m.contains("qwen3.8") || m.contains("qwen3-8") { Self::Finish } else { Self::Manual }
    }
}

#[derive(Clone)]
pub struct LiveTranslateConfig {
    /// `wss://…/api-ws/v1/realtime?model=…` (see `kiku_ai::realtime_url`).
    pub url: String,
    pub model: String,
    pub voice: String,
    /// `auto` or a language code.
    pub source_language: String,
    pub target_language: String,
    pub keys: Arc<dyn KeySource>,
}

impl std::fmt::Debug for LiveTranslateConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveTranslateConfig").field("url", &self.url).field("model", &self.model).finish_non_exhaustive()
    }
}

/// The `session.update` for a dialect.
pub fn session_update(dialect: Dialect, voice: &str, source: &str, target: &str) -> Value {
    let voice = if voice.trim().is_empty() { "Tina" } else { voice.trim() };
    let target = target.trim();
    let auto = kiku_core::is_auto_language(source);
    match dialect {
        Dialect::Manual => {
            let mut asr = json!({ "model": SOURCE_ASR_MODEL });
            if !auto {
                asr["language"] = json!(source.trim());
            }
            json!({
                "type": "session.update",
                "session": {
                    "modalities": ["text", "audio"],
                    "voice": voice,
                    "input_audio_format": "pcm",
                    "output_audio_format": "pcm",
                    "sample_rate": 16000,
                    "input_audio_transcription": asr,
                    "turn_detection": null,
                    "translation": { "language": target }
                }
            })
        }
        Dialect::Finish => json!({
            "type": "session.update",
            "session": {
                "output_modalities": ["text", "audio"],
                "audio": {
                    "input": { "format": { "type": "pcm", "sample_rate": 16000 } },
                    "output": { "voice": voice }
                },
                "translation": { "language": target }
            }
        }),
    }
}

pub fn append_event(pcm: &[i16]) -> Value {
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    json!({ "type": "input_audio_buffer.append", "audio": base64::engine::general_purpose::STANDARD.encode(bytes) })
}

pub fn commit_event() -> Value {
    json!({ "type": "input_audio_buffer.commit" })
}

pub fn finish_event() -> Value {
    json!({ "type": "session.finish" })
}

/// A server event, reduced to what the client uses.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerEvent {
    SessionCreated,
    SessionUpdated,
    Committed,
    /// 3.5 snapshot: confirmed `text` + provisional `stash`.
    SourceSnapshot { text: String, stash: String },
    /// 3.8 increment.
    SourceDelta(String),
    SourceDone(String),
    TranslatedSnapshot { text: String, stash: String },
    TranslatedDelta(String),
    /// `transcript` (audio transcript) or `text` (text-only response); may be empty.
    TranslatedDone(Option<String>),
    AudioDelta(Vec<u8>),
    ResponseDone,
    SessionFinished,
    Error { code: String },
    /// Known-harmless or unknown events.
    Other(String),
}

pub fn parse_server_event(text: &str) -> Result<ServerEvent, VoiceError> {
    let v: Value = serde_json::from_str(text).map_err(|_| VoiceError::Server { code: "bad_json".into() })?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let kind = s("type");
    Ok(match kind.as_str() {
        "session.created" => ServerEvent::SessionCreated,
        "session.updated" => ServerEvent::SessionUpdated,
        "input_audio_buffer.committed" => ServerEvent::Committed,
        "conversation.item.input_audio_transcription.text" => ServerEvent::SourceSnapshot { text: s("text"), stash: s("stash") },
        "conversation.item.input_audio_transcription.delta" => ServerEvent::SourceDelta(s("delta")),
        "conversation.item.input_audio_transcription.completed" => ServerEvent::SourceDone(s("transcript")),
        "conversation.item.input_audio_transcription.failed" => ServerEvent::Error { code: error_code(&v, "transcription_failed") },
        "response.audio_transcript.text" | "response.text.text" => ServerEvent::TranslatedSnapshot { text: s("text"), stash: s("stash") },
        "response.audio_transcript.delta" | "response.text.delta" => ServerEvent::TranslatedDelta(s("delta")),
        "response.audio_transcript.done" => ServerEvent::TranslatedDone(v.get("transcript").and_then(Value::as_str).map(str::to_string)),
        "response.text.done" => ServerEvent::TranslatedDone(v.get("text").and_then(Value::as_str).map(str::to_string)),
        "response.audio.delta" => {
            let b64 = s("delta");
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|_| VoiceError::Server { code: "bad_audio".into() })?;
            ServerEvent::AudioDelta(bytes)
        }
        "response.done" => {
            // A failed response carries its error in `response.status_details.error`.
            match v.pointer("/response/status").and_then(Value::as_str) {
                Some("failed") => ServerEvent::Error {
                    code: v
                        .pointer("/response/status_details/error/code")
                        .and_then(Value::as_str)
                        .unwrap_or("response_failed")
                        .to_string(),
                },
                _ => ServerEvent::ResponseDone,
            }
        }
        "session.finished" => ServerEvent::SessionFinished,
        "error" => ServerEvent::Error { code: error_code(&v, "error") },
        other => ServerEvent::Other(other.to_string()),
    })
}

fn error_code(v: &Value, fallback: &str) -> String {
    let code = v.pointer("/error/code").and_then(Value::as_str).or_else(|| v.pointer("/error/type").and_then(Value::as_str));
    // Codes are short identifiers; anything else is not logged or shown.
    match code {
        Some(c) if !c.is_empty() && c.len() <= 64 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) => c.to_string(),
        _ => fallback.to_string(),
    }
}

/// Builds the final text from snapshots / deltas across one or more responses.
#[derive(Debug, Clone, Default)]
pub struct TextAssembler {
    done: String,
    current: String,
}

impl TextAssembler {
    pub fn snapshot(&mut self, text: &str, stash: &str) {
        self.current = format!("{text}{stash}");
    }
    pub fn delta(&mut self, d: &str) {
        self.current.push_str(d);
    }
    /// Ends the current piece, preferring the server's full text when given.
    pub fn done(&mut self, full: Option<&str>) {
        let piece = match full {
            Some(t) if !t.trim().is_empty() => t.to_string(),
            _ => std::mem::take(&mut self.current),
        };
        self.current.clear();
        self.done = join_text(&self.done, &piece);
    }
    pub fn text(&self) -> String {
        join_text(&self.done, &self.current).trim().to_string()
    }
    pub fn has_text(&self) -> bool {
        !self.done.trim().is_empty() || !self.current.trim().is_empty()
    }
}

/// Folds server events into texts and audio for one utterance.
#[derive(Debug)]
pub struct Receiver {
    pub source: TextAssembler,
    pub translated: TextAssembler,
    pcm: PcmStream,
    pub had_audio: bool,
    pub committed: bool,
    pub response_done: bool,
    pub finished: bool,
}

impl Default for Receiver {
    fn default() -> Self {
        Self {
            source: TextAssembler::default(),
            translated: TextAssembler::default(),
            pcm: PcmStream::new(OUTPUT_RATE),
            had_audio: false,
            committed: false,
            response_done: false,
            finished: false,
        }
    }
}

impl Receiver {
    /// Something user-visible arrived (after which a retry would duplicate output).
    pub fn has_output(&self) -> bool {
        self.had_audio || self.translated.has_text()
    }

    /// Applies one event; returns what to forward. `Err` for server errors.
    pub fn apply(&mut self, ev: ServerEvent) -> Result<Vec<EngineEvent>, VoiceError> {
        let mut out = Vec::new();
        match ev {
            ServerEvent::SourceSnapshot { text, stash } => {
                self.source.snapshot(&text, &stash);
                out.push(EngineEvent::SourceText { text: self.source.text(), is_final: false });
            }
            ServerEvent::SourceDelta(d) => {
                self.source.delta(&d);
                out.push(EngineEvent::SourceText { text: self.source.text(), is_final: false });
            }
            ServerEvent::SourceDone(t) => {
                self.source.done(Some(&t));
                out.push(EngineEvent::SourceText { text: self.source.text(), is_final: true });
            }
            ServerEvent::TranslatedSnapshot { text, stash } => {
                self.translated.snapshot(&text, &stash);
                out.push(EngineEvent::TranslatedText { text: self.translated.text(), is_final: false });
            }
            ServerEvent::TranslatedDelta(d) => {
                self.translated.delta(&d);
                out.push(EngineEvent::TranslatedText { text: self.translated.text(), is_final: false });
            }
            ServerEvent::TranslatedDone(t) => {
                self.translated.done(t.as_deref());
                out.push(EngineEvent::TranslatedText { text: self.translated.text(), is_final: true });
            }
            ServerEvent::AudioDelta(bytes) => {
                let samples = self.pcm.push(&bytes);
                let samples = if self.pcm.sample_rate == OUTPUT_RATE { samples } else { resample_linear(&samples, self.pcm.sample_rate, OUTPUT_RATE) };
                if !samples.is_empty() {
                    self.had_audio = true;
                    out.push(EngineEvent::Audio(samples));
                }
            }
            ServerEvent::Committed => self.committed = true,
            ServerEvent::ResponseDone => self.response_done = true,
            ServerEvent::SessionFinished => self.finished = true,
            ServerEvent::Error { code } => return Err(VoiceError::Server { code }),
            ServerEvent::SessionCreated | ServerEvent::SessionUpdated | ServerEvent::Other(_) => {}
        }
        Ok(out)
    }

    pub fn outcome(&self) -> EngineOutcome {
        EngineOutcome { source_text: self.source.text(), translated_text: self.translated.text(), had_audio: self.had_audio }
    }
}

/// The live-translation engine.
pub struct LiveTranslate {
    cfg: LiveTranslateConfig,
    dialect: Dialect,
}

impl LiveTranslate {
    pub fn new(cfg: LiveTranslateConfig) -> Result<Self, VoiceError> {
        kiku_ai::validate_wss(&cfg.url).map_err(|e| VoiceError::Config(e.message))?;
        if cfg.model.trim().is_empty() {
            return Err(VoiceError::Config("实时翻译 Model 未配置。".into()));
        }
        let dialect = Dialect::for_model(&cfg.model);
        Ok(Self { cfg, dialect })
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// Without the `wss` check (tests against a local `ws://` server).
    #[cfg(test)]
    fn new_unchecked(cfg: LiveTranslateConfig) -> Self {
        let dialect = Dialect::for_model(&cfg.model);
        Self { cfg, dialect }
    }
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

fn map_ws_error(e: tungstenite::Error) -> VoiceError {
    match e {
        tungstenite::Error::Http(resp) => {
            let status = resp.status().as_u16();
            match status {
                401 | 403 => VoiceError::Auth(status),
                429 => VoiceError::RateLimited,
                500..=599 => VoiceError::Unavailable(format!("HTTP {status}")),
                _ => VoiceError::Server { code: format!("http_{status}") },
            }
        }
        tungstenite::Error::Io(_) | tungstenite::Error::Tls(_) | tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => {
            VoiceError::Network("连接中断".into())
        }
        tungstenite::Error::Url(_) => VoiceError::Config("实时 API 地址无效。".into()),
        _ => VoiceError::Network("WebSocket 错误".into()),
    }
}

/// A close frame from the server as an error.
pub fn close_error(code: Option<CloseCode>) -> VoiceError {
    match code {
        // 1007 is documented as the connection rate limit.
        Some(CloseCode::Invalid) => VoiceError::RateLimited,
        Some(CloseCode::Error) | Some(CloseCode::Again) | Some(CloseCode::Restart) => VoiceError::Unavailable("服务关闭了连接".into()),
        Some(CloseCode::Policy) => VoiceError::Auth(403),
        Some(c) => VoiceError::Server { code: format!("close_{}", u16::from(c)) },
        None => VoiceError::Network("连接被关闭".into()),
    }
}

/// Backoff before attempt `n` (1-based retries): 0.5 s, 1.5 s, … with jitter.
pub fn backoff(attempt: u32) -> Duration {
    let base = [500u64, 1500, 3000][(attempt.saturating_sub(1) as usize).min(2)];
    let jitter = rand::random_range(0..=base / 5);
    Duration::from_millis(base + jitter)
}

/// Where the utterance's input stands (shared across reconnects).
struct InputState {
    /// Everything received so far (replayed on reconnect).
    sent: Vec<i16>,
    ended: bool,
}

impl LiveTranslate {
    async fn connect(&self) -> Result<Ws, VoiceError> {
        let key = self.cfg.keys.api_key().map_err(VoiceError::Config)?;
        let mut req = self.cfg.url.as_str().into_client_request().map_err(|_| VoiceError::Config("实时 API 地址无效。".into()))?;
        let auth = format!("Bearer {key}").parse().map_err(|_| VoiceError::Config("API Key 含有无效字符。".into()))?;
        req.headers_mut().insert("Authorization", auth);
        let (ws, _resp) = tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(req))
            .await
            .map_err(|_| VoiceError::Timeout)?
            .map_err(map_ws_error)?;
        Ok(ws)
    }

    async fn send(ws: &mut Ws, v: &Value) -> Result<(), VoiceError> {
        ws.send(Message::Text(v.to_string().into())).await.map_err(map_ws_error)
    }

    /// Next parsed server event (pings answered by tungstenite; binary ignored).
    async fn next_event(ws: &mut Ws) -> Result<ServerEvent, VoiceError> {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(t))) => return parse_server_event(t.as_str()),
                Some(Ok(Message::Close(frame))) => return Err(close_error(frame.map(|f| f.code))),
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(map_ws_error(e)),
                None => return Err(close_error(None)),
            }
        }
    }

    /// Opens a session and waits until it accepts audio. `target` is a concrete language code.
    async fn open_session(&self, target: &str) -> Result<Ws, VoiceError> {
        let mut ws = self.connect().await?;
        let setup = async {
            // `session.created` comes first; then our update must be acknowledged.
            loop {
                match Self::next_event(&mut ws).await? {
                    ServerEvent::SessionCreated => break,
                    ServerEvent::Error { code } => return Err(VoiceError::Server { code }),
                    _ => {}
                }
            }
            let update = session_update(self.dialect, &self.cfg.voice, &self.cfg.source_language, target);
            Self::send(&mut ws, &update).await?;
            loop {
                match Self::next_event(&mut ws).await? {
                    ServerEvent::SessionUpdated => return Ok(()),
                    ServerEvent::Error { code } => return Err(VoiceError::Server { code }),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(SETUP_TIMEOUT, setup).await.map_err(|_| VoiceError::Timeout)??;
        Ok(ws)
    }

    /// One connection attempt. `Err((error, had_output))`.
    async fn attempt(
        &self,
        audio: &mut mpsc::UnboundedReceiver<AudioIn>,
        input: &mut InputState,
        rx: &mut Receiver,
        out: &mpsc::UnboundedSender<EngineEvent>,
        target: &str,
    ) -> Result<(), VoiceError> {
        let mut ws = self.open_session(target).await?;
        // Replay what was spoken while connecting (or before a reconnect).
        for chunk in input.sent.chunks(APPEND_SAMPLES) {
            Self::send(&mut ws, &append_event(chunk)).await?;
        }
        let mut pending: Vec<i16> = Vec::with_capacity(APPEND_SAMPLES * 2);
        let mut end_sent = false;
        let mut finish_sent = false;
        let mut finish_deadline: Option<tokio::time::Instant> = None;
        if input.ended {
            self.send_end(&mut ws, &mut end_sent, &mut finish_sent).await?;
        }
        loop {
            let idle = tokio::time::sleep(IDLE_TIMEOUT);
            tokio::pin!(idle);
            let grace = async {
                match finish_deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                msg = audio.recv(), if !input.ended => match msg {
                    Some(AudioIn::Pcm(p)) => {
                        input.sent.extend_from_slice(&p);
                        pending.extend_from_slice(&p);
                        while pending.len() >= APPEND_SAMPLES {
                            Self::send(&mut ws, &append_event(&pending[..APPEND_SAMPLES])).await?;
                            pending.drain(..APPEND_SAMPLES);
                        }
                    }
                    Some(AudioIn::End) => {
                        input.ended = true;
                        if !pending.is_empty() {
                            Self::send(&mut ws, &append_event(&pending)).await?;
                            pending.clear();
                        }
                        self.send_end(&mut ws, &mut end_sent, &mut finish_sent).await?;
                    }
                    None => {
                        let _ = ws.close(None).await;
                        return Err(VoiceError::Cancelled);
                    }
                },
                ev = Self::next_event(&mut ws) => {
                    let ev = match ev {
                        Ok(ev) => ev,
                        // The server may close right after finishing; what arrived counts.
                        Err(e) if input.ended && (rx.finished || (rx.response_done && rx.has_output())) => {
                            tracing::debug!(code = e.code(), "live translation closed after finishing");
                            return Ok(());
                        }
                        Err(e) => return Err(e),
                    };
                    for e in rx.apply(ev)? {
                        let _ = out.send(e);
                    }
                    if rx.finished {
                        let _ = ws.close(None).await;
                        return Ok(());
                    }
                    if self.dialect == Dialect::Manual && rx.response_done && end_sent && !finish_sent {
                        Self::send(&mut ws, &finish_event()).await?;
                        finish_sent = true;
                        finish_deadline = Some(tokio::time::Instant::now() + FINISH_GRACE);
                    }
                },
                _ = &mut idle, if input.ended => return Err(VoiceError::Timeout),
                _ = grace => {
                    // `session.finished` did not come; the response itself is complete.
                    let _ = ws.close(None).await;
                    return Ok(());
                }
            }
        }
    }

    async fn send_end(&self, ws: &mut Ws, end_sent: &mut bool, finish_sent: &mut bool) -> Result<(), VoiceError> {
        if *end_sent {
            return Ok(());
        }
        *end_sent = true;
        match self.dialect {
            Dialect::Manual => Self::send(ws, &commit_event()).await,
            Dialect::Finish => {
                *finish_sent = true;
                Self::send(ws, &finish_event()).await
            }
        }
    }
}

#[async_trait]
impl VoiceEngine for LiveTranslate {
    fn name(&self) -> &'static str {
        "livetranslate"
    }

    async fn run(
        &self,
        mut audio: mpsc::UnboundedReceiver<AudioIn>,
        out: mpsc::UnboundedSender<EngineEvent>,
        target_language: String,
    ) -> Result<EngineOutcome, VoiceError> {
        let target = kiku_core::resolve_voice_target(&target_language, "en").to_string();
        let mut input = InputState { sent: Vec::new(), ended: false };
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut rx = Receiver::default();
            match self.attempt(&mut audio, &mut input, &mut rx, &out, &target).await {
                Ok(()) => {
                    let outcome = rx.outcome();
                    if outcome.translated_text.is_empty() && !outcome.had_audio {
                        return Err(VoiceError::NoSpeech);
                    }
                    return Ok(outcome);
                }
                Err(VoiceError::Cancelled) => return Err(VoiceError::Cancelled),
                Err(e) if e.is_retryable() && !rx.has_output() && attempt < MAX_ATTEMPTS => {
                    tracing::warn!(code = e.code(), attempt, "live translation connection failed; retrying");
                    let wait = backoff(attempt);
                    // Keep collecting audio during the backoff.
                    let sleep = tokio::time::sleep(wait);
                    tokio::pin!(sleep);
                    loop {
                        tokio::select! {
                            _ = &mut sleep => break,
                            msg = audio.recv(), if !input.ended => match msg {
                                Some(AudioIn::Pcm(p)) => input.sent.extend_from_slice(&p),
                                Some(AudioIn::End) => input.ended = true,
                                None => return Err(VoiceError::Cancelled),
                            },
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(code = e.code(), server_code = match &e { VoiceError::Server { code } => code.as_str(), _ => "" }, "live translation failed");
                    return Err(e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(fixture: &str) -> Vec<ServerEvent> {
        fixture.lines().filter(|l| !l.trim().is_empty()).map(|l| parse_server_event(l).unwrap()).collect()
    }

    #[test]
    fn dialect_follows_the_model() {
        assert_eq!(Dialect::for_model("qwen3.5-livetranslate-flash-realtime"), Dialect::Manual);
        assert_eq!(Dialect::for_model("qwen3.5-livetranslate-flash-realtime-2026-05-19"), Dialect::Manual);
        assert_eq!(Dialect::for_model("qwen3.8-livetranslate-flash-realtime"), Dialect::Finish);
    }

    #[test]
    fn session_updates_per_dialect() {
        let m = session_update(Dialect::Manual, "Tina", "zh", "en");
        assert_eq!(m["type"], "session.update");
        assert!(m["session"]["turn_detection"].is_null());
        assert!(m["session"].as_object().unwrap().contains_key("turn_detection"), "null must be sent, not omitted");
        assert_eq!(m["session"]["modalities"], json!(["text", "audio"]));
        assert_eq!(m["session"]["voice"], "Tina");
        assert_eq!(m["session"]["input_audio_transcription"], json!({ "model": SOURCE_ASR_MODEL, "language": "zh" }));
        assert_eq!(m["session"]["translation"]["language"], "en");
        let auto = session_update(Dialect::Manual, "", "auto", "ja");
        assert_eq!(auto["session"]["input_audio_transcription"], json!({ "model": SOURCE_ASR_MODEL }));
        assert_eq!(auto["session"]["voice"], "Tina");

        let f = session_update(Dialect::Finish, "Cherry", "auto", "en");
        assert_eq!(f["session"]["output_modalities"], json!(["text", "audio"]));
        assert_eq!(f["session"]["audio"]["output"]["voice"], "Cherry");
        assert_eq!(f["session"]["audio"]["input"]["format"], json!({ "type": "pcm", "sample_rate": 16000 }));
        assert!(f["session"].get("turn_detection").is_none());
    }

    #[test]
    fn client_events() {
        let a = append_event(&[1, -1]);
        assert_eq!(a["type"], "input_audio_buffer.append");
        assert_eq!(a["audio"], base64::engine::general_purpose::STANDARD.encode([1u8, 0, 0xFF, 0xFF]));
        assert_eq!(commit_event(), json!({ "type": "input_audio_buffer.commit" }));
        assert_eq!(finish_event(), json!({ "type": "session.finish" }));
    }

    #[test]
    fn manual_dialect_fixture() {
        let evs = events(include_str!("../tests/fixtures/livetranslate-3.5-manual.jsonl"));
        let mut rx = Receiver::default();
        let mut audio = Vec::new();
        let mut partials = 0;
        for ev in evs {
            for e in rx.apply(ev).unwrap() {
                match e {
                    EngineEvent::Audio(s) => audio.extend(s),
                    EngineEvent::TranslatedText { is_final: false, .. } => partials += 1,
                    _ => {}
                }
            }
        }
        assert!(rx.committed && rx.response_done && rx.finished);
        assert!(partials >= 1);
        let o = rx.outcome();
        assert_eq!(o.source_text, "今天的会议改到下午三点。");
        assert_eq!(o.translated_text, "Today's meeting has been moved to 3 PM.");
        // The first delta carried a WAV header (24 kHz): only the 4 samples of data are kept.
        assert_eq!(audio, vec![1, 2, 3, 4, 5, 6]);
        assert!(o.had_audio);
    }

    #[test]
    fn finish_dialect_fixture_with_two_responses() {
        let evs = events(include_str!("../tests/fixtures/livetranslate-3.8-finish.jsonl"));
        let mut rx = Receiver::default();
        let mut audio = Vec::new();
        for ev in evs {
            for e in rx.apply(ev).unwrap() {
                if let EngineEvent::Audio(s) = e {
                    audio.extend(s);
                }
            }
        }
        assert!(rx.finished);
        let o = rx.outcome();
        assert_eq!(o.source_text, "你好。我们开始吧。");
        assert_eq!(o.translated_text, "Hello. Let's get started.");
        assert_eq!(audio, vec![256, -1]);
    }

    #[test]
    fn errors_keep_only_safe_codes() {
        let e = parse_server_event(
            r#"{"event_id":"e1","type":"error","error":{"type":"invalid_request_error","code":"invalid_value","message":"Invalid modalities: ['audio'].","param":"session.modalities"}}"#,
        )
        .unwrap();
        assert_eq!(e, ServerEvent::Error { code: "invalid_value".into() });
        let weird = parse_server_event(r#"{"type":"error","error":{"code":"has spaces and text"}}"#).unwrap();
        assert_eq!(weird, ServerEvent::Error { code: "error".into() });
        let failed = parse_server_event(r#"{"type":"response.done","response":{"status":"failed","status_details":{"error":{"code":"Throttling"}}}}"#).unwrap();
        assert_eq!(failed, ServerEvent::Error { code: "Throttling".into() });
        let mut rx = Receiver::default();
        assert_eq!(rx.apply(failed).unwrap_err(), VoiceError::Server { code: "Throttling".into() });
        assert!(parse_server_event("not json").is_err());
        assert_eq!(parse_server_event(r#"{"type":"response.created"}"#).unwrap(), ServerEvent::Other("response.created".into()));
    }

    #[test]
    fn close_codes_and_backoff() {
        assert_eq!(close_error(Some(CloseCode::Invalid)), VoiceError::RateLimited);
        assert!(close_error(Some(CloseCode::Invalid)).is_retryable());
        assert!(close_error(Some(CloseCode::Error)).is_retryable());
        assert!(!close_error(Some(CloseCode::Policy)).is_retryable());
        assert!(backoff(1) >= Duration::from_millis(500) && backoff(1) <= Duration::from_millis(600));
        assert!(backoff(9) >= Duration::from_millis(3000));
    }

    #[test]
    fn text_assembler_snapshots_and_deltas() {
        let mut t = TextAssembler::default();
        t.snapshot("Hello", " wor");
        assert_eq!(t.text(), "Hello wor");
        t.snapshot("Hello world.", "");
        t.done(None);
        t.delta("Bye");
        assert_eq!(t.text(), "Hello world. Bye");
        t.done(Some("Bye."));
        assert_eq!(t.text(), "Hello world. Bye.");
    }

    #[test]
    fn config_is_validated() {
        let keys: Arc<dyn KeySource> = Arc::new(kiku_ai::FnKeySource::new(|| Ok("k".to_string())));
        let cfg = |url: &str, model: &str| LiveTranslateConfig {
            url: url.into(),
            model: model.into(),
            voice: "Tina".into(),
            source_language: "auto".into(),
            target_language: "en".into(),
            keys: keys.clone(),
        };
        assert!(LiveTranslate::new(cfg("https://x.example", "m")).is_err());
        assert!(LiveTranslate::new(cfg("wss://x.example/api-ws/v1/realtime?model=m", " ")).is_err());
        let ok = LiveTranslate::new(cfg("wss://x.example/api-ws/v1/realtime?model=qwen3.8-livetranslate-flash-realtime", "qwen3.8-livetranslate-flash-realtime")).unwrap();
        assert_eq!(ok.dialect(), Dialect::Finish);
    }

    /// A local server speaking the documented protocol: checks the client's events and answers
    /// with the fixture.
    async fn serve_once(fixture: &'static str, dialect: Dialect) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/api-ws/v1/realtime?model=m", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let auth = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
            let a = auth.clone();
            let mut ws = tokio_tungstenite::accept_hdr_async(tcp, move |req: &tungstenite::handshake::server::Request, resp| {
                *a.lock().unwrap() = req.headers().get("Authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                Ok(resp)
            })
            .await
            .unwrap();
            assert_eq!(auth.lock().unwrap().as_str(), "Bearer test-key");
            let lines: Vec<&str> = fixture.lines().filter(|l| !l.trim().is_empty()).collect();
            let mut seen = Vec::new();
            ws.send(Message::Text(lines[0].to_string().into())).await.unwrap();
            let mut next = 1;
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(t) = msg else { continue };
                let v: Value = serde_json::from_str(t.as_str()).unwrap();
                let kind = v["type"].as_str().unwrap().to_string();
                seen.push(kind.clone());
                let reply_until = match (kind.as_str(), dialect) {
                    ("session.update", _) => Some("session.updated"),
                    ("input_audio_buffer.commit", Dialect::Manual) => Some("response.done"),
                    ("session.finish", _) => Some("session.finished"),
                    _ => None,
                };
                if let Some(last) = reply_until {
                    while next < lines.len() {
                        let line = lines[next];
                        next += 1;
                        ws.send(Message::Text(line.to_string().into())).await.unwrap();
                        if line.contains(&format!("\"type\": \"{last}\"")) {
                            break;
                        }
                    }
                }
                if kind == "session.finish" {
                    break;
                }
            }
            seen
        });
        (url, task)
    }

    async fn run_against(fixture: &'static str, model: &str) -> (Result<EngineOutcome, VoiceError>, Vec<String>, usize) {
        let dialect = Dialect::for_model(model);
        let (url, server) = serve_once(fixture, dialect).await;
        let keys: Arc<dyn KeySource> = Arc::new(kiku_ai::FnKeySource::new(|| Ok("test-key".to_string())));
        let engine = LiveTranslate::new_unchecked(LiveTranslateConfig {
            url,
            model: model.into(),
            voice: "Tina".into(),
            source_language: "zh".into(),
            target_language: "en".into(),
            keys,
        });
        let (atx, arx) = mpsc::unbounded_channel();
        let (otx, mut orx) = mpsc::unbounded_channel();
        // Audio sent before the connection is ready is replayed after `session.updated`.
        atx.send(AudioIn::Pcm(vec![1; 4000])).unwrap();
        atx.send(AudioIn::End).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(10), engine.run(arx, otx, "en".into())).await.expect("no hang");
        let seen = server.await.unwrap();
        let mut audio = 0;
        while let Ok(e) = orx.try_recv() {
            if let EngineEvent::Audio(a) = e {
                audio += a.len();
            }
        }
        (result, seen, audio)
    }

    #[tokio::test]
    async fn manual_flow_against_a_local_server() {
        let (r, seen, audio) = run_against(include_str!("../tests/fixtures/livetranslate-3.5-manual.jsonl"), "qwen3.5-livetranslate-flash-realtime").await;
        let o = r.unwrap();
        assert_eq!(o.translated_text, "Today's meeting has been moved to 3 PM.");
        assert_eq!(audio, 6);
        // update → 3 appends (4000 samples in 1600-sample messages) → commit → finish.
        assert_eq!(seen[0], "session.update");
        assert_eq!(seen.iter().filter(|k| *k == "input_audio_buffer.append").count(), 3);
        let commit = seen.iter().position(|k| k == "input_audio_buffer.commit").unwrap();
        let finish = seen.iter().position(|k| k == "session.finish").unwrap();
        assert!(commit < finish);
    }

    #[tokio::test]
    async fn finish_flow_against_a_local_server() {
        let (r, seen, audio) = run_against(include_str!("../tests/fixtures/livetranslate-3.8-finish.jsonl"), "qwen3.8-livetranslate-flash-realtime").await;
        assert_eq!(r.unwrap().translated_text, "Hello. Let's get started.");
        assert_eq!(audio, 2);
        assert!(!seen.contains(&"input_audio_buffer.commit".to_string()));
        assert_eq!(seen.last().unwrap(), "session.finish");
    }
}
