//! Path and API-setting resolution.
//!
//! Priority for each API field is flag, then environment variable, then the desktop app's
//! settings (only with `--use-app-settings`; the feature's provider, or `--provider`), then the
//! built-in default. A flag or environment endpoint is an ad-hoc provider: the complete request URL
//! of that feature's protocol. Keys are held in [`SecretString`], whose `Debug` output is only
//! `(set)` or `(empty)`.

use kiku_ai::chat::{AsrProtocol, ChatDialect, TtsProtocol};
use kiku_ai::AuthMode;
use kiku_config::api::{feature_from_preset, Feature, MigratedProvider};
use kiku_config::{SecretError, SecretStore, UserSettingsStore};
use std::collections::BTreeMap;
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
    /// ASR / TTS protocol id (`chat-audio`, `openai-transcriptions`, ...).
    pub protocol: Option<String>,
    /// TTS voice.
    pub voice: Option<String>,
}

/// One feature as the desktop app would run it.
#[derive(Clone, Debug)]
pub(crate) struct AppApi {
    /// Provider display name (for messages).
    pub provider: String,
    /// Provider preset id (`bailian`, `openai`, …).
    pub preset: String,
    /// The request URL of the feature's protocol.
    pub endpoint: String,
    /// Why this provider cannot serve the feature (e.g. an exact chat URL used for TTS).
    pub config_error: Option<String>,
    pub model: String,
    pub api_key: SecretString,
    pub auth_mode: String,
    pub header_name: String,
    pub proxy: String,
    pub api_version: String,
    pub timeout_seconds: i32,
    pub max_retries: i32,
    pub max_concurrency: i32,
    pub asr_protocol: AsrProtocol,
    pub tts_protocol: TtsProtocol,
    pub dialect: ChatDialect,
    pub voice: String,
}

#[derive(Clone, Debug)]
pub(crate) struct AppSnapshot {
    pub first_launch: bool,
    pub recognition_language: String,
    pub local_recognition_language: String,
    pub speaker_labels: bool,
    pub ui_language: String,
    /// The minutes' output language when chosen (zh / ja / en).
    pub summary_output_language: Option<String>,
    /// Features with a provider (absent when the app has no provider for it). Speech
    /// recognition here is always segmented (file transcription, `test-api`).
    pub features: BTreeMap<Feature, AppApi>,
    /// Streaming speech recognition for `realtime --engine api`: the app's choice when it is
    /// streaming, else the provider preset's streaming protocol (absent when it has none).
    pub asr_stream: Option<AppApi>,
}

impl AppSnapshot {
    pub(crate) fn feature(&self, f: Feature) -> Option<&AppApi> {
        self.features.get(&f)
    }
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
pub(crate) const SUMMARY_DEFAULTS: ApiDefaults = ApiDefaults {
    timeout_seconds: 90,
    max_retries: 3,
    max_concurrency: 1,
};
pub(crate) const TTS_DEFAULTS: ApiDefaults = ApiDefaults {
    timeout_seconds: 60,
    max_retries: 2,
    max_concurrency: 1,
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
    pub asr_protocol: AsrProtocol,
    pub tts_protocol: TtsProtocol,
    pub dialect: ChatDialect,
    pub voice: String,
    pub config_error: Option<String>,
}

pub(crate) struct ProcessEnv {
    pub asr: ApiOverride,
    pub translation: ApiOverride,
    pub summary: ApiOverride,
    pub tts: ApiOverride,
}

impl ProcessEnv {
    pub(crate) fn capture() -> Self {
        Self {
            asr: ApiOverride {
                endpoint: env_var("KIKU_ASR_ENDPOINT"),
                model: env_var("KIKU_ASR_MODEL"),
                api_key: env_var("KIKU_ASR_API_KEY"),
                auth_mode: env_var("KIKU_ASR_AUTH_MODE"),
                protocol: env_var("KIKU_ASR_PROTOCOL"),
                voice: None,
            },
            translation: ApiOverride {
                endpoint: env_var("KIKU_TRANSLATION_ENDPOINT"),
                model: env_var("KIKU_TRANSLATION_MODEL"),
                api_key: env_var("KIKU_TRANSLATION_API_KEY"),
                auth_mode: env_var("KIKU_TRANSLATION_AUTH_MODE"),
                protocol: None,
                voice: None,
            },
            summary: ApiOverride {
                endpoint: env_var("KIKU_SUMMARY_ENDPOINT"),
                model: env_var("KIKU_SUMMARY_MODEL"),
                api_key: env_var("KIKU_SUMMARY_API_KEY"),
                auth_mode: None,
                protocol: None,
                voice: None,
            },
            tts: ApiOverride {
                endpoint: env_var("KIKU_TTS_ENDPOINT"),
                model: env_var("KIKU_TTS_MODEL"),
                api_key: env_var("KIKU_TTS_API_KEY"),
                auth_mode: env_var("KIKU_TTS_AUTH_MODE"),
                protocol: env_var("KIKU_TTS_PROTOCOL"),
                voice: env_var("KIKU_TTS_VOICE"),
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
    // Run from inside a macOS `.app`: the runtime the app ships.
    if let Some(bundled) = SherpaRuntime::bundled_dir(dir) {
        return bundled;
    }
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
    // An endpoint from a flag or the environment is an ad-hoc provider: the app's protocol and
    // dialect belong to the app's provider and are not carried over.
    let ad_hoc = flags.endpoint.as_deref().or(env.endpoint.as_deref()).is_some_and(|e| !e.trim().is_empty());
    let app_proto = app.filter(|_| !ad_hoc);
    let protocol = flags.protocol.as_deref().or(env.protocol.as_deref()).map(str::trim).filter(|p| !p.is_empty());
    let asr_protocol = match protocol {
        Some(p) => AsrProtocol::parse(p).or_else(|| TtsProtocol::parse(p).map(|_| AsrProtocol::default())).ok_or_else(|| bad_protocol(p))?,
        None => app_proto.map_or(AsrProtocol::ChatAudio, |a| a.asr_protocol),
    };
    let tts_protocol = match protocol {
        Some(p) => TtsProtocol::parse(p).or_else(|| AsrProtocol::parse(p).map(|_| TtsProtocol::default())).ok_or_else(|| bad_protocol(p))?,
        None => app_proto.map_or(TtsProtocol::OpenAiSpeech, |a| a.tts_protocol),
    };
    let dialect = match app_proto {
        Some(a) => a.dialect,
        None if kiku_config::api::detect_preset(&endpoint) == kiku_config::api::PRESET_OPENAI => ChatDialect::OpenAi,
        None => ChatDialect::Classic,
    };
    let voice = pick(&flags.voice, &env.voice, app.map(|a| a.voice.as_str()), "");
    // An ad-hoc Azure Speech endpoint takes the resource key in its own header.
    let azure = protocol.is_some_and(|p| AsrProtocol::parse(p).is_some_and(|p| p.is_azure()) || TtsProtocol::parse(p).is_some_and(|p| p.is_azure()));
    let (auth_mode, header_name) = if azure && app_proto.is_none() && auth_mode != AuthMode::None {
        (AuthMode::ApiKeyHeader, kiku_config::api::AZURE_KEY_HEADER.to_string())
    } else {
        (auth_mode, header_name)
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
        asr_protocol,
        tts_protocol,
        dialect,
        voice,
        config_error: app_proto.and_then(|a| a.config_error.clone()),
    })
}

fn bad_protocol(p: &str) -> String {
    let asr: Vec<&str> = AsrProtocol::ALL.iter().map(|p| p.as_str()).collect();
    let tts: Vec<&str> = TtsProtocol::ALL.iter().map(|p| p.as_str()).collect();
    format!("未知的协议 {p}。ASR：{}；TTS：{}。", asr.join("、"), tts.join("、"))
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

pub(crate) fn load_app_snapshot(provider: Option<&str>) -> Result<AppSnapshot, String> {
    load_app_snapshot_from(&kiku_config::user_data_dir(), &SecretStore::default_dir(), provider)
}

/// The app's settings as each feature would use them. Settings that were never migrated to
/// provider profiles are migrated in memory only (the CLI does not write the desktop files).
/// `provider` (id or name) replaces every feature's provider; a feature then takes that
/// provider's preset model unless the provider kind is unchanged.
pub(crate) fn load_app_snapshot_from(
    settings_dir: &Path,
    secrets_dir: &Path,
    provider: Option<&str>,
) -> Result<AppSnapshot, String> {
    let store = UserSettingsStore::new(settings_dir, settings_dir)
        .map_err(|e| format!("无法读取用户设置：{e}"))?;
    let loaded = store.load();
    if loaded.was_reset {
        return Err("settings.json 已损坏并被备份，请修复后再使用 --use-app-settings。".into());
    }
    let secrets = SecretStore::new(secrets_dir).map_err(|e| format!("无法打开密钥目录：{e}"))?;
    let mut settings = loaded.settings;
    // id → (base URL, key) for providers that exist only in memory (unmigrated settings).
    let mut in_memory: BTreeMap<String, MigratedProvider> = BTreeMap::new();
    if settings.api_settings_version < kiku_config::api::API_SETTINGS_VERSION {
        let (translation, asr, unreadable) = kiku_config::api::legacy_from(
            &settings,
            &secrets,
            &kiku_config::api::LegacyDefaults::default(),
        );
        if let Some(what) = unreadable.first() {
            return Err(format!("读取 {what} 失败（可能属于其他 Windows 用户或已损坏）。"));
        }
        let plan = kiku_config::api::plan_migration(&translation, &asr, settings.asr_api_max_concurrency);
        kiku_config::api::apply_plan(&mut settings, &plan);
        in_memory = plan.providers.into_iter().map(|p| (p.provider.id.clone(), p)).collect();
    }
    if let Some(wanted) = provider.map(str::trim).filter(|p| !p.is_empty()) {
        let chosen = settings
            .api_providers
            .iter()
            .find(|p| p.id == wanted)
            .or_else(|| settings.api_providers.iter().find(|p| p.display_name().eq_ignore_ascii_case(wanted)))
            // A preset id (`--provider azure`): the first provider of that kind.
            .or_else(|| settings.api_providers.iter().find(|p| p.preset.eq_ignore_ascii_case(wanted)))
            .cloned()
            .ok_or_else(|| {
                let names: Vec<String> = settings.api_providers.iter().map(|p| format!("{} ({})", p.display_name(), p.id)).collect();
                format!("找不到服务商 {wanted}。可用：{}", if names.is_empty() { "（无）".into() } else { names.join("、") })
            })?;
        override_provider(&mut settings, &chosen);
    }
    let mut features = BTreeMap::new();
    let mut asr_stream = None;
    for feature in Feature::ALL {
        let Some(mut resolved) = kiku_config::api::resolve_feature(
            &settings.api_providers,
            &settings.primary_provider_id,
            &settings.api_features,
            feature,
        ) else {
            continue;
        };
        let id = resolved.provider.id.clone();
        let (base, key) = match in_memory.get(&id) {
            Some(p) => (p.base_url.clone(), p.key.clone().unwrap_or_default()),
            None => (
                read_endpoint(secrets.read_provider_url(&id), "服务商地址")?,
                read_key(secrets.read_provider_key(&id), "服务商 API Key")?.expose().to_string(),
            ),
        };
        let app_api = |resolved: &kiku_config::api::ResolvedFeature| {
            let live = kiku_ai::settings_for(resolved, &base);
            let p = &resolved.provider;
            AppApi {
                provider: p.display_name(),
                preset: p.preset.clone(),
                endpoint: live.endpoint,
                config_error: live.config_error,
                model: resolved.model.clone(),
                api_key: SecretString::new(key.clone()),
                // Azure Speech always uses its key header (see `kiku_ai::provider_auth`).
                auth_mode: live.auth_mode.as_str().to_string(),
                header_name: live.header_name.clone(),
                proxy: p.proxy.clone(),
                api_version: live.api_version,
                timeout_seconds: p.timeout_seconds,
                max_retries: p.max_retries,
                max_concurrency: resolved.max_concurrency,
                asr_protocol: resolved.asr_protocol,
                tts_protocol: resolved.tts_protocol,
                dialect: p.dialect(),
                voice: resolved.voice.clone(),
            }
        };
        if feature == Feature::Asr {
            if let Some(stream) = streaming_variant(&resolved) {
                asr_stream = Some(app_api(&stream));
            }
            resolved = resolved.segmented_asr();
        }
        features.insert(feature, app_api(&resolved));
    }
    Ok(AppSnapshot {
        first_launch: loaded.first_launch,
        recognition_language: settings.recognition_language,
        local_recognition_language: settings.local_recognition_language,
        speaker_labels: settings.speaker_labels,
        ui_language: settings.ui_language,
        summary_output_language: settings
            .summary_output_language
            .map(|l| l.trim().to_string())
            .filter(|l| matches!(l.as_str(), "zh" | "ja" | "en")),
        features,
        asr_stream,
    })
}

/// The streaming form of a speech-recognition choice: itself when streaming, else the provider
/// preset's streaming protocol and model.
fn streaming_variant(resolved: &kiku_config::api::ResolvedFeature) -> Option<kiku_config::api::ResolvedFeature> {
    if resolved.asr_protocol.is_streaming() {
        return Some(resolved.clone());
    }
    let fp = resolved.provider.preset().asr_streaming?;
    Some(kiku_config::api::ResolvedFeature {
        asr_protocol: AsrProtocol::parse(fp.protocol)?,
        model: fp.model.to_string(),
        ..resolved.clone()
    })
}

/// Points every feature at `chosen`. A feature whose current provider has another preset takes
/// the chosen preset's recommended model, protocol and voice.
fn override_provider(settings: &mut kiku_config::UserSettings, chosen: &kiku_config::api::ApiProvider) {
    for feature in Feature::ALL {
        let current = kiku_config::api::resolve_feature(
            &settings.api_providers,
            &settings.primary_provider_id,
            &settings.api_features,
            feature,
        );
        let same_kind = current.as_ref().is_some_and(|c| c.provider.preset == chosen.preset);
        let fs = settings.api_features.get_mut(feature);
        if same_kind {
            fs.provider_id = chosen.id.clone();
        } else {
            *fs = feature_from_preset(&chosen.preset, feature, &chosen.id, fs);
        }
    }
    settings.primary_provider_id = chosen.id.clone();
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
            provider: "app".into(),
            preset: String::new(),
            config_error: None,
            asr_protocol: AsrProtocol::QwenAsr,
            tts_protocol: TtsProtocol::DashScopeTts,
            dialect: ChatDialect::Classic,
            voice: "Cherry".into(),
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

    #[test]
    fn ad_hoc_endpoints_do_not_inherit_the_app_protocol() {
        let app = app_api();
        let from_app = resolve_api(&ApiOverride::default(), &ApiOverride::default(), Some(&app), ASR_DEFAULTS).unwrap();
        assert_eq!(from_app.asr_protocol, AsrProtocol::QwenAsr);
        assert_eq!(from_app.voice, "Cherry");
        let env = ApiOverride { endpoint: Some("https://api.openai.com/v1/chat/completions".into()), ..ApiOverride::default() };
        let ad_hoc = resolve_api(&ApiOverride::default(), &env, Some(&app), ASR_DEFAULTS).unwrap();
        assert_eq!(ad_hoc.asr_protocol, AsrProtocol::ChatAudio, "legacy KIKU_ASR_ENDPOINT keeps chat + input_audio");
        assert_eq!(ad_hoc.dialect, ChatDialect::OpenAi);
        let flags = ApiOverride { protocol: Some("openai-transcriptions".into()), ..ApiOverride::default() };
        let env = ApiOverride { endpoint: Some("https://gw.example/v1/audio/transcriptions".into()), ..ApiOverride::default() };
        let r = resolve_api(&flags, &env, None, ASR_DEFAULTS).unwrap();
        assert_eq!((r.asr_protocol, r.dialect), (AsrProtocol::OpenAiTranscriptions, ChatDialect::Classic));
        let tts = ApiOverride { protocol: Some("dashscope-tts".into()), voice: Some("Cherry".into()), ..ApiOverride::default() };
        let r = resolve_api(&tts, &ApiOverride::default(), None, TTS_DEFAULTS).unwrap();
        assert_eq!((r.tts_protocol, r.voice.as_str()), (TtsProtocol::DashScopeTts, "Cherry"));
        let gone = ApiOverride { protocol: Some("deepseek-tts".into()), ..ApiOverride::default() };
        assert!(resolve_api(&gone, &ApiOverride::default(), None, TTS_DEFAULTS).is_err(), "removed protocols are rejected");
        let az = ApiOverride { protocol: Some("azure-short-audio".into()), endpoint: Some("https://eastus.stt.speech.microsoft.com/speech/recognition/conversation/cognitiveservices/v1".into()), ..ApiOverride::default() };
        let r = resolve_api(&az, &ApiOverride::default(), Some(&app), ASR_DEFAULTS).unwrap();
        assert_eq!((r.asr_protocol, r.auth_mode, r.header_name.as_str()), (AsrProtocol::AzureShortAudio, AuthMode::ApiKeyHeader, "Ocp-Apim-Subscription-Key"));
        let bad = ApiOverride { protocol: Some("smtp".into()), ..ApiOverride::default() };
        assert!(resolve_api(&bad, &ApiOverride::default(), None, ASR_DEFAULTS).unwrap_err().contains("chat-audio"));
    }

    #[cfg(windows)]
    #[test]
    fn unmigrated_app_settings_are_migrated_in_memory_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        std::fs::write(
            store.path(),
            r#"{"AsrApiModel":"asr-model","RecognitionLanguage":"zh","LocalRecognitionLanguage":"en","SpeakerLabels":false,"TranslationModel":"tr-model","TranslationApiVersion":"2024-10-01"}"#,
        )
        .unwrap();
        let secrets_dir = dir.path().join("secrets");
        let secrets = SecretStore::new(&secrets_dir).unwrap();
        secrets.save_asr_api_key("asr-super-secret").unwrap();
        secrets.save_asr_endpoint("https://asr.example/v1/chat/completions").unwrap();
        secrets.save_api_key("tr-super-secret").unwrap();
        secrets.save_endpoint("https://tr.example/v1/chat/completions").unwrap();
        let before = std::fs::read_to_string(store.path()).unwrap();

        let snap = load_app_snapshot_from(dir.path(), &secrets_dir, None).unwrap();
        assert!(!snap.first_launch);
        assert_eq!(snap.recognition_language, "zh");
        assert_eq!(snap.local_recognition_language, "en");
        assert!(!snap.speaker_labels);
        let asr = snap.feature(Feature::Asr).unwrap();
        assert_eq!(asr.model, "asr-model");
        assert_eq!(asr.endpoint, "https://asr.example/v1/chat/completions");
        assert_eq!(asr.api_key.expose(), "asr-super-secret");
        assert_eq!(asr.asr_protocol, AsrProtocol::ChatAudio);
        let tr = snap.feature(Feature::Translation).unwrap();
        assert_eq!(tr.model, "tr-model");
        assert_eq!(tr.api_version, "2024-10-01");
        assert_eq!(tr.api_key.expose(), "tr-super-secret");
        assert_eq!(snap.feature(Feature::Summary).unwrap().endpoint, "https://tr.example/v1/chat/completions");
        let dumped = format!("{snap:?}");
        assert!(!dumped.contains("asr-super-secret") && !dumped.contains("tr-super-secret"), "debug output leaked a secret");
        assert_eq!(std::fs::read_to_string(store.path()).unwrap(), before, "the CLI does not write settings.json");
        assert!(!secrets_dir.read_dir().unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with("provider-")));
    }

    #[cfg(windows)]
    #[test]
    fn provider_override_switches_every_feature() {
        use kiku_config::api::{ApiProvider, PRESET_BAILIAN, PRESET_OPENAI};
        let dir = tempfile::tempdir().unwrap();
        let store = UserSettingsStore::new(dir.path(), dir.path()).unwrap();
        let mut settings = kiku_config::UserSettings {
            api_settings_version: kiku_config::api::API_SETTINGS_VERSION,
            api_providers: vec![
                ApiProvider { id: "bl".into(), preset: PRESET_BAILIAN.into(), name: "百炼".into(), ..ApiProvider::default() },
                ApiProvider { id: "oa".into(), preset: PRESET_OPENAI.into(), name: "OA".into(), ..ApiProvider::default() },
            ],
            primary_provider_id: "bl".into(),
            ..kiku_config::UserSettings::default()
        };
        settings.api_features.translation.model = "qwen-plus".into();
        store.save(&settings).unwrap();
        let secrets_dir = dir.path().join("secrets");
        let secrets = SecretStore::new(&secrets_dir).unwrap();
        secrets.save_provider_url("bl", "https://dashscope.aliyuncs.com/compatible-mode/v1").unwrap();
        secrets.save_provider_url("oa", "https://api.openai.com/v1").unwrap();
        secrets.save_provider_key("oa", "oa-key").unwrap();

        let snap = load_app_snapshot_from(dir.path(), &secrets_dir, None).unwrap();
        let tr = snap.feature(Feature::Translation).unwrap();
        assert_eq!((tr.provider.as_str(), tr.model.as_str()), ("百炼", "qwen-plus"));
        assert_eq!(snap.feature(Feature::Tts).unwrap().endpoint, "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation");
        assert!(tr.api_key.is_empty());

        let snap = load_app_snapshot_from(dir.path(), &secrets_dir, Some("oa")).unwrap();
        let tr = snap.feature(Feature::Translation).unwrap();
        assert_eq!((tr.model.as_str(), tr.api_key.expose()), ("gpt-5.4-mini", "oa-key"));
        let asr = snap.feature(Feature::Asr).unwrap();
        assert_eq!((asr.endpoint.as_str(), asr.asr_protocol), ("https://api.openai.com/v1/audio/transcriptions", AsrProtocol::OpenAiTranscriptions));
        assert_eq!(snap.feature(Feature::Tts).unwrap().voice, "alloy");
        assert!(load_app_snapshot_from(dir.path(), &secrets_dir, Some("百炼")).is_ok(), "by name");
        let by_preset = load_app_snapshot_from(dir.path(), &secrets_dir, Some("openai")).unwrap();
        assert_eq!(by_preset.feature(Feature::Translation).unwrap().provider, "OA", "by preset id");
        assert!(load_app_snapshot_from(dir.path(), &secrets_dir, Some("nope")).unwrap_err().contains("OA (oa)"));
    }
}
