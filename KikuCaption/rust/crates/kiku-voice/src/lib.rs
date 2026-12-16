//! Push-to-talk speech translation (按键同传).
//!
//! Hold a hotkey, speak, release: the microphone audio (with a short pre-roll) goes to a cloud
//! engine that returns translated speech, which plays into a virtual microphone (VB-CABLE
//! "CABLE Input") so a meeting app picks it up from "CABLE Output". Three engines:
//!
//! * [`livetranslate::LiveTranslate`]: DashScope `qwen3.5-livetranslate-flash-realtime` (manual
//!   commit) or `qwen3.8-livetranslate-flash-realtime` (`session.finish`) over WebSocket.
//! * [`pipeline::Pipeline`]: speech recognition → chat translation → TTS with the existing
//!   kiku-ai clients, for providers without a live-translation model.
//! * [`azure::AzureTranslate`]: Azure AI Speech native speech translation through the Speech
//!   SDK's C API (bundled `tools/azure-speech`, loaded at run time). Azure has no pipeline
//!   fallback: without the SDK the feature reports the component as missing.
//!
//! When the key is not held, optional passthrough sends the real microphone to the same output
//! ([`passthrough`]). This crate knows nothing about the app's settings file: the app maps its
//! settings into [`VoiceOptions`].

pub mod azure;
pub mod engine;
pub mod livetranslate;
pub mod passthrough;
pub mod pipeline;
pub mod preroll;
pub mod session;
pub mod wav;

use serde::Serialize;
use std::time::Duration;

pub use engine::{AudioIn, EngineEvent, EngineOutcome, VoiceEngine};
pub use kiku_audio::render::RenderTarget;
pub use session::{play_once, Command, EventSink, Io, MeetingLanguage, Session, SessionHandle};

/// Microphone capture rate (what engines receive).
pub const MIC_RATE: u32 = 16_000;
/// Playback rate (the live-translation models return 24 kHz PCM; other audio is resampled).
pub const OUTPUT_RATE: u32 = 24_000;

/// Everything a running session needs, resolved by the app (device ids already looked up).
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceOptions {
    /// `auto` or a language code.
    pub source_language: String,
    /// `auto` (resolved per utterance) or a language code. Empty becomes `en` in [`Self::normalized`].
    pub target_language: String,
    /// `None` = the default communications microphone.
    pub microphone_device_id: Option<String>,
    /// The render endpoint translated speech goes to (CABLE Input). `None` = the default speakers
    /// (only for tests / "monitor only"; the app refuses to start without a CABLE device).
    pub output_device_id: Option<String>,
    /// Display name of the output (status).
    pub output_device_name: Option<String>,
    /// A second render endpoint to hear yourself; `None` = no monitor.
    pub monitor_device_id: Option<String>,
    pub monitor_volume: f32,
    /// Monitor muted at start (e.g. while captions run).
    pub monitor_muted: bool,
    /// Real microphone → output while the key is not held.
    pub passthrough: bool,
    pub pre_roll_ms: u32,
    /// Shorter presses are treated as accidental and discarded.
    pub min_hold_ms: u32,
    /// Longer presses are released automatically.
    pub max_hold_seconds: u32,
    /// Utterances recording / translating / playing at once.
    pub max_in_flight: usize,
}

impl Default for VoiceOptions {
    fn default() -> Self {
        Self {
            source_language: "auto".into(),
            target_language: "en".into(),
            microphone_device_id: None,
            output_device_id: None,
            output_device_name: None,
            monitor_device_id: None,
            monitor_volume: 0.6,
            monitor_muted: false,
            passthrough: true,
            pre_roll_ms: 300,
            min_hold_ms: 300,
            max_hold_seconds: 60,
            max_in_flight: 2,
        }
    }
}

impl VoiceOptions {
    /// Values clamped to the ranges the settings page allows.
    pub fn normalized(mut self) -> Self {
        self.monitor_volume = if self.monitor_volume.is_finite() { self.monitor_volume.clamp(0.0, 1.0) } else { 0.6 };
        self.pre_roll_ms = self.pre_roll_ms.min(1000);
        self.min_hold_ms = self.min_hold_ms.min(2000);
        self.max_hold_seconds = self.max_hold_seconds.clamp(5, 300);
        self.max_in_flight = self.max_in_flight.clamp(1, 4);
        if self.source_language.trim().is_empty() {
            self.source_language = "auto".into();
        }
        if self.target_language.trim().is_empty() {
            self.target_language = "en".into();
        }
        self
    }

    pub fn min_hold(&self) -> Duration {
        Duration::from_millis(self.min_hold_ms as u64)
    }
    pub fn max_hold(&self) -> Duration {
        Duration::from_secs(self.max_hold_seconds as u64)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VoiceState {
    #[default]
    Disabled,
    Idle,
    Recording,
    Translating,
    Playing,
}

/// The most recent finished utterance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LastUtterance {
    pub source_text: String,
    pub translated_text: String,
    pub latency_ms: u64,
}

/// The `voice` event payload and `voice_status` result (see docs/PushToTalk.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VoiceStatus {
    pub state: VoiceState,
    pub queue_len: usize,
    /// Filled by the app (hotkeys are registered there).
    pub hotkey_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_device: Option<String>,
    pub passthrough: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<LastUtterance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One finished utterance: what was said and its translation.
#[derive(Debug, Clone, PartialEq)]
pub struct Utterance {
    pub source_text: String,
    pub translated_text: String,
    pub source_language: String,
    pub target_language: String,
    /// Release → first translated audio (or → done when there was no audio).
    pub latency_ms: u64,
    /// When the key was pressed / how long it was held (caption timing).
    pub pressed_at: std::time::Instant,
    pub held: Duration,
}

/// What a session reports to the app.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceEvent {
    /// The status changed (state, queue, error, last utterance...).
    Status(VoiceStatus),
    /// An utterance finished successfully (for writing to captions).
    Utterance(Utterance),
}

/// De-identified failures. Messages are short and never contain audio, text or keys.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VoiceError {
    #[error("{0}")]
    Config(String),
    #[error("API Key 无效或没有权限（HTTP {0}）。")]
    Auth(u16),
    #[error("请求过于频繁，请稍后再试。")]
    RateLimited,
    #[error("网络错误：{0}")]
    Network(String),
    #[error("服务暂时不可用（{0}）。")]
    Unavailable(String),
    #[error("翻译服务返回错误（{code}）。")]
    Server { code: String },
    #[error("翻译服务响应超时。")]
    Timeout,
    #[error("{0}")]
    Audio(String),
    #[error("上一句还在翻译或播放，请稍候。")]
    Busy,
    #[error("已取消。")]
    Cancelled,
    #[error("{0}")]
    Unsupported(String),
    #[error("没有识别到语音。")]
    NoSpeech,
}

impl VoiceError {
    /// A stable code for logs (never the message).
    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(_) => "config",
            Self::Auth(_) => "auth",
            Self::RateLimited => "rate_limited",
            Self::Network(_) => "network",
            Self::Unavailable(_) => "unavailable",
            Self::Server { .. } => "server",
            Self::Timeout => "timeout",
            Self::Audio(_) => "audio",
            Self::Busy => "busy",
            Self::Cancelled => "cancelled",
            Self::Unsupported(_) => "unsupported",
            Self::NoSpeech => "no_speech",
        }
    }

    /// Worth another connection attempt (before any output was received).
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::RateLimited | Self::Network(_) | Self::Unavailable(_) | Self::Timeout)
    }
}

impl From<kiku_ai::ApiError> for VoiceError {
    fn from(e: kiku_ai::ApiError) -> Self {
        use kiku_core::TranslationErrorCode as C;
        match e.code {
            C::InvalidConfig | C::BadRequest | C::InputTooLong => Self::Config(e.message),
            C::Auth => Self::Auth(401),
            C::RateLimited => Self::RateLimited,
            C::Timeout => Self::Timeout,
            C::Network => Self::Network(e.message),
            C::ServiceUnavailable => Self::Unavailable(e.message),
            C::Cancelled => Self::Cancelled,
            _ => Self::Server { code: kiku_ai::error_code(e.code).to_string() },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_serializes_with_the_contract_names() {
        let s = VoiceStatus {
            state: VoiceState::Playing,
            queue_len: 1,
            hotkey_ok: true,
            output_device: Some("CABLE Input".into()),
            passthrough: true,
            last: Some(LastUtterance { source_text: "你好".into(), translated_text: "Hello".into(), latency_ms: 900 }),
            ..VoiceStatus::default()
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "state": "playing", "queueLen": 1, "hotkeyOk": true, "outputDevice": "CABLE Input", "passthrough": true,
                "last": { "sourceText": "你好", "translatedText": "Hello", "latencyMs": 900 }
            })
        );
        let d = serde_json::to_value(VoiceStatus::default()).unwrap();
        assert_eq!(d, serde_json::json!({ "state": "disabled", "queueLen": 0, "hotkeyOk": false, "passthrough": false }));
    }

    #[test]
    fn options_are_clamped() {
        let o = VoiceOptions {
            monitor_volume: 2.0,
            pre_roll_ms: 5000,
            min_hold_ms: 9000,
            max_hold_seconds: 1,
            max_in_flight: 0,
            source_language: " ".into(),
            ..VoiceOptions::default()
        }
        .normalized();
        assert_eq!((o.monitor_volume, o.pre_roll_ms, o.min_hold_ms, o.max_hold_seconds, o.max_in_flight), (1.0, 1000, 2000, 5, 1));
        assert_eq!(o.source_language, "auto");
    }
}
