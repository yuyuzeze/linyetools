//! Text-to-speech for the TTS feature (configured and testable now; later features use it).
//!
//! * `openai-speech`: `POST {base}/audio/speech` `{model, input, voice, response_format:"wav"}` →
//!   audio bytes.
//! * `azure-tts`: Azure AI Speech `POST …/cognitiveservices/v1`, SSML
//!   (`<speak><voice name>…`), `X-Microsoft-OutputFormat: riff-24khz-16bit-mono-pcm` → WAV bytes
//!   (no model field). See [`crate::azure`].
//! * `dashscope-tts`: `POST {host}/api/v1/services/aigc/multimodal-generation/generation`
//!   `{model, input:{text, voice}}` → `output.audio.url` (a pre-signed link, valid for 24 h),
//!   downloaded without the API key; `output.audio.data` (base64) is used when present instead.

use crate::chat::{with_retries, ApiError, ChatClient, KeySource, SharedSettings, TtsProtocol};
use base64::Engine as _;
use kiku_core::TranslationErrorCode;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Long enough for a paragraph; the services have their own (larger) limits.
pub const MAX_TTS_CHARS: usize = 2000;
pub const MAX_AUDIO_BYTES: usize = 32 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 64 * 1024 * 1024 / 2;

#[derive(Debug, Clone, PartialEq)]
pub struct SynthesizedAudio {
    pub bytes: Vec<u8>,
    /// `audio/wav`, `audio/mpeg`, ...
    pub mime: String,
    pub latency: Duration,
}

/// The JSON body for a JSON protocol (Azure takes SSML: [`tts_request`]).
pub fn tts_body(protocol: TtsProtocol, model: &str, text: &str, voice: &str) -> serde_json::Value {
    match protocol {
        TtsProtocol::OpenAiSpeech => json!({ "model": model, "input": text, "voice": voice, "response_format": "wav" }),
        TtsProtocol::DashScopeTts => json!({ "model": model, "input": { "text": text, "voice": voice } }),
        TtsProtocol::AzureTts => json!({ "ssml": crate::azure::ssml(text, voice) }),
    }
}

/// Content type, body and extra headers of one synthesis request.
pub fn tts_request(protocol: TtsProtocol, model: &str, text: &str, voice: &str) -> (&'static str, Vec<u8>, Vec<(&'static str, &'static str)>) {
    match protocol {
        TtsProtocol::AzureTts => (
            "application/ssml+xml",
            crate::azure::ssml(text, voice).into_bytes(),
            vec![("X-Microsoft-OutputFormat", crate::azure::TTS_OUTPUT_FORMAT), ("User-Agent", crate::azure::USER_AGENT)],
        ),
        _ => ("application/json; charset=utf-8", tts_body(protocol, model, text, voice).to_string().into_bytes(), Vec::new()),
    }
}

/// Where a DashScope reply keeps the audio.
#[derive(Debug, Clone, PartialEq)]
pub enum DashScopeAudio {
    Url(String),
    Data(Vec<u8>),
}

pub fn parse_dashscope_reply(body: &[u8]) -> Result<DashScopeAudio, ApiError> {
    let invalid = |m: &str| ApiError::new(TranslationErrorCode::InvalidResponse, m);
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| invalid("响应不是有效 JSON。"))?;
    let audio = v.pointer("/output/audio").ok_or_else(|| invalid("响应结构无效。"))?;
    if let Some(data) = audio.get("data").and_then(|d| d.as_str()).filter(|d| !d.is_empty()) {
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| invalid("音频数据无效。"))?;
        return Ok(DashScopeAudio::Data(bytes));
    }
    audio
        .get("url")
        .and_then(|u| u.as_str())
        .filter(|u| !u.is_empty())
        .map(|u| DashScopeAudio::Url(secure_result_url(u)))
        .ok_or_else(|| invalid("响应中没有音频。"))
}

/// DashScope hands out its OSS result links as `http://…aliyuncs.com/…`. The same signed link
/// works over HTTPS (the signature does not cover the scheme), so Alibaba Cloud hosts are
/// upgraded; any other plain-HTTP link is left as is and refused by the download.
fn secure_result_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut u)
            if u.scheme() == "http"
                && u.host_str().is_some_and(|h| h == "aliyuncs.com" || h.ends_with(".aliyuncs.com")) =>
        {
            let _ = u.set_scheme("https");
            u.to_string()
        }
        _ => url.to_string(),
    }
}

/// A best guess of the audio type from the bytes, then the header.
pub fn audio_mime(bytes: &[u8], content_type: Option<&str>) -> String {
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        "audio/wav".into()
    } else if bytes.starts_with(b"ID3") || bytes.first() == Some(&0xFF) {
        "audio/mpeg".into()
    } else if bytes.starts_with(b"OggS") {
        "audio/ogg".into()
    } else {
        content_type.filter(|c| c.starts_with("audio/")).map(|c| c.split(';').next().unwrap_or(c).trim().to_string()).unwrap_or_else(|| "audio/wav".into())
    }
}

pub struct TtsClient {
    client: ChatClient,
}

impl TtsClient {
    pub fn new(settings: SharedSettings, keys: Arc<dyn KeySource>) -> Self {
        Self { client: ChatClient::new(settings, keys) }
    }

    /// Synthesizes `text` with the feature's model and voice (retrying transient failures).
    pub async fn synthesize(&self, text: &str) -> Result<SynthesizedAudio, ApiError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ApiError::new(TranslationErrorCode::BadRequest, "没有要合成的文字。"));
        }
        if text.chars().count() > MAX_TTS_CHARS {
            return Err(ApiError::new(TranslationErrorCode::InputTooLong, "文字过长。"));
        }
        let (protocol, model, voice, timeout, retries) = {
            let s = self.client.settings().read().unwrap();
            (s.tts_protocol, s.model.trim().to_string(), s.voice.trim().to_string(), s.asr_timeout(), s.effective_max_retries())
        };
        if protocol.needs_model() && model.is_empty() {
            return Err(ApiError::new(TranslationErrorCode::InvalidConfig, "语音合成 Model 未配置。"));
        }
        if voice.is_empty() {
            return Err(ApiError::new(TranslationErrorCode::InvalidConfig, "语音合成音色未配置。"));
        }
        self.client.validated_endpoint()?;
        let (content_type, body, headers) = tts_request(protocol, &model, text, &voice);
        let started = Instant::now();
        let audio = with_retries(retries, Duration::from_secs(1), Duration::from_secs(30), "tts", |_| async {
            let cap = if protocol == TtsProtocol::DashScopeTts { MAX_JSON_BYTES } else { MAX_AUDIO_BYTES };
            let reply = self.client.post_endpoint_with(content_type, body.clone(), timeout, cap, &[], &headers).await?;
            match protocol {
                TtsProtocol::DashScopeTts => match parse_dashscope_reply(&reply.body)? {
                    DashScopeAudio::Data(bytes) => Ok((bytes, None)),
                    DashScopeAudio::Url(url) => {
                        let file = self.client.download(&url, timeout, MAX_AUDIO_BYTES).await?;
                        Ok((file.body, file.content_type))
                    }
                },
                _ => Ok((reply.body, reply.content_type)),
            }
        })
        .await?;
        let (bytes, content_type) = audio;
        if bytes.len() < 16 {
            return Err(ApiError::new(TranslationErrorCode::InvalidResponse, "返回的音频为空。"));
        }
        let mime = audio_mime(&bytes, content_type.as_deref());
        Ok(SynthesizedAudio { bytes, mime, latency: started.elapsed() })
    }
}

/// Synthesizes a short fixed phrase in the UI language (never meeting text).
pub async fn test_tts(client: &TtsClient, ui_language: &str) -> Result<SynthesizedAudio, ApiError> {
    let phrase = match kiku_core::ui_target_language(ui_language) {
        "ja" => "これは KikuCaption の音声合成テストです。",
        "en" => "This is a KikuCaption speech synthesis test.",
        _ => "这是 KikuCaption 的语音合成测试。",
    };
    let audio = client.synthesize(phrase).await?;
    tracing::info!(ms = audio.latency.as_millis() as u64, bytes = audio.bytes.len(), "TTS test succeeded");
    Ok(audio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{ApiSettings, FnKeySource};
    use std::sync::RwLock;

    #[test]
    fn bodies_per_protocol() {
        assert_eq!(
            tts_body(TtsProtocol::OpenAiSpeech, "gpt-4o-mini-tts", "hi", "alloy"),
            json!({ "model": "gpt-4o-mini-tts", "input": "hi", "voice": "alloy", "response_format": "wav" })
        );
        assert_eq!(
            tts_body(TtsProtocol::DashScopeTts, "qwen3-tts-flash", "你好", "Cherry"),
            json!({ "model": "qwen3-tts-flash", "input": { "text": "你好", "voice": "Cherry" } })
        );
    }

    #[test]
    fn azure_requests_are_ssml_with_a_riff_format() {
        let (ct, body, headers) = tts_request(TtsProtocol::AzureTts, "", "A & B", "ja-JP-NanamiNeural");
        assert_eq!(ct, "application/ssml+xml");
        assert_eq!(
            String::from_utf8(body).unwrap(),
            "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='ja-JP'><voice name='ja-JP-NanamiNeural'>A &amp; B</voice></speak>"
        );
        assert_eq!(headers, vec![("X-Microsoft-OutputFormat", "riff-24khz-16bit-mono-pcm"), ("User-Agent", "KikuCaption")]);
        let (ct, body, headers) = tts_request(TtsProtocol::OpenAiSpeech, "m", "hi", "alloy");
        assert_eq!(ct, "application/json; charset=utf-8");
        assert!(headers.is_empty());
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap()["voice"], "alloy");
    }

    #[tokio::test]
    async fn azure_needs_no_model_but_a_voice() {
        let client = |s: ApiSettings| TtsClient::new(Arc::new(RwLock::new(s)), Arc::new(FnKeySource::new(|| Ok("k".to_string()))));
        let base = ApiSettings { endpoint: "http://eastus.tts.speech.microsoft.com/cognitiveservices/v1".into(), tts_protocol: TtsProtocol::AzureTts, voice: "en-US-AvaNeural".into(), ..ApiSettings::default() };
        // No model is fine: the request gets as far as the endpoint check.
        assert!(client(base.clone()).synthesize("hi").await.unwrap_err().message.contains("HTTPS"));
        let no_voice = ApiSettings { voice: String::new(), ..base };
        assert_eq!(client(no_voice).synthesize("hi").await.unwrap_err().code, TranslationErrorCode::InvalidConfig);
    }

    #[test]
    fn dashscope_replies() {
        let url = br#"{"output":{"finish_reason":"stop","audio":{"url":"https://oss.example/a.wav?Expires=1","data":"","id":"x","expires_at":1}},"request_id":"r"}"#;
        assert_eq!(parse_dashscope_reply(url).unwrap(), DashScopeAudio::Url("https://oss.example/a.wav?Expires=1".into()));
        let http = br#"{"output":{"audio":{"url":"http://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/a.wav?Expires=1&Signature=x%2B","data":""}}}"#;
        assert!(matches!(
            parse_dashscope_reply(http).unwrap(),
            DashScopeAudio::Url(u) if u == "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/a.wav?Expires=1&Signature=x%2B"
        ));
        let other = br#"{"output":{"audio":{"url":"http://evil-aliyuncs.com.example/a.wav","data":""}}}"#;
        assert!(matches!(parse_dashscope_reply(other).unwrap(), DashScopeAudio::Url(u) if u.starts_with("http://")));
        let data = br#"{"output":{"audio":{"url":"","data":"UklGRg=="}}}"#;
        assert_eq!(parse_dashscope_reply(data).unwrap(), DashScopeAudio::Data(b"RIFF".to_vec()));
        assert!(parse_dashscope_reply(br#"{"output":{"audio":{}}}"#).is_err());
        assert!(parse_dashscope_reply(b"<html>").is_err());
    }

    #[test]
    fn mime_detection() {
        assert_eq!(audio_mime(b"RIFF\0\0\0\0WAVEfmt ", None), "audio/wav");
        assert_eq!(audio_mime(b"ID3\x04", None), "audio/mpeg");
        assert_eq!(audio_mime(b"OggS", None), "audio/ogg");
        assert_eq!(audio_mime(b"\0\0", Some("audio/flac; x=1")), "audio/flac");
        assert_eq!(audio_mime(b"\0\0", Some("application/json")), "audio/wav");
    }

    #[tokio::test]
    async fn configuration_is_checked_before_sending() {
        let client = |s: ApiSettings| TtsClient::new(Arc::new(RwLock::new(s)), Arc::new(FnKeySource::new(|| Ok("k".to_string()))));
        let base = ApiSettings { endpoint: "https://x.example/v1/audio/speech".into(), model: "m".into(), voice: "alloy".into(), ..ApiSettings::default() };
        assert_eq!(client(base.clone()).synthesize(" ").await.unwrap_err().code, TranslationErrorCode::BadRequest);
        assert_eq!(client(base.clone()).synthesize(&"x".repeat(MAX_TTS_CHARS + 1)).await.unwrap_err().code, TranslationErrorCode::InputTooLong);
        let no_model = ApiSettings { model: String::new(), ..base.clone() };
        assert_eq!(client(no_model).synthesize("hi").await.unwrap_err().code, TranslationErrorCode::InvalidConfig);
        let no_voice = ApiSettings { voice: String::new(), ..base.clone() };
        assert_eq!(client(no_voice).synthesize("hi").await.unwrap_err().code, TranslationErrorCode::InvalidConfig);
        let http = ApiSettings { endpoint: "http://x.example".into(), ..base };
        assert!(client(http).synthesize("hi").await.unwrap_err().message.contains("HTTPS"));
    }
}
