//! KikuCaption resident speech worker (Rust). Drop-in replacement for `python/whisper_worker`.
//!
//! Protocol v1, JSON Lines (PROJECT.md 8.3, 13):
//! * stdin  (C# -> worker): `initialize`, `audio`, `flush`, `shutdown`
//! * stdout (worker -> C#): `ready`, `partial`, `final_candidate`, `flushed`, `error`
//! * Only protocol messages go to stdout; diagnostics go to stderr (never caption text, prompts or
//!   hotwords — counts only).
//! * Input is untrusted: version, required fields, Base64, PCM length and message size are all
//!   validated, and every failure becomes a structured `error` message.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use base64::Engine as _;
use kiku_asr::{Recognizer, RecognizerConfig, pcm16le_to_f32, resolve_model};
use serde_json::{Map, Value, json};

const PROTOCOL_VERSION: i64 = 1;
/// Max PCM bytes per audio message: 10 s of 16 kHz mono int16.
const MAX_AUDIO_BYTES: usize = 16_000 * 2 * 10;
/// Hard cap on the whole buffered utterance (the C# side bounds utterances far below this).
const MAX_BUFFER_BYTES: usize = 16_000 * 2 * 120;
const MODEL_DIR_NAME: &str = "whisper-cpp";

#[derive(Debug)]
struct ProtocolError {
    code: &'static str,
    message: String,
}

impl ProtocolError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

struct Envelope {
    kind: String,
    session_id: String,
    seq: i64,
    body: Map<String, Value>,
}

fn parse_line(line: &str) -> Result<Envelope, ProtocolError> {
    let value: Value = serde_json::from_str(line)
        .map_err(|e| ProtocolError::new("invalid_json", format!("无法解析 JSON: {e}")))?;
    let Value::Object(body) = value else {
        return Err(ProtocolError::new("invalid_message", "消息必须是 JSON 对象。"));
    };

    let version = body.get("v");
    if version.and_then(Value::as_i64) != Some(PROTOCOL_VERSION) {
        let shown = version.map_or_else(|| "None".to_string(), Value::to_string);
        return Err(ProtocolError::new("version_mismatch", format!("协议版本不匹配: {shown}")));
    }

    let kind = body.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
    if !matches!(kind.as_str(), "initialize" | "audio" | "flush" | "shutdown") {
        let shown = body.get("type").map_or_else(|| "None".to_string(), Value::to_string);
        return Err(ProtocolError::new("unknown_type", format!("未知消息类型: {shown}")));
    }

    let session_id = match body.get("sessionId").and_then(Value::as_str) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => return Err(ProtocolError::new("missing_field", "缺少 sessionId。")),
    };
    let Some(seq) = body.get("seq").and_then(Value::as_i64) else {
        return Err(ProtocolError::new("missing_field", "缺少 seq。"));
    };

    Ok(Envelope { kind, session_id, seq, body })
}

fn decode_audio(body: &Map<String, Value>) -> Result<Vec<u8>, ProtocolError> {
    let pcm_b64 = match body.get("pcm").and_then(Value::as_str) {
        Some(s) if !s.is_empty() => s,
        _ => return Err(ProtocolError::new("missing_field", "audio 缺少 pcm。")),
    };
    let pcm = base64::engine::general_purpose::STANDARD
        .decode(pcm_b64)
        .map_err(|e| ProtocolError::new("invalid_base64", format!("Base64 解码失败: {e}")))?;

    if pcm.is_empty() {
        return Err(ProtocolError::new("invalid_pcm", "PCM 为空。"));
    }
    if pcm.len() % 2 != 0 {
        return Err(ProtocolError::new("invalid_pcm", "PCM 长度不是 int16 的整数倍。"));
    }
    if pcm.len() > MAX_AUDIO_BYTES {
        return Err(ProtocolError::new(
            "message_too_large",
            format!("音频消息过大: {} > {MAX_AUDIO_BYTES}", pcm.len()),
        ));
    }
    if let Some(frames) = body.get("frames").and_then(Value::as_i64) {
        if frames != (pcm.len() / 2) as i64 {
            return Err(ProtocolError::new("invalid_pcm", "frames 与 PCM 长度不一致。"));
        }
    }
    Ok(pcm)
}

struct Output<W: Write> {
    out: W,
    seq: i64,
}

impl<W: Write> Output<W> {
    fn send(&mut self, mut msg: Value) {
        self.seq += 1;
        msg["v"] = json!(PROTOCOL_VERSION);
        msg["seq"] = json!(self.seq);
        // One compact line per message; flush so the C# reader sees it immediately.
        let _ = writeln!(self.out, "{msg}");
        let _ = self.out.flush();
    }

    fn error(&mut self, session_id: &str, seq: i64, code: &str, message: &str) {
        // Errors echo the request's seq (not the output counter), matching the Python worker.
        let msg = json!({
            "v": PROTOCOL_VERSION, "type": "error", "sessionId": session_id, "seq": seq,
            "code": code, "message": message,
        });
        let _ = writeln!(self.out, "{msg}");
        let _ = self.out.flush();
    }
}

struct Session {
    recognizer: Recognizer,
    language: String,
    session_id: String,
    buffer: Vec<u8>,
}

struct Args {
    model_dir: Option<PathBuf>,
}

fn parse_args() -> Args {
    let mut args = std::env::args().skip(1);
    let mut model_dir = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            // `--download-root` is what the C# host already passes to the Python worker.
            "--model-dir" | "--download-root" => model_dir = args.next().map(PathBuf::from),
            "--version" => {
                println!("kiku-worker {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            // Load-only self check used by the host after a model download: exit 0 when whisper.cpp
            // can load the file, 2 when it cannot (bad/corrupt/unsupported model), 64 on bad usage.
            "--check-model" => std::process::exit(match args.next() {
                Some(path) => check_model(Path::new(&path)),
                None => 64,
            }),
            _ => {}
        }
    }
    Args { model_dir }
}

/// Candidate directories holding `ggml-*.bin`, most specific first.
fn model_dirs(explicit: &[Option<&Path>]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in explicit.iter().flatten() {
        dirs.push(dir.to_path_buf());
        dirs.push(dir.join(MODEL_DIR_NAME));
        if let Some(parent) = dir.parent() {
            dirs.push(parent.join(MODEL_DIR_NAME)); // models/whisper -> models/whisper-cpp
        }
    }
    // Walk up from the executable looking for models/whisper-cpp (dev tree and published layout).
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().skip(1).take(8) {
            dirs.push(ancestor.join("models").join(MODEL_DIR_NAME));
        }
    }
    dirs
}

fn handle_initialize(
    env: &Envelope,
    args: &Args,
    out: &mut Output<impl Write>,
) -> Result<Session, ProtocolError> {
    let body = &env.body;
    let language = body.get("language").and_then(Value::as_str).unwrap_or_default();
    if !matches!(language, "ja" | "zh") {
        return Err(ProtocolError::new("invalid_language", "language 必须为 ja 或 zh。"));
    }

    let model = body.get("model").and_then(Value::as_str).unwrap_or("small").to_string();
    let device = body.get("device").and_then(Value::as_str).unwrap_or("cpu").to_string();
    let compute_type = body.get("computeType").and_then(Value::as_str).unwrap_or("int8").to_string();
    let beam_size = body.get("beamSize").and_then(Value::as_u64).unwrap_or(1).clamp(1, 16) as u32;
    let threads = body.get("threads").and_then(Value::as_u64).unwrap_or(0).min(64) as u32;
    let cache_dir = body.get("modelCacheDir").and_then(Value::as_str).map(PathBuf::from);
    let initial_prompt = body.get("initialPrompt").and_then(Value::as_str).map(str::to_string);
    let hotwords: Vec<String> = body
        .get("hotwords")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();

    let dirs = model_dirs(&[args.model_dir.as_deref(), cache_dir.as_deref()]);
    let model_path = dirs
        .iter()
        .find_map(|d| resolve_model(&model, Some(d)))
        .ok_or_else(|| {
            ProtocolError::new(
                "model_not_found",
                format!("找不到 whisper.cpp 模型 ggml-{model}*.bin（请放到 models/{MODEL_DIR_NAME}）。"),
            )
        })?;

    let started = Instant::now();
    let recognizer = Recognizer::load(&RecognizerConfig {
        model_path: model_path.clone(),
        beam_size,
        threads,
        use_gpu: device != "cpu",
        initial_prompt: initial_prompt.clone(),
        hotwords: hotwords.clone(),
    })
    .map_err(|e| ProtocolError::new("model_load_failed", e.to_string()))?;
    let load_ms = (started.elapsed().as_secs_f64() * 10_000.0).round() / 10.0;

    let file = model_path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    eprintln!(
        "model '{model}' ({file}) loaded in {load_ms:.0} ms (device={device}, beam={beam_size}, \
         initialPrompt={}, hotwords={})",
        if initial_prompt.is_some() { "yes" } else { "no" },
        hotwords.len()
    );

    out.send(json!({
        "type": "ready", "sessionId": env.session_id, "modelLoadMs": load_ms,
        "model": model, "device": device, "computeType": compute_type,
    }));

    Ok(Session {
        recognizer,
        language: language.to_string(),
        session_id: env.session_id.clone(),
        buffer: Vec::new(),
    })
}

fn handle_flush(session: &mut Session, sid: &str, out: &mut Output<impl Write>) {
    let audio = pcm16le_to_f32(&session.buffer);
    session.buffer.clear();

    let mut finals = Vec::new();
    if !audio.is_empty() {
        match session.recognizer.transcribe(&audio, &session.language) {
            Ok(segments) => finals = segments,
            // A single decode failure must never tear down the caption stream: the C# side owns
            // the authoritative buffer and re-sends it next cycle.
            Err(e) => eprintln!("decode skipped ({} samples): {e}", audio.len()),
        }
    }

    for seg in &finals {
        out.send(json!({
            "type": "partial", "sessionId": sid,
            "start": round3(seg.start), "end": round3(seg.end), "text": seg.text,
        }));
    }
    for seg in &finals {
        out.send(json!({
            "type": "final_candidate", "sessionId": sid,
            "start": round3(seg.start), "end": round3(seg.end), "text": seg.text,
            "confidence": seg.confidence,
        }));
    }
    out.send(json!({ "type": "flushed", "sessionId": sid, "count": finals.len() }));
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn run(input: impl BufRead, output: impl Write, args: &Args) {
    let mut out = Output { out: output, seq: 0 };
    let mut session: Option<Session> = None;

    for line in input.lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let env = match parse_line(line) {
            Ok(env) => env,
            Err(e) => {
                let sid = session.as_ref().map(|s| s.session_id.clone()).unwrap_or_default();
                out.error(&sid, 0, e.code, &e.message);
                continue;
            }
        };
        let (sid, seq) = (env.session_id.clone(), env.seq);

        let result: Result<(), ProtocolError> = match env.kind.as_str() {
            "initialize" => {
                if session.is_some() {
                    Err(ProtocolError::new("already_initialized", "Worker 已初始化。"))
                } else {
                    handle_initialize(&env, args, &mut out).map(|s| session = Some(s))
                }
            }
            "audio" => match session.as_mut() {
                None => Err(ProtocolError::new("not_initialized", "未初始化。")),
                Some(s) if s.session_id != sid => {
                    Err(ProtocolError::new("session_mismatch", "sessionId 不匹配。"))
                }
                Some(s) => decode_audio(&env.body).and_then(|pcm| {
                    if s.buffer.len() + pcm.len() > MAX_BUFFER_BYTES {
                        return Err(ProtocolError::new("buffer_full", "缓冲音频过多，请先 flush。"));
                    }
                    s.buffer.extend_from_slice(&pcm);
                    Ok(())
                }),
            },
            "flush" => match session.as_mut() {
                None => Err(ProtocolError::new("not_initialized", "未初始化。")),
                Some(s) => {
                    handle_flush(s, &sid, &mut out);
                    Ok(())
                }
            },
            "shutdown" => {
                eprintln!("shutdown requested");
                break;
            }
            _ => unreachable!("parse_line only accepts known types"),
        };

        if let Err(e) = result {
            out.error(&sid, seq, e.code, &e.message);
        }
    }
}

fn check_model(path: &Path) -> i32 {
    kiku_asr::install_logging_hooks();
    let config = RecognizerConfig {
        model_path: path.to_path_buf(),
        beam_size: 1,
        threads: 0,
        use_gpu: false,
        initial_prompt: None,
        hotwords: Vec::new(),
    };
    match Recognizer::load(&config) {
        Ok(_) => {
            println!("ok");
            0
        }
        Err(e) => {
            eprintln!("model check failed: {e}");
            2
        }
    }
}

fn main() {
    // Route whisper.cpp / ggml logging away from the console (it would otherwise flood stderr).
    kiku_asr::install_logging_hooks();
    let args = parse_args();
    eprintln!("worker started (protocol v{PROTOCOL_VERSION}, rust)");
    let stdin = io::stdin();
    let stdout = io::stdout();
    run(stdin.lock(), io::BufWriter::new(stdout.lock()), &args);
    eprintln!("worker exiting");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_lines(lines: &[&str]) -> Vec<Value> {
        let input = lines.join("\n");
        let mut buf = Vec::new();
        run(input.as_bytes(), &mut buf, &Args { model_dir: None });
        String::from_utf8(buf)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn only_error(lines: &[&str]) -> (String, i64) {
        let out = run_lines(lines);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0]["type"], "error");
        (out[0]["code"].as_str().unwrap().to_string(), out[0]["seq"].as_i64().unwrap())
    }

    #[test]
    fn rejects_bad_envelopes_with_structured_errors() {
        assert_eq!(only_error(&["{not json"]).0, "invalid_json");
        assert_eq!(only_error(&["[1,2]"]).0, "invalid_message");
        assert_eq!(only_error(&[r#"{"v":2,"type":"flush","sessionId":"s","seq":1}"#]).0, "version_mismatch");
        assert_eq!(only_error(&[r#"{"v":1,"type":"nope","sessionId":"s","seq":1}"#]).0, "unknown_type");
        assert_eq!(only_error(&[r#"{"v":1,"type":"flush","seq":1}"#]).0, "missing_field");
        assert_eq!(only_error(&[r#"{"v":1,"type":"flush","sessionId":"s"}"#]).0, "missing_field");
    }

    #[test]
    fn requires_initialize_first_and_echoes_request_seq() {
        assert_eq!(
            only_error(&[r#"{"v":1,"type":"flush","sessionId":"s","seq":7}"#]),
            ("not_initialized".to_string(), 7)
        );
        assert_eq!(
            only_error(&[r#"{"v":1,"type":"audio","sessionId":"s","seq":3,"pcm":"AAA="}"#]).0,
            "not_initialized"
        );
    }

    #[test]
    fn validates_language_before_loading_a_model() {
        assert_eq!(
            only_error(&[r#"{"v":1,"type":"initialize","sessionId":"s","seq":1,"language":"en"}"#]).0,
            "invalid_language"
        );
    }

    #[test]
    fn missing_model_is_reported_not_crashed() {
        let line = r#"{"v":1,"type":"initialize","sessionId":"s","seq":1,"language":"ja","model":"definitely-missing"}"#;
        assert_eq!(only_error(&[line]).0, "model_not_found");
    }

    #[test]
    fn shutdown_stops_reading() {
        let out = run_lines(&[
            r#"{"v":1,"type":"shutdown","sessionId":"s","seq":1}"#,
            r#"{"v":1,"type":"flush","sessionId":"s","seq":2}"#,
        ]);
        assert!(out.is_empty());
    }

    fn body(pcm: &str, frames: Option<i64>) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("pcm".into(), json!(pcm));
        if let Some(f) = frames {
            m.insert("frames".into(), json!(f));
        }
        m
    }

    #[test]
    fn audio_payload_validation() {
        let code = |b: Map<String, Value>| decode_audio(&b).unwrap_err().code;
        assert_eq!(code(Map::new()), "missing_field");
        assert_eq!(code(body("!!!", None)), "invalid_base64");
        assert_eq!(code(body("AA==", None)), "invalid_pcm"); // 1 byte
        assert_eq!(code(body("AAAA", Some(5))), "invalid_pcm"); // 3 bytes -> odd
        assert_eq!(code(body("AAAAAA==", Some(3))), "invalid_pcm"); // 4 bytes = 2 frames
        let big = base64::engine::general_purpose::STANDARD.encode(vec![0u8; MAX_AUDIO_BYTES + 2]);
        assert_eq!(code(body(&big, None)), "message_too_large");
        assert_eq!(decode_audio(&body("AAAAAA==", Some(2))).unwrap().len(), 4);
    }
}
