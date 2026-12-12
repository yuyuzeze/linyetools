//! Composition root: the same services the WPF `App` constructed, held for Tauri commands.

use kiku_ai::translation::QueueTiming;
use kiku_ai::{ApiSettings, AuthMode, ChatClient, KeySource, SharedSettings, TranslationQueue};
use kiku_components::{
    model_directory, ModelCatalog, ModelDownloadCoordinator, ModelDownloadOptions, ModelUsageRegistry,
    NativeModelRuntimeLoader, ReqwestTransport, SecureDownloader,
};
use kiku_config::{user_data_dir, AppConfig, DictionaryStore, SecretStore, SpeechContext, UserSettings, UserSettingsStore};
use kiku_core::session::SessionStateMachine;
use kiku_speech::speech_cpp::{self, SpeechCppRecognizer, SpeechCppWorkerOptions};
use kiku_speech::whisper::{self, WhisperRecognizer, WhisperWorkerOptions};
use kiku_speech::options::EngineSelection;
use kiku_speech::prewarm::RecognizerFactory;
use kiku_speech::{ModelPurpose, ProgressiveCaptionOptions, RealtimeCaptionPipeline, SpeechEngine, SpeechOptions, SpeechOptionsProvider};
use kiku_storage::{Exporter, SessionRecorder, StorageOptions, TranscriptStore};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::host::Live;
use tauri::{AppHandle, Emitter};

/// Set once in `setup`, after the state is managed; background services emit through it.
pub type AppSlot = Arc<OnceLock<AppHandle>>;

pub struct AppState {
    pub base: PathBuf,
    pub settings_store: UserSettingsStore,
    pub settings: Mutex<UserSettings>,
    pub dictionaries: Arc<DictionaryStore>,
    pub secrets: Arc<SecretStore>,
    pub machine: SessionStateMachine,
    pub coordinator: ModelDownloadCoordinator,
    pub pipeline: RealtimeCaptionPipeline,
    pub model_directory: PathBuf,
    pub worker_executable: Option<PathBuf>,
    pub storage_options: StorageOptions,
    pub storage: Arc<SessionRecorder>,
    pub store: Arc<TranscriptStore>,
    pub translation: Option<Arc<TranslationQueue>>,
    pub api: SharedSettings,
    pub live: Mutex<Option<Live>>,
    pub download_cancel: Mutex<CancellationToken>,
    pub meter: kiku_audio::meter::LevelMeter,
    pub minimum_free_gb: f64,
    pub app: AppSlot,
    pub exporter: Arc<Exporter>,
    /// `Translation.Enabled` from appsettings.json (an admin default on top of the user toggle).
    pub translation_enabled_by_config: bool,
    /// Startup crash-recovery outcome shown once on the home page (empty when nothing happened).
    pub recovery: Mutex<String>,
    /// The post-meeting correction in progress (one at a time).
    pub correction: Mutex<Option<(uuid::Uuid, CancellationToken)>>,
    /// Same factory and options the realtime pipeline uses (the audio page's WAV recognition).
    pub recognizer_factory: RecognizerFactory,
    pub speech_options: SpeechOptionsProvider,
    pub wav_tool: Mutex<crate::audio_tools::WavTool>,
}

impl AppState {
    pub fn open(base: &Path) -> Result<Self, String> {
        let config = AppConfig::load(&base.join("appsettings.json")).unwrap_or_default();
        let data = user_data_dir();
        let settings_store = UserSettingsStore::new(&data, base).map_err(|e| e.to_string())?;
        let settings = settings_store.load().settings;
        let secrets = Arc::new(SecretStore::new(&SecretStore::default_dir()).map_err(|e| e.to_string())?);

        let mut seeds = BTreeMap::new();
        for (lang, ctx) in &config.speech.contexts {
            seeds.insert(
                lang.clone(),
                SpeechContext {
                    initial_prompt: Some(ctx.initial_prompt.clone()).filter(|s| !s.trim().is_empty()),
                    hotwords: ctx.hotwords.clone(),
                },
            );
        }
        let dictionaries = Arc::new(DictionaryStore::open(&data, seeds).map_err(|e| e.to_string())?);

        let model_dir = config
            .speech
            .model_directory
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| model_directory(base));
        let worker = config
            .speech
            .worker_executable
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| whisper::locate_executable(base));
        let whisper_options = WhisperWorkerOptions {
            worker_executable: worker.clone(),
            model_directory: Some(model_dir.clone()),
            shutdown_timeout: Duration::from_secs(5),
        };
        let speech_exe = speech_cpp::locate_executable(None, base);
        let bundled = speech_cpp::locate_bundled_model(base, Some("haas"));
        let whisper_for_factory = whisper_options.clone();
        let factory: RecognizerFactory = Arc::new(move |opts: &SpeechOptions| -> Box<dyn kiku_speech::SpeechRecognizer> {
            if opts.engine == SpeechEngine::SpeechCpp {
                let exe = speech_exe.clone().unwrap_or_else(|| PathBuf::from("speech.exe"));
                Box::new(SpeechCppRecognizer::new(SpeechCppWorkerOptions::new(exe)))
            } else {
                Box::new(WhisperRecognizer::new(whisper_for_factory.clone()))
            }
        });
        let resolver_dir = model_dir.clone();
        let provider = SpeechOptionsProvider::new(SpeechOptions {
            model: config.speech.model.clone(),
            compute_type: config.speech.compute_type.clone(),
            beam_size: config.speech.beam_size,
            language: config.speech.language.clone(),
            model_cache_dir: Some(model_dir.display().to_string()),
            ..SpeechOptions::default()
        })
        .with_dictionaries(dictionaries.clone())
        .with_model_resolver(Arc::new(move |model: &str, purpose: ModelPurpose| {
            let size = if purpose == ModelPurpose::PostMeetingCorrection { "medium" } else { model };
            whisper::resolve_model(Some(&resolver_dir), size).map(|p| p.display().to_string()).unwrap_or_else(|| model.to_string())
        }))
        .with_engine(EngineSelection {
            engine: if config.speech.engine.eq_ignore_ascii_case("SpeechCpp") { SpeechEngine::SpeechCpp } else { SpeechEngine::Whisper },
            speech_cpp_model: bundled.map(|p| p.display().to_string()).or_else(|| Some(config.speech.speech_cpp_model.clone())),
        });
        let mut progressive = ProgressiveCaptionOptions {
            partial_interval_ms: config.speech.partial_interval_ms.max(1) as u64,
            silence_final_ms: config.speech.silence_final_ms.max(1) as u64,
            stable_repeat_count: config.speech.stable_repeat_count.max(1) as u32,
            max_sentence_seconds: config.speech.max_sentence_seconds,
            max_wait_seconds: config.speech.max_wait_seconds,
            max_lines: config.subtitle.max_lines.clamp(1, 5) as u32,
            ..ProgressiveCaptionOptions::default()
        };
        if let Err(e) = progressive.validate() {
            tracing::warn!(error = %e, "subtitle timing fell back to defaults");
            progressive = ProgressiveCaptionOptions::default();
        }
        let pipeline = RealtimeCaptionPipeline::new(factory.clone(), progressive, provider.clone());

        let output = settings.output_directory.clone().unwrap_or_else(|| config.storage.output_directory.clone());
        let storage_options = StorageOptions {
            output_directory: output,
            base_directory: base.to_path_buf(),
            minimum_free_space_gb: config.storage.minimum_free_space_gb,
            ..StorageOptions::default()
        };
        let store = Arc::new(TranscriptStore::new(storage_options.resolve_database_path()));
        let exporter = Arc::new(Exporter::new(env!("CARGO_PKG_VERSION")));
        let storage = Arc::new(SessionRecorder::new(store.clone(), exporter.clone(), storage_options.clone()));

        let endpoint = secrets.read_endpoint().ok().flatten().filter(|s| !s.is_empty()).unwrap_or_else(|| config.translation.endpoint.clone());
        let api_settings = ApiSettings {
            enabled: settings.translation_enabled || config.translation.enabled,
            endpoint,
            model: if settings.translation_model.is_empty() { config.translation.model.clone() } else { settings.translation_model.clone() },
            api_version: config.translation.api_version.clone(),
            auth_mode: AuthMode::parse(&settings.translation_auth_mode),
            header_name: settings.translation_header_name.clone(),
            proxy: settings.translation_proxy.clone(),
            timeout_seconds: settings.translation_timeout_seconds,
            max_retries: settings.translation_max_retries,
            source_language: config.translation.source_language.clone(),
            target_language: settings.translation_target_language.clone(),
            max_concurrency: config.translation.max_concurrency.max(1) as usize,
            ..ApiSettings::default()
        };
        let mut api_settings = api_settings;
        apply_user_settings(&mut api_settings, &settings, config.translation.enabled);
        let api: SharedSettings = Arc::new(RwLock::new(api_settings));
        let keys: Arc<dyn KeySource> = secrets.clone();
        let app: AppSlot = Arc::new(OnceLock::new());
        let sink_app = app.clone();
        let translation = Some(Arc::new(TranslationQueue::start(
            store.clone(),
            Arc::new(ChatClient::new(api.clone(), keys)),
            api.clone(),
            QueueTiming::default(),
            Arc::new(move |outcome| {
                tracing::info!(state = %outcome.state, "translation job");
                if let Some(app) = sink_app.get() {
                    let _ = app.emit("translation", &crate::views::TranslationView::from(&outcome));
                }
            }),
        )));

        let downloader = SecureDownloader::new(Arc::new(ReqwestTransport::new().map_err(|e| e.to_string())?), config.model_download.max_redirects);
        let model_directory = model_dir.clone();
        let worker_executable = worker.clone();
        let coordinator = ModelDownloadCoordinator::new(
            ModelCatalog::new(Some(model_dir)),
            downloader,
            Arc::new(NativeModelRuntimeLoader::new(worker, Duration::from_secs(120))),
            Arc::new(ModelUsageRegistry::new()),
            ModelDownloadOptions {
                enabled: config.model_download.enabled,
                base_url: config.model_download.base_url.clone(),
                max_redirects: config.model_download.max_redirects,
            },
        );

        Ok(Self {
            base: base.to_path_buf(),
            settings_store,
            settings: Mutex::new(settings),
            dictionaries,
            secrets,
            machine: SessionStateMachine::new(),
            coordinator,
            pipeline,
            model_directory,
            worker_executable,
            storage_options,
            storage,
            store,
            translation,
            api,
            live: Mutex::new(None),
            download_cancel: Mutex::new(CancellationToken::new()),
            meter: kiku_audio::meter::LevelMeter::default(),
            minimum_free_gb: config.storage.minimum_free_space_gb,
            app,
            exporter,
            translation_enabled_by_config: config.translation.enabled,
            recovery: Mutex::new(String::new()),
            correction: Mutex::new(None),
            recognizer_factory: factory,
            speech_options: provider,
            wav_tool: Mutex::new(Default::default()),
        })
    }
}

impl AppState {
    pub fn settings(&self) -> UserSettings {
        self.settings.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Persists settings and pushes the translation-related ones into the live API settings, so a
    /// change takes effect without a restart.
    pub fn store_settings(&self, settings: UserSettings) -> Result<(), String> {
        self.settings_store.save(&settings).map_err(|e| e.to_string())?;
        {
            let mut api = self.api.write().unwrap_or_else(|p| p.into_inner());
            apply_user_settings(&mut api, &settings, self.translation_enabled_by_config);
        }
        *self.settings.lock().unwrap_or_else(|p| p.into_inner()) = settings.clone();
        if let Some(app) = self.app.get() {
            let _ = app.emit("settings-changed", &settings);
        }
        Ok(())
    }
}

fn apply_user_settings(api: &mut ApiSettings, s: &UserSettings, enabled_by_config: bool) {
    api.enabled = s.translation_enabled || enabled_by_config;
    if !s.translation_model.trim().is_empty() {
        api.model = s.translation_model.trim().to_string();
    }
    if !s.translation_api_version.trim().is_empty() {
        api.api_version = s.translation_api_version.trim().to_string();
    }
    api.auth_mode = AuthMode::parse(&s.translation_auth_mode);
    api.header_name = s.translation_header_name.clone();
    api.proxy = s.translation_proxy.clone();
    api.timeout_seconds = s.translation_timeout_seconds;
    api.max_retries = s.translation_max_retries;
    if !s.translation_target_language.trim().is_empty() {
        api.target_language = s.translation_target_language.clone();
    }
}

impl AppState {
    /// Finishes meetings a crash left open (rows, exports), recovers interrupted translation jobs
    /// and purges quarantined deletes. Runs once at startup.
    pub fn recover_on_startup(&self) {
        let message = match kiku_storage::recover(&self.store, &self.exporter) {
            Ok(r) if r.recovered == 0 && r.failed == 0 => String::new(),
            Ok(r) if r.failed == 0 => format!("启动恢复：已恢复 {} 个会话。", r.recovered),
            Ok(r) => format!("启动恢复：已恢复 {} 个会话，{} 个失败（详见日志）。", r.recovered, r.failed),
            Err(e) => {
                tracing::error!(error = %e, "startup recovery failed");
                format!("启动恢复失败（数据库可能损坏）：{e}")
            }
        };
        kiku_storage::purge_quarantine(&self.storage_options);
        *self.recovery.lock().unwrap_or_else(|p| p.into_inner()) = message;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_settings_reach_the_live_api_settings() {
        let mut api = ApiSettings { model: "gpt-x".into(), target_language: "zh".into(), ..ApiSettings::default() };
        let s = UserSettings {
            translation_enabled: false,
            translation_model: "  ".into(),
            translation_api_version: "2025-01-01".into(),
            translation_auth_mode: "ApiKeyHeader".into(),
            translation_header_name: "api-key".into(),
            translation_timeout_seconds: 42,
            translation_max_retries: 1,
            translation_target_language: "en".into(),
            ..UserSettings::default()
        };
        apply_user_settings(&mut api, &s, false);
        assert!(!api.enabled);
        assert_eq!(api.model, "gpt-x", "a blank model keeps the configured one");
        assert_eq!(api.api_version, "2025-01-01");
        assert_eq!(api.auth_mode, AuthMode::ApiKeyHeader);
        assert_eq!(api.header_name, "api-key");
        assert_eq!((api.timeout_seconds, api.max_retries), (42, 1));
        assert_eq!(api.target_language, "en");

        // appsettings.json can force translation on regardless of the user toggle.
        apply_user_settings(&mut api, &s, true);
        assert!(api.enabled);
    }
}
