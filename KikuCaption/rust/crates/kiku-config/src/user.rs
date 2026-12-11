//! `%LOCALAPPDATA%\KikuCaption\settings.json`: non-sensitive user preferences. The file is written
//! with PascalCase keys exactly like the .NET `UserSettingsStore`, so either version can read it.
//! Unknown keys are ignored; missing keys take their defaults.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UserSettings {
    pub output_directory: Option<String>,
    pub recognition_language: String,
    pub whisper_model_path: Option<String>,
    #[serde(rename = "FFmpegPath")]
    pub ffmpeg_path: Option<String>,
    pub capture_type: String,
    pub capture_target: Option<String>,
    pub frame_rate: i32,
    pub preferred_encoder: String,
    pub record_system_audio: bool,
    pub record_microphone: bool,
    pub microphone_device_id: Option<String>,
    pub minimize_to_tray: bool,
    pub close_to_tray: bool,
    pub enable_speech_recognition: bool,
    pub summary_output_language: Option<String>,
    pub auto_correct_after_meeting: bool,
    pub prewarm_whisper_in_background: bool,
    pub translation_enabled: bool,
    pub translation_model: String,
    pub translation_api_version: String,
    pub translation_auth_mode: String,
    pub translation_header_name: String,
    pub translation_proxy: String,
    pub translation_target_language: String,
    pub translation_timeout_seconds: i32,
    pub translation_max_retries: i32,
    pub subtitle_font_size: f64,
    pub subtitle_opacity: f64,
    pub timeline_width: f64,
    pub click_through: bool,
    pub auto_scroll: bool,
    /// "zh-CN", "en-US" or "ja-JP".
    pub ui_language: String,
    pub load_recent_on_startup: bool,
    pub log_retention_days: i32,
    pub default_show_overlay: bool,
    pub subtitle_font_family: String,
    pub subtitle_max_lines: i32,
    pub subtitle_topmost: bool,
    pub subtitle_show_original: bool,
    pub subtitle_show_translation: bool,
    pub subtitle_original_color: String,
    pub subtitle_translation_color: String,
    pub subtitle_partial_opacity: f64,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            output_directory: None,
            recognition_language: "ja".into(),
            whisper_model_path: None,
            ffmpeg_path: None,
            capture_type: "screen".into(),
            capture_target: None,
            frame_rate: 15,
            preferred_encoder: "h264_qsv".into(),
            record_system_audio: true,
            record_microphone: true,
            microphone_device_id: None,
            minimize_to_tray: true,
            close_to_tray: false,
            enable_speech_recognition: true,
            summary_output_language: None,
            auto_correct_after_meeting: true,
            prewarm_whisper_in_background: false,
            translation_enabled: false,
            translation_model: String::new(),
            translation_api_version: String::new(),
            translation_auth_mode: "Bearer".into(),
            translation_header_name: "Authorization".into(),
            translation_proxy: String::new(),
            translation_target_language: "zh".into(),
            translation_timeout_seconds: 30,
            translation_max_retries: 3,
            subtitle_font_size: 26.0,
            subtitle_opacity: 0.85,
            timeline_width: 430.0,
            click_through: false,
            auto_scroll: true,
            ui_language: "zh-CN".into(),
            load_recent_on_startup: false,
            log_retention_days: 14,
            default_show_overlay: false,
            subtitle_font_family: "Segoe UI, Microsoft YaHei UI".into(),
            subtitle_max_lines: 4,
            subtitle_topmost: true,
            subtitle_show_original: true,
            subtitle_show_translation: true,
            subtitle_original_color: "#F5F5F5".into(),
            subtitle_translation_color: "#6FC3FF".into(),
            subtitle_partial_opacity: 0.6,
        }
    }
}

/// The per-user data directory: `%LOCALAPPDATA%\KikuCaption`.
pub fn user_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir())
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
            Ok(Some(settings)) => Loaded { settings, was_reset: false, first_launch: false },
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
        assert!(l.settings.auto_correct_after_meeting); // missing → default
        store.save(&l.settings).unwrap();
        let text = std::fs::read_to_string(store.path()).unwrap();
        assert!(text.contains("\"RecognitionLanguage\": \"zh\"") && text.contains("\"FFmpegPath\""), "{text}");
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
    fn recording_only_edition_defaults_speech_off_on_first_launch() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("edition.txt"), "RecordingOnly\n").unwrap();
        let store = UserSettingsStore::new(dir.path().join("u"), dir.path()).unwrap();
        let l = store.load();
        assert!(l.first_launch);
        assert!(!l.settings.enable_speech_recognition);
    }
}
