//! The `kiku-worker` JSON Lines protocol v1 (must match `crates/kiku-worker/src/main.rs`).

use crate::SpeechError;
use base64::Engine as _;
use serde::{Deserialize, Serialize};

pub const VERSION: i32 = 1;

/// Max PCM bytes per audio message: 10 s of 16 kHz mono int16.
pub const MAX_AUDIO_BYTES: usize = 16_000 * 2 * 10;

pub mod types {
    pub const INITIALIZE: &str = "initialize";
    pub const AUDIO: &str = "audio";
    pub const FLUSH: &str = "flush";
    pub const SHUTDOWN: &str = "shutdown";
    pub const READY: &str = "ready";
    pub const PARTIAL: &str = "partial";
    pub const FINAL_CANDIDATE: &str = "final_candidate";
    pub const FLUSHED: &str = "flushed";
    pub const ERROR: &str = "error";
}

/// One flat message covering every type; unused fields are omitted on the wire.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolMessage {
    #[serde(default)]
    pub v: i32,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub seq: i64,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compute_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beam_size: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_cache_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotwords: Option<Vec<String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_load_ms: Option<f64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub pcm: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<i64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
}

impl ProtocolMessage {
    pub fn new(kind: &str, session_id: &str, seq: i64) -> Self {
        Self { v: VERSION, kind: kind.into(), session_id: session_id.into(), seq, ..Default::default() }
    }
}

pub fn serialize(message: &ProtocolMessage) -> String {
    serde_json::to_string(message).expect("protocol messages always serialize")
}

/// Parses and validates one worker stdout line.
pub fn parse(line: &str) -> Result<ProtocolMessage, SpeechError> {
    let message: ProtocolMessage = serde_json::from_str(line)
        .map_err(|e| SpeechError::new("invalid_json", format!("无法解析 JSON: {e}")))?;
    if message.v != VERSION {
        return Err(SpeechError::new("version_mismatch", format!("协议版本不匹配: {}", message.v)));
    }
    if message.kind.is_empty() {
        return Err(SpeechError::new("missing_field", "缺少 type。"));
    }
    if message.session_id.is_empty() {
        return Err(SpeechError::new("missing_field", "缺少 sessionId。"));
    }
    Ok(message)
}

/// A validated audio message from raw little-endian int16 PCM.
pub fn create_audio(session_id: &str, seq: i64, pcm: &[u8]) -> Result<ProtocolMessage, SpeechError> {
    if pcm.is_empty() || !pcm.len().is_multiple_of(2) {
        return Err(SpeechError::new("invalid_pcm", "PCM 长度非法（必须为 int16 的整数倍且非空）。"));
    }
    if pcm.len() > MAX_AUDIO_BYTES {
        return Err(SpeechError::new(
            "message_too_large",
            format!("音频消息过大: {} > {MAX_AUDIO_BYTES}", pcm.len()),
        ));
    }
    Ok(ProtocolMessage {
        pcm: Some(base64::engine::general_purpose::STANDARD.encode(pcm)),
        frames: Some((pcm.len() / 2) as i64),
        ..ProtocolMessage::new(types::AUDIO, session_id, seq)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_only_set_fields_in_wire_names() {
        let m = ProtocolMessage {
            beam_size: Some(2),
            model_cache_dir: Some("C:\\m".into()),
            ..ProtocolMessage::new(types::INITIALIZE, "s", 1)
        };
        assert_eq!(
            serialize(&m),
            r#"{"v":1,"type":"initialize","sessionId":"s","seq":1,"beamSize":2,"modelCacheDir":"C:\\m"}"#
        );
    }

    #[test]
    fn parses_worker_output_and_rejects_bad_envelopes() {
        let m = parse(r#"{"type":"final_candidate","sessionId":"s","start":0.0,"end":1.5,"text":"はい","confidence":0.9,"v":1,"seq":3}"#).unwrap();
        assert_eq!((m.kind.as_str(), m.seq, m.text.as_deref(), m.end), ("final_candidate", 3, Some("はい"), Some(1.5)));
        assert_eq!(parse("{x").unwrap_err().code, "invalid_json");
        assert_eq!(parse(r#"{"v":2,"type":"ready","sessionId":"s","seq":1}"#).unwrap_err().code, "version_mismatch");
        // The worker reports pre-initialize parse errors with an empty sessionId.
        assert_eq!(parse(r#"{"v":1,"type":"error","sessionId":"","seq":0}"#).unwrap_err().code, "missing_field");
    }

    #[test]
    fn audio_validation() {
        assert_eq!(create_audio("s", 1, &[]).unwrap_err().code, "invalid_pcm");
        assert_eq!(create_audio("s", 1, &[0]).unwrap_err().code, "invalid_pcm");
        assert_eq!(create_audio("s", 1, &vec![0; MAX_AUDIO_BYTES + 2]).unwrap_err().code, "message_too_large");
        let m = create_audio("s", 1, &[0, 0, 0, 0]).unwrap();
        assert_eq!((m.pcm.as_deref(), m.frames), (Some("AAAAAA=="), Some(2)));
    }
}
