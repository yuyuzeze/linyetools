//! `appsettings.json` next to the executable: PascalCase keys, every field optional, validated at
//! startup like the .NET `KikuCaptionOptionsValidator`.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub speech: SpeechSettings,
    pub translation: TranslationSettings,
    pub recording: RecordingSettings,
    pub subtitle: SubtitleSettings,
    pub storage: StorageSettings,
    pub model_download: ModelDownloadSettings,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            speech: SpeechSettings::default(),
            translation: TranslationSettings::default(),
            recording: RecordingSettings::default(),
            subtitle: SubtitleSettings::default(),
            storage: StorageSettings::default(),
            model_download: ModelDownloadSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SpeechSettings {
    /// "Whisper" (default) or "SpeechCpp".
    pub engine: String,
    pub speech_cpp_model: String,
    pub model: String,
    pub compute_type: String,
    pub language: String,
    pub beam_size: i32,
    pub partial_interval_ms: i32,
    pub silence_final_ms: i32,
    pub stable_repeat_count: i32,
    pub max_sentence_seconds: f64,
    pub max_wait_seconds: f64,
    /// Per-language decoding context ("ja"/"zh"), seeding the built-in dictionaries.
    pub contexts: BTreeMap<String, SpeechContextSettings>,
    /// Empty = auto-detect `tools/kiku-worker/kiku-worker.exe`.
    pub worker_executable: Option<String>,
    /// Empty = `<app>/models/whisper-cpp`.
    pub model_directory: Option<String>,
}

impl Default for SpeechSettings {
    fn default() -> Self {
        Self {
            engine: "Whisper".into(),
            speech_cpp_model: "haas-ja-v1.0".into(),
            model: "small".into(),
            compute_type: "int8".into(),
            language: "ja".into(),
            beam_size: 2,
            partial_interval_ms: 2000,
            silence_final_ms: 700,
            stable_repeat_count: 2,
            max_sentence_seconds: 12.0,
            max_wait_seconds: 20.0,
            contexts: BTreeMap::new(),
            worker_executable: None,
            model_directory: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SpeechContextSettings {
    pub initial_prompt: String,
    pub hotwords: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TranslationSettings {
    pub enabled: bool,
    pub endpoint: String,
    pub model: String,
    pub api_version: String,
    /// Bearer | ApiKeyHeader | None.
    pub authentication_mode: String,
    pub header_name: String,
    pub proxy: String,
    pub timeout_seconds: i32,
    pub max_retries: i32,
    pub max_queue_length: i32,
    pub max_concurrency: i32,
    pub max_input_characters: i32,
    pub source_language: String,
    pub target_language: String,
}

impl Default for TranslationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: String::new(),
            model: String::new(),
            api_version: String::new(),
            authentication_mode: "Bearer".into(),
            header_name: "Authorization".into(),
            proxy: String::new(),
            timeout_seconds: 30,
            max_retries: 3,
            max_queue_length: 100,
            max_concurrency: 1,
            max_input_characters: 4000,
            source_language: "ja".into(),
            target_language: "zh".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RecordingSettings {
    pub frame_rate: i32,
    pub preferred_encoder: String,
    pub fallback_encoder: String,
    pub audio_sample_rate: i32,
    #[serde(rename = "FFmpegPath")]
    pub ffmpeg_path: Option<String>,
}

impl Default for RecordingSettings {
    fn default() -> Self {
        Self {
            frame_rate: 15,
            preferred_encoder: "h264_qsv".into(),
            fallback_encoder: "libx264".into(),
            audio_sample_rate: 48000,
            ffmpeg_path: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SubtitleSettings {
    pub font_size: f64,
    pub opacity: f64,
    pub max_lines: i32,
    pub click_through: bool,
}

impl Default for SubtitleSettings {
    fn default() -> Self {
        Self { font_size: 26.0, opacity: 0.85, max_lines: 4, click_through: false }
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

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ModelDownloadSettings {
    pub enabled: bool,
    pub base_url: String,
    pub max_redirects: u32,
}

impl Default for ModelDownloadSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            base_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/".into(),
            max_redirects: 5,
        }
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
        let mut e = Vec::new();
        if self.speech.beam_size < 1 {
            e.push("Speech.BeamSize must be at least 1.");
        }
        if !(1..=60).contains(&self.recording.frame_rate) {
            e.push("Recording.FrameRate must be between 1 and 60.");
        }
        if self.recording.audio_sample_rate <= 0 {
            e.push("Recording.AudioSampleRate must be positive.");
        }
        if self.subtitle.font_size <= 0.0 {
            e.push("Subtitle.FontSize must be positive.");
        }
        if !(0.0..=1.0).contains(&self.subtitle.opacity) {
            e.push("Subtitle.Opacity must be between 0 and 1.");
        }
        if self.subtitle.max_lines < 1 {
            e.push("Subtitle.MaxLines must be at least 1.");
        }
        if self.storage.minimum_free_space_gb < 0.0 {
            e.push("Storage.MinimumFreeSpaceGb cannot be negative.");
        }
        if self.storage.log_retention_days < 1 {
            e.push("Storage.LogRetentionDays must be at least 1.");
        }
        if self.storage.output_directory.trim().is_empty() {
            e.push("Storage.OutputDirectory is required.");
        }
        if self.translation.timeout_seconds <= 0 {
            e.push("Translation.TimeoutSeconds must be positive.");
        }
        if self.translation.max_retries < 0 {
            e.push("Translation.MaxRetries cannot be negative.");
        }
        if self.translation.max_queue_length < 1 {
            e.push("Translation.MaxQueueLength must be at least 1.");
        }
        if self.translation.enabled && self.translation.endpoint.trim().is_empty() {
            e.push("Translation.Endpoint is required when translation is enabled.");
        }
        if e.is_empty() { Ok(()) } else { Err(ConfigError::Invalid(e.join("\n"))) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_appsettings_parses() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../src/KikuCaption.App/appsettings.json");
        let cfg = AppConfig::load(&path).unwrap();
        assert_eq!(cfg.speech.beam_size, 2);
        assert!(cfg.speech.contexts["ja"].hotwords.contains(&"施策".to_string()));
        assert!(cfg.model_download.base_url.starts_with("https://"));
    }

    #[test]
    fn invalid_values_are_reported() {
        let cfg: AppConfig = serde_json::from_str(r#"{"Subtitle":{"Opacity":2},"Recording":{"FrameRate":0}}"#).unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("Opacity") && err.contains("FrameRate"), "{err}");
    }
}
