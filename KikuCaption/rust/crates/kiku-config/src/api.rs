//! Cloud API settings: **provider profiles** (address, key, proxy, timeout and retries entered once
//! per provider) and **per-feature model selection** (speech recognition, translation, meeting
//! summary, text-to-speech).
//!
//! Only non-secret fields live in `settings.json`. A provider's base URL and API key are DPAPI
//! secrets ([`crate::SecretStore::save_provider_url`] / [`crate::SecretStore::save_provider_key`]),
//! like the endpoints and keys before them (an address can embed a credential).
//!
//! Older settings (`Translation*` and `AsrApi*` fields plus `translation.*` / `asr.*` secrets) are
//! turned into providers once by [`plan_migration`] / [`migrate_legacy`]. The secret files stay so
//! an older build can still read them. The legacy fields are not written back into `settings.json`.

use serde::{Deserialize, Serialize};

pub const PRESET_BAILIAN: &str = "bailian";
pub const PRESET_OPENAI: &str = "openai";
pub const PRESET_CUSTOM: &str = "custom";
/// Azure AI Speech (also offered as Microsoft Foundry Speech): speech recognition, text-to-speech
/// and speech translation only, keyed by a resource key and a region (or a resource endpoint).
pub const PRESET_AZURE: &str = "azure";
/// A preset earlier versions offered. Saved profiles with it load as [`PRESET_CUSTOM`] (its chat API
/// is OpenAI-compatible); see [`ApiProvider::normalize`].
pub const LEGACY_PRESET_DEEPSEEK: &str = "deepseek";

/// The Azure AI Services key header.
pub const AZURE_KEY_HEADER: &str = "Ocp-Apim-Subscription-Key";

/// `ApiSettingsVersion` after the legacy fields were migrated into providers.
pub const API_SETTINGS_VERSION: i32 = 1;

pub const PROVIDER_TIMEOUT_SECONDS: std::ops::RangeInclusive<i32> = 5..=600;
pub const PROVIDER_MAX_RETRIES: std::ops::RangeInclusive<i32> = 0..=10;
pub const ASR_MAX_CONCURRENCY: std::ops::RangeInclusive<i32> = 1..=8;

// ----- protocols -------------------------------------------------------------------------------

/// How a speech segment is sent to a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AsrProtocol {
    /// Chat Completions with an `input_audio` content part and a transcription prompt (any
    /// audio-capable chat model; the behaviour of earlier versions).
    #[default]
    ChatAudio,
    /// Chat Completions in the Qwen3-ASR shape: the audio as a data URL, the dictionary as the
    /// system message (context), `asr_options.language` (Alibaba Cloud Bailian `qwen3-asr-flash`).
    QwenAsr,
    /// `POST {base}/audio/transcriptions`, multipart (OpenAI `gpt-transcribe`, `gpt-4o-*-transcribe`).
    OpenAiTranscriptions,
    /// Azure AI Speech fast transcription: multipart `audio` + `definition` (locales or language
    /// identification, phrase list). No model.
    AzureFastTranscription,
    /// Azure AI Speech REST API for short audio (≤ 60 s, one locale, no language identification,
    /// no phrase list). No model.
    AzureShortAudio,
    /// Streaming: Alibaba Cloud Bailian realtime ASR over WebSocket
    /// (`wss://{host}/api-ws/v1/realtime?model=qwen3-asr-flash-realtime`, manual commit). Live
    /// captions only; file transcription uses the preset's segmented protocol.
    QwenAsrRealtime,
}

impl AsrProtocol {
    pub const ALL: [Self; 6] = [
        Self::ChatAudio,
        Self::QwenAsr,
        Self::OpenAiTranscriptions,
        Self::AzureFastTranscription,
        Self::AzureShortAudio,
        Self::QwenAsrRealtime,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChatAudio => "chat-audio",
            Self::QwenAsr => "qwen-asr",
            Self::OpenAiTranscriptions => "openai-transcriptions",
            Self::AzureFastTranscription => "azure-fast-transcription",
            Self::AzureShortAudio => "azure-short-audio",
            Self::QwenAsrRealtime => "qwen-asr-realtime",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str().eq_ignore_ascii_case(s.trim()))
    }

    /// False when the endpoint has no model field (Azure Speech).
    pub fn needs_model(self) -> bool {
        !self.is_azure()
    }

    /// The dictionary reaches the model (prompt, context, vocabulary hint or phrase list). The
    /// realtime ASR session has no context field (docs read 2026-12-16), so the terms only reach
    /// it through the minutes and translation glossaries.
    pub fn supports_hints(self) -> bool {
        !matches!(self, Self::AzureShortAudio | Self::QwenAsrRealtime)
    }

    /// Live captions stream over one connection (partials while speaking) instead of one request
    /// per VAD segment.
    pub fn is_streaming(self) -> bool {
        matches!(self, Self::QwenAsrRealtime)
    }

    /// Only an Azure Speech provider speaks this protocol (and it speaks no other).
    pub fn is_azure(self) -> bool {
        matches!(self, Self::AzureFastTranscription | Self::AzureShortAudio)
    }
}

/// How a phrase is synthesized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TtsProtocol {
    /// `POST {base}/audio/speech`, JSON → audio bytes (OpenAI).
    #[default]
    OpenAiSpeech,
    /// DashScope native `POST {host}/api/v1/services/aigc/multimodal-generation/generation`
    /// → `output.audio.url` (Alibaba Cloud Bailian `qwen3-tts-flash`).
    DashScopeTts,
    /// Azure AI Speech text-to-speech REST: SSML in, `riff-24khz-16bit-mono-pcm` out. No model;
    /// the voice is a neural voice name such as `ja-JP-NanamiNeural`.
    AzureTts,
}

impl TtsProtocol {
    pub const ALL: [Self; 3] = [Self::OpenAiSpeech, Self::DashScopeTts, Self::AzureTts];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiSpeech => "openai-speech",
            Self::DashScopeTts => "dashscope-tts",
            Self::AzureTts => "azure-tts",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str().eq_ignore_ascii_case(s.trim()))
    }

    pub fn needs_model(self) -> bool {
        !self.is_azure()
    }

    pub fn is_azure(self) -> bool {
        matches!(self, Self::AzureTts)
    }
}

/// Chat Completions body dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChatDialect {
    /// `max_tokens`, `temperature`, `top_p` (most OpenAI-compatible services).
    #[default]
    Classic,
    /// `max_completion_tokens` and no sampling fields: current OpenAI models (GPT-5 family)
    /// reject `max_tokens` and non-default sampling.
    OpenAi,
}

/// How push-to-talk speech translation talks to a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceProtocol {
    /// Alibaba Cloud Bailian live-translate realtime (`qwen3.5` / `qwen3.8` livetranslate).
    QwenLiveTranslate,
    /// No live-translate model: speech recognition, then translation, then TTS.
    #[default]
    Pipeline,
    /// Azure AI Speech translation through the Speech SDK's native library (a downloaded
    /// component): speech in, translated text and synthesized speech out, in one service call.
    AzureSpeechTranslation,
}

impl VoiceProtocol {
    pub const ALL: [Self; 3] = [Self::QwenLiveTranslate, Self::Pipeline, Self::AzureSpeechTranslation];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::QwenLiveTranslate => "qwen-livetranslate",
            Self::Pipeline => "pipeline",
            Self::AzureSpeechTranslation => "azure-speech-translation",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str().eq_ignore_ascii_case(s.trim()))
    }

    /// The speech-translation feature itself names a model. Pipeline uses ASR, translation and TTS.
    pub fn needs_model(self) -> bool {
        matches!(self, Self::QwenLiveTranslate)
    }

    pub fn is_azure(self) -> bool {
        matches!(self, Self::AzureSpeechTranslation)
    }
}

/// A cloud feature that uses a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Feature {
    Asr,
    Translation,
    Summary,
    Tts,
    SpeechTranslation,
}

impl Feature {
    pub const ALL: [Self; 5] = [Self::Asr, Self::Translation, Self::Summary, Self::Tts, Self::SpeechTranslation];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asr => "asr",
            Self::Translation => "translation",
            Self::Summary => "summary",
            Self::Tts => "tts",
            Self::SpeechTranslation => "speech-translation",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.as_str().eq_ignore_ascii_case(s.trim()))
    }
}

// ----- stored settings -------------------------------------------------------------------------

/// One provider profile. Base URL and API key are secrets, stored under [`Self::id`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ApiProvider {
    /// `[a-z0-9-]`, unique; names the secret files.
    pub id: String,
    /// `bailian` | `openai` | `azure` | `custom` (an old `deepseek` loads as `custom`).
    pub preset: String,
    pub name: String,
    /// Bailian: `cn` (Beijing), `intl` (Singapore) or `us` (Virginia); fills the base URL.
    /// Azure: the resource's region (`eastus`, `japaneast`, …); not secret. With Azure the stored
    /// base URL is optional and, when set, is the resource endpoint that overrides the region
    /// (`https://<name>.cognitiveservices.azure.com`, sovereign clouds, private endpoints).
    pub region: String,
    /// Bailian only, optional: a workspace id for the workspace-specific host.
    pub workspace_id: String,
    /// Bearer | ApiKeyHeader | None.
    pub auth_mode: String,
    pub header_name: String,
    /// Empty = system proxy.
    pub proxy: String,
    /// Appended as `api-version` to chat requests when set (Azure OpenAI).
    pub api_version: String,
    pub timeout_seconds: i32,
    pub max_retries: i32,
    /// The stored address is the complete chat request URL, used verbatim (a gateway whose
    /// address does not end in `/chat/completions`). Other endpoints are not available then.
    pub exact_chat_url: bool,
}

impl Default for ApiProvider {
    fn default() -> Self {
        Self {
            id: String::new(),
            preset: PRESET_CUSTOM.into(),
            name: String::new(),
            region: String::new(),
            workspace_id: String::new(),
            auth_mode: "Bearer".into(),
            header_name: "Authorization".into(),
            proxy: String::new(),
            api_version: String::new(),
            timeout_seconds: 60,
            max_retries: 2,
            exact_chat_url: false,
        }
    }
}

impl ApiProvider {
    pub fn preset(&self) -> &'static Preset {
        preset(&self.preset)
    }

    pub fn is_azure(&self) -> bool {
        self.preset == PRESET_AZURE
    }

    pub fn dialect(&self) -> ChatDialect {
        if self.preset == PRESET_OPENAI { ChatDialect::OpenAi } else { ChatDialect::Classic }
    }

    pub fn display_name(&self) -> String {
        if self.name.trim().is_empty() { self.preset().name.to_string() } else { self.name.trim().to_string() }
    }

    /// Repairs out-of-range values from a hand-edited file.
    pub fn normalize(&mut self) {
        if !crate::user::AUTH_MODES.contains(&self.auth_mode.as_str()) {
            self.auth_mode = "Bearer".into();
        }
        if self.header_name.trim().is_empty() {
            self.header_name = if self.auth_mode == "ApiKeyHeader" { "api-key".into() } else { "Authorization".into() };
        }
        if self.preset.trim().eq_ignore_ascii_case(LEGACY_PRESET_DEEPSEEK) {
            // DeepSeek's chat API is OpenAI-compatible: address and key keep working for
            // translation and summary. Its own ASR/TTS protocols are gone (see
            // `ApiFeatures::drop_unknown_protocols`).
            if self.name.trim().is_empty() {
                self.name = "DeepSeek".into();
            }
            self.preset = PRESET_CUSTOM.into();
        }
        if find_preset(&self.preset).is_none() {
            self.preset = PRESET_CUSTOM.into();
        }
        if self.is_azure() {
            let region = self.region.trim().to_ascii_lowercase();
            self.region = if valid_azure_region(&region) { region } else { String::new() };
        }
        self.timeout_seconds = self.timeout_seconds.clamp(*PROVIDER_TIMEOUT_SECONDS.start(), *PROVIDER_TIMEOUT_SECONDS.end());
        self.max_retries = self.max_retries.clamp(*PROVIDER_MAX_RETRIES.start(), *PROVIDER_MAX_RETRIES.end());
    }
}

/// An Azure region name as the portal shows it (`eastus`, `japaneast`, `chinaeast2`): it becomes
/// part of a host name, so only lowercase letters and digits.
pub fn valid_azure_region(region: &str) -> bool {
    (2..=40).contains(&region.len()) && region.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// `true` for ids safe to use in a file name.
pub fn valid_provider_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A fresh provider id (`p` + 10 hex digits).
pub fn new_provider_id() -> String {
    format!("p{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
}

/// The model choice of one feature.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct FeatureSettings {
    /// Empty = the primary provider.
    pub provider_id: String,
    pub model: String,
    /// ASR / TTS protocol id; empty = the provider preset's default.
    pub protocol: String,
    /// TTS voice.
    pub voice: String,
    /// ASR: parallel segment requests (1–8).
    pub max_concurrency: i32,
}

impl Default for FeatureSettings {
    fn default() -> Self {
        Self { provider_id: String::new(), model: String::new(), protocol: String::new(), voice: String::new(), max_concurrency: 2 }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ApiFeatures {
    pub asr: FeatureSettings,
    pub translation: FeatureSettings,
    pub summary: FeatureSettings,
    pub tts: FeatureSettings,
    /// Push-to-talk speech translation. `protocol` is a [`VoiceProtocol`] id.
    pub speech_translation: FeatureSettings,
}

impl ApiFeatures {
    pub fn get(&self, f: Feature) -> &FeatureSettings {
        match f {
            Feature::Asr => &self.asr,
            Feature::Translation => &self.translation,
            Feature::Summary => &self.summary,
            Feature::Tts => &self.tts,
            Feature::SpeechTranslation => &self.speech_translation,
        }
    }

    /// Clears protocol ids this build does not know (e.g. `deepseek-asr` / `deepseek-tts` from an
    /// older version), with the TTS voice that belonged to them, so the feature falls back to its
    /// provider's preset protocol. Model and provider are kept; a feature that then lacks a model
    /// shows as not configured until the user picks one.
    pub fn drop_unknown_protocols(&mut self) {
        let asr = &mut self.asr;
        if !asr.protocol.trim().is_empty() && AsrProtocol::parse(&asr.protocol).is_none() {
            asr.protocol.clear();
        }
        let tts = &mut self.tts;
        if !tts.protocol.trim().is_empty() && TtsProtocol::parse(&tts.protocol).is_none() {
            tts.protocol.clear();
            tts.voice.clear();
        }
        let st = &mut self.speech_translation;
        if !st.protocol.trim().is_empty() && VoiceProtocol::parse(&st.protocol).is_none() {
            st.protocol.clear();
        }
    }

    pub fn get_mut(&mut self, f: Feature) -> &mut FeatureSettings {
        match f {
            Feature::Asr => &mut self.asr,
            Feature::Translation => &mut self.translation,
            Feature::Summary => &mut self.summary,
            Feature::Tts => &mut self.tts,
            Feature::SpeechTranslation => &mut self.speech_translation,
        }
    }
}

// ----- presets ---------------------------------------------------------------------------------

/// Recommended settings of one feature for a preset. `None` in [`Preset`] = not supported.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FeaturePreset {
    /// ASR / TTS protocol id (empty for chat features).
    pub protocol: &'static str,
    pub model: &'static str,
    pub models: &'static [&'static str],
    pub voice: &'static str,
    pub voices: &'static [&'static str],
}

const fn chat(model: &'static str, models: &'static [&'static str]) -> Option<FeaturePreset> {
    Some(FeaturePreset { protocol: "", model, models, voice: "", voices: &[] })
}

/// Azure Speech voices offered as suggestions (verified on the language-support page, 2026-12-16).
/// The multilingual voice speaks the language of the text, so it is the TTS default.
/// Qwen3-TTS system voices (help.aliyun.com/zh/model-studio/qwen-tts-voice-list, read 2026-12-23):
/// the same list for `qwen3-tts-flash` and `qwen3-tts-flash-realtime`; the last ten speak a dialect.
pub const QWEN_TTS_VOICES: &[&str] = &[
    "Cherry", "Serena", "Ethan", "Chelsie", "Momo", "Vivian", "Moon", "Maia", "Kai", "Nofish",
    "Bella", "Jennifer", "Ryan", "Katerina", "Aiden", "Eldric Sage", "Mia", "Mochi", "Bellona",
    "Vincent", "Bunny", "Neil", "Elias", "Arthur", "Nini", "Seren", "Pip", "Stella", "Bodega",
    "Sonrisa", "Alek", "Dolce", "Sohee", "Ono Anna", "Lenn", "Emilien", "Andre", "Radio Gol",
    "Jada", "Dylan", "Li", "Marcus", "Roy", "Peter", "Sunny", "Eric", "Rocky", "Kiki",
];

/// Qwen LiveTranslate 3.5 / 3.8 realtime voices (help.aliyun.com/zh/model-studio/omni-voice-list,
/// read 2026-12-23). `Tina` is the default.
pub const LIVETRANSLATE_VOICES: &[&str] = &[
    "Tina", "Cindy", "Liora Mira", "Sunnybobi", "Raymond", "Ethan", "Theo Calm", "Serena", "Harvey",
    "Maia", "Evan", "Qiao", "Momo", "Wil", "Angel", "Li Cassian", "Mia", "Joyner", "Gold",
    "Katerina", "Ryan", "Jennifer", "Aiden", "Mione", "Sohee", "Lenn", "Ono Anna", "Sonrisa",
    "Bodega", "Emilien", "Andre", "Radio Gol", "Alek", "Rizky", "Roya", "Arda", "Hana", "Dolce",
    "Jakub", "Griet", "Eliška", "Marina", "Siiri", "Ingrid", "Sigga", "Bea", "Chloe",
];

pub const AZURE_VOICES: &[&str] = &[
    "en-US-AvaMultilingualNeural",
    "ja-JP-NanamiNeural",
    "en-US-AvaNeural",
    "en-US-JennyNeural",
    "zh-CN-XiaoxiaoNeural",
    "zh-TW-HsiaoChenNeural",
    "ko-KR-SunHiNeural",
    "fr-FR-DeniseNeural",
    "de-DE-KatjaNeural",
    "es-ES-ElviraNeural",
];

/// OpenAI and custom providers have no live-translate model.
const fn pipeline_voice() -> FeaturePreset {
    FeaturePreset { protocol: "pipeline", model: "", models: &[], voice: "", voices: &[] }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preset {
    pub id: &'static str,
    /// Shown in the UI (the UI localizes `Api.Preset.<id>`; this is the fallback).
    pub name: &'static str,
    /// `(region id, base URL)`; the first is the default. Empty for `custom` and `azure`.
    pub regions: &'static [(&'static str, &'static str)],
    /// The region is typed in (Azure: dozens of regions, none implies an address); the base URL
    /// is then optional.
    pub free_region: bool,
    /// Segmented speech recognition (one request per VAD segment): file transcription, and live
    /// captions when no streaming protocol is chosen. Also the fallback for an empty protocol, so
    /// settings saved before streaming existed keep working.
    pub asr: Option<FeaturePreset>,
    /// Streaming speech recognition for live captions, when the provider has it. The default for
    /// new settings ([`feature_from_preset`]).
    pub asr_streaming: Option<FeaturePreset>,
    pub translation: Option<FeaturePreset>,
    pub summary: Option<FeaturePreset>,
    pub tts: Option<FeaturePreset>,
    pub speech_translation: Option<FeaturePreset>,
    /// Official documentation the values come from (docs/Rust.md lists them with dates).
    pub docs: &'static [&'static str],
}

impl Preset {
    pub fn feature(&self, f: Feature) -> Option<&FeaturePreset> {
        match f {
            Feature::Asr => self.asr.as_ref(),
            Feature::Translation => self.translation.as_ref(),
            Feature::Summary => self.summary.as_ref(),
            Feature::Tts => self.tts.as_ref(),
            Feature::SpeechTranslation => self.speech_translation.as_ref(),
        }
    }

    /// The preset can serve `f` at all (Azure Speech has no chat models: no translation, no summary).
    pub fn supports(&self, f: Feature) -> bool {
        self.feature(f).is_some()
    }

    /// Base URL for a region (and, for Bailian, an optional workspace id).
    pub fn base_url(&self, region: &str, workspace_id: &str) -> String {
        let ws = workspace_id.trim();
        if self.id == PRESET_BAILIAN && !ws.is_empty() && valid_workspace_id(ws) {
            match region {
                "intl" => return format!("https://{ws}.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1"),
                "us" => {}
                _ => return format!("https://{ws}.cn-beijing.maas.aliyuncs.com/compatible-mode/v1"),
            }
        }
        self.regions
            .iter()
            .find(|(id, _)| *id == region)
            .or_else(|| self.regions.first())
            .map(|(_, url)| url.to_string())
            .unwrap_or_default()
    }
}

fn valid_workspace_id(ws: &str) -> bool {
    ws.len() <= 64 && ws.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Verified on 2026-12-15; see docs/Rust.md "API 设置" for the sources and caveats.
pub const PRESETS: [Preset; 4] = [
    Preset {
        id: PRESET_BAILIAN,
        name: "阿里云百炼（通义）",
        regions: &[
            ("cn", "https://dashscope.aliyuncs.com/compatible-mode/v1"),
            ("intl", "https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
            ("us", "https://dashscope-us.aliyuncs.com/compatible-mode/v1"),
        ],
        asr: Some(FeaturePreset { protocol: "qwen-asr", model: "qwen3-asr-flash", models: &["qwen3-asr-flash"], voice: "", voices: &[] }),
        asr_streaming: Some(FeaturePreset {
            protocol: "qwen-asr-realtime",
            model: "qwen3-asr-flash-realtime",
            models: &["qwen3-asr-flash-realtime"],
            voice: "",
            voices: &[],
        }),
        translation: chat("qwen-flash", &["qwen-flash", "qwen-plus", "qwen-turbo", "qwen3-max"]),
        summary: chat("qwen-plus", &["qwen-plus", "qwen-flash", "qwen3-max"]),
        tts: Some(FeaturePreset {
            protocol: "dashscope-tts",
            model: "qwen3-tts-flash",
            models: &["qwen3-tts-flash"],
            voice: "Cherry",
            voices: QWEN_TTS_VOICES,
        }),
        speech_translation: Some(FeaturePreset {
            protocol: "qwen-livetranslate",
            model: "qwen3.5-livetranslate-flash-realtime",
            models: &["qwen3.5-livetranslate-flash-realtime", "qwen3.8-livetranslate-flash-realtime"],
            voice: "Tina",
            voices: LIVETRANSLATE_VOICES,
        }),
        free_region: false,
        docs: &[
            "https://help.aliyun.com/en/model-studio/base-url",
            "https://help.aliyun.com/en/model-studio/qwen-asr-api-reference",
            "https://help.aliyun.com/zh/model-studio/qwen-real-time-speech-recognition",
            "https://help.aliyun.com/en/model-studio/qwen-tts-api",
            "https://help.aliyun.com/zh/model-studio/machine-translation",
        ],
    },
    Preset {
        id: PRESET_OPENAI,
        name: "OpenAI (ChatGPT)",
        regions: &[("global", "https://api.openai.com/v1")],
        asr: Some(FeaturePreset {
            protocol: "openai-transcriptions",
            model: "gpt-transcribe",
            models: &["gpt-transcribe", "gpt-4o-mini-transcribe", "gpt-4o-transcribe"],
            voice: "",
            voices: &[],
        }),
        asr_streaming: None,
        translation: chat("gpt-5.4-mini", &["gpt-5.4-mini", "gpt-5.4-nano"]),
        summary: chat("gpt-5.4-mini", &["gpt-5.4-mini", "gpt-5.4-nano"]),
        tts: Some(FeaturePreset {
            protocol: "openai-speech",
            model: "gpt-4o-mini-tts",
            models: &["gpt-4o-mini-tts", "tts-1", "tts-1-hd"],
            voice: "alloy",
            voices: &["alloy", "ash", "ballad", "coral", "echo", "fable", "nova", "onyx", "sage", "shimmer", "verse", "marin", "cedar"],
        }),
        speech_translation: Some(pipeline_voice()),
        free_region: false,
        docs: &[
            "https://developers.openai.com/api/docs/guides/speech-to-text",
            "https://developers.openai.com/api/docs/guides/text-to-speech",
            "https://developers.openai.com/api/docs/models/gpt-5.4-mini",
            "https://developers.openai.com/api/docs/deprecations",
        ],
    },
    Preset {
        id: PRESET_AZURE,
        name: "Azure AI Speech",
        regions: &[],
        asr: Some(FeaturePreset { protocol: "azure-fast-transcription", model: "", models: &[], voice: "", voices: &[] }),
        asr_streaming: None,
        translation: None,
        summary: None,
        tts: Some(FeaturePreset { protocol: "azure-tts", model: "", models: &[], voice: "en-US-AvaMultilingualNeural", voices: AZURE_VOICES }),
        // Empty voice: a default neural voice per target language.
        speech_translation: Some(FeaturePreset { protocol: "azure-speech-translation", model: "", models: &[], voice: "", voices: AZURE_VOICES }),
        free_region: true,
        docs: &[
            "https://learn.microsoft.com/en-us/azure/ai-services/speech-service/fast-transcription-create",
            "https://learn.microsoft.com/en-us/azure/ai-services/speech-service/rest-speech-to-text-short",
            "https://learn.microsoft.com/en-us/azure/ai-services/speech-service/rest-text-to-speech",
            "https://learn.microsoft.com/en-us/azure/ai-services/speech-service/how-to-translate-speech",
        ],
    },
    Preset {
        id: PRESET_CUSTOM,
        name: "自定义 OpenAI 兼容",
        regions: &[],
        asr: Some(FeaturePreset { protocol: "chat-audio", model: "", models: &[], voice: "", voices: &[] }),
        asr_streaming: None,
        translation: chat("", &[]),
        summary: chat("", &[]),
        tts: Some(FeaturePreset { protocol: "openai-speech", model: "", models: &[], voice: "", voices: &[] }),
        speech_translation: Some(pipeline_voice()),
        free_region: false,
        docs: &[],
    },
];

pub fn find_preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id.eq_ignore_ascii_case(id.trim()))
}

/// The model for rolling (incremental) minutes passes: a cheap, fast chat model of the summary
/// provider's preset. The closing pass and manual generation use the summary model itself.
/// Unknown and custom presets keep the summary model.
pub fn minutes_fast_model(preset: &str, summary_model: &str) -> String {
    let fast = match preset.trim().to_ascii_lowercase().as_str() {
        PRESET_BAILIAN => "qwen-flash",
        PRESET_OPENAI => "gpt-5.4-nano",
        _ => "",
    };
    if fast.is_empty() || summary_model.trim().is_empty() { summary_model.trim().to_string() } else { fast.to_string() }
}

/// The preset for an id; unknown ids are `custom`.
pub fn preset(id: &str) -> &'static Preset {
    find_preset(id).unwrap_or(&PRESETS[PRESETS.len() - 1])
}

/// A provider filled from a preset (region default, recommended timeout).
pub fn provider_from_preset(preset_id: &str, region: &str) -> ApiProvider {
    let p = preset(preset_id);
    if p.id == PRESET_AZURE {
        let region = region.trim().to_ascii_lowercase();
        return ApiProvider {
            id: new_provider_id(),
            preset: p.id.into(),
            name: p.name.into(),
            region: if valid_azure_region(&region) { region } else { String::new() },
            auth_mode: "ApiKeyHeader".into(),
            header_name: AZURE_KEY_HEADER.into(),
            ..ApiProvider::default()
        };
    }
    let region = if p.regions.iter().any(|(id, _)| *id == region) {
        region.to_string()
    } else {
        p.regions.first().map(|(id, _)| id.to_string()).unwrap_or_default()
    };
    ApiProvider { id: new_provider_id(), preset: p.id.into(), name: p.name.into(), region, ..ApiProvider::default() }
}

/// The preset's recommendation for `feature` (model, protocol, voice), keeping ASR concurrency.
/// Speech recognition takes the streaming protocol where the provider has one.
pub fn feature_from_preset(preset_id: &str, feature: Feature, provider_id: &str, keep: &FeatureSettings) -> FeatureSettings {
    let p = preset(preset_id);
    let fp = match feature {
        Feature::Asr => p.asr_streaming.or(p.asr),
        _ => p.feature(feature).copied(),
    };
    FeatureSettings {
        provider_id: provider_id.to_string(),
        model: fp.map(|f| f.model.to_string()).unwrap_or_default(),
        protocol: fp.map(|f| f.protocol.to_string()).unwrap_or_default(),
        voice: fp.map(|f| f.voice.to_string()).unwrap_or_default(),
        max_concurrency: keep.max_concurrency,
    }
}

/// Guess the preset from a stored address (migration and ad-hoc CLI providers).
pub fn detect_preset(url: &str) -> &'static str {
    let host = url
        .trim()
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if host == "api.openai.com" {
        PRESET_OPENAI
    } else if host.ends_with("dashscope.aliyuncs.com")
        || host.ends_with("dashscope-intl.aliyuncs.com")
        || host.ends_with("dashscope-us.aliyuncs.com")
        || host.ends_with(".maas.aliyuncs.com")
    {
        PRESET_BAILIAN
    } else {
        PRESET_CUSTOM
    }
}

// ----- resolution ------------------------------------------------------------------------------

/// The provider and model a feature uses now.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFeature {
    pub feature: Feature,
    pub provider: ApiProvider,
    pub model: String,
    pub asr_protocol: AsrProtocol,
    pub tts_protocol: TtsProtocol,
    /// Meaningful for [`Feature::SpeechTranslation`]. Other features leave the default.
    pub voice_protocol: VoiceProtocol,
    pub voice: String,
    pub max_concurrency: i32,
}

/// The provider for `feature`: its own when it names an existing one; otherwise the primary when
/// its preset can serve the feature, else the first provider that can, else the primary (or the
/// first provider) anyway, which then reports the feature as unsupported. `None` when there are no
/// providers. A saved protocol of the wrong family (an Azure protocol on another provider or the
/// reverse) is replaced by the provider preset's default.
pub fn resolve_feature(providers: &[ApiProvider], primary_id: &str, features: &ApiFeatures, feature: Feature) -> Option<ResolvedFeature> {
    let fs = features.get(feature);
    let by_id = |id: &str| providers.iter().find(|p| !id.is_empty() && p.id == id);
    let serves = |p: &&ApiProvider| p.preset().supports(feature);
    let provider = by_id(&fs.provider_id)
        .or_else(|| by_id(primary_id).filter(serves))
        .or_else(|| providers.iter().find(serves))
        .or_else(|| by_id(primary_id))
        .or_else(|| providers.first())?
        .clone();
    let azure = provider.is_azure();
    let preset = provider.preset().feature(feature).copied();
    let streams = provider.preset().asr_streaming.is_some();
    // A protocol that belongs to another built-in provider (a Bailian protocol saved before the
    // primary was switched to OpenAI, say) is replaced by this provider's default.
    let own = |protocol: &str| protocol_owner(protocol).is_none_or(|owner| owner == provider.preset().id || provider.preset().id == PRESET_CUSTOM);
    let asr_protocol = AsrProtocol::parse(&fs.protocol)
        .filter(|p| p.is_azure() == azure && (!p.is_streaming() || streams) && own(p.as_str()))
        .or_else(|| preset.and_then(|p| AsrProtocol::parse(p.protocol)))
        .unwrap_or_default();
    let tts_protocol = TtsProtocol::parse(&fs.protocol)
        .filter(|p| p.is_azure() == azure && own(p.as_str()))
        .or_else(|| preset.and_then(|p| TtsProtocol::parse(p.protocol)))
        .unwrap_or_default();
    let voice_protocol = VoiceProtocol::parse(&fs.protocol)
        .filter(|p| p.is_azure() == azure && own(p.as_str()))
        .or_else(|| preset.and_then(|p| VoiceProtocol::parse(p.protocol)))
        .unwrap_or_default();
    let voice = if fs.voice.trim().is_empty() { preset.map(|p| p.voice.to_string()).unwrap_or_default() } else { fs.voice.trim().to_string() };
    let model = model_for(&provider, feature, fs.model.trim(), asr_protocol);
    Some(ResolvedFeature {
        feature,
        provider,
        model,
        asr_protocol,
        tts_protocol,
        voice_protocol,
        voice,
        max_concurrency: fs.max_concurrency.clamp(*ASR_MAX_CONCURRENCY.start(), *ASR_MAX_CONCURRENCY.end()),
    })
}

/// The built-in preset a vendor-specific protocol belongs to (`None`: any provider may use it).
fn protocol_owner(protocol: &str) -> Option<&'static str> {
    match protocol {
        "qwen-asr" | "qwen-asr-realtime" | "dashscope-tts" | "qwen-livetranslate" => Some(PRESET_BAILIAN),
        "openai-transcriptions" | "openai-speech" => Some(PRESET_OPENAI),
        _ => None,
    }
}

/// The saved model, unless it is a model another built-in preset offers and this built-in
/// provider does not (a Bailian model left behind after switching to OpenAI, which answers 404
/// `model_not_found`); then this provider's default for the feature. Typed-in model names and
/// custom providers are left alone.
fn model_for(provider: &ApiProvider, feature: Feature, saved: &str, asr_protocol: AsrProtocol) -> String {
    let own = provider.preset();
    if saved.is_empty() || own.id == PRESET_CUSTOM {
        return saved.to_string();
    }
    let lists = |p: &Preset| -> Vec<&'static str> {
        [p.asr, p.asr_streaming, p.translation, p.summary, p.tts, p.speech_translation].into_iter().flatten().flat_map(|f| f.models.iter().copied()).collect()
    };
    if lists(own).contains(&saved) || !PRESETS.iter().filter(|p| p.id != own.id).any(|p| lists(p).contains(&saved)) {
        return saved.to_string();
    }
    let default = match feature {
        Feature::Asr if asr_protocol.is_streaming() => own.asr_streaming.map(|f| f.model),
        _ => own.feature(feature).map(|f| f.model),
    };
    default.unwrap_or_default().to_string()
}

impl ResolvedFeature {
    /// Speech recognition for one request per segment (file transcription): a streaming choice is
    /// replaced by the provider preset's segmented protocol and model.
    pub fn segmented_asr(&self) -> Self {
        if !self.asr_protocol.is_streaming() {
            return self.clone();
        }
        let fp = self.provider.preset().asr;
        Self {
            asr_protocol: fp.and_then(|f| AsrProtocol::parse(f.protocol)).unwrap_or_default(),
            model: fp.map(|f| f.model.to_string()).unwrap_or_default(),
            ..self.clone()
        }
    }

    /// The provider's preset offers this feature (Azure Speech: not translation or summary).
    pub fn supported(&self) -> bool {
        self.provider.preset().supports(self.feature)
    }

    /// The feature can send a request without a model name.
    pub fn model_ok(&self) -> bool {
        match self.feature {
            Feature::Asr if !self.asr_protocol.needs_model() => true,
            Feature::Tts if !self.tts_protocol.needs_model() => true,
            Feature::SpeechTranslation if !self.voice_protocol.needs_model() => true,
            _ => !self.model.is_empty(),
        }
    }
}

// ----- migration -------------------------------------------------------------------------------

/// One API as configured before providers existed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LegacyApi {
    /// The full chat request URL (DPAPI-decrypted).
    pub endpoint: String,
    pub key: Option<String>,
    pub model: String,
    pub auth_mode: String,
    pub header_name: String,
    pub proxy: String,
    pub api_version: String,
    pub timeout_seconds: i32,
    pub max_retries: i32,
}

impl LegacyApi {
    fn configured(&self) -> bool {
        !self.endpoint.trim().is_empty() || self.key.as_deref().is_some_and(|k| !k.is_empty()) || !self.model.trim().is_empty()
    }

    /// The same service and credentials: one provider can serve both.
    fn same_provider(&self, other: &Self) -> bool {
        normalize_url(&self.endpoint) == normalize_url(&other.endpoint)
            && self.key == other.key
            && self.auth_mode.eq_ignore_ascii_case(&other.auth_mode)
            && (self.auth_mode.eq_ignore_ascii_case("None") || self.header_name.trim().eq_ignore_ascii_case(other.header_name.trim()))
            && self.proxy.trim() == other.proxy.trim()
            && self.api_version.trim() == other.api_version.trim()
    }
}

fn normalize_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// A provider produced by migration with its secrets (written by [`migrate_legacy`]).
#[derive(Debug, Clone, PartialEq)]
pub struct MigratedProvider {
    pub provider: ApiProvider,
    pub base_url: String,
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MigrationPlan {
    pub providers: Vec<MigratedProvider>,
    pub primary_id: String,
    pub features: ApiFeatures,
}

/// Splits a legacy full chat URL into a provider base URL. `/chat/completions` (with any query)
/// is kept as is: the request builder uses such a URL for chat directly and strips the suffix for
/// other endpoints. Anything else is a gateway URL and gets `exact_chat_url`.
fn legacy_base(endpoint: &str) -> (String, bool) {
    let e = endpoint.trim();
    let path = e.split(['?', '#']).next().unwrap_or("").trim_end_matches('/');
    if e.is_empty() || path.to_ascii_lowercase().ends_with("/chat/completions") {
        (e.to_string(), false)
    } else {
        (e.to_string(), true)
    }
}

fn provider_from_legacy(api: &LegacyApi, id: &str) -> MigratedProvider {
    let preset_id = detect_preset(&api.endpoint);
    let (base_url, exact) = legacy_base(&api.endpoint);
    let host = base_url.split("://").nth(1).and_then(|r| r.split(['/', '?']).next()).unwrap_or("").to_string();
    let mut provider = ApiProvider {
        id: id.to_string(),
        preset: preset_id.into(),
        name: if host.is_empty() { preset(preset_id).name.to_string() } else { host },
        auth_mode: if api.auth_mode.trim().is_empty() { "Bearer".into() } else { api.auth_mode.trim().to_string() },
        header_name: api.header_name.trim().to_string(),
        proxy: api.proxy.trim().to_string(),
        api_version: api.api_version.trim().to_string(),
        timeout_seconds: api.timeout_seconds,
        max_retries: api.max_retries,
        exact_chat_url: exact,
        ..ApiProvider::default()
    };
    if preset_id == PRESET_BAILIAN {
        provider.region = if base_url.contains("dashscope-intl.") || base_url.contains(".ap-southeast-1.") {
            "intl".into()
        } else if base_url.contains("dashscope-us.") {
            "us".into()
        } else {
            "cn".into()
        };
    }
    provider.normalize();
    MigratedProvider { provider, base_url, key: api.key.clone().filter(|k| !k.is_empty()) }
}

/// Providers and feature choices for the legacy translation and ASR settings. Both point to the
/// same service with the same key (and auth, proxy, api-version) → one provider whose timeout and
/// retries are the larger of the two. Summary used the translation API, so it follows it.
pub fn plan_migration(translation: &LegacyApi, asr: &LegacyApi, asr_max_concurrency: i32) -> MigrationPlan {
    plan_migration_with_ids(translation, asr, asr_max_concurrency, &mut new_provider_id)
}

pub fn plan_migration_with_ids(
    translation: &LegacyApi,
    asr: &LegacyApi,
    asr_max_concurrency: i32,
    next_id: &mut dyn FnMut() -> String,
) -> MigrationPlan {
    let mut plan = MigrationPlan::default();
    let tr = translation.configured().then(|| provider_from_legacy(translation, &next_id()));
    let asr_provider = match &tr {
        _ if !asr.configured() => None,
        Some(t) if translation.same_provider(asr) => {
            plan.providers.push(plan_shared(t, asr));
            None
        }
        _ => Some(provider_from_legacy(asr, &next_id())),
    };
    let tr_id = tr.as_ref().map(|p| p.provider.id.clone());
    if plan.providers.is_empty()
        && let Some(tr) = tr
    {
        plan.providers.push(tr);
    }
    let asr_id = match asr_provider {
        Some(p) => {
            let id = p.provider.id.clone();
            plan.providers.push(p);
            Some(id)
        }
        None if asr.configured() => tr_id.clone(),
        None => None,
    };
    plan.primary_id = tr_id.clone().or_else(|| asr_id.clone()).unwrap_or_default();
    let model = translation.model.trim().to_string();
    if let Some(id) = &tr_id {
        plan.features.translation = FeatureSettings { provider_id: id.clone(), model: model.clone(), ..FeatureSettings::default() };
        plan.features.summary = FeatureSettings { provider_id: id.clone(), model, ..FeatureSettings::default() };
    }
    plan.features.asr = FeatureSettings {
        provider_id: asr_id.unwrap_or_default(),
        model: asr.model.trim().to_string(),
        // The legacy ASR mode always sent chat completions with input_audio.
        protocol: if asr.configured() { AsrProtocol::ChatAudio.as_str().into() } else { String::new() },
        max_concurrency: asr_max_concurrency.clamp(*ASR_MAX_CONCURRENCY.start(), *ASR_MAX_CONCURRENCY.end()),
        ..FeatureSettings::default()
    };
    plan
}

fn plan_shared(tr: &MigratedProvider, asr: &LegacyApi) -> MigratedProvider {
    let mut shared = tr.clone();
    shared.provider.timeout_seconds = shared.provider.timeout_seconds.max(asr.timeout_seconds);
    shared.provider.max_retries = shared.provider.max_retries.max(asr.max_retries);
    shared.provider.normalize();
    shared
}

/// Outcome of [`migrate_legacy`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MigrationReport {
    pub migrated: bool,
    pub providers: usize,
    pub backup: Option<std::path::PathBuf>,
    /// Legacy secrets that could not be decrypted (left in place; the provider has no key).
    pub unreadable: Vec<&'static str>,
}

/// Admin defaults from `appsettings.json` used when the user never saved a translation endpoint.
#[derive(Debug, Clone, Default)]
pub struct LegacyDefaults {
    pub translation_endpoint: String,
    pub translation_model: String,
    pub translation_api_version: String,
}

/// Reads the legacy settings and secrets of `settings`.
pub fn legacy_from(settings: &crate::UserSettings, secrets: &crate::SecretStore, defaults: &LegacyDefaults) -> (LegacyApi, LegacyApi, Vec<&'static str>) {
    let mut unreadable = Vec::new();
    let mut read = |r: Result<Option<String>, crate::SecretError>, what: &'static str| match r {
        Ok(v) => v.filter(|s| !s.trim().is_empty()),
        Err(_) => {
            unreadable.push(what);
            None
        }
    };
    let tr_endpoint = read(secrets.read_endpoint(), "translation.endpoint").unwrap_or_else(|| defaults.translation_endpoint.trim().to_string());
    let tr_key = read(secrets.read_api_key().map(Some).or_else(not_configured), "translation.key");
    let asr_endpoint = read(secrets.read_asr_endpoint(), "asr.endpoint").unwrap_or_default();
    let asr_key = read(secrets.read_asr_api_key().map(Some).or_else(not_configured), "asr.key");
    let translation = LegacyApi {
        endpoint: tr_endpoint,
        key: tr_key,
        model: if settings.translation_model.trim().is_empty() { defaults.translation_model.clone() } else { settings.translation_model.clone() },
        auth_mode: settings.translation_auth_mode.clone(),
        header_name: settings.translation_header_name.clone(),
        proxy: settings.translation_proxy.clone(),
        api_version: if settings.translation_api_version.trim().is_empty() {
            defaults.translation_api_version.clone()
        } else {
            settings.translation_api_version.clone()
        },
        timeout_seconds: settings.translation_timeout_seconds,
        max_retries: settings.translation_max_retries,
    };
    let asr = LegacyApi {
        endpoint: asr_endpoint,
        key: asr_key,
        model: settings.asr_api_model.clone(),
        auth_mode: settings.asr_api_auth_mode.clone(),
        header_name: settings.asr_api_header_name.clone(),
        proxy: settings.asr_api_proxy.clone(),
        api_version: String::new(),
        timeout_seconds: settings.asr_api_timeout_seconds,
        max_retries: settings.asr_api_max_retries,
    };
    (translation, asr, unreadable)
}

fn not_configured(e: crate::SecretError) -> Result<Option<String>, crate::SecretError> {
    match e {
        crate::SecretError::NotConfigured => Ok(None),
        other => Err(other),
    }
}

/// Puts a plan into `settings` (without touching secrets).
pub fn apply_plan(settings: &mut crate::UserSettings, plan: &MigrationPlan) {
    settings.api_providers = plan.providers.iter().map(|p| p.provider.clone()).collect();
    settings.primary_provider_id = plan.primary_id.clone();
    settings.api_features = plan.features.clone();
    settings.api_settings_version = API_SETTINGS_VERSION;
}

/// Migrates once (`ApiSettingsVersion` 0 → 1): writes the provider secrets, backs up
/// `settings.json` as `settings.json.pre-api-providers.bak` (first time only) and saves the new
/// settings. Legacy secret files stay. Legacy `Translation*` / `AsrApi*` fields are not written back.
pub fn migrate_legacy(
    store: &crate::UserSettingsStore,
    settings: &mut crate::UserSettings,
    secrets: &crate::SecretStore,
    defaults: &LegacyDefaults,
) -> Result<MigrationReport, String> {
    if settings.api_settings_version >= API_SETTINGS_VERSION {
        return Ok(MigrationReport::default());
    }
    let (translation, asr, unreadable) = legacy_from(settings, secrets, defaults);
    let plan = plan_migration(&translation, &asr, settings.asr_api_max_concurrency);
    for p in &plan.providers {
        if !p.base_url.is_empty() {
            secrets.save_provider_url(&p.provider.id, &p.base_url).map_err(|e| e.to_string())?;
        }
        if let Some(key) = &p.key {
            secrets.save_provider_key(&p.provider.id, key).map_err(|e| e.to_string())?;
        }
    }
    let backup = store.backup_once("pre-api-providers").map_err(|e| e.to_string())?;
    apply_plan(settings, &plan);
    store.save(settings).map_err(|e| e.to_string())?;
    Ok(MigrationReport { migrated: true, providers: plan.providers.len(), backup, unreadable })
}

#[cfg(test)]
mod minutes_model_tests {
    use super::*;

    #[test]
    fn fast_minutes_model_per_preset() {
        assert_eq!(minutes_fast_model("bailian", "qwen-plus"), "qwen-flash");
        assert_eq!(minutes_fast_model("openai", "gpt-5.4-mini"), "gpt-5.4-nano");
        assert_eq!(minutes_fast_model("custom", "my-model"), "my-model");
        assert_eq!(minutes_fast_model("azure", "x"), "x");
        assert_eq!(minutes_fast_model("unknown", " m "), "m");
        // No summary model means the feature is not configured: do not invent one.
        assert_eq!(minutes_fast_model("bailian", ""), "");
        // Every fast model is one the preset offers for chat.
        for p in PRESETS.iter() {
            if let Some(s) = &p.summary {
                let fast = minutes_fast_model(p.id, "x");
                assert!(fast == "x" || s.models.contains(&fast.as_str()) || p.translation.as_ref().is_some_and(|t| t.models.contains(&fast.as_str())), "{}", p.id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> impl FnMut() -> String {
        let mut n = 0;
        move || {
            n += 1;
            format!("p{n}")
        }
    }

    fn legacy(endpoint: &str, key: Option<&str>, model: &str) -> LegacyApi {
        LegacyApi {
            endpoint: endpoint.into(),
            key: key.map(str::to_string),
            model: model.into(),
            auth_mode: "Bearer".into(),
            header_name: "Authorization".into(),
            timeout_seconds: 30,
            max_retries: 3,
            ..LegacyApi::default()
        }
    }

    #[test]
    fn same_endpoint_and_key_become_one_provider() {
        let tr = legacy("https://api.openai.com/v1/chat/completions", Some("k"), "gpt-x");
        let asr = LegacyApi { timeout_seconds: 90, max_retries: 2, model: "gpt-audio".into(), ..legacy("https://api.openai.com/v1/chat/completions/", Some("k"), "") };
        let plan = plan_migration_with_ids(&tr, &asr, 3, &mut ids());
        assert_eq!(plan.providers.len(), 1);
        let p = &plan.providers[0];
        assert_eq!((p.provider.id.as_str(), p.provider.preset.as_str()), ("p1", PRESET_OPENAI));
        assert_eq!((p.provider.timeout_seconds, p.provider.max_retries), (90, 3));
        assert_eq!(p.base_url, "https://api.openai.com/v1/chat/completions");
        assert!(!p.provider.exact_chat_url);
        assert_eq!(p.key.as_deref(), Some("k"));
        assert_eq!(plan.primary_id, "p1");
        assert_eq!(plan.features.translation.provider_id, "p1");
        assert_eq!(plan.features.translation.model, "gpt-x");
        assert_eq!(plan.features.summary.model, "gpt-x");
        assert_eq!(plan.features.asr.provider_id, "p1");
        assert_eq!(plan.features.asr.model, "gpt-audio");
        assert_eq!(plan.features.asr.protocol, "chat-audio");
        assert_eq!(plan.features.asr.max_concurrency, 3);
    }

    #[test]
    fn different_keys_or_endpoints_stay_separate() {
        let tr = legacy("https://gw.example/v1/chat/completions", Some("a"), "m1");
        let asr = legacy("https://gw.example/v1/chat/completions", Some("b"), "m2");
        let plan = plan_migration_with_ids(&tr, &asr, 2, &mut ids());
        assert_eq!(plan.providers.len(), 2);
        assert_eq!(plan.providers[0].key.as_deref(), Some("a"));
        assert_eq!(plan.providers[1].key.as_deref(), Some("b"));
        assert_eq!(plan.primary_id, "p1");
        assert_eq!(plan.features.asr.provider_id, "p2");
        assert_eq!(plan.features.translation.provider_id, "p1");

        let asr = LegacyApi { api_version: "2024-01-01".into(), ..legacy("https://gw.example/v1/chat/completions", Some("a"), "m2") };
        assert_eq!(plan_migration_with_ids(&tr, &asr, 2, &mut ids()).providers.len(), 2, "api-version differs");
    }

    #[test]
    fn only_asr_or_nothing_configured() {
        let none = LegacyApi::default();
        let asr = LegacyApi { auth_mode: "ApiKeyHeader".into(), header_name: "api-key".into(), ..legacy("https://x.example/openai/deployments/a/chat/completions?api-version=1", Some("k"), "m") };
        let plan = plan_migration_with_ids(&none, &asr, 9, &mut ids());
        assert_eq!(plan.providers.len(), 1);
        assert_eq!(plan.primary_id, "p1");
        assert_eq!(plan.features.asr.provider_id, "p1");
        assert_eq!(plan.features.asr.max_concurrency, 8);
        assert!(plan.features.translation.provider_id.is_empty());
        assert_eq!(plan.providers[0].provider.auth_mode, "ApiKeyHeader");
        assert_eq!(plan.providers[0].provider.header_name, "api-key");
        assert!(!plan.providers[0].provider.exact_chat_url, "query after /chat/completions is fine");

        let plan = plan_migration_with_ids(&none, &none, 2, &mut ids());
        assert!(plan.providers.is_empty());
        assert!(plan.primary_id.is_empty());
        assert!(plan.features.asr.protocol.is_empty());
    }

    #[test]
    fn gateway_urls_keep_the_exact_url_and_presets_are_detected() {
        let tr = legacy("https://gw.example/api/invoke?code=secret", Some("k"), "m");
        let plan = plan_migration_with_ids(&tr, &LegacyApi::default(), 2, &mut ids());
        assert!(plan.providers[0].provider.exact_chat_url);
        assert_eq!(plan.providers[0].base_url, "https://gw.example/api/invoke?code=secret");
        assert_eq!(plan.providers[0].provider.name, "gw.example");
        assert_eq!(detect_preset("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions"), PRESET_BAILIAN);
        assert_eq!(detect_preset("https://ws1.cn-beijing.maas.aliyuncs.com/compatible-mode/v1"), PRESET_BAILIAN);
        assert_eq!(detect_preset("https://API.DeepSeek.com/chat/completions"), PRESET_CUSTOM, "DeepSeek is no longer a preset");
        assert_eq!(detect_preset("https://api.openai.com.evil.example/v1"), PRESET_CUSTOM);
        assert_eq!(detect_preset("not a url"), PRESET_CUSTOM);
        let intl = plan_migration_with_ids(&legacy("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions", None, "qwen-plus"), &LegacyApi::default(), 2, &mut ids());
        assert_eq!((intl.providers[0].provider.preset.as_str(), intl.providers[0].provider.region.as_str()), (PRESET_BAILIAN, "intl"));
        assert_eq!(intl.providers[0].key, None);
    }

    #[test]
    fn presets_fill_base_urls_and_models() {
        let b = preset(PRESET_BAILIAN);
        assert_eq!(b.base_url("cn", ""), "https://dashscope.aliyuncs.com/compatible-mode/v1");
        assert_eq!(b.base_url("intl", ""), "https://dashscope-intl.aliyuncs.com/compatible-mode/v1");
        assert_eq!(b.base_url("us", ""), "https://dashscope-us.aliyuncs.com/compatible-mode/v1");
        assert_eq!(b.base_url("cn", "ws-1"), "https://ws-1.cn-beijing.maas.aliyuncs.com/compatible-mode/v1");
        assert_eq!(b.base_url("intl", "ws-1"), "https://ws-1.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1");
        assert_eq!(b.base_url("us", "ws-1"), "https://dashscope-us.aliyuncs.com/compatible-mode/v1");
        assert_eq!(b.base_url("cn", "bad/host"), "https://dashscope.aliyuncs.com/compatible-mode/v1");
        assert_eq!(b.base_url("mars", ""), "https://dashscope.aliyuncs.com/compatible-mode/v1");
        assert_eq!(preset(PRESET_OPENAI).base_url("", ""), "https://api.openai.com/v1");
        assert_eq!(preset(LEGACY_PRESET_DEEPSEEK).id, PRESET_CUSTOM);
        assert_eq!(preset(PRESET_CUSTOM).base_url("", ""), "");
        assert_eq!(preset("nope").id, PRESET_CUSTOM);

        let keep = FeatureSettings { max_concurrency: 5, ..FeatureSettings::default() };
        let asr = feature_from_preset(PRESET_BAILIAN, Feature::Asr, "p1", &keep);
        assert_eq!((asr.model.as_str(), asr.protocol.as_str(), asr.max_concurrency), ("qwen3-asr-flash-realtime", "qwen-asr-realtime", 5));
        let tts = feature_from_preset(PRESET_OPENAI, Feature::Tts, "p1", &keep);
        assert_eq!((tts.model.as_str(), tts.protocol.as_str(), tts.voice.as_str()), ("gpt-4o-mini-tts", "openai-speech", "alloy"));
        let custom = feature_from_preset(PRESET_CUSTOM, Feature::Asr, "p2", &keep);
        assert_eq!((custom.model.as_str(), custom.protocol.as_str()), ("", "chat-audio"));
        let live = feature_from_preset(PRESET_BAILIAN, Feature::SpeechTranslation, "p1", &keep);
        assert_eq!(
            (live.protocol.as_str(), live.model.as_str(), live.voice.as_str()),
            ("qwen-livetranslate", "qwen3.5-livetranslate-flash-realtime", "Tina")
        );
        assert!(preset(PRESET_BAILIAN)
            .feature(Feature::SpeechTranslation)
            .unwrap()
            .models
            .contains(&"qwen3.8-livetranslate-flash-realtime"));
        for id in [PRESET_OPENAI, PRESET_CUSTOM] {
            assert_eq!(feature_from_preset(id, Feature::SpeechTranslation, "p", &keep).protocol, "pipeline");
        }

        let p = provider_from_preset(PRESET_BAILIAN, "intl");
        assert!(valid_provider_id(&p.id));
        assert_eq!((p.preset.as_str(), p.region.as_str()), (PRESET_BAILIAN, "intl"));
        assert_eq!(provider_from_preset(PRESET_BAILIAN, "x").region, "cn");
        assert_eq!(p.dialect(), ChatDialect::Classic);
        assert_eq!(provider_from_preset(PRESET_OPENAI, "").dialect(), ChatDialect::OpenAi);
    }

    #[test]
    fn switching_the_primary_drops_the_old_providers_protocol_and_model() {
        let bailian = ApiProvider { id: "a".into(), preset: PRESET_BAILIAN.into(), ..ApiProvider::default() };
        let openai = ApiProvider { id: "b".into(), preset: PRESET_OPENAI.into(), ..ApiProvider::default() };
        let custom = ApiProvider { id: "c".into(), preset: PRESET_CUSTOM.into(), ..ApiProvider::default() };
        let providers = vec![bailian, openai, custom];
        let mut f = ApiFeatures {
            asr: FeatureSettings { model: "qwen3-asr-flash".into(), protocol: "qwen-asr".into(), ..FeatureSettings::default() },
            translation: FeatureSettings { model: "qwen-flash".into(), ..FeatureSettings::default() },
            summary: FeatureSettings::default(),
            tts: FeatureSettings { model: "qwen3-tts-flash".into(), protocol: "dashscope-tts".into(), ..FeatureSettings::default() },
            speech_translation: FeatureSettings { model: "qwen3.5-livetranslate-flash-realtime".into(), protocol: "qwen-livetranslate".into(), ..FeatureSettings::default() },
        };

        // Still on Bailian: everything as saved.
        let asr = resolve_feature(&providers, "a", &f, Feature::Asr).unwrap();
        assert_eq!((asr.asr_protocol, asr.model.as_str()), (AsrProtocol::QwenAsr, "qwen3-asr-flash"));

        // Primary switched to OpenAI: its own protocol and default model, not a 404.
        let asr = resolve_feature(&providers, "b", &f, Feature::Asr).unwrap();
        assert_eq!((asr.asr_protocol, asr.model.as_str()), (AsrProtocol::OpenAiTranscriptions, "gpt-transcribe"));
        let tr = resolve_feature(&providers, "b", &f, Feature::Translation).unwrap();
        assert_eq!(tr.model, "gpt-5.4-mini");
        let tts = resolve_feature(&providers, "b", &f, Feature::Tts).unwrap();
        assert_eq!((tts.tts_protocol, tts.model.as_str()), (TtsProtocol::OpenAiSpeech, "gpt-4o-mini-tts"));
        let speech = resolve_feature(&providers, "b", &f, Feature::SpeechTranslation).unwrap();
        assert_eq!(speech.voice_protocol, VoiceProtocol::Pipeline);

        // A typed-in model name the presets don't know is kept; so is anything on a custom provider.
        f.translation.model = "gpt-5.4-mini-2026-11-01".into();
        assert_eq!(resolve_feature(&providers, "b", &f, Feature::Translation).unwrap().model, "gpt-5.4-mini-2026-11-01");
        f.translation.model = "qwen-flash".into();
        assert_eq!(resolve_feature(&providers, "c", &f, Feature::Translation).unwrap().model, "qwen-flash");
        assert_eq!(resolve_feature(&providers, "c", &f, Feature::Asr).unwrap().asr_protocol, AsrProtocol::QwenAsr);
    }

    #[test]
    fn features_resolve_to_their_own_provider_or_the_primary() {
        let a = ApiProvider { id: "a".into(), preset: PRESET_BAILIAN.into(), ..ApiProvider::default() };
        let b = ApiProvider { id: "b".into(), preset: PRESET_OPENAI.into(), ..ApiProvider::default() };
        let providers = vec![a, b];
        let mut features = ApiFeatures::default();
        features.translation.model = " qwen-plus ".into();
        features.asr = FeatureSettings { provider_id: "b".into(), max_concurrency: 0, ..FeatureSettings::default() };
        features.tts = FeatureSettings { provider_id: "gone".into(), ..FeatureSettings::default() };

        let tr = resolve_feature(&providers, "a", &features, Feature::Translation).unwrap();
        assert_eq!((tr.provider.id.as_str(), tr.model.as_str()), ("a", "qwen-plus"));
        let asr = resolve_feature(&providers, "a", &features, Feature::Asr).unwrap();
        assert_eq!(asr.provider.id, "b");
        assert_eq!(asr.asr_protocol, AsrProtocol::OpenAiTranscriptions, "preset default protocol");
        assert_eq!(asr.max_concurrency, 1);
        assert!(!asr.model_ok(), "no model chosen yet");
        let tts = resolve_feature(&providers, "a", &features, Feature::Tts).unwrap();
        assert_eq!(tts.provider.id, "a", "a deleted provider falls back to the primary");
        assert_eq!(tts.tts_protocol, TtsProtocol::DashScopeTts);
        assert_eq!(tts.voice, "Cherry");
        assert!(!tts.model_ok());
        let summary = resolve_feature(&providers, "missing", &features, Feature::Summary).unwrap();
        assert_eq!(summary.provider.id, "a", "no primary → the first provider");

        features.asr.protocol = "chat-audio".into();
        assert_eq!(resolve_feature(&providers, "a", &features, Feature::Asr).unwrap().asr_protocol, AsrProtocol::ChatAudio);
        assert!(resolve_feature(&[], "a", &features, Feature::Asr).is_none());

        let speech = resolve_feature(&providers, "a", &features, Feature::SpeechTranslation).unwrap();
        assert_eq!(speech.voice_protocol, VoiceProtocol::QwenLiveTranslate, "empty protocol uses the Bailian preset");
        assert!(!speech.model_ok(), "live translate still needs a model name");
        features.speech_translation.protocol = "pipeline".into();
        let speech = resolve_feature(&providers, "a", &features, Feature::SpeechTranslation).unwrap();
        assert_eq!(speech.voice_protocol, VoiceProtocol::Pipeline);
        assert!(speech.model_ok(), "pipeline does not need its own model");
    }

    #[test]
    fn streaming_asr_is_the_bailian_default_and_files_stay_segmented() {
        let bl = ApiProvider { id: "bl".into(), preset: PRESET_BAILIAN.into(), ..ApiProvider::default() };
        let oa = ApiProvider { id: "oa".into(), preset: PRESET_OPENAI.into(), ..ApiProvider::default() };
        // New settings: streaming.
        let fresh = feature_from_preset(PRESET_BAILIAN, Feature::Asr, "bl", &FeatureSettings::default());
        assert_eq!((fresh.protocol.as_str(), fresh.model.as_str()), ("qwen-asr-realtime", "qwen3-asr-flash-realtime"));
        assert_eq!(feature_from_preset(PRESET_OPENAI, Feature::Asr, "oa", &FeatureSettings::default()).protocol, "openai-transcriptions");
        // Saved settings without a protocol keep the segmented default; a saved protocol is kept.
        let mut features = ApiFeatures::default();
        features.asr = FeatureSettings { provider_id: "bl".into(), model: "qwen3-asr-flash".into(), ..FeatureSettings::default() };
        let old = resolve_feature(&[bl.clone()], "bl", &features, Feature::Asr).unwrap();
        assert_eq!(old.asr_protocol, AsrProtocol::QwenAsr);
        features.asr = fresh.clone();
        let live = resolve_feature(&[bl.clone()], "bl", &features, Feature::Asr).unwrap();
        assert!(live.asr_protocol.is_streaming() && !live.asr_protocol.supports_hints());
        // File transcription: the preset's segmented protocol and model.
        let file = live.segmented_asr();
        assert_eq!((file.asr_protocol, file.model.as_str()), (AsrProtocol::QwenAsr, "qwen3-asr-flash"));
        assert_eq!(old.segmented_asr(), old);
        // A provider without streaming never resolves to it.
        features.asr = FeatureSettings { provider_id: "oa".into(), protocol: "qwen-asr-realtime".into(), ..FeatureSettings::default() };
        assert_eq!(resolve_feature(&[bl, oa], "bl", &features, Feature::Asr).unwrap().asr_protocol, AsrProtocol::OpenAiTranscriptions);
    }

    #[test]
    fn protocol_and_feature_ids_round_trip() {
        for p in AsrProtocol::ALL {
            assert_eq!(AsrProtocol::parse(p.as_str()), Some(p));
        }
        for p in TtsProtocol::ALL {
            assert_eq!(TtsProtocol::parse(p.as_str()), Some(p));
        }
        for f in Feature::ALL {
            assert_eq!(Feature::parse(f.as_str()), Some(f));
        }
        for p in VoiceProtocol::ALL {
            assert_eq!(VoiceProtocol::parse(p.as_str()), Some(p));
        }
        assert_eq!(VoiceProtocol::parse("Qwen-LiveTranslate"), Some(VoiceProtocol::QwenLiveTranslate));
        assert_eq!(AsrProtocol::parse("nope"), None);
        assert!(valid_provider_id("p0a-1") && !valid_provider_id("../x") && !valid_provider_id("") && !valid_provider_id("P1"));
    }

    #[test]
    fn old_settings_files_load_unmigrated_and_new_fields_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(store.path(), r#"{"TranslationModel":"gpt-x","AsrApiModel":"gpt-audio","AsrApiMaxConcurrency":4}"#).unwrap();
        let s = store.load().settings;
        assert_eq!(s.api_settings_version, 0);
        assert!(s.api_providers.is_empty());
        let mut s = s;
        s.api_providers.push(ApiProvider { id: "p1".into(), preset: "weird".into(), timeout_seconds: 9999, ..ApiProvider::default() });
        s.api_providers.push(ApiProvider { id: "p1".into(), ..ApiProvider::default() });
        s.api_providers.push(ApiProvider { id: "Bad Id".into(), ..ApiProvider::default() });
        s.primary_provider_id = "gone".into();
        s.api_features.asr.max_concurrency = 50;
        store.save(&s).unwrap();
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("\"ApiProviders\"") && text.contains("\"ApiFeatures\"") && text.contains("\"PrimaryProviderId\""), "{text}");
        let loaded = store.load().settings;
        assert_eq!(loaded.api_providers.len(), 1, "duplicates and invalid ids are dropped");
        assert_eq!(loaded.api_providers[0].preset, PRESET_CUSTOM);
        assert_eq!(loaded.api_providers[0].timeout_seconds, 600);
        assert_eq!(loaded.primary_provider_id, "p1");
        assert_eq!(loaded.api_features.asr.max_concurrency, 8);
        assert_eq!(s.translation_model, "gpt-x", "legacy fields still load");
        assert!(loaded.translation_model.is_empty() && !text.contains("TranslationModel"), "legacy fields are not written back: {text}");
    }

    #[test]
    fn azure_preset_serves_only_speech_features() {
        let az = preset(PRESET_AZURE);
        assert!(az.free_region && az.regions.is_empty());
        assert!(az.supports(Feature::Asr) && az.supports(Feature::Tts) && az.supports(Feature::SpeechTranslation));
        assert!(!az.supports(Feature::Translation) && !az.supports(Feature::Summary));
        assert_eq!(az.base_url("eastus", ""), "", "no base URL: addresses come from the region");
        let keep = FeatureSettings::default();
        let asr = feature_from_preset(PRESET_AZURE, Feature::Asr, "p", &keep);
        assert_eq!((asr.protocol.as_str(), asr.model.as_str()), ("azure-fast-transcription", ""));
        let tts = feature_from_preset(PRESET_AZURE, Feature::Tts, "p", &keep);
        assert_eq!((tts.protocol.as_str(), tts.voice.as_str()), ("azure-tts", "en-US-AvaMultilingualNeural"));
        let st = feature_from_preset(PRESET_AZURE, Feature::SpeechTranslation, "p", &keep);
        assert_eq!((st.protocol.as_str(), st.voice.as_str()), ("azure-speech-translation", ""));
        assert!(feature_from_preset(PRESET_AZURE, Feature::Translation, "p", &keep).model.is_empty());

        let p = provider_from_preset(PRESET_AZURE, " JapanEast ");
        assert_eq!((p.region.as_str(), p.auth_mode.as_str(), p.header_name.as_str()), ("japaneast", "ApiKeyHeader", AZURE_KEY_HEADER));
        assert_eq!(provider_from_preset(PRESET_AZURE, "east us").region, "");
        assert!(valid_azure_region("chinaeast2") && !valid_azure_region("x") && !valid_azure_region("east-us") && !valid_azure_region("a.b"));
        let mut odd = ApiProvider { preset: PRESET_AZURE.into(), region: "WestEurope".into(), ..ApiProvider::default() };
        odd.normalize();
        assert_eq!(odd.region, "westeurope");
        odd.region = "../x".into();
        odd.normalize();
        assert_eq!(odd.region, "");
    }

    #[test]
    fn features_skip_providers_that_cannot_serve_them() {
        let az = ApiProvider { id: "az".into(), preset: PRESET_AZURE.into(), region: "eastus".into(), ..ApiProvider::default() };
        let bl = ApiProvider { id: "bl".into(), preset: PRESET_BAILIAN.into(), ..ApiProvider::default() };
        let mut features = ApiFeatures::default();
        // Azure is primary: speech features use it, chat features the first provider that has chat.
        let providers = vec![az.clone(), bl.clone()];
        assert_eq!(resolve_feature(&providers, "az", &features, Feature::Asr).unwrap().provider.id, "az");
        let tr = resolve_feature(&providers, "az", &features, Feature::Translation).unwrap();
        assert_eq!(tr.provider.id, "bl");
        assert!(tr.supported());
        // Only Azure: translation still resolves (to show "not supported"), but is not supported.
        let tr = resolve_feature(std::slice::from_ref(&az), "az", &features, Feature::Translation).unwrap();
        assert_eq!(tr.provider.id, "az");
        assert!(!tr.supported());
        // An explicit choice is kept even when it cannot serve the feature.
        features.summary.provider_id = "az".into();
        assert!(!resolve_feature(&providers, "bl", &features, Feature::Summary).unwrap().supported());

        // Azure protocols on Azure; another family's saved protocol falls back to the preset's.
        features.asr = FeatureSettings { provider_id: "az".into(), protocol: "qwen-asr".into(), ..FeatureSettings::default() };
        let asr = resolve_feature(&providers, "bl", &features, Feature::Asr).unwrap();
        assert_eq!(asr.asr_protocol, AsrProtocol::AzureFastTranscription);
        assert!(asr.model_ok(), "Azure ASR has no model field");
        features.asr = FeatureSettings { provider_id: "bl".into(), protocol: "azure-short-audio".into(), ..FeatureSettings::default() };
        assert_eq!(resolve_feature(&providers, "bl", &features, Feature::Asr).unwrap().asr_protocol, AsrProtocol::QwenAsr);
        features.tts = FeatureSettings { provider_id: "az".into(), protocol: "openai-speech".into(), ..FeatureSettings::default() };
        let tts = resolve_feature(&providers, "bl", &features, Feature::Tts).unwrap();
        assert_eq!((tts.tts_protocol, tts.model_ok()), (TtsProtocol::AzureTts, true));
        features.speech_translation = FeatureSettings { provider_id: "az".into(), protocol: "pipeline".into(), ..FeatureSettings::default() };
        let st = resolve_feature(&providers, "bl", &features, Feature::SpeechTranslation).unwrap();
        assert_eq!((st.voice_protocol, st.model_ok(), st.voice.as_str()), (VoiceProtocol::AzureSpeechTranslation, true, ""));
        assert!(AsrProtocol::AzureShortAudio.is_azure() && !AsrProtocol::AzureShortAudio.supports_hints() && AsrProtocol::AzureFastTranscription.supports_hints());
    }

    #[test]
    fn saved_deepseek_profiles_load_as_custom_and_drop_their_protocols() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        // settings.json as written by the previous version with a DeepSeek provider for everything.
        std::fs::write(
            store.path(),
            r#"{
              "ApiSettingsVersion": 1,
              "PrimaryProviderId": "ds",
              "ApiProviders": [
                {"Id":"ds","Preset":"deepseek","Name":"","Region":"","AuthMode":"Bearer","HeaderName":"Authorization","TimeoutSeconds":60,"MaxRetries":2},
                {"Id":"oa","Preset":"openai","Name":"OpenAI","AuthMode":"Bearer","HeaderName":"Authorization"}
              ],
              "ApiFeatures": {
                "Asr": {"ProviderId":"ds","Model":"","Protocol":"deepseek-asr","Voice":"","MaxConcurrency":3},
                "Translation": {"ProviderId":"ds","Model":"deepseek-flash","Protocol":""},
                "Summary": {"ProviderId":"","Model":"deepseek-v4-pro","Protocol":""},
                "Tts": {"ProviderId":"ds","Model":"","Protocol":"deepseek-tts","Voice":"stella"},
                "SpeechTranslation": {"ProviderId":"ds","Protocol":"pipeline"}
              }
            }"#,
        )
        .unwrap();
        let s = store.load().settings;
        let ds = &s.api_providers[0];
        assert_eq!((ds.preset.as_str(), ds.name.as_str()), (PRESET_CUSTOM, "DeepSeek"), "kept as an OpenAI-compatible profile");
        assert_eq!(s.primary_provider_id, "ds");
        assert_eq!(s.api_features.asr.protocol, "", "deepseek-asr is dropped");
        assert_eq!(s.api_features.asr.max_concurrency, 3);
        assert_eq!((s.api_features.tts.protocol.as_str(), s.api_features.tts.voice.as_str()), ("", ""));
        assert_eq!(s.api_features.translation.model, "deepseek-flash", "chat models keep working");
        assert_eq!(s.api_features.speech_translation.protocol, "pipeline");

        // Translation and summary still resolve to the same address (chat completions).
        let tr = resolve_feature(&s.api_providers, &s.primary_provider_id, &s.api_features, Feature::Translation).unwrap();
        assert_eq!((tr.provider.id.as_str(), tr.model_ok()), ("ds", true));
        // ASR and TTS now use the custom preset's protocols and need a model: "not configured".
        let asr = resolve_feature(&s.api_providers, &s.primary_provider_id, &s.api_features, Feature::Asr).unwrap();
        assert_eq!(asr.asr_protocol, AsrProtocol::ChatAudio);
        assert!(!asr.model_ok());
        let tts = resolve_feature(&s.api_providers, &s.primary_provider_id, &s.api_features, Feature::Tts).unwrap();
        assert_eq!(tts.tts_protocol, TtsProtocol::OpenAiSpeech);
        assert!(!tts.model_ok());

        // Saving writes the converted values; loading again is stable.
        store.save(&s).unwrap();
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(!text.contains("deepseek-asr") && !text.contains("deepseek-tts") && !text.contains("\"deepseek\""), "{text}");
        assert_eq!(store.load().settings, s);
    }

    #[cfg(windows)]
    #[test]
    fn migrate_legacy_writes_provider_secrets_and_a_backup_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(
            store.path(),
            r#"{"TranslationModel":"qwen-plus","TranslationTimeoutSeconds":30,"AsrApiModel":"qwen-omni","AsrApiTimeoutSeconds":120,"AsrApiMaxConcurrency":3,"CaptionMode":"LlmApi"}"#,
        )
        .unwrap();
        let secrets_dir = dir.path().join("secrets");
        let secrets = crate::SecretStore::new(&secrets_dir).unwrap();
        let url = "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions";
        secrets.save_endpoint(url).unwrap();
        secrets.save_api_key("same-key").unwrap();
        secrets.save_asr_endpoint(url).unwrap();
        secrets.save_asr_api_key("same-key").unwrap();

        let mut s = store.load().settings;
        let report = migrate_legacy(&store, &mut s, &secrets, &LegacyDefaults::default()).unwrap();
        assert!(report.migrated);
        assert_eq!(report.providers, 1);
        assert!(report.unreadable.is_empty());
        let backup = report.backup.unwrap();
        assert!(std::fs::read_to_string(&backup).unwrap().contains("qwen-omni"), "backup holds the old file");
        assert_eq!(s.api_settings_version, API_SETTINGS_VERSION);
        let p = &s.api_providers[0];
        assert_eq!((p.preset.as_str(), p.region.as_str(), p.timeout_seconds), (PRESET_BAILIAN, "cn", 120));
        assert_eq!(secrets.read_provider_key(&p.id).unwrap(), "same-key");
        assert_eq!(secrets.read_provider_url(&p.id).unwrap().as_deref(), Some(url));
        assert_eq!(s.api_features.asr.model, "qwen-omni");
        assert_eq!(s.api_features.translation.model, "qwen-plus");
        assert_eq!(s.api_features.asr.max_concurrency, 3);
        // Legacy secret files stay. The settings file no longer contains the legacy keys.
        assert_eq!(secrets.read_api_key().unwrap(), "same-key");
        let saved = std::fs::read_to_string(store.path()).unwrap();
        assert!(!saved.contains("AsrApiModel") && !saved.contains("TranslationModel"), "{saved}");
        let reloaded = store.load().settings;
        assert_eq!(reloaded.api_providers, s.api_providers);
        assert_eq!(reloaded.api_features, s.api_features);
        assert_eq!(reloaded.api_settings_version, s.api_settings_version);
        assert!(reloaded.asr_api_model.is_empty(), "legacy fields are not written back");
        assert_eq!(s.asr_api_model, "qwen-omni");

        // Second run: nothing happens, the backup is not overwritten.
        std::fs::write(&backup, "first").unwrap();
        let mut again = reloaded;
        let report = migrate_legacy(&store, &mut again, &secrets, &LegacyDefaults::default()).unwrap();
        assert!(!report.migrated);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "first");
    }

    #[cfg(windows)]
    #[test]
    fn migration_uses_admin_defaults_and_survives_unreadable_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        let secrets_dir = dir.path().join("secrets");
        let secrets = crate::SecretStore::new(&secrets_dir).unwrap();
        std::fs::write(secrets_dir.join("asr.key"), b"garbage").unwrap();
        secrets.save_asr_endpoint("https://asr.example/v1/chat/completions").unwrap();
        let defaults = LegacyDefaults {
            translation_endpoint: "https://admin.example/v1/chat/completions".into(),
            translation_model: "admin-model".into(),
            translation_api_version: String::new(),
        };
        let mut s = crate::UserSettings::default();
        let report = migrate_legacy(&store, &mut s, &secrets, &defaults).unwrap();
        assert_eq!(report.unreadable, vec!["asr.key"]);
        assert_eq!(report.backup, None, "no settings file yet");
        assert_eq!(s.api_providers.len(), 2);
        assert_eq!(s.api_features.translation.model, "admin-model");
        assert!(!secrets.has_provider_key(&s.api_features.asr.provider_id));
        assert!(secrets_dir.join("asr.key").is_file(), "the unreadable file is kept");
    }
}
