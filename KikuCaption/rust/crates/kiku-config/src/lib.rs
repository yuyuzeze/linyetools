//! Configuration and per-user state: appsettings.json, settings.json, dictionaries.json and the
//! DPAPI-encrypted API secrets (provider profiles; legacy translation and speech recognition). Files shared with the .NET
//! version keep its format.

pub mod api;
pub mod app;
mod dpapi;
pub mod dictionary;
pub mod secrets;
pub mod user;
pub mod voiceprints;

pub use app::{AppConfig, ConfigError};
pub use dictionary::{DictionaryProfile, DictionaryStore, Misheard, SpeechContext};
pub use secrets::{SecretError, SecretStore};
pub use user::{user_data_dir, UserSettings, UserSettingsStore, AUTH_MODES, DEFAULT_LOCAL_ASR_MODEL};
pub use voiceprints::{
    enroll_rename, plan_matches, voiceprints_allowed, AutoHit, NameChange, VoiceBook, VoiceprintError, VoiceprintInfo,
    VoiceprintStore, RECOGNITION_THRESHOLD,
};
