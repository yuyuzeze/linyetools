//! `appsettings.json` next to the executable: PascalCase keys, every field optional, validated at
//! startup like the .NET `KikuCaptionOptionsValidator`.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub speech: SpeechSettings,
    pub translation: TranslationSettings,
    pub recording: RecordingSettings,
    pub subtitle: SubtitleSettings,
    pub storage: StorageSettings,
    pub model_download: ModelDownloadSettings,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SpeechSettings {
    pub language: String,
    /// How often local mode re-decodes the VAD segment that is still open.
    pub partial_interval_ms: i32,
    /// Kept so older appsettings.json files still load. The VAD pipeline does not read it.
    pub silence_final_ms: i32,
    /// Kept so older appsettings.json files still load. The VAD pipeline does not read it.
    pub stable_repeat_count: i32,
    /// Kept so older appsettings.json files still load. The VAD pipeline does not read it.
    pub max_sentence_seconds: f64,
    /// Kept so older appsettings.json files still load. The VAD pipeline does not read it.
    pub max_wait_seconds: f64,
    /// Per-language decoding context ("ja"/"zh"), seeding the built-in dictionaries.
    pub contexts: BTreeMap<String, SpeechContextSettings>,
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
            language: "ja".into(),
            partial_interval_ms: 1000,
            silence_final_ms: 700,
            stable_repeat_count: 2,
            max_sentence_seconds: 12.0,
            max_wait_seconds: 20.0,
            contexts: BTreeMap::new(),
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
            // Independent captions do not share context, so the default queue runs two at once.
            max_concurrency: 2,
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
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("appsettings.json");
        let cfg = AppConfig::load(&path).unwrap();
        assert_eq!(cfg.speech.vad_threshold, 0.5);
        assert_eq!((cfg.speech.vad_min_silence_ms, cfg.speech.vad_min_speech_ms), (500, 250));
        assert_eq!(cfg.speech.vad_max_speech_seconds, 15.0);
        assert_eq!((cfg.speech.speaker_threshold, cfg.speech.max_speakers, cfg.speech.num_threads), (0.6, 8, 4));
        assert!(cfg.speech.model_directory.as_deref().unwrap_or("").is_empty());
        assert!(cfg.speech.contexts["ja"].hotwords.contains(&"施策".to_string()));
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
    fn invalid_values_are_reported() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{"Subtitle":{"Opacity":2},"Recording":{"FrameRate":0},"Speech":{"VadThreshold":1.5,"SpeakerThreshold":0,"MaxSpeakers":0,"NumThreads":0}}"#,
        )
        .unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        for field in ["Opacity", "FrameRate", "VadThreshold", "SpeakerThreshold", "MaxSpeakers", "NumThreads"] {
            assert!(err.contains(field), "{field}: {err}");
        }
    }
}
