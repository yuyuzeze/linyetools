//! Path and API-setting resolution.
//!
//! Priority for each API field is flag, then environment variable, then the desktop app's
//! settings (only with `--use-app-settings`), then the built-in default. Keys are held in
//! [`SecretString`], whose `Debug` output is only `(set)` or `(empty)`.

use kiku_ai::AuthMode;
use kiku_config::{SecretError, SecretStore, UserSettingsStore};
use kiku_sherpa::SherpaRuntime;
use std::path::{Path, PathBuf};

/// ONNX Runtime threads, matching `appsettings.json` `Speech.NumThreads`.
pub(crate) const NUM_THREADS: i32 = 4;

pub(crate) const LOCAL_MODEL_SUBDIR: &str = "parakeet-tdt_ctc-0.6b-ja-int8";
pub(crate) const LOCAL_MODEL_FILE: &str = "model.int8.onnx";
pub(crate) const LOCAL_TOKENS_FILE: &str = "tokens.txt";
pub(crate) const VAD_FILE: &str = "silero_vad.onnx";
pub(crate) const SPEAKER_FILE: &str = "3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx";

/// A value that must not appear in logs or `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SecretString(String);

impl SecretString {
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_empty() {
            "(empty)"
        } else {
            "(set)"
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PathFlags {
    pub runtime_dir: Option<PathBuf>,
    pub model_dir: Option<PathBuf>,
    pub model: Option<PathBuf>,
    pub tokens: Option<PathBuf>,
    pub vad: Option<PathBuf>,
    pub speaker_model: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelLayout {
    pub runtime_dir: PathBuf,
    /// Where the English and Chinese models are found (catalog layout).
    pub model_dir: PathBuf,
    /// The Japanese CTC model and its tokens.
    pub model: PathBuf,
    pub tokens: PathBuf,
    pub vad: PathBuf,
    pub speaker_model: PathBuf,
}

/// Flag / environment values for one API. Empty strings are treated as absent.
#[derive(Clone, Default)]
pub(crate) struct ApiOverride {
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub auth_mode: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct AppApi {
    pub endpoint: String,
    pub model: String,
    pub api_key: SecretString,
    pub auth_mode: String,
    pub header_name: String,
    pub proxy: String,
    pub api_version: String,
    pub timeout_seconds: i32,
    pub max_retries: i32,
    pub max_concurrency: i32,
}

#[derive(Clone, Debug)]
pub(crate) struct AppSnapshot {
    pub first_launch: bool,
    pub recognition_language: String,
    pub local_recognition_language: String,
    pub speaker_labels: bool,
    pub ui_language: String,
    pub asr: AppApi,
    pub translation: AppApi,
}

#[derive(Clone, Copy)]
pub(crate) struct ApiDefaults {
    pub timeout_seconds: i32,
    pub max_retries: i32,
    pub max_concurrency: i32,
}

pub(crate) const ASR_DEFAULTS: ApiDefaults = ApiDefaults {
    timeout_seconds: 60,
    max_retries: 2,
    max_concurrency: 2,
};
pub(crate) const TRANSLATION_DEFAULTS: ApiDefaults = ApiDefaults {
    timeout_seconds: 30,
    max_retries: 3,
    max_concurrency: 2,
};

#[derive(Clone, Debug)]
pub(crate) struct ResolvedApi {
    pub endpoint: String,
    pub model: String,
    pub api_key: SecretString,
    pub auth_mode: AuthMode,
    pub header_name: String,
    pub proxy: String,
    pub api_version: String,
    pub timeout_seconds: i32,
    pub max_retries: i32,
    pub max_concurrency: i32,
}

pub(crate) struct ProcessEnv {
    pub asr: ApiOverride,
    pub translation: ApiOverride,
}

impl ProcessEnv {
    pub(crate) fn capture() -> Self {
        Self {
            asr: ApiOverride {
                endpoint: env_var("KIKU_ASR_ENDPOINT"),
                model: env_var("KIKU_ASR_MODEL"),
                api_key: env_var("KIKU_ASR_API_KEY"),
                auth_mode: env_var("KIKU_ASR_AUTH_MODE"),
            },
            translation: ApiOverride {
                endpoint: env_var("KIKU_TRANSLATION_ENDPOINT"),
                model: env_var("KIKU_TRANSLATION_MODEL"),
                api_key: env_var("KIKU_TRANSLATION_API_KEY"),
                auth_mode: None,
            },
        }
    }
}

fn env_var(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `<exe>/tools/sherpa-onnx` when that directory exists (or when the `./tools/sherpa-onnx`
/// fallback does not); otherwise the fallback. An explicit flag always wins.
pub(crate) fn resolve_layout(
    flags: &PathFlags,
    exe_dir: Option<&Path>,
    is_dir: impl Fn(&Path) -> bool,
) -> ModelLayout {
    let runtime_dir = flags
        .runtime_dir
        .clone()
        .unwrap_or_else(|| default_runtime_dir(exe_dir, &is_dir));
    let model_dir = flags
        .model_dir
        .clone()
        .unwrap_or_else(|| default_model_dir(exe_dir));
    ModelLayout {
        runtime_dir,
        model_dir: model_dir.clone(),
        model: flags
            .model
            .clone()
            .unwrap_or_else(|| model_dir.join(LOCAL_MODEL_SUBDIR).join(LOCAL_MODEL_FILE)),
        tokens: flags
            .tokens
            .clone()
            .unwrap_or_else(|| model_dir.join(LOCAL_MODEL_SUBDIR).join(LOCAL_TOKENS_FILE)),
        vad: flags
            .vad
            .clone()
            .unwrap_or_else(|| model_dir.join(VAD_FILE)),
        speaker_model: flags
            .speaker_model
            .clone()
            .unwrap_or_else(|| model_dir.join("speaker").join(SPEAKER_FILE)),
    }
}

fn default_runtime_dir(exe_dir: Option<&Path>, is_dir: &impl Fn(&Path) -> bool) -> PathBuf {
    let fallback = SherpaRuntime::default_dir(Path::new("."));
    let Some(dir) = exe_dir else { return fallback };
    let primary = SherpaRuntime::default_dir(dir);
    if is_dir(&primary) || !is_dir(&fallback) {
        primary
    } else {
        fallback
    }
}

fn default_model_dir(exe_dir: Option<&Path>) -> PathBuf {
    match exe_dir {
        Some(dir) => dir.join("models").join("sherpa"),
        None => PathBuf::from("models").join("sherpa"),
    }
}

pub(crate) fn resolve_api(
    flags: &ApiOverride,
    env: &ApiOverride,
    app: Option<&AppApi>,
    defaults: ApiDefaults,
) -> Result<ResolvedApi, String> {
    let endpoint = pick(
        &flags.endpoint,
        &env.endpoint,
        app.map(|a| a.endpoint.as_str()),
        "",
    );
    let model = pick(&flags.model, &env.model, app.map(|a| a.model.as_str()), "");
    let api_key = SecretString::new(pick(
        &flags.api_key,
        &env.api_key,
        app.map(|a| a.api_key.expose()),
        "",
    ));
    let auth_raw = pick(
        &flags.auth_mode,
        &env.auth_mode,
        app.map(|a| a.auth_mode.as_str()),
        "Bearer",
    );
    let auth_mode = parse_auth(&auth_raw)?;
    let header_name = app
        .map(|a| a.header_name.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_header(auth_mode))
        .to_string();
    let (proxy, api_version, timeout_seconds, max_retries, max_concurrency) = match app {
        Some(app) => (
            app.proxy.clone(),
            app.api_version.clone(),
            app.timeout_seconds,
            app.max_retries,
            app.max_concurrency,
        ),
        None => (
            String::new(),
            String::new(),
            defaults.timeout_seconds,
            defaults.max_retries,
            defaults.max_concurrency,
        ),
    };
    Ok(ResolvedApi {
        endpoint,
        model,
        api_key,
        auth_mode,
        header_name,
        proxy,
        api_version,
        timeout_seconds,
        max_retries,
        max_concurrency,
    })
}

fn pick(flag: &Option<String>, env: &Option<String>, app: Option<&str>, default: &str) -> String {
    for value in [flag.as_deref(), env.as_deref(), app] {
        if let Some(value) = value.map(str::trim).filter(|s| !s.is_empty()) {
            return value.to_string();
        }
    }
    default.to_string()
}

pub(crate) fn parse_auth(value: &str) -> Result<AuthMode, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "bearer" => Ok(AuthMode::Bearer),
        "apikeyheader" => Ok(AuthMode::ApiKeyHeader),
        "none" => Ok(AuthMode::None),
        _ => Err(format!(
            "认证模式必须是 Bearer、ApiKeyHeader 或 None（收到 {value}）。"
        )),
    }
}

fn default_header(mode: AuthMode) -> &'static str {
    match mode {
        AuthMode::ApiKeyHeader => "api-key",
        AuthMode::Bearer | AuthMode::None => "Authorization",
    }
}

/// `--speakers` / `--no-speakers` win. With neither flag, the app setting is used when present,
/// otherwise speaker labels stay on (the desktop default).
pub(crate) fn speakers_enabled(speakers: bool, no_speakers: bool, app: Option<bool>) -> bool {
    if no_speakers {
        false
    } else if speakers {
        true
    } else {
        app.unwrap_or(true)
    }
}

/// Explicit language, otherwise the app's recognition language, otherwise `ja`.
pub(crate) fn language_or(flag: Option<&str>, app_language: Option<&str>, default: &str) -> String {
    for value in [flag, app_language] {
        if let Some(value) = value.map(str::trim).filter(|s| !s.is_empty()) {
            return value.to_string();
        }
    }
    default.to_string()
}

pub(crate) fn load_app_snapshot() -> Result<AppSnapshot, String> {
    load_app_snapshot_from(&kiku_config::user_data_dir(), &SecretStore::default_dir())
}

pub(crate) fn load_app_snapshot_from(
    settings_dir: &Path,
    secrets_dir: &Path,
) -> Result<AppSnapshot, String> {
    let store = UserSettingsStore::new(settings_dir, settings_dir)
        .map_err(|e| format!("无法读取用户设置：{e}"))?;
    let loaded = store.load();
    if loaded.was_reset {
        return Err("settings.json 已损坏并被备份，请修复后再使用 --use-app-settings。".into());
    }
    let secrets = SecretStore::new(secrets_dir).map_err(|e| format!("无法打开密钥目录：{e}"))?;
    let settings = loaded.settings;
    let asr = AppApi {
        endpoint: read_endpoint(secrets.read_asr_endpoint(), " ASR Endpoint ")?,
        model: settings.asr_api_model,
        api_key: read_key(secrets.read_asr_api_key(), " ASR API Key ")?,
        auth_mode: settings.asr_api_auth_mode,
        header_name: settings.asr_api_header_name,
        proxy: settings.asr_api_proxy,
        api_version: String::new(),
        timeout_seconds: settings.asr_api_timeout_seconds,
        max_retries: settings.asr_api_max_retries,
        max_concurrency: settings.asr_api_max_concurrency,
    };
    let translation = AppApi {
        endpoint: read_endpoint(secrets.read_endpoint(), "翻译 Endpoint ")?,
        model: settings.translation_model,
        api_key: read_key(secrets.read_api_key(), "翻译 API Key ")?,
        auth_mode: settings.translation_auth_mode,
        header_name: settings.translation_header_name,
        proxy: settings.translation_proxy,
        api_version: settings.translation_api_version,
        timeout_seconds: settings.translation_timeout_seconds,
        max_retries: settings.translation_max_retries,
        max_concurrency: 2,
    };
    Ok(AppSnapshot {
        first_launch: loaded.first_launch,
        recognition_language: settings.recognition_language,
        local_recognition_language: settings.local_recognition_language,
        speaker_labels: settings.speaker_labels,
        ui_language: settings.ui_language,
        asr,
        translation,
    })
}

fn read_endpoint(
    result: Result<Option<String>, SecretError>,
    what: &str,
) -> Result<String, String> {
    match result {
        Ok(value) => Ok(value.unwrap_or_default()),
        Err(err) => Err(format!("读取{what}失败：{err}")),
    }
}

fn read_key(result: Result<String, SecretError>, what: &str) -> Result<SecretString, String> {
    match result {
        Ok(value) => Ok(SecretString::new(value)),
        Err(SecretError::NotConfigured) => Ok(SecretString::new(String::new())),
        Err(err) => Err(format!("读取{what}失败：{err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe() -> &'static Path {
        Path::new(r"C:\KikuCaption")
    }

    #[test]
    fn explicit_paths_win_and_defaults_follow_the_catalog_layout() {
        let flags = PathFlags {
            runtime_dir: Some("R".into()),
            model_dir: Some("M".into()),
            model: Some("model.onnx".into()),
            tokens: Some("tokens.txt".into()),
            vad: Some("vad.onnx".into()),
            speaker_model: Some("spk.onnx".into()),
        };
        let layout = resolve_layout(&flags, Some(exe()), |_| true);
        assert_eq!(layout.runtime_dir, PathBuf::from("R"));
        assert_eq!(layout.model, PathBuf::from("model.onnx"));
        assert_eq!(layout.tokens, PathBuf::from("tokens.txt"));
        assert_eq!(layout.vad, PathBuf::from("vad.onnx"));
        assert_eq!(layout.speaker_model, PathBuf::from("spk.onnx"));

        assert_eq!(layout.model_dir, PathBuf::from("M"));

        let layout = resolve_layout(&PathFlags::default(), Some(exe()), |_| false);
        let dir = exe().join("models").join("sherpa");
        assert_eq!(layout.model_dir, dir);
        assert_eq!(layout.runtime_dir, SherpaRuntime::default_dir(exe()));
        assert_eq!(
            layout.model,
            dir.join(LOCAL_MODEL_SUBDIR).join(LOCAL_MODEL_FILE)
        );
        assert_eq!(
            layout.tokens,
            dir.join(LOCAL_MODEL_SUBDIR).join(LOCAL_TOKENS_FILE)
        );
        assert_eq!(layout.vad, dir.join(VAD_FILE));
        assert_eq!(layout.speaker_model, dir.join("speaker").join(SPEAKER_FILE));
    }

    #[test]
    fn runtime_dir_falls_back_to_the_working_directory() {
        let primary = SherpaRuntime::default_dir(exe());
        let fallback = SherpaRuntime::default_dir(Path::new("."));
        let layout = resolve_layout(&PathFlags::default(), Some(exe()), |p| p == fallback);
        assert_eq!(layout.runtime_dir, fallback);
        assert_ne!(primary, fallback);

        let layout = resolve_layout(&PathFlags::default(), None, |_| false);
        assert_eq!(layout.runtime_dir, fallback);
        assert_eq!(
            layout.model,
            PathBuf::from("models")
                .join("sherpa")
                .join(LOCAL_MODEL_SUBDIR)
                .join(LOCAL_MODEL_FILE)
        );
    }

    fn app_api() -> AppApi {
        AppApi {
            endpoint: "https://app.example/asr".into(),
            model: "app-model".into(),
            api_key: SecretString::new("app-secret-key"),
            auth_mode: "ApiKeyHeader".into(),
            header_name: "api-key".into(),
            proxy: "http://127.0.0.1:9".into(),
            api_version: "2024-01-01".into(),
            timeout_seconds: 90,
            max_retries: 4,
            max_concurrency: 3,
        }
    }

    #[test]
    fn flags_beat_env_beat_app_settings_and_keys_are_redacted() {
        let flags = ApiOverride {
            endpoint: Some(" https://flag.example ".into()),
            ..ApiOverride::default()
        };
        let env = ApiOverride {
            endpoint: Some("https://env.example".into()),
            model: Some("env-model".into()),
            ..ApiOverride::default()
        };
        let app = app_api();
        let resolved = resolve_api(&flags, &env, Some(&app), ASR_DEFAULTS).unwrap();
        assert_eq!(resolved.endpoint, "https://flag.example");
        assert_eq!(resolved.model, "env-model");
        assert_eq!(resolved.api_key.expose(), "app-secret-key");
        assert_eq!(resolved.auth_mode, AuthMode::ApiKeyHeader);
        assert_eq!(resolved.header_name, "api-key");
        assert_eq!(resolved.timeout_seconds, 90);
        assert_eq!(resolved.max_concurrency, 3);
        let dumped = format!("{resolved:?}");
        assert!(
            !dumped.contains("app-secret-key"),
            "debug output leaked a secret"
        );
        assert!(dumped.contains("(set)"));
    }

    #[test]
    fn empty_flag_does_not_override_and_unknown_auth_hides_the_key() {
        let flags = ApiOverride {
            endpoint: Some("  ".into()),
            auth_mode: Some("Basic".into()),
            api_key: Some("super-secret-key".into()),
            ..ApiOverride::default()
        };
        let env = ApiOverride {
            endpoint: Some("https://env.example".into()),
            ..ApiOverride::default()
        };
        let err = resolve_api(&flags, &env, None, ASR_DEFAULTS).unwrap_err();
        assert!(err.contains("Bearer"), "{err}");
        assert!(!err.contains("super-secret-key"), "{err}");

        let resolved = resolve_api(&ApiOverride::default(), &env, None, ASR_DEFAULTS).unwrap();
        assert_eq!(resolved.endpoint, "https://env.example");
        assert_eq!(resolved.auth_mode, AuthMode::Bearer);
        assert_eq!(resolved.header_name, "Authorization");
        assert_eq!(resolved.timeout_seconds, 60);
        assert!(resolved.api_key.is_empty());
        assert!(format!("{:?}", resolved.api_key).contains("(empty)"));
    }

    #[test]
    fn speaker_and_language_defaults() {
        assert!(!speakers_enabled(false, true, Some(true)));
        assert!(speakers_enabled(true, false, Some(false)));
        assert!(!speakers_enabled(false, false, Some(false)));
        assert!(speakers_enabled(false, false, None));
        assert_eq!(language_or(Some(" en "), Some("ja"), "ja"), "en");
        assert_eq!(language_or(Some(" "), Some("zh"), "ja"), "zh");
        assert_eq!(language_or(None, None, "ja"), "ja");
    }

    #[cfg(windows)]
    #[test]
    fn app_settings_round_trip_does_not_debug_print_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        let settings = kiku_config::UserSettings {
            asr_api_model: "asr-model".into(),
            recognition_language: "zh".into(),
            local_recognition_language: "en".into(),
            speaker_labels: false,
            translation_model: "tr-model".into(),
            translation_target_language: "en".into(),
            translation_api_version: "2024-10-01".into(),
            ..kiku_config::UserSettings::default()
        };
        store.save(&settings).unwrap();
        let secrets_dir = dir.path().join("secrets");
        let secrets = SecretStore::new(&secrets_dir).unwrap();
        secrets.save_asr_api_key("asr-super-secret").unwrap();
        secrets.save_asr_endpoint("https://asr.example/v1").unwrap();
        secrets.save_api_key("tr-super-secret").unwrap();
        secrets.save_endpoint("https://tr.example/v1").unwrap();

        let snap = load_app_snapshot_from(dir.path(), &secrets_dir).unwrap();
        assert!(!snap.first_launch);
        assert_eq!(snap.recognition_language, "zh");
        assert_eq!(snap.local_recognition_language, "en");
        assert!(!snap.speaker_labels);
        assert_eq!(snap.ui_language, "zh-CN");
        assert_eq!(snap.asr.model, "asr-model");
        assert_eq!(snap.asr.endpoint, "https://asr.example/v1");
        assert_eq!(snap.asr.api_key.expose(), "asr-super-secret");
        assert_eq!(snap.translation.model, "tr-model");
        assert_eq!(snap.translation.api_version, "2024-10-01");
        assert_eq!(snap.translation.api_key.expose(), "tr-super-secret");
        let dumped = format!("{snap:?}");
        assert!(
            !dumped.contains("asr-super-secret"),
            "debug output leaked a secret"
        );
        assert!(
            !dumped.contains("tr-super-secret"),
            "debug output leaked a secret"
        );
    }
}
