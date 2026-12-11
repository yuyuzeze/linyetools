//! Configuration and per-user state: appsettings.json, settings.json, dictionaries.json and the
//! DPAPI-encrypted translation secrets. All file formats match the .NET version.

pub mod app;
pub mod dictionary;
pub mod secrets;
pub mod user;

pub use app::{AppConfig, ConfigError};
pub use dictionary::{DictionaryProfile, DictionaryStore, SpeechContext};
pub use secrets::{SecretError, SecretStore};
pub use user::{user_data_dir, UserSettings, UserSettingsStore};
