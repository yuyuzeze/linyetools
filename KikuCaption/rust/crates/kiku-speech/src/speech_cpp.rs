//! The speech.cpp backend: `speech.exe worker MODEL --device ... [--threads ...]`, JSON Lines
//! protocol 4 (`chunk`/`transcribe`/`cancel` out; `ready`/`end`/`cancelled`/`error`/`fatal` in).

use crate::process::{JsonLinesChannel, WorkerProcess};
use crate::{seconds, SpeechEngine, SpeechError, SpeechOptions, SpeechRecognizer, BYTES_PER_SECOND};
use async_trait::async_trait;
use base64::Engine as _;
use kiku_core::{TranscriptUpdate, TranscriptUpdateKind};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

pub const EXE_NAME: &str = "speech.exe";
/// Even, and keeps a single JSON line reasonable.
const MAX_CHUNK_BYTES: usize = 262_144;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeechCppMessage {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pcm: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamps: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untimed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<SpeechCppSegment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub done: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<SpeechCppError>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeechCppSegment {
    #[serde(default)]
    pub start: f64,
    #[serde(default)]
    pub end: f64,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeechCppError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub fn parse(line: &str) -> Result<SpeechCppMessage, SpeechError> {
    let m: SpeechCppMessage = serde_json::from_str(line)
        .map_err(|e| SpeechError::new("invalid_json", format!("无法解析 speech.cpp 输出：{e}")))?;
    if m.kind.is_empty() {
        return Err(SpeechError::new("invalid_message", "speech.cpp 输出缺少 type。"));
    }
    Ok(m)
}

#[derive(Debug, Clone)]
pub struct SpeechCppWorkerOptions {
    pub executable_path: PathBuf,
    pub device: String,
    pub threads: Option<u32>,
    pub shutdown_timeout: Duration,
}

impl SpeechCppWorkerOptions {
    pub fn new(executable_path: PathBuf) -> Self {
        Self { executable_path, device: "cpu".into(), threads: None, shutdown_timeout: Duration::from_secs(5) }
    }

    pub fn is_available(&self) -> bool {
        self.executable_path.is_file()
    }
}

/// An explicit existing path, else `<base>/tools/speech/speech.exe`.
pub fn locate_executable(explicit: Option<&str>, base: &Path) -> Option<PathBuf> {
    if let Some(p) = explicit.filter(|p| !p.trim().is_empty()).map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    Some(base.join("tools").join("speech").join(EXE_NAME)).filter(|p| p.is_file())
}

/// A `.gguf` under `<base>/models/speech`: the one matching the name hint's first token, or the
/// only one present.
pub fn locate_bundled_model(base: &Path, name_hint: Option<&str>) -> Option<PathBuf> {
    let mut ggufs: Vec<PathBuf> = std::fs::read_dir(base.join("models").join("speech"))
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gguf")))
        .collect();
    ggufs.sort();
    if let Some(token) = name_hint.and_then(|h| h.split(['-', '.', '/', '\\']).next()).filter(|t| !t.is_empty()) {
        let token = token.to_lowercase();
        if let Some(m) = ggufs.iter().find(|p| {
            p.file_name().is_some_and(|f| f.to_string_lossy().to_lowercase().contains(&token))
        }) {
            return Some(m.clone());
        }
    }
    (ggufs.len() == 1).then(|| ggufs.remove(0))
}

/// The model to hand to speech.exe: an existing configured path, else a bundled model, else the
/// configured name (speech.cpp resolves it from its own store).
pub fn effective_model(configured: &str, bundled: Option<&Path>) -> String {
    if !configured.trim().is_empty() && Path::new(configured).is_file() {
        return configured.to_string();
    }
    if let Some(b) = bundled {
        return b.display().to_string();
    }
    if configured.trim().is_empty() { "haas-ja-v1.0".into() } else { configured.to_string() }
}

enum Link {
    None,
    Process(Box<WorkerProcess>),
    Channel(JsonLinesChannel),
}

impl Link {
    fn channel(&mut self) -> Option<&mut JsonLinesChannel> {
        match self {
            Link::None => None,
            Link::Process(p) => Some(&mut p.channel),
            Link::Channel(c) => Some(c),
        }
    }
}

/// Each recognition is ONE speech.cpp request: ordered `chunk`s, then `transcribe`; the terminal
/// `end` becomes final candidate(s) — one per timed segment when timestamps were requested.
pub struct SpeechCppRecognizer {
    options: Option<SpeechCppWorkerOptions>,
    link: Link,
    session_id: Uuid,
    request_counter: u64,
    update_seq: i64,
    keywords: Option<String>,
    request_timestamps: bool,
    initialized: bool,
    fault: Option<SpeechError>,
}

impl SpeechCppRecognizer {
    pub fn new(options: SpeechCppWorkerOptions) -> Self {
        Self {
            options: Some(options),
            link: Link::None,
            session_id: Uuid::nil(),
            request_counter: 0,
            update_seq: 0,
            keywords: None,
            request_timestamps: false,
            initialized: false,
            fault: None,
        }
    }

    pub fn with_channel(channel: JsonLinesChannel) -> Self {
        Self { options: None, link: Link::Channel(channel), ..Self::new(SpeechCppWorkerOptions::new(PathBuf::new())) }
    }

    async fn send(&mut self, m: &SpeechCppMessage) -> Result<(), SpeechError> {
        let line = serde_json::to_string(m).expect("speech.cpp messages always serialize");
        let c = self.link.channel().ok_or_else(|| SpeechError::new("not_started", "speech.cpp worker 尚未启动。"))?;
        c.send(&line).await.map_err(|_| exited())
    }

    async fn recv(&mut self) -> Option<SpeechCppMessage> {
        let c = self.link.channel()?;
        loop {
            let line = c.recv().await?;
            match parse(&line) {
                Ok(m) => return Some(m),
                Err(e) => tracing::warn!(code = %e.code, "ignoring malformed speech.cpp stdout line"),
            }
        }
    }

    fn fail(&mut self, e: SpeechError) -> SpeechError {
        tracing::warn!(code = %e.code, message = %e.message, "speech.cpp error");
        self.fault = Some(e.clone());
        e
    }

    async fn wait_ready(&mut self) -> Result<(), SpeechError> {
        loop {
            match self.recv().await {
                None => return Err(self.fail(exited())),
                Some(m) if m.kind == "ready" => return Ok(()),
                Some(m) if m.kind == "error" || m.kind == "fatal" => return Err(self.fail(error_of(&m))),
                Some(_) => {}
            }
        }
    }

    fn update(&mut self, start: f64, end: f64, text: String) -> TranscriptUpdate {
        self.update_seq += 1;
        TranscriptUpdate {
            session_id: self.session_id,
            kind: TranscriptUpdateKind::FinalCandidate,
            start: seconds(start),
            end: seconds(end),
            text,
            confidence: None,
            sequence: self.update_seq,
        }
    }
}

fn exited() -> SpeechError {
    SpeechError::new("worker_exited", "speech.cpp worker 意外退出。")
}

fn error_of(m: &SpeechCppMessage) -> SpeechError {
    let e = m.error.clone().unwrap_or_default();
    SpeechError::new(e.code.unwrap_or_else(|| "error".into()), e.message.unwrap_or_else(|| "speech.cpp worker 错误。".into()))
}

#[async_trait]
impl SpeechRecognizer for SpeechCppRecognizer {
    async fn initialize(&mut self, options: &SpeechOptions) -> Result<(), SpeechError> {
        if self.initialized {
            return Err(SpeechError::new("already_initialized", "识别器已初始化。"));
        }
        self.initialized = true;
        if options.engine != SpeechEngine::SpeechCpp {
            return Err(SpeechError::new("wrong_engine", "SpeechCpp 识别器收到了非 SpeechCpp 的配置。"));
        }
        if options.model.trim().is_empty() {
            return Err(SpeechError::new("model_missing", "未指定 speech.cpp 模型。"));
        }
        self.session_id = Uuid::new_v4();
        self.keywords = options.keywords.clone().filter(|k| !k.trim().is_empty());
        self.request_timestamps = options.request_timestamps;

        if let (Link::None, Some(o)) = (&self.link, &self.options) {
            if !o.is_available() {
                return Err(SpeechError::new(
                    "speech_exe_missing",
                    format!("找不到 speech.exe：{}", o.executable_path.display()),
                ));
            }
            let mut args = vec!["worker".to_string(), options.model.clone()];
            if !o.device.trim().is_empty() {
                args.extend(["--device".to_string(), o.device.clone()]);
            }
            if let Some(t) = o.threads.filter(|t| *t > 0) {
                args.extend(["--threads".to_string(), t.to_string()]);
            }
            let p = WorkerProcess::spawn(&o.executable_path, &args, "speech.cpp")
                .map_err(|e| SpeechError::new("worker_start_failed", format!("无法启动 speech.cpp worker 进程：{e}")))?;
            self.link = Link::Process(Box::new(p));
        }

        match tokio::time::timeout(options.initialize_timeout, self.wait_ready()).await {
            Ok(r) => r,
            Err(_) => Err(self.fail(SpeechError::new(
                "timeout",
                format!("speech.cpp worker 初始化/模型加载超时（>{}s）。", options.initialize_timeout.as_secs()),
            ))),
        }
    }

    async fn recognize(&mut self, pcm: &[i16]) -> Result<Vec<TranscriptUpdate>, SpeechError> {
        if !self.initialized {
            return Err(SpeechError::new("not_initialized", "识别器尚未初始化。"));
        }
        if let Some(f) = &self.fault {
            return Err(f.clone());
        }
        if let Some(c) = self.link.channel() {
            while c.try_recv().is_some() {}
        }
        self.request_counter += 1;
        let id = format!("r{}", self.request_counter);

        let bytes = crate::pcm_to_le_bytes(pcm);
        for (seq, chunk) in bytes.chunks(MAX_CHUNK_BYTES).enumerate() {
            let m = SpeechCppMessage {
                kind: "chunk".into(),
                id: Some(id.clone()),
                seq: Some(seq as i64),
                pcm: Some(base64::engine::general_purpose::STANDARD.encode(chunk)),
                ..Default::default()
            };
            if let Err(e) = self.send(&m).await {
                return Err(self.fail(e));
            }
        }
        let duration = bytes.len() as f64 / BYTES_PER_SECOND as f64;
        // Haas forbids keywords together with timestamps; timestamps win.
        let ts = self.request_timestamps;
        let transcribe = SpeechCppMessage {
            kind: "transcribe".into(),
            id: Some(id.clone()),
            sample_rate: Some(16_000),
            timestamps: ts.then_some(true),
            keywords: if ts { None } else { self.keywords.clone() },
            ..Default::default()
        };
        if let Err(e) = self.send(&transcribe).await {
            return Err(self.fail(e));
        }

        loop {
            let Some(m) = self.recv().await else { return Err(self.fail(exited())) };
            match m.kind.as_str() {
                "end" if m.id.as_deref() == Some(id.as_str()) => {
                    return Ok(match m.segments {
                        Some(segs) if !segs.is_empty() => {
                            segs.into_iter().map(|s| self.update(s.start, s.end, s.text)).collect()
                        }
                        _ => vec![self.update(0.0, duration, m.text.unwrap_or_default())],
                    });
                }
                "cancelled" if m.id.as_deref() == Some(id.as_str()) => return Ok(Vec::new()),
                "error" | "fatal" => return Err(self.fail(error_of(&m))),
                _ => {}
            }
        }
    }

    async fn shutdown(&mut self) {
        let timeout = self.options.as_ref().map_or(Duration::from_secs(5), |o| o.shutdown_timeout);
        if let Link::Process(p) = &mut self.link {
            p.shutdown(timeout).await;
        }
        self.link = Link::None;
        self.fault.get_or_insert_with(|| SpeechError::new("disposed", "识别器已关闭。"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn fake_worker() -> JsonLinesChannel {
        let (client, server) = tokio::io::duplex(1 << 20);
        let (cr, cw) = tokio::io::split(client);
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(server);
            w.write_all(b"{\"type\":\"ready\",\"protocol\":4,\"version\":\"1.0\"}\n").await.unwrap();
            let mut lines = BufReader::new(r).lines();
            let mut chunks = 0;
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                match m["type"].as_str().unwrap() {
                    "chunk" => {
                        assert_eq!(m["seq"], json!(chunks));
                        chunks += 1;
                    }
                    "transcribe" => {
                        let id = m["id"].clone();
                        let out = if m["timestamps"] == json!(true) {
                            json!({"type":"end","id":id,"segments":[{"start":0.0,"end":0.5,"text":"あ"},{"start":0.5,"end":1.0,"text":"い"}]})
                        } else {
                            json!({"type":"end","id":id,"text":format!("{chunks}:{}", m["keywords"].as_str().unwrap_or(""))})
                        };
                        chunks = 0;
                        w.write_all(format!("{out}\n").as_bytes()).await.unwrap();
                    }
                    _ => {}
                }
            }
        });
        JsonLinesChannel::new(cr, cw, 16)
    }

    fn opts(ts: bool) -> SpeechOptions {
        SpeechOptions {
            engine: SpeechEngine::SpeechCpp,
            model: "haas".into(),
            keywords: Some("会議=かいぎ".into()),
            request_timestamps: ts,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn untimed_request_maps_to_one_candidate_over_the_whole_buffer() {
        let mut r = SpeechCppRecognizer::with_channel(fake_worker());
        r.initialize(&opts(false)).await.unwrap();
        // 10 s = 320000 bytes -> two chunks.
        let u = r.recognize(&vec![0; 160_000]).await.unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].text, "2:会議=かいぎ");
        assert_eq!(u[0].end, Duration::from_secs(10));
    }

    #[tokio::test]
    async fn timestamps_win_over_keywords_and_map_segments() {
        let mut r = SpeechCppRecognizer::with_channel(fake_worker());
        r.initialize(&opts(true)).await.unwrap();
        let u = r.recognize(&[0; 320]).await.unwrap();
        assert_eq!(u.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), ["あ", "い"]);
        assert_eq!(u[1].start, Duration::from_millis(500));
    }

    #[tokio::test]
    async fn rejects_whisper_options() {
        let mut r = SpeechCppRecognizer::with_channel(fake_worker());
        assert_eq!(r.initialize(&SpeechOptions::default()).await.unwrap_err().code, "wrong_engine");
    }

    #[test]
    fn messages_serialize_in_snake_case_without_escaping_japanese() {
        let m = SpeechCppMessage {
            kind: "transcribe".into(),
            id: Some("r1".into()),
            sample_rate: Some(16000),
            keywords: Some("会議".into()),
            ..Default::default()
        };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"type":"transcribe","id":"r1","sample_rate":16000,"keywords":"会議"}"#);
        let e = parse(r#"{"type":"fatal","error":{"code":"bad_model","message":"m"},"extra":1}"#).unwrap();
        assert_eq!(error_of(&e).code, "bad_model");
        assert!(parse(r#"{"id":"x"}"#).is_err());
    }

    #[test]
    fn bundled_model_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let models = dir.path().join("models").join("speech");
        std::fs::create_dir_all(&models).unwrap();
        assert_eq!(locate_bundled_model(dir.path(), None), None);
        std::fs::write(models.join("haas-ja.gguf"), b"x").unwrap();
        assert_eq!(locate_bundled_model(dir.path(), None), Some(models.join("haas-ja.gguf")));
        std::fs::write(models.join("other.gguf"), b"x").unwrap();
        assert_eq!(locate_bundled_model(dir.path(), Some("haas-ja-v1.0")), Some(models.join("haas-ja.gguf")));
        assert_eq!(locate_bundled_model(dir.path(), Some("zzz")), None);
        assert_eq!(effective_model("", None), "haas-ja-v1.0");
    }
}
