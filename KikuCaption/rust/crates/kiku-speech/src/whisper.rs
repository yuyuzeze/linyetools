//! The whisper.cpp backend: locating `kiku-worker` and its GGML models, and the recognizer that
//! drives the worker (one `audio`* + `flush` round trip per recognition).

use crate::process::{JsonLinesChannel, WorkerProcess};
use crate::protocol::{self, types, ProtocolMessage};
use crate::{seconds, SpeechError, SpeechOptions, SpeechRecognizer};
use async_trait::async_trait;
use kiku_core::{TranscriptUpdate, TranscriptUpdateKind};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

pub const EXE_NAME: &str = "kiku-worker.exe";
pub const MODEL_DIRECTORY_NAME: &str = "whisper-cpp";

const SIZES: [&str; 8] = ["large-v3-turbo", "large-v3", "large-v2", "large", "medium", "small", "base", "tiny"];
// Same preference order as `kiku_asr::resolve_model`: q8_0 is closest to faster-whisper int8.
const SUFFIXES: [&str; 4] = ["-q8_0", "-q5_1", "-q5_0", ""];

/// `<base>/tools/kiku-worker/kiku-worker.exe`, walking up to 8 levels (dev checkout).
pub fn locate_executable(base: &Path) -> Option<PathBuf> {
    walk_up(base, &Path::new("tools").join("kiku-worker").join(EXE_NAME), Path::is_file)
}

/// `<base>/models/whisper-cpp`, walking up to 8 levels.
pub fn locate_model_directory(base: &Path) -> Option<PathBuf> {
    walk_up(base, &Path::new("models").join(MODEL_DIRECTORY_NAME), Path::is_dir)
}

/// Where models live and are downloaded to.
pub fn default_model_directory(base: &Path) -> PathBuf {
    locate_model_directory(base).unwrap_or_else(|| base.join("models").join(MODEL_DIRECTORY_NAME))
}

/// Resolves `small`, `Systran/faster-whisper-small`, a directory path or a file path to a GGML file.
pub fn resolve_model(model_directory: Option<&Path>, model: &str) -> Option<PathBuf> {
    if model.trim().is_empty() {
        return None;
    }
    let direct = Path::new(model);
    if direct.is_file() {
        return Some(direct.to_path_buf());
    }
    let dir = model_directory.filter(|d| d.is_dir())?;
    let size = canonical_size(model);
    SUFFIXES.iter().map(|s| dir.join(format!("ggml-{size}{s}.bin"))).find(|p| p.is_file())
}

/// Maps any model identifier to a whisper.cpp size name (`small`, `large-v3-turbo`, ...).
pub fn canonical_size(model: &str) -> String {
    let trimmed = model.trim_end_matches(['\\', '/']);
    let name = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    let base = if name.is_empty() { trimmed } else { name }.to_lowercase();
    SIZES.iter().find(|s| base.contains(*s)).map_or(base.clone(), |s| (*s).to_string())
}

fn walk_up(base: &Path, relative: &Path, exists: fn(&Path) -> bool) -> Option<PathBuf> {
    base.ancestors().take(8).map(|d| d.join(relative)).find(|p| exists(p))
}

#[derive(Debug, Clone)]
pub struct WhisperWorkerOptions {
    pub worker_executable: Option<PathBuf>,
    pub model_directory: Option<PathBuf>,
    pub shutdown_timeout: Duration,
}

impl Default for WhisperWorkerOptions {
    fn default() -> Self {
        Self { worker_executable: None, model_directory: None, shutdown_timeout: Duration::from_secs(5) }
    }
}

impl WhisperWorkerOptions {
    pub fn has_executable(&self) -> bool {
        self.worker_executable.as_deref().is_some_and(Path::is_file)
    }

    pub fn resolve_model(&self, model: &str) -> Option<PathBuf> {
        resolve_model(self.model_directory.as_deref(), model)
    }

    pub fn can_serve(&self, model: &str) -> bool {
        self.has_executable() && self.resolve_model(model).is_some()
    }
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

/// Recognizer backed by the resident `kiku-worker` process. The model is loaded once at
/// [`SpeechRecognizer::initialize`]; each recognition streams the buffer and waits for `flushed`.
pub struct WhisperRecognizer {
    options: WhisperWorkerOptions,
    link: Link,
    session_id: Uuid,
    seq: i64,
    initialized: bool,
    fault: Option<SpeechError>,
}

impl WhisperRecognizer {
    pub fn new(options: WhisperWorkerOptions) -> Self {
        Self { options, link: Link::None, session_id: Uuid::nil(), seq: 0, initialized: false, fault: None }
    }

    /// A recognizer over an existing line channel (tests, or a worker launched elsewhere).
    pub fn with_channel(channel: JsonLinesChannel) -> Self {
        Self { link: Link::Channel(channel), ..Self::new(WhisperWorkerOptions::default()) }
    }

    fn next_seq(&mut self) -> i64 {
        self.seq += 1;
        self.seq
    }

    fn sid(&self) -> String {
        self.session_id.to_string()
    }

    pub fn stderr_tail(&self) -> String {
        match &self.link {
            Link::Process(p) => p.stderr_tail(),
            _ => String::new(),
        }
    }

    async fn send(&mut self, message: &ProtocolMessage) -> Result<(), SpeechError> {
        let line = protocol::serialize(message);
        let channel = self.link.channel().ok_or_else(not_started)?;
        channel.send(&line).await.map_err(|_| worker_exited())
    }

    /// Next valid protocol message; malformed lines are logged and skipped.
    async fn recv(&mut self) -> Option<ProtocolMessage> {
        let channel = self.link.channel()?;
        loop {
            let line = channel.recv().await?;
            match protocol::parse(&line) {
                Ok(m) => return Some(m),
                Err(e) => tracing::warn!(code = %e.code, "ignoring malformed worker stdout line"),
            }
        }
    }

    fn fail(&mut self, error: SpeechError) -> SpeechError {
        tracing::warn!(code = %error.code, message = %error.message, "speech worker error");
        self.fault = Some(error.clone());
        error
    }

    async fn wait_ready(&mut self) -> Result<f64, SpeechError> {
        loop {
            match self.recv().await {
                None => return Err(self.fail(worker_exited())),
                Some(m) if m.kind == types::READY => return Ok(m.model_load_ms.unwrap_or(0.0)),
                Some(m) if m.kind == types::ERROR => return Err(self.fail(worker_error(&m))),
                Some(_) => {}
            }
        }
    }

    fn to_update(&self, m: &ProtocolMessage, kind: TranscriptUpdateKind) -> TranscriptUpdate {
        TranscriptUpdate {
            session_id: self.session_id,
            kind,
            start: seconds(m.start.unwrap_or(0.0)),
            end: seconds(m.end.unwrap_or(0.0)),
            text: m.text.clone().unwrap_or_default(),
            confidence: m.confidence,
            sequence: m.seq,
        }
    }
}

fn not_started() -> SpeechError {
    SpeechError::new("not_started", "Worker 尚未启动。")
}

fn worker_exited() -> SpeechError {
    SpeechError::new("worker_exited", "Worker 意外退出。")
}

fn worker_error(m: &ProtocolMessage) -> SpeechError {
    SpeechError::new(
        m.code.clone().unwrap_or_else(|| "error".into()),
        m.message.clone().unwrap_or_else(|| "Worker 错误。".into()),
    )
}

#[async_trait]
impl SpeechRecognizer for WhisperRecognizer {
    async fn initialize(&mut self, options: &SpeechOptions) -> Result<(), SpeechError> {
        if self.initialized {
            return Err(SpeechError::new("already_initialized", "识别器已初始化。"));
        }
        if !matches!(options.language.as_str(), "ja" | "zh") {
            return Err(SpeechError::new("invalid_language", "识别语言必须为 ja 或 zh。"));
        }
        self.initialized = true;
        self.session_id = Uuid::new_v4();

        if matches!(self.link, Link::None) {
            if !self.options.has_executable() {
                let shown = self.options.worker_executable.as_deref().map(|p| p.display().to_string()).unwrap_or_default();
                return Err(SpeechError::new("worker_missing", format!("找不到语音识别程序 {EXE_NAME}：{shown}")));
            }
            let exe = self.options.worker_executable.clone().unwrap_or_default();
            let mut args = Vec::new();
            if let Some(dir) = &self.options.model_directory {
                args.push("--model-dir".to_string());
                args.push(dir.display().to_string());
            }
            let process = WorkerProcess::spawn(&exe, &args, "kiku-worker")
                .map_err(|e| SpeechError::new("worker_start_failed", format!("无法启动 Worker 进程：{e}")))?;
            self.link = Link::Process(Box::new(process));
        }

        let hotwords = match options.hotwords.as_deref() {
            Some(h) if !h.is_empty() => Some(kiku_core::hotwords::normalize(h).map_err(|e| SpeechError::new("invalid_hotwords", e))?),
            _ => None,
        };
        let seq = self.next_seq();
        let init = ProtocolMessage {
            model: Some(options.model.clone()),
            device: Some(options.device.clone()),
            compute_type: Some(options.compute_type.clone()),
            beam_size: Some(options.beam_size),
            language: Some(options.language.clone()),
            model_cache_dir: options.model_cache_dir.clone(),
            initial_prompt: options.initial_prompt.clone().filter(|p| !p.trim().is_empty()),
            hotwords,
            ..ProtocolMessage::new(types::INITIALIZE, &self.sid(), seq)
        };
        self.send(&init).await?;

        match tokio::time::timeout(options.initialize_timeout, self.wait_ready()).await {
            Ok(Ok(load_ms)) => {
                tracing::info!(load_ms, language = %options.language, "whisper model ready");
                Ok(())
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err(self.fail(SpeechError::new(
                "timeout",
                format!("Worker 初始化/模型加载超时（>{}s）。", options.initialize_timeout.as_secs()),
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
        // Drop anything left over from an abandoned request.
        if let Some(c) = self.link.channel() {
            while c.try_recv().is_some() {}
        }

        let bytes = crate::pcm_to_le_bytes(pcm);
        let sid = self.sid();
        for chunk in bytes.chunks(protocol::MAX_AUDIO_BYTES) {
            let seq = self.next_seq();
            let message = protocol::create_audio(&sid, seq, chunk)?;
            if let Err(e) = self.send(&message).await {
                return Err(self.fail(e));
            }
        }
        let seq = self.next_seq();
        if let Err(e) = self.send(&ProtocolMessage::new(types::FLUSH, &sid, seq)).await {
            return Err(self.fail(e));
        }

        let mut updates = Vec::new();
        loop {
            match self.recv().await {
                None => return Err(self.fail(worker_exited())),
                Some(m) => match m.kind.as_str() {
                    types::PARTIAL => updates.push(self.to_update(&m, TranscriptUpdateKind::Partial)),
                    types::FINAL_CANDIDATE => updates.push(self.to_update(&m, TranscriptUpdateKind::FinalCandidate)),
                    types::FLUSHED => return Ok(updates),
                    types::ERROR => return Err(self.fail(worker_error(&m))),
                    _ => {}
                },
            }
        }
    }

    async fn shutdown(&mut self) {
        if self.initialized && self.fault.is_none() {
            let seq = self.next_seq();
            let _ = self.send(&ProtocolMessage::new(types::SHUTDOWN, &self.sid(), seq)).await;
        }
        let timeout = self.options.shutdown_timeout;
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

    /// A fake worker on a duplex pipe: answers `initialize` with `ready` and every `flush` with one
    /// final candidate echoing the number of audio frames received since the previous flush.
    fn fake_worker(fail_init: bool) -> JsonLinesChannel {
        let (client, server) = tokio::io::duplex(1 << 20);
        let (client_r, client_w) = tokio::io::split(client);
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(server);
            let mut lines = BufReader::new(r).lines();
            let mut frames = 0i64;
            let mut seq = 0;
            while let Ok(Some(line)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&line).unwrap();
                let sid = m["sessionId"].as_str().unwrap().to_string();
                let mut out = Vec::new();
                match m["type"].as_str().unwrap() {
                    "initialize" if fail_init => out.push(json!({"type":"error","sessionId":sid,"code":"model_not_found","message":"x"})),
                    "initialize" => out.push(json!({"type":"ready","sessionId":sid,"modelLoadMs":1.5})),
                    "audio" => frames += m["frames"].as_i64().unwrap(),
                    "flush" => {
                        out.push(json!({"type":"partial","sessionId":sid,"start":0.0,"end":1.0,"text":"p"}));
                        out.push(json!({"type":"final_candidate","sessionId":sid,"start":0.0,"end":1.0,"text":format!("{frames}"),"confidence":0.5}));
                        out.push(json!({"type":"flushed","sessionId":sid,"count":1}));
                        frames = 0;
                    }
                    "shutdown" => break,
                    _ => {}
                }
                for mut o in out {
                    seq += 1;
                    o["v"] = json!(1);
                    o["seq"] = json!(seq);
                    w.write_all(format!("{o}\n").as_bytes()).await.unwrap();
                }
            }
        });
        JsonLinesChannel::new(client_r, client_w, 16)
    }

    fn ja() -> SpeechOptions {
        SpeechOptions::default()
    }

    #[tokio::test]
    async fn initialize_then_recognize_streams_audio_in_bounded_messages() {
        let mut r = WhisperRecognizer::with_channel(fake_worker(false));
        r.initialize(&ja()).await.unwrap();
        // 25 s of audio crosses the 10 s per-message limit twice.
        let pcm = vec![1i16; 16_000 * 25];
        let updates = r.recognize(&pcm).await.unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(crate::final_text(&updates), "400000");
        assert_eq!(updates[1].confidence, Some(0.5));
        assert_eq!(crate::final_text(&r.recognize(&[0; 320]).await.unwrap()), "320");
        r.shutdown().await;
        assert_eq!(r.recognize(&[0; 320]).await.unwrap_err().code, "disposed");
    }

    #[tokio::test]
    async fn worker_error_at_initialize_is_reported() {
        let mut r = WhisperRecognizer::with_channel(fake_worker(true));
        assert_eq!(r.initialize(&ja()).await.unwrap_err().code, "model_not_found");
        assert_eq!(r.recognize(&[0; 320]).await.unwrap_err().code, "model_not_found");
    }

    #[tokio::test]
    async fn invalid_language_and_missing_exe_fail_fast() {
        let mut r = WhisperRecognizer::new(WhisperWorkerOptions::default());
        let en = SpeechOptions { language: "en".into(), ..ja() };
        assert_eq!(r.initialize(&en).await.unwrap_err().code, "invalid_language");
        assert_eq!(r.initialize(&ja()).await.unwrap_err().code, "worker_missing");
    }

    #[test]
    fn model_resolution_matches_the_worker() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ggml-small.bin"), b"x").unwrap();
        assert_eq!(resolve_model(Some(dir.path()), "small"), Some(dir.path().join("ggml-small.bin")));
        std::fs::write(dir.path().join("ggml-small-q8_0.bin"), b"x").unwrap();
        assert_eq!(resolve_model(Some(dir.path()), "Systran/faster-whisper-small"), Some(dir.path().join("ggml-small-q8_0.bin")));
        assert_eq!(resolve_model(Some(dir.path()), "medium"), None);
        assert_eq!(canonical_size(r"D:\m\faster-whisper-large-v3-turbo\"), "large-v3-turbo");
        assert_eq!(canonical_size("Custom"), "custom");
    }

    /// The real worker and model from the repo (`KIKU_REAL_WORKER=1`).
    #[tokio::test]
    async fn real_worker_round_trip() {
        if std::env::var("KIKU_REAL_WORKER").is_err() {
            return;
        }
        let base = Path::new(env!("CARGO_MANIFEST_DIR"));
        let options = WhisperWorkerOptions {
            worker_executable: locate_executable(base),
            model_directory: locate_model_directory(base),
            ..Default::default()
        };
        let mut r = WhisperRecognizer::new(options);
        r.initialize(&ja()).await.unwrap();
        let updates = r.recognize(&vec![0i16; 16_000 * 2]).await.unwrap();
        println!("silence -> {:?}", crate::final_text(&updates));
        r.shutdown().await;
    }
}
