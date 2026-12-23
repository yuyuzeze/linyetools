//! `%LOCALAPPDATA%\KikuCaption\settings.json`: non-sensitive user preferences. The file is written
//! with PascalCase keys exactly like the .NET `UserSettingsStore`, so either version can read it.
//! Unknown keys are ignored; missing keys take their defaults.

use kiku_core::CaptionMode;
use serde::{Deserialize, Deserializer, Serialize};
use std::path::{Path, PathBuf};

/// Catalog id of the default local CTC model (Parakeet TDT-CTC 0.6B ja, int8).
pub const DEFAULT_LOCAL_ASR_MODEL: &str = "parakeet-tdt_ctc-0.6b-ja";

/// Authentication modes shared by the translation and ASR APIs.
pub const AUTH_MODES: [&str; 3] = ["Bearer", "ApiKeyHeader", "None"];

pub const ASR_API_TIMEOUT_SECONDS: std::ops::RangeInclusive<i32> = 5..=600;
pub const ASR_API_MAX_RETRIES: std::ops::RangeInclusive<i32> = 0..=10;
pub const ASR_API_MAX_CONCURRENCY: std::ops::RangeInclusive<i32> = 1..=8;
pub const VOICE_MONITOR_VOLUME: std::ops::RangeInclusive<f32> = 0.0..=1.0;
pub const VOICE_PRE_ROLL_MS: std::ops::RangeInclusive<u32> = 0..=1000;
pub const VOICE_MIN_HOLD_MS: std::ops::RangeInclusive<u32> = 0..=2000;
pub const VOICE_MAX_HOLD_SECONDS: std::ops::RangeInclusive<u32> = 5..=300;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UserSettings {
    pub output_directory: Option<String>,
    pub recognition_language: String,
    /// `LocalCtc` (default) or `LlmApi`; an unknown value loads as the default.
    #[serde(deserialize_with = "lenient_caption_mode")]
    pub caption_mode: CaptionMode,
    /// Component catalog id of the Japanese local model. Older builds pick the local model with
    /// it; the local model now follows [`Self::local_recognition_language`].
    pub local_asr_model: String,
    /// Language of the local caption mode: `ja` (default), `en` or `zh`. Each has its own model.
    pub local_recognition_language: String,
    /// Local voiceprint clustering ("S1", "S2", ...) in both caption modes.
    pub speaker_labels: bool,
    /// Remember named speakers' voiceprints on this PC and reuse them in later group meetings.
    /// Off by default. Single-presenter meetings never read or write them, and the switch does
    /// nothing while [`Self::speaker_labels`] is off.
    pub remember_speaker_voices: bool,
    #[serde(rename = "FFmpegPath")]
    pub ffmpeg_path: Option<String>,
    pub capture_type: String,
    pub capture_target: Option<String>,
    pub frame_rate: i32,
    pub preferred_encoder: String,
    pub record_system_audio: bool,
    pub record_microphone: bool,
    pub microphone_device_id: Option<String>,
    pub close_to_tray: bool,
    pub enable_speech_recognition: bool,
    /// Output language of the meeting minutes (zh / ja / en); `None` follows the UI language.
    pub summary_output_language: Option<String>,
    /// Rolling meeting minutes while a meeting runs (滚动生成纪要). Missing from older files: on.
    pub minutes_rolling: bool,
    /// The user dismissed the one-time notice that minutes send meeting text to the cloud API.
    pub minutes_privacy_ack: bool,
    /// Last meeting type chosen in the start dialog: `single` or `group`.
    pub meeting_type: String,
    pub translation_enabled: bool,
    /// Cut long speech into caption-sized pieces at breathing pauses (`kiku_speech::split`).
    /// Off, a caption waits for the speaker to pause. Missing from older files: on.
    pub sentence_split_enabled: bool,
    /// Legacy translation settings. `migrate_legacy` / `plan_migration` (and kiku-cli) still read
    /// them from an old file. They are not written back, so a save drops the keys.
    #[serde(skip_serializing)]
    pub translation_model: String,
    #[serde(skip_serializing)]
    pub translation_api_version: String,
    #[serde(skip_serializing)]
    pub translation_auth_mode: String,
    #[serde(skip_serializing)]
    pub translation_header_name: String,
    #[serde(skip_serializing)]
    pub translation_proxy: String,
    /// Not read anymore (the live target is the UI language). Still accepted on load so an old
    /// file does not have to be rewritten just to drop the key; a save omits it.
    #[serde(skip_serializing)]
    pub translation_target_language: String,
    #[serde(skip_serializing)]
    pub translation_timeout_seconds: i32,
    #[serde(skip_serializing)]
    pub translation_max_retries: i32,
    /// Legacy ASR API settings, same rule as the `Translation*` fields above: deserialized for
    /// the one-time migration, never serialized.
    #[serde(skip_serializing)]
    pub asr_api_model: String,
    /// Bearer | ApiKeyHeader | None.
    #[serde(skip_serializing)]
    pub asr_api_auth_mode: String,
    #[serde(skip_serializing)]
    pub asr_api_header_name: String,
    #[serde(skip_serializing)]
    pub asr_api_proxy: String,
    #[serde(skip_serializing)]
    pub asr_api_timeout_seconds: i32,
    #[serde(skip_serializing)]
    pub asr_api_max_retries: i32,
    #[serde(skip_serializing)]
    pub asr_api_max_concurrency: i32,
    pub subtitle_font_size: f64,
    pub subtitle_opacity: f64,
    pub click_through: bool,
    pub auto_scroll: bool,
    /// "zh-CN", "en-US" or "ja-JP".
    pub ui_language: String,
    /// Not used anymore (startup no longer opens the recent meeting). Still accepted on load so
    /// an old file does not have to be rewritten just to drop the key; a save omits it.
    #[serde(skip_serializing)]
    pub load_recent_on_startup: bool,
    pub default_show_overlay: bool,
    pub subtitle_font_family: String,
    pub subtitle_max_lines: i32,
    pub subtitle_topmost: bool,
    pub subtitle_show_original: bool,
    pub subtitle_show_translation: bool,
    pub subtitle_original_color: String,
    pub subtitle_translation_color: String,
    pub subtitle_partial_opacity: f64,
    /// Provider profiles (base URL and key are DPAPI secrets keyed by provider id).
    pub api_providers: Vec<crate::api::ApiProvider>,
    /// Used by every feature that does not pick its own provider.
    pub primary_provider_id: String,
    /// Provider and model per feature (speech recognition, translation, summary, TTS).
    pub api_features: crate::api::ApiFeatures,
    /// 0 = the `Translation*` / `AsrApi*` fields have not been migrated into providers yet.
    pub api_settings_version: i32,
    /// The user finished the VB-CABLE install step in this app. The driver itself is detected separately.
    pub voice_installed: bool,
    /// Push-to-talk is running (hotkey registered). Stays false until installed.
    pub voice_enabled: bool,
    pub voice_hotkey: String,
    /// Legacy cancel hotkey. Still accepted on load; a save omits it. The queue is no longer
    /// cleared from the UI or a hotkey (disable and shutdown still cancel the session).
    #[serde(skip_serializing)]
    pub voice_cancel_hotkey: String,
    /// `auto` or a language id (`ja`, `en`, `zh`, ...).
    pub voice_source_language: String,
    /// `auto` (the other side's recognition language, resolved when an utterance starts),
    /// `en`, `ja` or `zh`. Fresh settings use `auto`; a file that already stores a value keeps it.
    pub voice_target_language: String,
    /// Empty = follow [`Self::microphone_device_id`], then the default microphone.
    pub voice_microphone_device_id: String,
    /// Empty = the first render endpoint whose name contains "CABLE Input".
    pub voice_output_device_id: String,
    /// Empty = do not monitor.
    pub voice_monitor_device_id: String,
    pub voice_monitor_volume: f32,
    /// While the hotkey is up, copy the microphone through to CABLE Input.
    pub voice_passthrough: bool,
    /// Write each interpreted sentence into the meeting captions.
    pub voice_write_to_captions: bool,
    pub voice_pre_roll_ms: u32,
    pub voice_min_hold_ms: u32,
    pub voice_max_hold_seconds: u32,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            output_directory: None,
            // New installs. Local caption mode still recognizes Japanese; API mode treats this as
            // "no language hint". A file that already stores RecognitionLanguage keeps that value.
            recognition_language: "auto".into(),
            caption_mode: CaptionMode::LocalCtc,
            local_asr_model: DEFAULT_LOCAL_ASR_MODEL.into(),
            local_recognition_language: "ja".into(),
            speaker_labels: true,
            remember_speaker_voices: false,
            ffmpeg_path: None,
            capture_type: "screen".into(),
            capture_target: None,
            frame_rate: 15,
            preferred_encoder: "h264_qsv".into(),
            record_system_audio: true,
            record_microphone: true,
            microphone_device_id: None,
            close_to_tray: false,
            enable_speech_recognition: true,
            summary_output_language: None,
            minutes_rolling: true,
            minutes_privacy_ack: false,
            meeting_type: "group".into(),
            translation_enabled: false,
            sentence_split_enabled: true,
            translation_model: String::new(),
            translation_api_version: String::new(),
            translation_auth_mode: "Bearer".into(),
            translation_header_name: "Authorization".into(),
            translation_proxy: String::new(),
            translation_target_language: "zh".into(),
            translation_timeout_seconds: 30,
            translation_max_retries: 3,
            asr_api_model: String::new(),
            asr_api_auth_mode: "Bearer".into(),
            asr_api_header_name: "Authorization".into(),
            asr_api_proxy: String::new(),
            asr_api_timeout_seconds: 60,
            asr_api_max_retries: 2,
            asr_api_max_concurrency: 2,
            subtitle_font_size: 26.0,
            subtitle_opacity: 0.85,
            click_through: false,
            auto_scroll: true,
            ui_language: "zh-CN".into(),
            load_recent_on_startup: false,
            default_show_overlay: false,
            subtitle_font_family: "Segoe UI, Microsoft YaHei UI".into(),
            subtitle_max_lines: 4,
            subtitle_topmost: true,
            subtitle_show_original: true,
            subtitle_show_translation: true,
            subtitle_original_color: "#F5F5F5".into(),
            subtitle_translation_color: "#6FC3FF".into(),
            subtitle_partial_opacity: 0.6,
            api_providers: Vec::new(),
            primary_provider_id: String::new(),
            api_features: crate::api::ApiFeatures::default(),
            // Migration runs once on every install; with no legacy settings it only bumps this.
            api_settings_version: 0,
            voice_installed: false,
            voice_enabled: false,
            voice_hotkey: "Ctrl+Alt+Space".into(),
            voice_cancel_hotkey: "Ctrl+Alt+Backspace".into(),
            voice_source_language: "auto".into(),
            voice_target_language: "auto".into(),
            voice_microphone_device_id: String::new(),
            voice_output_device_id: String::new(),
            voice_monitor_device_id: String::new(),
            voice_monitor_volume: 0.6,
            voice_passthrough: true,
            voice_write_to_captions: true,
            voice_pre_roll_ms: 300,
            voice_min_hold_ms: 300,
            voice_max_hold_seconds: 60,
        }
    }
}

fn lenient_caption_mode<'de, D: Deserializer<'de>>(d: D) -> Result<CaptionMode, D::Error> {
    Ok(Option::<String>::deserialize(d)?.map(|s| CaptionMode::parse_or_default(&s)).unwrap_or_default())
}

impl UserSettings {
    /// Problems a settings page should report before saving (empty when valid).
    pub fn validate(&self) -> Vec<&'static str> {
        let mut e = Vec::new();
        if self.local_asr_model.trim().is_empty() {
            e.push("LocalAsrModel is required.");
        }
        if !AUTH_MODES.contains(&self.asr_api_auth_mode.as_str()) {
            e.push("AsrApiAuthMode must be Bearer, ApiKeyHeader or None.");
        }
        if self.asr_api_auth_mode != "None" && self.asr_api_header_name.trim().is_empty() {
            e.push("AsrApiHeaderName is required unless AsrApiAuthMode is None.");
        }
        if !ASR_API_TIMEOUT_SECONDS.contains(&self.asr_api_timeout_seconds) {
            e.push("AsrApiTimeoutSeconds must be between 5 and 600.");
        }
        if !ASR_API_MAX_RETRIES.contains(&self.asr_api_max_retries) {
            e.push("AsrApiMaxRetries must be between 0 and 10.");
        }
        if !ASR_API_MAX_CONCURRENCY.contains(&self.asr_api_max_concurrency) {
            e.push("AsrApiMaxConcurrency must be between 1 and 8.");
        }
        if !self.voice_monitor_volume.is_finite() || !VOICE_MONITOR_VOLUME.contains(&self.voice_monitor_volume) {
            e.push("VoiceMonitorVolume must be between 0 and 1.");
        }
        if !VOICE_PRE_ROLL_MS.contains(&self.voice_pre_roll_ms) {
            e.push("VoicePreRollMs must be between 0 and 1000.");
        }
        if !VOICE_MIN_HOLD_MS.contains(&self.voice_min_hold_ms) {
            e.push("VoiceMinHoldMs must be between 0 and 2000.");
        }
        if !VOICE_MAX_HOLD_SECONDS.contains(&self.voice_max_hold_seconds) {
            e.push("VoiceMaxHoldSeconds must be between 5 and 300.");
        }
        e
    }

    /// Repairs out-of-range values from a hand-edited or older file instead of rejecting it.
    pub fn normalize(&mut self) {
        let defaults = Self::default();
        if self.local_asr_model.trim().is_empty() {
            self.local_asr_model = defaults.local_asr_model;
        }
        self.local_recognition_language = kiku_core::local_language(&self.local_recognition_language).into();
        if !AUTH_MODES.contains(&self.asr_api_auth_mode.as_str()) {
            self.asr_api_auth_mode = defaults.asr_api_auth_mode;
        }
        if self.asr_api_header_name.trim().is_empty() {
            self.asr_api_header_name = defaults.asr_api_header_name;
        }
        self.asr_api_timeout_seconds = clamp(self.asr_api_timeout_seconds, &ASR_API_TIMEOUT_SECONDS);
        self.asr_api_max_retries = clamp(self.asr_api_max_retries, &ASR_API_MAX_RETRIES);
        self.asr_api_max_concurrency = clamp(self.asr_api_max_concurrency, &ASR_API_MAX_CONCURRENCY);
        let mut seen = std::collections::HashSet::new();
        self.api_providers.retain(|p| crate::api::valid_provider_id(&p.id) && seen.insert(p.id.clone()));
        for p in &mut self.api_providers {
            p.normalize();
        }
        if !self.api_providers.iter().any(|p| p.id == self.primary_provider_id) {
            self.primary_provider_id = self.api_providers.first().map(|p| p.id.clone()).unwrap_or_default();
        }
        self.api_features.drop_unknown_protocols();
        for f in crate::api::Feature::ALL {
            let fs = self.api_features.get_mut(f);
            fs.max_concurrency = clamp(fs.max_concurrency, &crate::api::ASR_MAX_CONCURRENCY);
        }
        self.voice_monitor_volume = if self.voice_monitor_volume.is_finite() {
            self.voice_monitor_volume.clamp(*VOICE_MONITOR_VOLUME.start(), *VOICE_MONITOR_VOLUME.end())
        } else {
            defaults.voice_monitor_volume
        };
        self.voice_pre_roll_ms = self.voice_pre_roll_ms.clamp(*VOICE_PRE_ROLL_MS.start(), *VOICE_PRE_ROLL_MS.end());
        self.voice_min_hold_ms = self.voice_min_hold_ms.clamp(*VOICE_MIN_HOLD_MS.start(), *VOICE_MIN_HOLD_MS.end());
        self.voice_max_hold_seconds = self.voice_max_hold_seconds.clamp(*VOICE_MAX_HOLD_SECONDS.start(), *VOICE_MAX_HOLD_SECONDS.end());
    }
}

fn clamp(value: i32, range: &std::ops::RangeInclusive<i32>) -> i32 {
    value.clamp(*range.start(), *range.end())
}

/// The per-user data directory: `%LOCALAPPDATA%\KikuCaption` on Windows,
/// `~/Library/Application Support/KikuCaption` on macOS.
#[cfg(not(target_os = "macos"))]
pub fn user_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("KikuCaption")
}

/// The per-user data directory: `%LOCALAPPDATA%\KikuCaption` on Windows,
/// `~/Library/Application Support/KikuCaption` on macOS.
#[cfg(target_os = "macos")]
pub fn user_data_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join("Library").join("Application Support"))
        .unwrap_or_else(std::env::temp_dir)
        .join("KikuCaption")
}

pub struct UserSettingsStore {
    path: PathBuf,
    edition_marker_dir: PathBuf,
}

/// Result of [`UserSettingsStore::load`].
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub settings: UserSettings,
    /// True when the file existed but was corrupt (it was backed up and defaults returned).
    pub was_reset: bool,
    /// True when no file existed yet.
    pub first_launch: bool,
}

impl UserSettingsStore {
    pub fn new(directory: impl AsRef<Path>, edition_marker_dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        std::fs::create_dir_all(directory.as_ref())?;
        Ok(Self { path: directory.as_ref().join("settings.json"), edition_marker_dir: edition_marker_dir.into() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Loaded {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(_) => {
                // First launch: the RecordingOnly edition ships without models, so speech is off.
                let settings = UserSettings {
                    enable_speech_recognition: !self.is_recording_only_edition(),
                    ..UserSettings::default()
                };
                return Loaded { settings, was_reset: false, first_launch: true };
            }
        };
        match serde_json::from_str::<Option<UserSettings>>(text.trim_start_matches('\u{feff}')) {
            Ok(Some(mut settings)) => {
                settings.normalize();
                Loaded { settings, was_reset: false, first_launch: false }
            }
            Ok(None) => Loaded { settings: UserSettings::default(), was_reset: true, first_launch: false },
            Err(_) => {
                let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
                let mut backup = self.path.as_os_str().to_owned();
                backup.push(format!(".corrupt-{stamp}.bak"));
                let _ = std::fs::rename(&self.path, PathBuf::from(backup));
                Loaded { settings: UserSettings::default(), was_reset: true, first_launch: false }
            }
        }
    }

    pub fn save(&self, settings: &UserSettings) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(settings).map_err(std::io::Error::other)?;
        write_atomic(&self.path, json.as_bytes())
    }

    /// Copies `settings.json` to `settings.json.<tag>.bak` unless that backup already exists.
    /// `None` when there is no settings file yet.
    pub fn backup_once(&self, tag: &str) -> std::io::Result<Option<PathBuf>> {
        let mut backup = self.path.as_os_str().to_owned();
        backup.push(format!(".{tag}.bak"));
        let backup = PathBuf::from(backup);
        if !self.path.is_file() {
            return Ok(None);
        }
        if !backup.exists() {
            std::fs::copy(&self.path, &backup)?;
        }
        Ok(Some(backup))
    }

    fn is_recording_only_edition(&self) -> bool {
        std::fs::read_to_string(self.edition_marker_dir.join("edition.txt"))
            .is_ok_and(|t| t.trim().eq_ignore_ascii_case("RecordingOnly"))
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_dotnet_file_and_keeps_pascal_case_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        // A .NET-written file with an unknown key and a missing key.
        std::fs::write(
            store.path(),
            "\u{feff}{\n  \"RecognitionLanguage\": \"zh\",\n  \"FFmpegPath\": \"C:\\\\ff.exe\",\n  \"SomeFutureKey\": 1,\n  \"UiLanguage\": \"ja-JP\"\n}",
        )
        .unwrap();
        let l = store.load();
        assert!(!l.was_reset && !l.first_launch);
        assert_eq!(l.settings.recognition_language, "zh");
        assert_eq!(l.settings.ffmpeg_path.as_deref(), Some("C:\\ff.exe"));
        assert_eq!(l.settings.ui_language, "ja-JP");
        assert_eq!(l.settings.recognition_language, "zh");
        assert!(!l.settings.click_through);
        store.save(&l.settings).unwrap();
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("\"RecognitionLanguage\": \"zh\"") && text.contains("\"FFmpegPath\""), "{text}");
    }

    #[test]
    fn removed_correction_field_and_an_old_target_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(
            store.path(),
            r#"{"RecognitionLanguage":"ja","AutoCorrectAfterMeeting":true,"TranslationTargetLanguage":"en","ClickThrough":false}"#,
        )
        .unwrap();
        let loaded = store.load();
        assert!(!loaded.was_reset);
        assert_eq!(loaded.settings.recognition_language, "ja");
        assert_eq!(loaded.settings.translation_target_language, "en");
        assert!(!loaded.settings.click_through);
    }

    #[test]
    fn local_recognition_language_defaults_to_japanese_and_is_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(store.path(), r#"{"RecognitionLanguage":"zh","LocalAsrModel":"parakeet-tdt_ctc-0.6b-ja"}"#).unwrap();
        let s = store.load().settings;
        assert_eq!((s.local_recognition_language.as_str(), s.recognition_language.as_str()), ("ja", "zh"));
        std::fs::write(store.path(), r#"{"LocalRecognitionLanguage":"EN"}"#).unwrap();
        assert_eq!(store.load().settings.local_recognition_language, "en");
        std::fs::write(store.path(), r#"{"LocalRecognitionLanguage":"auto"}"#).unwrap();
        assert_eq!(store.load().settings.local_recognition_language, "ja");
        let mut zh = UserSettings { local_recognition_language: "zh".into(), ..UserSettings::default() };
        store.save(&zh).unwrap();
        assert!(std::fs::read_to_string(store.path()).unwrap().contains("\"LocalRecognitionLanguage\": \"zh\""));
        zh.normalize();
        assert_eq!(zh.local_recognition_language, "zh");
    }

    #[test]
    fn new_settings_default_to_auto_recognition_and_click_through_off() {
        let fresh = UserSettings::default();
        assert_eq!(fresh.recognition_language, "auto");
        assert!(!fresh.click_through);
    }

    #[test]
    fn old_whisper_settings_still_load_with_the_new_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(
            store.path(),
            r#"{"WhisperModelPath": "C:\\models\\ggml-small.bin", "PrewarmWhisperInBackground": true, "TranslationModel": "gpt"}"#,
        )
        .unwrap();
        let l = store.load();
        assert!(!l.was_reset);
        assert_eq!(l.settings.translation_model, "gpt");
        assert_eq!(l.settings.caption_mode, CaptionMode::LocalCtc);
        assert_eq!(l.settings.local_asr_model, DEFAULT_LOCAL_ASR_MODEL);
        assert!(l.settings.speaker_labels);
        assert!(!l.settings.remember_speaker_voices);
        assert_eq!((l.settings.asr_api_timeout_seconds, l.settings.asr_api_max_retries, l.settings.asr_api_max_concurrency), (60, 2, 2));
        store.save(&l.settings).unwrap();
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(!text.contains("Whisper"), "{text}");
        assert!(text.contains("\"CaptionMode\": \"LocalCtc\""), "{text}");
        assert!(!text.contains("AsrApi") && !text.contains("TranslationModel"), "{text}");
    }

    #[test]
    fn asr_api_fields_round_trip_and_bad_values_are_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(
            store.path(),
            r#"{"CaptionMode": "LlmApi", "SpeakerLabels": false, "AsrApiModel": "gpt-4o-audio", "AsrApiAuthMode": "ApiKeyHeader",
                "AsrApiHeaderName": "api-key", "AsrApiTimeoutSeconds": 0, "AsrApiMaxConcurrency": 99, "LocalAsrModel": ""}"#,
        )
        .unwrap();
        let s = store.load().settings;
        assert_eq!(s.caption_mode, CaptionMode::LlmApi);
        assert!(!s.speaker_labels);
        assert_eq!((s.asr_api_model.as_str(), s.asr_api_auth_mode.as_str(), s.asr_api_header_name.as_str()), ("gpt-4o-audio", "ApiKeyHeader", "api-key"));
        assert_eq!((s.asr_api_timeout_seconds, s.asr_api_max_concurrency), (5, 8));
        assert_eq!(s.local_asr_model, DEFAULT_LOCAL_ASR_MODEL);
        assert!(s.validate().is_empty());

        std::fs::write(store.path(), r#"{"CaptionMode": "SpeechCpp"}"#).unwrap();
        let l = store.load();
        assert!(!l.was_reset);
        assert_eq!(l.settings.caption_mode, CaptionMode::LocalCtc);
    }

    #[test]
    fn validate_reports_each_bad_asr_field() {
        let bad = UserSettings {
            asr_api_auth_mode: "Basic".into(),
            asr_api_timeout_seconds: 1000,
            asr_api_max_retries: -1,
            asr_api_max_concurrency: 0,
            local_asr_model: " ".into(),
            ..UserSettings::default()
        };
        assert_eq!(bad.validate().len(), 5);
        assert!(UserSettings::default().validate().is_empty());
        let no_header = UserSettings { asr_api_header_name: String::new(), ..UserSettings::default() };
        assert_eq!(no_header.validate().len(), 1);
        let none = UserSettings { asr_api_auth_mode: "None".into(), ..no_header };
        assert!(none.validate().is_empty());
    }

    #[test]
    fn corrupt_file_is_backed_up_and_defaults_returned() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(store.path(), "{ nope").unwrap();
        let l = store.load();
        assert!(l.was_reset);
        assert_eq!(l.settings, UserSettings::default());
        assert!(!store.path().exists());
        assert!(std::fs::read_dir(dir.path()).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().contains(".corrupt-")));
    }

    #[test]
    fn voice_fields_default_round_trip_and_old_files_still_load() {
        let fresh = UserSettings::default();
        assert!(!fresh.voice_installed && !fresh.voice_enabled);
        assert_eq!(fresh.voice_hotkey, "Ctrl+Alt+Space");
        assert_eq!(fresh.voice_cancel_hotkey, "Ctrl+Alt+Backspace");
        assert_eq!((fresh.voice_source_language.as_str(), fresh.voice_target_language.as_str()), ("auto", "auto"));
        assert!(fresh.voice_microphone_device_id.is_empty() && fresh.voice_output_device_id.is_empty() && fresh.voice_monitor_device_id.is_empty());
        assert_eq!(fresh.voice_monitor_volume, 0.6);
        assert!(fresh.voice_passthrough && fresh.voice_write_to_captions);
        assert_eq!((fresh.voice_pre_roll_ms, fresh.voice_min_hold_ms, fresh.voice_max_hold_seconds), (300, 300, 60));
        assert!(fresh.validate().is_empty());

        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(store.path(), r#"{"RecognitionLanguage":"ja","TranslationModel":"gpt"}"#).unwrap();
        let old = store.load().settings;
        assert_eq!(old.recognition_language, "ja");
        assert_eq!(old.translation_model, "gpt");
        assert_eq!(old.voice_hotkey, fresh.voice_hotkey);
        assert!(!old.voice_installed);
        assert_eq!(old.api_features.speech_translation, crate::api::FeatureSettings::default());

        let mut custom = UserSettings {
            voice_installed: true,
            voice_enabled: true,
            voice_hotkey: "Ctrl+Shift+A".into(),
            voice_source_language: "ja".into(),
            voice_target_language: "zh".into(),
            voice_microphone_device_id: "mic-1".into(),
            voice_output_device_id: "cable".into(),
            voice_monitor_device_id: "spk".into(),
            voice_monitor_volume: 0.25,
            voice_passthrough: false,
            voice_write_to_captions: false,
            voice_pre_roll_ms: 100,
            voice_min_hold_ms: 400,
            voice_max_hold_seconds: 90,
            ..UserSettings::default()
        };
        store.save(&custom).unwrap();
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("\"VoiceHotkey\": \"Ctrl+Shift+A\""), "{text}");
        assert!(text.contains("\"VoiceTargetLanguage\": \"zh\""), "{text}");
        assert!(!text.contains("VoiceCancelHotkey") && !text.contains("LoadRecentOnStartup"), "{text}");
        assert!(text.contains("\"VoiceInstalled\": true"), "{text}");
        assert!(text.contains("\"VoiceMonitorVolume\": 0.25"), "{text}");
        assert!(text.contains("\"VoicePassthrough\": false"), "{text}");
        let back = store.load().settings;
        assert_eq!(back.voice_hotkey, "Ctrl+Shift+A");
        assert_eq!(back.voice_cancel_hotkey, fresh.voice_cancel_hotkey);
        assert!(!back.load_recent_on_startup);
        assert_eq!(back.voice_monitor_volume, 0.25);
        assert_eq!((back.voice_pre_roll_ms, back.voice_min_hold_ms, back.voice_max_hold_seconds), (100, 400, 90));
        assert!(back.voice_installed && back.voice_enabled);
        assert!(!back.voice_passthrough && !back.voice_write_to_captions);
        assert_eq!(back.voice_output_device_id, "cable");

        custom.voice_monitor_volume = 2.5;
        custom.voice_pre_roll_ms = 5_000;
        custom.voice_min_hold_ms = 9_000;
        custom.voice_max_hold_seconds = 1;
        assert_eq!(custom.validate().len(), 4);
        custom.voice_monitor_volume = f32::NAN;
        assert!(custom.validate().iter().any(|m| m.contains("VoiceMonitorVolume")));
        custom.normalize();
        assert_eq!(custom.voice_monitor_volume, 0.6);
        assert_eq!((custom.voice_pre_roll_ms, custom.voice_min_hold_ms, custom.voice_max_hold_seconds), (1000, 2000, 5));
        assert!(custom.validate().is_empty());
    }

    #[test]
    fn retired_cancel_hotkey_and_startup_load_are_kept_on_read_and_dropped_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(
            store.path(),
            r#"{"VoiceCancelHotkey":"Ctrl+Alt+K","LoadRecentOnStartup":true,"VoiceTargetLanguage":"en","RecognitionLanguage":"ja"}"#,
        )
        .unwrap();
        let loaded = store.load().settings;
        assert_eq!(loaded.voice_cancel_hotkey, "Ctrl+Alt+K");
        assert!(loaded.load_recent_on_startup);
        assert_eq!(loaded.voice_target_language, "en", "a saved target stays; only a missing key becomes auto");
        assert_eq!(loaded.recognition_language, "ja");
        store.save(&loaded).unwrap();
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(!text.contains("VoiceCancelHotkey") && !text.contains("LoadRecentOnStartup"), "{text}");
        assert!(text.contains("\"VoiceTargetLanguage\": \"en\""), "{text}");
        let again = store.load().settings;
        assert_eq!(again.voice_cancel_hotkey, UserSettings::default().voice_cancel_hotkey);
        assert!(!again.load_recent_on_startup);
        assert_eq!(again.voice_target_language, "en");

        store.save(&UserSettings::default()).unwrap();
        let fresh = std::fs::read_to_string(store.path()).unwrap();
        assert!(fresh.contains("\"VoiceTargetLanguage\": \"auto\""), "{fresh}");
        assert!(!fresh.contains("VoiceCancelHotkey") && !fresh.contains("LoadRecentOnStartup"), "{fresh}");
    }

    #[test]
    fn old_settings_load_migrate_and_save_without_retired_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(
            store.path(),
            r#"{
                "RecognitionLanguage": "ja",
                "LogRetentionDays": 30,
                "TimelineWidth": 800,
                "TranslationEnabled": true,
                "TranslationModel": "gpt-x",
                "TranslationApiVersion": "2024-02-01",
                "TranslationAuthMode": "ApiKeyHeader",
                "TranslationHeaderName": "api-key",
                "TranslationProxy": "http://proxy:8080",
                "TranslationTargetLanguage": "en",
                "TranslationTimeoutSeconds": 45,
                "TranslationMaxRetries": 5,
                "AsrApiModel": "gpt-audio",
                "AsrApiAuthMode": "Bearer",
                "AsrApiHeaderName": "Authorization",
                "AsrApiProxy": "http://asr-proxy",
                "AsrApiTimeoutSeconds": 90,
                "AsrApiMaxRetries": 4,
                "AsrApiMaxConcurrency": 3,
                "UiLanguage": "ja-JP"
            }"#,
        )
        .unwrap();
        let loaded = store.load();
        assert!(!loaded.was_reset, "LogRetentionDays and TimelineWidth are unknown and must not reject the file");
        let mut s = loaded.settings;
        assert_eq!(s.recognition_language, "ja");
        assert!(s.translation_enabled);
        assert_eq!(s.translation_model, "gpt-x");
        assert_eq!(s.translation_api_version, "2024-02-01");
        assert_eq!(s.translation_auth_mode, "ApiKeyHeader");
        assert_eq!(s.translation_header_name, "api-key");
        assert_eq!(s.translation_proxy, "http://proxy:8080");
        assert_eq!(s.translation_target_language, "en");
        assert_eq!((s.translation_timeout_seconds, s.translation_max_retries), (45, 5));
        assert_eq!(s.asr_api_model, "gpt-audio");
        assert_eq!((s.asr_api_auth_mode.as_str(), s.asr_api_header_name.as_str(), s.asr_api_proxy.as_str()), ("Bearer", "Authorization", "http://asr-proxy"));
        assert_eq!((s.asr_api_timeout_seconds, s.asr_api_max_retries, s.asr_api_max_concurrency), (90, 4, 3));
        assert_eq!(s.ui_language, "ja-JP");

        let secrets = crate::SecretStore::new(&dir.path().join("secrets")).unwrap();
        let report = crate::api::migrate_legacy(&store, &mut s, &secrets, &crate::api::LegacyDefaults::default()).unwrap();
        assert!(report.migrated);
        assert_eq!(s.api_features.translation.model, "gpt-x");
        assert_eq!(s.api_features.asr.model, "gpt-audio");
        assert_eq!(s.api_features.asr.max_concurrency, 3);
        assert_eq!(s.api_providers.len(), 2, "different auth and proxy stay two providers");
        assert!(s.api_providers.iter().any(|p| p.proxy == "http://proxy:8080"));

        let text = std::fs::read_to_string(store.path()).unwrap();
        for key in [
            "LogRetentionDays",
            "TimelineWidth",
            "TranslationModel",
            "TranslationApiVersion",
            "TranslationAuthMode",
            "TranslationHeaderName",
            "TranslationProxy",
            "TranslationTargetLanguage",
            "TranslationTimeoutSeconds",
            "TranslationMaxRetries",
            "AsrApiModel",
            "AsrApiAuthMode",
            "AsrApiHeaderName",
            "AsrApiProxy",
            "AsrApiTimeoutSeconds",
            "AsrApiMaxRetries",
            "AsrApiMaxConcurrency",
        ] {
            assert!(!text.contains(&format!("\"{key}\"")), "{key} still present:\n{text}");
        }
        assert!(text.contains("\"TranslationEnabled\": true"), "{text}");
        assert!(text.contains("\"ApiProviders\""), "{text}");

        let again = store.load().settings;
        assert!(again.translation_enabled);
        assert!(again.translation_model.is_empty() && again.asr_api_model.is_empty());
        assert_eq!(again.translation_target_language, "zh");
        assert_eq!(again.api_features.translation.model, "gpt-x");
        assert_eq!(again.api_features.asr.max_concurrency, 3);
        assert_eq!(again.ui_language, "ja-JP");
    }

    #[test]
    fn sentence_split_defaults_on_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(store.path(), r#"{ "TranslationEnabled": true }"#).unwrap();
        let mut s = store.load().settings;
        assert!(s.sentence_split_enabled, "a file without the key loads as on");
        s.sentence_split_enabled = false;
        store.save(&s).unwrap();
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("\"SentenceSplitEnabled\": false"), "{text}");
        assert!(!store.load().settings.sentence_split_enabled);
    }

    #[test]
    fn recording_only_edition_defaults_speech_off_on_first_launch() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("edition.txt"), "RecordingOnly\n").unwrap();
        let store = UserSettingsStore::new(dir.path().join("u"), dir.path()).unwrap();
        let l = store.load();
        assert!(l.first_launch);
        assert!(!l.settings.enable_speech_recognition);
    }
}
