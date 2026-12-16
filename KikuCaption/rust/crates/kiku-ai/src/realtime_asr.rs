//! Streaming speech recognition: Alibaba Cloud Bailian `qwen3-asr-flash-realtime` over WebSocket
//! (`wss://{host}/api-ws/v1/realtime?model=…`, `Authorization: Bearer <key>`), in manual-commit
//! mode. Implements [`kiku_speech::StreamingRecognizer`] for the streaming caption pipeline.
//!
//! Protocol (help.aliyun.com/zh/model-studio/qwen-real-time-speech-recognition, client and server
//! event pages, read 2026-12-16; checked against the service on the same day):
//!
//! * `session.created` → client `session.update` with `turn_detection: null` (manual mode),
//!   `input_audio_format: "pcm"`, `sample_rate: 16000`, `input_audio_transcription.language`
//!   (omitted for "auto") → `session.updated`. The session has no context / hotword field.
//! * `input_audio_buffer.append` (base64 PCM16; sent in ~100 ms messages);
//!   `input_audio_buffer.commit` closes an item; `session.finish` → `session.finished`.
//! * `conversation.item.input_audio_transcription.text` carries `text` (confirmed) and `stash`
//!   (provisional) of the oldest open item; `.completed` its `transcript`; `.failed` an error.
//!   In manual mode these events carry no `item_id`: items are strictly sequential.
//! * Server VAD (`turn_detection: server_vad`) was measured and not used: it rarely ends a
//!   Japanese turn, force-cuts Chinese/English at ~30 s, and commits are not accepted with it.
//!
//! Only error codes are logged, never audio, text or the key. The provider's proxy setting is
//! not applied to the WebSocket (same as push-to-talk live translation).

use crate::chat::{KeySource, SharedSettings};
use async_trait::async_trait;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use kiku_speech::{SpeechError, StreamCommand, StreamConnection, StreamEvent, StreamingRecognizer, TranscribeContext};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Audio is sent in messages of this many samples (100 ms).
const APPEND_SAMPLES: usize = 1600;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The `session.update` for manual-commit recognition in `language` ("auto": no hint).
pub fn session_update(language: &str) -> Value {
    let mut asr = json!({});
    let lang = kiku_core::language_tag(language);
    if !kiku_core::is_auto_language(language) && !lang.is_empty() {
        asr["language"] = json!(lang);
    }
    json!({
        "type": "session.update",
        "session": {
            "modalities": ["text"],
            "input_audio_format": "pcm",
            "sample_rate": 16000,
            "input_audio_transcription": asr,
            "turn_detection": null
        }
    })
}

pub fn append_event(pcm: &[i16]) -> Value {
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    json!({ "type": "input_audio_buffer.append", "audio": base64::engine::general_purpose::STANDARD.encode(bytes) })
}

/// A server event, reduced to what the client uses.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerEvent {
    SessionCreated,
    SessionUpdated,
    Text { text: String, stash: String },
    Completed(String),
    ItemFailed(String),
    Finished,
    Error(String),
    Other,
}

pub fn parse_server_event(raw: &str) -> ServerEvent {
    let Ok(v) = serde_json::from_str::<Value>(raw) else { return ServerEvent::Error("bad_json".into()) };
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    match s("type").as_str() {
        "session.created" => ServerEvent::SessionCreated,
        "session.updated" => ServerEvent::SessionUpdated,
        "conversation.item.input_audio_transcription.text" => ServerEvent::Text { text: s("text"), stash: s("stash") },
        "conversation.item.input_audio_transcription.completed" => ServerEvent::Completed(s("transcript")),
        "conversation.item.input_audio_transcription.failed" => ServerEvent::ItemFailed(safe_code(&v, "transcription_failed")),
        "session.finished" => ServerEvent::Finished,
        "error" => ServerEvent::Error(safe_code(&v, "error")),
        _ => ServerEvent::Other,
    }
}

/// The error's code when it is a short identifier (anything else is neither logged nor shown).
fn safe_code(v: &Value, fallback: &str) -> String {
    let code = v.pointer("/error/code").and_then(Value::as_str).or_else(|| v.pointer("/error/type").and_then(Value::as_str));
    match code {
        Some(c) if !c.is_empty() && c.len() <= 64 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) => c.to_string(),
        _ => fallback.to_string(),
    }
}

/// A server error code as a pipeline error code: credentials and access problems become
/// `auth_*` and an unknown model `config` (both stop the retries), the rest stays retryable.
pub fn server_error(code: &str) -> SpeechError {
    let lower = code.to_ascii_lowercase();
    if ["apikey", "accessdenied", "unauthorized", "forbidden", "invalidkey"].iter().any(|k| lower.replace(['_', '.', '-'], "").contains(k)) {
        return SpeechError::new(format!("auth_{code}"), "服务商拒绝了请求（API Key 或模型权限）。");
    }
    if lower.contains("modelnotfound") || lower.contains("model_not_found") || lower.contains("model.notfound") {
        return SpeechError::new("config", "服务商不认识这个流式识别模型。");
    }
    SpeechError::new(format!("server_{code}"), "流式识别服务返回了错误。")
}

fn ws_error(e: tungstenite::Error) -> SpeechError {
    match e {
        tungstenite::Error::Http(resp) => match resp.status().as_u16() {
            s @ (401 | 403) => SpeechError::new(format!("auth_{s}"), "API Key 无效或没有权限（流式识别）。"),
            404 => SpeechError::new("http_404", "流式识别地址不存在。"),
            429 => SpeechError::new("rate_limited", "流式识别请求太频繁。"),
            s @ 500..=599 => SpeechError::new("unavailable", format!("流式识别服务暂不可用（HTTP {s}）。")),
            s => SpeechError::new(format!("http_{s}"), format!("流式识别连接失败（HTTP {s}）。")),
        },
        tungstenite::Error::Url(_) => SpeechError::new("config", "流式识别地址无效。"),
        _ => SpeechError::new("network", "流式识别连接中断。"),
    }
}

fn close_error(code: Option<CloseCode>) -> SpeechError {
    match code {
        // 1007 is DashScope's connection rate limit.
        Some(CloseCode::Invalid) => SpeechError::new("rate_limited", "流式识别连接被限流。"),
        Some(CloseCode::Policy) => SpeechError::new("auth_policy", "服务商拒绝了流式识别连接。"),
        Some(c) => SpeechError::new(format!("close_{}", u16::from(c)), "服务商关闭了流式识别连接。"),
        None => SpeechError::new("network", "流式识别连接被关闭。"),
    }
}

/// The streaming recognizer for one provider. Reads the live ASR settings (URL, model in the
/// URL) and the key at every connect, so a settings change applies to the next connection.
pub struct RealtimeAsr {
    settings: SharedSettings,
    keys: Arc<dyn KeySource>,
    allow_insecure: bool,
}

impl RealtimeAsr {
    pub fn new(settings: SharedSettings, keys: Arc<dyn KeySource>) -> Self {
        Self { settings, keys, allow_insecure: false }
    }

    /// Accepts `ws://` (tests against a local server).
    pub fn allow_insecure(mut self) -> Self {
        self.allow_insecure = true;
        self
    }

    fn url(&self) -> Result<String, SpeechError> {
        let s = self.settings.read().unwrap_or_else(|p| p.into_inner());
        if let Some(e) = &s.config_error {
            return Err(SpeechError::new("config", e.clone()));
        }
        let url = s.endpoint.trim().to_string();
        let ok = url.starts_with("wss://") || (self.allow_insecure && url.starts_with("ws://"));
        if !ok {
            return Err(SpeechError::new("config", "流式识别地址未配置或不是 WSS 地址（设置 → API 设置）。"));
        }
        Ok(url)
    }

    async fn open(&self, language: &str) -> Result<Ws, SpeechError> {
        let url = self.url()?;
        let key = self.keys.api_key().map_err(|m| SpeechError::new("config", m))?;
        let mut req = url.as_str().into_client_request().map_err(|_| SpeechError::new("config", "流式识别地址无效。"))?;
        let auth = format!("Bearer {key}").parse().map_err(|_| SpeechError::new("config", "API Key 含有无效字符。"))?;
        req.headers_mut().insert("Authorization", auth);
        let (mut ws, _) = tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(req))
            .await
            .map_err(|_| SpeechError::new("timeout", "流式识别连接超时。"))?
            .map_err(ws_error)?;
        let setup = async {
            wait_for(&mut ws, ServerEvent::SessionCreated).await?;
            send(&mut ws, &session_update(language)).await?;
            wait_for(&mut ws, ServerEvent::SessionUpdated).await
        };
        tokio::time::timeout(SETUP_TIMEOUT, setup).await.map_err(|_| SpeechError::new("timeout", "流式识别会话没有就绪。"))??;
        Ok(ws)
    }
}

async fn send(ws: &mut Ws, v: &Value) -> Result<(), SpeechError> {
    ws.send(Message::Text(v.to_string().into())).await.map_err(ws_error)
}

async fn next_event(ws: &mut Ws) -> Result<ServerEvent, SpeechError> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(t))) => return Ok(parse_server_event(t.as_str())),
            Some(Ok(Message::Close(frame))) => return Err(close_error(frame.map(|f| f.code))),
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(ws_error(e)),
            None => return Err(close_error(None)),
        }
    }
}

async fn wait_for(ws: &mut Ws, want: ServerEvent) -> Result<(), SpeechError> {
    loop {
        match next_event(ws).await? {
            e if e == want => return Ok(()),
            ServerEvent::Error(code) => return Err(server_error(&code)),
            _ => {}
        }
    }
}

#[async_trait]
impl StreamingRecognizer for RealtimeAsr {
    async fn connect(&self, context: &TranscribeContext) -> Result<StreamConnection, SpeechError> {
        let ws = self.open(&context.language).await.inspect_err(|e| tracing::warn!(code = %e.code, "realtime ASR connect failed"))?;
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        tokio::spawn(pump(ws, cmd_rx, ev_tx));
        Ok(StreamConnection { commands: cmd_tx, events: ev_rx })
    }
}

/// Moves commands to the socket and server events to the pipeline until the session ends.
async fn pump(ws: Ws, mut commands: mpsc::UnboundedReceiver<StreamCommand>, events: mpsc::UnboundedSender<Result<StreamEvent, SpeechError>>) {
    let (mut sink, mut stream) = ws.split();
    let mut pending: Vec<i16> = Vec::with_capacity(APPEND_SAMPLES * 2);
    let fail = |e: SpeechError| {
        tracing::warn!(code = %e.code, "realtime ASR connection ended");
        let _ = events.send(Err(e));
    };
    macro_rules! out {
        ($v:expr) => {
            if let Err(e) = sink.send(Message::Text($v.to_string().into())).await {
                fail(ws_error(e));
                return;
            }
        };
    }
    loop {
        tokio::select! {
            cmd = commands.recv() => match cmd {
                Some(StreamCommand::Audio(pcm)) => {
                    pending.extend_from_slice(&pcm);
                    while pending.len() >= APPEND_SAMPLES {
                        out!(append_event(&pending[..APPEND_SAMPLES]));
                        pending.drain(..APPEND_SAMPLES);
                    }
                }
                Some(c @ (StreamCommand::Commit | StreamCommand::Finish)) => {
                    if !pending.is_empty() {
                        out!(append_event(&pending));
                        pending.clear();
                    }
                    if c == StreamCommand::Commit {
                        out!(json!({ "type": "input_audio_buffer.commit" }));
                    } else {
                        out!(json!({ "type": "session.finish" }));
                    }
                }
                None => {
                    // The pipeline let go of this connection.
                    let _ = sink.send(Message::Close(None)).await;
                    return;
                }
            },
            msg = stream.next() => {
                let ev = match msg {
                    Some(Ok(Message::Text(t))) => parse_server_event(t.as_str()),
                    Some(Ok(Message::Close(frame))) => return fail(close_error(frame.map(|f| f.code))),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return fail(ws_error(e)),
                    None => return fail(close_error(None)),
                };
                let forward = match ev {
                    ServerEvent::Text { text, stash } => StreamEvent::Partial { text, stash },
                    ServerEvent::Completed(transcript) => StreamEvent::Completed { transcript },
                    ServerEvent::ItemFailed(code) => StreamEvent::ItemFailed { code },
                    ServerEvent::Finished => {
                        let _ = events.send(Ok(StreamEvent::Finished));
                        let _ = sink.send(Message::Close(None)).await;
                        return;
                    }
                    ServerEvent::Error(code) => return fail(server_error(&code)),
                    ServerEvent::SessionCreated | ServerEvent::SessionUpdated | ServerEvent::Other => continue,
                };
                if events.send(Ok(forward)).is_err() {
                    let _ = sink.send(Message::Close(None)).await;
                    return;
                }
            }
        }
    }
}

/// Result of [`test_realtime_asr`].
#[derive(Debug, Clone, PartialEq)]
pub struct RealtimeAsrTestReport {
    /// Connect + session setup.
    pub connect: Duration,
    /// From the end of the audio to the completed transcript.
    pub completed: Duration,
    pub transcript_chars: usize,
}

/// Connects, streams 1 s of a generated tone (never meeting audio), commits and finishes. An
/// empty transcript still counts as success.
pub async fn test_realtime_asr(asr: &RealtimeAsr, language: &str) -> Result<RealtimeAsrTestReport, SpeechError> {
    let started = Instant::now();
    let context = TranscribeContext { language: language.to_string(), ..TranscribeContext::default() };
    let mut conn = asr.connect(&context).await?;
    let connect = started.elapsed();
    let pcm = crate::transcription::test_tone(Duration::from_secs(1));
    let send = |c| conn.commands.send(c).map_err(|_| SpeechError::new("network", "流式识别连接中断。"));
    send(StreamCommand::Audio(pcm))?;
    send(StreamCommand::Commit)?;
    send(StreamCommand::Finish)?;
    let sent = Instant::now();
    let mut chars = 0;
    let wait = async {
        while let Some(ev) = conn.events.recv().await {
            match ev? {
                StreamEvent::Completed { transcript } => chars = transcript.chars().count(),
                StreamEvent::Finished => return Ok(()),
                _ => {}
            }
        }
        Err(SpeechError::new("network", "流式识别连接提前关闭。"))
    };
    tokio::time::timeout(Duration::from_secs(20), wait).await.map_err(|_| SpeechError::new("timeout", "流式识别没有返回结果。"))??;
    Ok(RealtimeAsrTestReport { connect, completed: sent.elapsed(), transcript_chars: chars })
}

#[cfg(test)]
mod tests;
