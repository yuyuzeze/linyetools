//! `appsettings.json` next to the executable: PascalCase keys, every field optional, validated at
//! startup like the .NET `KikuCaptionOptionsValidator`.
//!
//! Unknown keys are ignored (`AppConfig` has no `deny_unknown_fields`), so an older file that still
//! has `Speech.Language`, `Speech.Contexts`, `Recording`, `Subtitle`, `RemoteResources`, `Updates`
//! or the retired translation knobs still loads. Only the fields below are read.

use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub speech: SpeechSettings,
    pub translation: TranslationSettings,
    pub storage: StorageSettings,
    pub model_download: ModelDownloadSettings,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SpeechSettings {
    /// How often local mode re-decodes the VAD segment that is still open.
    pub partial_interval_ms: i32,
    /// Empty = `<app>/models/sherpa`; a relative path is resolved against the app directory.
    pub model_directory: Option<String>,
    /// Silero VAD speech probability threshold (0–1).
    pub vad_threshold: f32,
    pub vad_min_silence_ms: i32,
    pub vad_min_speech_ms: i32,
    /// A longer speech run is cut into segments of at most this length.
    pub vad_max_speech_seconds: f64,
    /// Cosine similarity at or above which a voiceprint joins an existing speaker.
    pub speaker_threshold: f32,
    pub max_speakers: i32,
    /// ONNX Runtime threads per model.
    pub num_threads: i32,
}

impl Default for SpeechSettings {
    fn default() -> Self {
        Self {
            partial_interval_ms: 1000,
            model_directory: None,
            vad_threshold: 0.5,
            vad_min_silence_ms: 500,
            vad_min_speech_ms: 250,
            vad_max_speech_seconds: 15.0,
            speaker_threshold: 0.6,
            max_speakers: 8,
            num_threads: 4,
        }
    }
}

impl SpeechSettings {
    fn problems(&self) -> Vec<&'static str> {
        let mut e = Vec::new();
        if !(self.vad_threshold > 0.0 && self.vad_threshold < 1.0) {
            e.push("Speech.VadThreshold must be between 0 and 1.");
        }
        if self.vad_min_silence_ms <= 0 || self.vad_min_speech_ms <= 0 {
            e.push("Speech.VadMinSilenceMs and Speech.VadMinSpeechMs must be positive.");
        }
        if self.vad_max_speech_seconds <= 0.0 {
            e.push("Speech.VadMaxSpeechSeconds must be positive.");
        }
        if !(self.speaker_threshold > 0.0 && self.speaker_threshold <= 1.0) {
            e.push("Speech.SpeakerThreshold must be in (0, 1].");
        }
        if !(1..=64).contains(&self.max_speakers) {
            e.push("Speech.MaxSpeakers must be between 1 and 64.");
        }
        if !(1..=64).contains(&self.num_threads) {
            e.push("Speech.NumThreads must be between 1 and 64.");
        }
        e
    }
}

/// What the app still reads from `Translation`. `endpoint` / `model` / `api_version` are only the
/// one-time legacy migration defaults (`LegacyDefaults` in `kiku-app`); the shipped file omits
/// them (empty). Authentication, proxy, timeout, retries and the target language live on the
/// provider profile and the UI language, not here.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TranslationSettings {
    pub enabled: bool,
    pub endpoint: String,
    pub model: String,
    pub api_version: String,
    pub max_concurrency: i32,
    pub source_language: String,
}

impl Default for TranslationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: String::new(),
            model: String::new(),
            api_version: String::new(),
            // Independent captions do not share context, so the default queue runs two at once.
            // The shipped appsettings.json sets 1; an absent file uses this.
            max_concurrency: 2,
            source_language: "ja".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct StorageSettings {
    pub output_directory: String,
    pub minimum_free_space_gb: f64,
    pub log_retention_days: i32,
}

impl Default for StorageSettings {
    fn default() -> Self {
        Self { output_directory: "Meetings".into(), minimum_free_space_gb: 2.0, log_retention_days: 14 }
    }
}

/// One-click component downloads. Every file has its own pinned HTTPS URL in the component
/// catalog (`kiku-components`), so there is no base URL to configure.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ModelDownloadSettings {
    pub enabled: bool,
    pub max_redirects: u32,
}

impl Default for ModelDownloadSettings {
    fn default() -> Self {
        Self { enabled: true, max_redirects: 5 }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("无法读取配置文件 {path}：{source}")]
    Read { path: String, source: std::io::Error },
    #[error("配置文件 {path} 格式错误：{source}")]
    Parse { path: String, source: serde_json::Error },
    #[error("配置文件校验失败：\n{0}")]
    Invalid(String),
}

impl AppConfig {
    /// Missing file = defaults; a malformed or invalid file is an error (shown at startup).
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => return Err(ConfigError::Read { path: path.display().to_string(), source }),
        };
        let cfg: Self = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|source| ConfigError::Parse { path: path.display().to_string(), source })?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut e = self.speech.problems();
        if self.storage.minimum_free_space_gb < 0.0 {
            e.push("Storage.MinimumFreeSpaceGb cannot be negative.");
        }
        if self.storage.log_retention_days < 1 {
            e.push("Storage.LogRetentionDays must be at least 1.");
        }
        if self.storage.output_directory.trim().is_empty() {
            e.push("Storage.OutputDirectory is required.");
        }
        if e.is_empty() { Ok(()) } else { Err(ConfigError::Invalid(e.join("\n"))) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_appsettings_parses_and_validates() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("appsettings.json");
        let text = std::fs::read_to_string(&path).unwrap();
        for gone in [
            "SilenceFinalMs",
            "StableRepeatCount",
            "MaxSentenceSeconds",
            "MaxWaitSeconds",
            "Contexts",
            "AuthenticationMode",
            "MaxQueueLength",
            "MaxInputCharacters",
            "TargetLanguage",
            "Recording",
            "Subtitle",
            "RemoteResources",
            "Updates",
        ] {
            assert!(!text.contains(gone), "{gone} is still in the shipped file");
        }
        let cfg = AppConfig::load(&path).unwrap();
        assert_eq!(cfg.speech.partial_interval_ms, 1000);
        assert_eq!(cfg.speech.vad_threshold, 0.5);
        assert_eq!((cfg.speech.vad_min_silence_ms, cfg.speech.vad_min_speech_ms), (500, 250));
        assert_eq!(cfg.speech.vad_max_speech_seconds, 15.0);
        assert_eq!((cfg.speech.speaker_threshold, cfg.speech.max_speakers, cfg.speech.num_threads), (0.6, 8, 4));
        assert!(cfg.speech.model_directory.as_deref().unwrap_or("").is_empty());
        assert!(!cfg.translation.enabled);
        assert!(cfg.translation.endpoint.is_empty() && cfg.translation.model.is_empty() && cfg.translation.api_version.is_empty());
        assert_eq!((cfg.translation.max_concurrency, cfg.translation.source_language.as_str()), (1, "ja"));
        assert_eq!(cfg.storage.log_retention_days, 14);
        assert!(cfg.model_download.enabled);
    }

    #[test]
    fn an_old_whisper_speech_section_still_loads() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{"Speech":{"Engine":"Whisper","Model":"small","BeamSize":2,"WorkerExecutable":"x.exe","ModelDirectory":"models\\sherpa"},
                "ModelDownload":{"BaseUrl":"https://huggingface.co/x/"}}"#,
        )
        .unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.speech.model_directory.as_deref(), Some(r"models\sherpa"));
        assert_eq!(cfg.speech.num_threads, 4);
    }

    #[test]
    fn old_appsettings_with_removed_keys_still_loads() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{
                "Speech": {
                    "Language": "zh",
                    "PartialIntervalMs": 800,
                    "SilenceFinalMs": 1,
                    "StableRepeatCount": 9,
                    "MaxSentenceSeconds": 99,
                    "MaxWaitSeconds": 99,
                    "ModelDirectory": "models\\sherpa",
                    "VadThreshold": 0.4,
                    "Contexts": {"ja": {"InitialPrompt": "DMOの施策", "Hotwords": ["施策"]}}
                },
                "Translation": {
                    "Enabled": true,
                    "Endpoint": "https://old.example/v1/chat/completions",
                    "Model": "gpt-x",
                    "ApiVersion": "2024-01-01",
                    "AuthenticationMode": "Bearer",
                    "HeaderName": "Authorization",
                    "Proxy": "http://proxy",
                    "TimeoutSeconds": 0,
                    "MaxRetries": -1,
                    "MaxQueueLength": 0,
                    "MaxConcurrency": 3,
                    "MaxInputCharacters": 10,
                    "SourceLanguage": "en",
                    "TargetLanguage": "ja"
                },
                "Recording": {"FrameRate": 0, "PreferredEncoder": "x", "FallbackEncoder": "libx264", "AudioSampleRate": -1, "FFmpegPath": "ffmpeg.exe"},
                "Subtitle": {"FontSize": 0, "Opacity": 2, "MaxLines": 0, "ClickThrough": true},
                "Storage": {"OutputDirectory": "Meetings", "MinimumFreeSpaceGb": 2, "LogRetentionDays": 30},
                "RemoteResources": {"Enabled": true, "ManifestUrl": "http://x", "AllowInsecureHttp": true},
                "Updates": {"Enabled": true, "Channel": "beta", "CheckOnStartup": true},
                "ModelDownload": {"Enabled": false, "BaseUrl": "https://example.invalid/"}
            }"#,
        )
        .unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.speech.partial_interval_ms, 800);
        assert_eq!(cfg.speech.model_directory.as_deref(), Some(r"models\sherpa"));
        assert_eq!(cfg.speech.vad_threshold, 0.4);
        assert!(cfg.translation.enabled);
        assert_eq!(cfg.translation.endpoint, "https://old.example/v1/chat/completions");
        assert_eq!(cfg.translation.model, "gpt-x");
        assert_eq!(cfg.translation.api_version, "2024-01-01");
        assert_eq!((cfg.translation.max_concurrency, cfg.translation.source_language.as_str()), (3, "en"));
        assert!(!cfg.model_download.enabled);
        assert_eq!(cfg.storage.log_retention_days, 30);
    }

    #[test]
    fn invalid_values_are_reported() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{"Subtitle":{"Opacity":2},"Recording":{"FrameRate":0},"Speech":{"VadThreshold":1.5,"SpeakerThreshold":0,"MaxSpeakers":0,"NumThreads":0},"Storage":{"LogRetentionDays":0,"OutputDirectory":"","MinimumFreeSpaceGb":-1}}"#,
        )
        .unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        for field in ["VadThreshold", "SpeakerThreshold", "MaxSpeakers", "NumThreads", "LogRetentionDays", "OutputDirectory", "MinimumFreeSpaceGb"] {
            assert!(err.contains(field), "{field}: {err}");
        }
        assert!(!err.contains("Opacity") && !err.contains("FrameRate"), "{err}");
    }
}
