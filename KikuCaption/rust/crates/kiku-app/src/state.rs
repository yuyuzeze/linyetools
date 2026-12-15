//! Composition root: the long-lived services shared by the Tauri commands.

use kiku_ai::translation::QueueTiming;
use kiku_ai::{
    ApiSegmentTranscriber, ApiSettings, AuthMode, ChatClient, FnKeySource, KeySource, SharedSettings, TranslationQueue,
};
use kiku_components::{
    model_directory, probe_sherpa_runtime, sherpa_runtime_dir, LocalModelType, ModelCatalog, ModelDownloadCoordinator,
    ModelDownloadOptions, ModelLease, ModelUsageRegistry, ReqwestTransport, SecureDownloader, SILERO_VAD, SPEAKER_CAMPPLUS,
};
use kiku_config::{user_data_dir, AppConfig, DictionaryStore, SecretStore, SpeechContext, UserSettings, UserSettingsStore};
use kiku_core::session::SessionStateMachine;
use kiku_core::CaptionMode;
use kiku_ctc::{HotwordCtcConfig, HotwordCtcRecognizer};
use kiku_sherpa::{
    CtcModelConfig, CtcRecognizer, OfflineModel, OfflineModelConfig, OfflineRecognizer, SherpaRuntime, SileroVad,
    SpeakerEmbedder as SherpaSpeaker, SpeakerEmbedderConfig, VadConfig,
};
use kiku_speech::{
    ApiPipelineOptions, CaptionEngine, FileBackend, LocalVadOptions, LocalVadPipeline, ReplacingTranscriber, SegmentTranscriber,
    SegmentedApiPipeline, SpeakerConfig, SpeakerEmbedder, SpeechError, SpeechOptions, SpeechOptionsProvider,
    SpeechRecognizerPrewarmer, TranscriberLoader, VadFactory, VoiceActivityDetector,
};
use kiku_storage::{Exporter, SessionRecorder, StorageOptions, TranscriptStore};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::host::Live;
use tauri::{AppHandle, Emitter};

/// Set once in `setup`, after the state is managed; background services emit through it.
pub type AppSlot = Arc<OnceLock<AppHandle>>;

/// sherpa-onnx loaded on first use from `<app>/tools/sherpa-onnx` and then shared.
struct SherpaSlot {
    dir: PathBuf,
    loaded: Mutex<Option<Arc<SherpaRuntime>>>,
}

impl SherpaSlot {
    fn new(dir: PathBuf) -> Self {
        Self { dir, loaded: Mutex::new(None) }
    }

    fn get(&self) -> Result<Arc<SherpaRuntime>, SpeechError> {
        let mut slot = self.loaded.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(rt) = slot.as_ref() {
            return Ok(Arc::clone(rt));
        }
        let rt = SherpaRuntime::load(&self.dir)?;
        tracing::info!(version = %rt.version(), "sherpa-onnx runtime loaded");
        *slot = Some(Arc::clone(&rt));
        Ok(rt)
    }
}

/// Counts in-flight recognition so a background prewarm does not load a second copy of the model.
struct InFlight(Arc<AtomicUsize>);

impl InFlight {
    fn acquire(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(counter))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Holds model leases and the in-flight count until a meeting or file transcription ends.
pub struct SpeechGuard {
    _leases: Vec<ModelLease>,
    _inflight: InFlight,
}

/// Silero VAD settings from `appsettings.json`, copied so a file job can build detectors later.
#[derive(Clone, Copy)]
struct VadParams {
    threshold: f32,
    min_silence_ms: u32,
    min_speech_ms: u32,
    max_speech_seconds: f32,
}

/// A file transcription (the audio page) with its models kept leased.
pub struct FileJob {
    pub vad: VadFactory,
    pub backend: FileBackend,
    pub speakers: Option<SpeakerConfig>,
    _guard: SpeechGuard,
}

pub struct AppState {
    pub base: PathBuf,
    pub settings_store: UserSettingsStore,
    pub settings: Arc<Mutex<UserSettings>>,
    pub dictionaries: Arc<DictionaryStore>,
    pub secrets: Arc<SecretStore>,
    pub machine: SessionStateMachine,
    pub coordinator: ModelDownloadCoordinator,
    pub model_directory: PathBuf,
    pub storage_options: StorageOptions,
    pub storage: Arc<SessionRecorder>,
    pub store: Arc<TranscriptStore>,
    pub translation: Option<Arc<TranslationQueue>>,
    pub api: SharedSettings,
    /// ASR API settings (separate endpoint, key and model from translation).
    pub asr: SharedSettings,
    asr_keys: Arc<dyn KeySource>,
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
    pub wav_tool: Mutex<crate::audio_tools::WavTool>,
    sherpa: Arc<SherpaSlot>,
    loader: TranscriberLoader,
    prewarmer: Arc<SpeechRecognizerPrewarmer>,
    /// Local-mode partial re-decode interval (`Speech.PartialIntervalMs`).
    partial_interval: Duration,
    vad: VadParams,
    speaker_threshold: f32,
    max_speakers: usize,
    num_threads: i32,
    usage: Arc<ModelUsageRegistry>,
    inflight: Arc<AtomicUsize>,
}

impl AppState {
    pub fn open(base: &Path) -> Result<Self, String> {
        let config = match AppConfig::load(&base.join("appsettings.json")) {
            Ok(config) => config,
            Err(e) => {
                tracing::warn!(error = %e, "appsettings.json was not loaded; using defaults");
                AppConfig::default()
            }
        };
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

        let model_dir = model_directory(base, config.speech.model_directory.as_deref());
        let sherpa = Arc::new(SherpaSlot::new(sherpa_runtime_dir(base)));
        let loader = local_loader(sherpa.clone(), model_dir.clone());
        let prewarmer = Arc::new(SpeechRecognizerPrewarmer::new(loader.clone()));
        let partial_interval = Duration::from_millis(config.speech.partial_interval_ms.clamp(200, 5_000) as u64);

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
        let mut api_settings = ApiSettings {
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
        apply_user_settings(&mut api_settings, &settings, config.translation.enabled);
        let api: SharedSettings = Arc::new(RwLock::new(api_settings));
        let asr_endpoint = secrets.read_asr_endpoint().ok().flatten().unwrap_or_default();
        let asr: SharedSettings = Arc::new(RwLock::new(asr_settings_from(&settings, &asr_endpoint)));
        let secrets_for_keys = secrets.clone();
        let asr_keys: Arc<dyn KeySource> = Arc::new(FnKeySource::new(move || {
            if !secrets_for_keys.has_asr_api_key() {
                return Err("未配置语音识别 API Key。".into());
            }
            secrets_for_keys.read_asr_api_key().map_err(|_| "读取语音识别 API Key 失败（密文可能损坏）。".to_string())
        }));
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
        let usage = Arc::new(ModelUsageRegistry::new());
        let coordinator = ModelDownloadCoordinator::new(
            ModelCatalog::new(Some(model_dir.clone())),
            downloader,
            usage.clone(),
            ModelDownloadOptions { enabled: config.model_download.enabled, max_redirects: config.model_download.max_redirects },
        );

        let state = Self {
            base: base.to_path_buf(),
            settings_store,
            settings: Arc::new(Mutex::new(settings)),
            dictionaries,
            secrets,
            machine: SessionStateMachine::new(),
            coordinator,
            model_directory: model_dir,
            storage_options,
            storage,
            store,
            translation,
            api,
            asr,
            asr_keys,
            live: Mutex::new(None),
            download_cancel: Mutex::new(CancellationToken::new()),
            meter: kiku_audio::meter::LevelMeter::default(),
            minimum_free_gb: config.storage.minimum_free_space_gb,
            app,
            exporter,
            translation_enabled_by_config: config.translation.enabled,
            recovery: Mutex::new(String::new()),
            wav_tool: Mutex::new(Default::default()),
            sherpa,
            loader,
            prewarmer,
            partial_interval,
            vad: VadParams {
                threshold: config.speech.vad_threshold,
                min_silence_ms: config.speech.vad_min_silence_ms.max(1) as u32,
                min_speech_ms: config.speech.vad_min_speech_ms.max(1) as u32,
                max_speech_seconds: config.speech.vad_max_speech_seconds as f32,
            },
            speaker_threshold: config.speech.speaker_threshold,
            max_speakers: config.speech.max_speakers.max(1) as usize,
            num_threads: config.speech.num_threads.max(1),
            usage,
            inflight: Arc::new(AtomicUsize::new(0)),
        };
        state.schedule_prewarm();
        Ok(state)
    }
}

impl AppState {
    pub fn settings(&self) -> UserSettings {
        self.settings.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Persists settings and pushes the translation and ASR ones into the live API settings.
    pub fn store_settings(&self, mut settings: UserSettings) -> Result<(), String> {
        // The live target is the UI language. Keep the stored field aligned so older readers
        // and the CLI still see a concrete language after the next save.
        settings.translation_target_language = kiku_core::ui_target_language(&settings.ui_language).into();
        self.settings_store.save(&settings).map_err(|e| e.to_string())?;
        {
            let mut api = self.api.write().unwrap_or_else(|p| p.into_inner());
            apply_user_settings(&mut api, &settings, self.translation_enabled_by_config);
        }
        *self.settings.lock().unwrap_or_else(|p| p.into_inner()) = settings.clone();
        self.sync_asr_settings(&settings);
        self.schedule_prewarm();
        if let Some(app) = self.app.get() {
            let _ = app.emit("settings-changed", &settings);
            crate::tray::sync(app);
        }
        Ok(())
    }

    /// Copies the saved ASR settings (and the DPAPI endpoint) into the live client settings.
    pub(crate) fn sync_asr_settings(&self, settings: &UserSettings) {
        let endpoint = self.asr_endpoint();
        *self.asr.write().unwrap_or_else(|p| p.into_inner()) = asr_settings_from(settings, &endpoint);
    }

    pub(crate) fn asr_endpoint(&self) -> String {
        self.secrets.read_asr_endpoint().ok().flatten().unwrap_or_default()
    }

    /// The stored ASR key decrypts. Auth mode `None` is handled by the caller.
    pub(crate) fn asr_key_stored_readable(&self) -> bool {
        self.secrets.has_asr_api_key() && self.secrets.read_asr_api_key().is_ok()
    }

    pub(crate) fn asr_keys(&self) -> Arc<dyn KeySource> {
        Arc::clone(&self.asr_keys)
    }

    pub(crate) fn runtime_present(&self) -> bool {
        probe_sherpa_runtime(&self.sherpa.dir).is_complete()
    }

    pub(crate) fn runtime_dir(&self) -> PathBuf {
        self.sherpa.dir.clone()
    }

    pub(crate) fn model_installed(&self, id: &str) -> bool {
        ModelCatalog::find(id).is_some_and(|entry| self.coordinator.catalog().is_installed(&entry))
    }

    /// Loads the runtime if it is not already loaded. A missing or wrong DLL is a clear error.
    pub(crate) async fn ensure_runtime(&self) -> Result<(), String> {
        let sherpa = self.sherpa.clone();
        tokio::task::spawn_blocking(move || sherpa.get())
            .await
            .map_err(|e| format!("语音识别运行库不可用：{e}"))?
            .map_err(|e| format!("语音识别运行库不可用：{e}"))?;
        Ok(())
    }

    /// The engine for the current settings. Local mode keeps the prewarmer; API mode does not.
    pub(crate) async fn caption_engine(&self) -> Result<CaptionEngine, String> {
        let settings = self.settings();
        self.sync_asr_settings(&settings);
        self.ensure_runtime().await?;
        let speakers = self.speakers_for(&settings).await;
        let provider = self.provider_for(&settings);
        match settings.caption_mode {
            CaptionMode::LocalCtc => Ok(CaptionEngine::Local(self.local_pipeline(provider, speakers)?)),
            CaptionMode::LlmApi => {
                let vad = self.vad_factory()?;
                Ok(CaptionEngine::Api(self.api_pipeline(&settings, provider, speakers, vad)))
            }
        }
    }

    /// Leases the models a meeting is about to use, until the guard is dropped.
    pub(crate) fn meeting_guard(&self) -> SpeechGuard {
        let settings = self.settings();
        let mut ids = Vec::new();
        match settings.caption_mode {
            CaptionMode::LocalCtc => {
                ids.push(local_model_id(&settings));
                ids.push(SILERO_VAD.to_string());
            }
            CaptionMode::LlmApi => ids.push(SILERO_VAD.to_string()),
        }
        if settings.speaker_labels {
            ids.push(SPEAKER_CAMPPLUS.to_string());
        }
        self.guard(ids)
    }

    /// File transcription for the current mode: VAD plus local CTC or the ASR API, and speakers
    /// when the setting is on and the speaker model is installed.
    pub(crate) async fn prepare_file_job(&self, language: &str) -> Result<FileJob, String> {
        let mut settings = self.settings();
        // The audio page picks the language per file; in local mode that picks the model too.
        if kiku_core::LOCAL_LANGUAGES.contains(&kiku_core::language_tag(language).as_str()) {
            settings.local_recognition_language = kiku_core::language_tag(language);
        }
        let language = kiku_core::effective_recognition_language(settings.caption_mode, language, &settings.local_recognition_language);
        self.sync_asr_settings(&settings);
        self.ensure_runtime().await?;
        let mut ids = vec![SILERO_VAD.to_string()];
        if settings.caption_mode == CaptionMode::LocalCtc {
            ids.push(local_model_id(&settings));
        }
        if settings.speaker_labels {
            ids.push(SPEAKER_CAMPPLUS.to_string());
        }
        let guard = self.guard(ids);
        let vad = self.vad_factory()?;
        let speakers = self.speakers_for(&settings).await;
        let provider = self.provider_for(&settings);
        let backend = match settings.caption_mode {
            CaptionMode::LocalCtc => {
                let options = provider.for_language(&language);
                let replacer = options.replacer();
                let loader = self.loader.clone();
                let transcriber = tokio::task::spawn_blocking(move || loader(&options))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.message)?;
                FileBackend::Local(ReplacingTranscriber::wrap(transcriber, replacer))
            }
            CaptionMode::LlmApi => {
                let transcriber: Arc<dyn SegmentTranscriber> =
                    Arc::new(ApiSegmentTranscriber::new(self.asr.clone(), Arc::clone(&self.asr_keys)));
                FileBackend::Api {
                    transcriber,
                    context: provider.transcribe_context(&language),
                    concurrency: settings.asr_api_max_concurrency.max(1) as usize,
                }
            }
        };
        Ok(FileJob { vad, backend, speakers, _guard: guard })
    }

    /// Warms the local CTC model when it is installed and nothing else is using it.
    /// Switching away from local mode drops the warm copy.
    pub(crate) fn schedule_prewarm(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let settings = self.settings();
        if settings.caption_mode != CaptionMode::LocalCtc {
            let prewarmer = self.prewarmer.clone();
            handle.spawn(async move { prewarmer.clear().await });
            return;
        }
        if self.inflight.load(Ordering::SeqCst) > 0 || !self.runtime_present() || !self.model_installed(&local_model_id(&settings)) {
            return;
        }
        let language = kiku_core::effective_recognition_language(
            settings.caption_mode,
            &settings.recognition_language,
            &settings.local_recognition_language,
        );
        let options = self.provider_for(&settings).for_language(&language);
        let prewarmer = self.prewarmer.clone();
        handle.spawn(async move {
            if let Err(e) = prewarmer.prewarm(&options).await {
                tracing::warn!(code = %e.code, "local speech model prewarm failed");
            }
        });
    }

    fn guard(&self, ids: Vec<String>) -> SpeechGuard {
        SpeechGuard {
            _leases: ids.into_iter().map(|id| self.usage.acquire(&id)).collect(),
            _inflight: InFlight::acquire(&self.inflight),
        }
    }

    fn provider_for(&self, settings: &UserSettings) -> SpeechOptionsProvider {
        SpeechOptionsProvider::new(SpeechOptions {
            mode: settings.caption_mode,
            language: settings.recognition_language.clone(),
            local_model: local_model_id(settings),
            model_dir: Some(self.model_directory.clone()),
            num_threads: self.num_threads.max(1) as usize,
            initial_prompt: None,
            hotwords: Vec::new(),
            replacements: Vec::new(),
        })
        .with_dictionaries(self.dictionaries.clone())
    }

    fn local_pipeline(&self, provider: SpeechOptionsProvider, speakers: Option<SpeakerConfig>) -> Result<LocalVadPipeline, String> {
        let vad = self.vad_factory()?;
        let mut pipeline = LocalVadPipeline::from_prewarmer(self.prewarmer.clone(), vad, provider).with_options(LocalVadOptions {
            partial_interval: self.partial_interval,
            ..LocalVadOptions::default()
        });
        if let Some(speakers) = speakers {
            pipeline = pipeline.with_speakers(speakers);
        }
        Ok(pipeline)
    }

    fn api_pipeline(
        &self,
        settings: &UserSettings,
        provider: SpeechOptionsProvider,
        speakers: Option<SpeakerConfig>,
        vad: VadFactory,
    ) -> SegmentedApiPipeline {
        let transcriber: Arc<dyn SegmentTranscriber> = Arc::new(ApiSegmentTranscriber::new(self.asr.clone(), Arc::clone(&self.asr_keys)));
        let mut pipeline = SegmentedApiPipeline::new(transcriber, vad, provider).with_options(ApiPipelineOptions {
            max_concurrency: settings.asr_api_max_concurrency.max(1) as usize,
            stop_timeout: Duration::from_secs(15),
        });
        if let Some(speakers) = speakers {
            pipeline = pipeline.with_speakers(speakers);
        }
        pipeline
    }

    fn vad_factory(&self) -> Result<VadFactory, String> {
        let name = onnx_name(SILERO_VAD)?;
        let path = self.installed_named(SILERO_VAD, &name).ok_or_else(|| "VAD 模型未安装（环境页可下载）。".to_string())?;
        Ok(make_vad_factory(self.sherpa.clone(), path, self.vad, self.num_threads))
    }

    /// Speaker labels when the setting is on and the model is on disk. A load failure is logged
    /// and captions continue without labels (preflight already warned).
    async fn speakers_for(&self, settings: &UserSettings) -> Option<SpeakerConfig> {
        if !settings.speaker_labels {
            return None;
        }
        let Ok(name) = onnx_name(SPEAKER_CAMPPLUS) else { return None };
        let Some(path) = self.installed_named(SPEAKER_CAMPPLUS, &name) else {
            tracing::info!("speaker labels skipped: model not installed");
            return None;
        };
        let sherpa = self.sherpa.clone();
        let threads = self.num_threads;
        let threshold = self.speaker_threshold;
        let max_speakers = self.max_speakers;
        match tokio::task::spawn_blocking(move || load_speaker(&sherpa, path, threads, threshold, max_speakers)).await {
            Ok(Ok(config)) => Some(config),
            Ok(Err(e)) => {
                tracing::warn!(code = %e.code, error = %e, "speaker model failed to load");
                None
            }
            Err(e) => {
                tracing::warn!(error = %e, "speaker model task failed");
                None
            }
        }
    }

    fn installed_named(&self, id: &str, name: &str) -> Option<PathBuf> {
        let entry = ModelCatalog::find(id)?;
        self.coordinator.catalog().installed_file(&entry, name)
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
    api.target_language = kiku_core::ui_target_language(&s.ui_language).into();
}

pub(crate) fn asr_settings_from(settings: &UserSettings, endpoint: &str) -> ApiSettings {
    ApiSettings {
        enabled: true,
        endpoint: endpoint.trim().to_string(),
        model: settings.asr_api_model.trim().to_string(),
        api_version: String::new(),
        auth_mode: AuthMode::parse(&settings.asr_api_auth_mode),
        header_name: settings.asr_api_header_name.clone(),
        proxy: settings.asr_api_proxy.clone(),
        timeout_seconds: settings.asr_api_timeout_seconds,
        max_retries: settings.asr_api_max_retries,
        max_concurrency: settings.asr_api_max_concurrency.max(1) as usize,
        ..ApiSettings::default()
    }
}

/// Endpoint and model are set (`LlmApi` preflight).
pub(crate) fn asr_config_ok(endpoint: &str, model: &str) -> bool {
    endpoint.trim().starts_with("https://") && !model.trim().is_empty()
}

/// The key decrypts, or the auth mode does not use one.
pub(crate) fn asr_key_ok(auth_mode: &str, stored_key_readable: bool) -> bool {
    auth_mode == "None" || stored_key_readable
}

/// Catalog id of the local model for the settings' local recognition language.
pub(crate) fn local_model_id(settings: &UserSettings) -> String {
    ModelCatalog::local_model_for(&settings.local_recognition_language).component_id
}

fn onnx_name(id: &str) -> Result<String, String> {
    let entry = ModelCatalog::find(id).ok_or_else(|| format!("未知组件：{id}"))?;
    entry
        .files
        .iter()
        .find(|f| f.name.ends_with(".onnx"))
        .map(|f| f.name.clone())
        .ok_or_else(|| format!("{id} 没有模型文件。"))
}

/// Loads the local recognizer of `opts.local_model`: sherpa-onnx for every model type, or
/// `kiku-ctc` for a NeMo CTC model with dictionary hotwords.
fn local_loader(sherpa: Arc<SherpaSlot>, fallback_dir: PathBuf) -> TranscriberLoader {
    Arc::new(move |opts: &SpeechOptions| {
        let rt = sherpa.get()?;
        let dir = opts.model_dir.clone().unwrap_or_else(|| fallback_dir.clone());
        let catalog = ModelCatalog::new(Some(dir));
        let entry = ModelCatalog::find(&opts.local_model)
            .ok_or_else(|| SpeechError::new("model_not_found", format!("未知的本地识别模型：{}", opts.local_model)))?;
        if catalog.installed_files(&entry).is_none() {
            return Err(SpeechError::new("model_not_found", "本地识别模型未安装（环境页可下载）。"));
        }
        let file = |name: &str| catalog.installed_file(&entry, name).ok_or_else(|| SpeechError::new("model_not_found", format!("本地识别模型缺少 {name}。")));
        match entry.model_type {
            Some(LocalModelType::NemoCtc) => {}
            Some(model_type) => {
                let model = local_offline_model(model_type, &opts.language, &file)?;
                let mut cfg = OfflineModelConfig::new(model, file("tokens.txt")?, opts.num_threads.max(1) as i32);
                cfg.hotwords = opts.local_hotwords() && model_type.supports_hotwords();
                cfg.bpe_vocab = entry.file("bpe.vocab").map(|_| file("bpe.vocab")).transpose()?;
                let recognizer = OfflineRecognizer::new(&rt, &cfg)?;
                let sequences = recognizer.set_hotwords(&opts.hotwords);
                tracing::info!(model = %entry.component_id, hotwords = cfg.hotwords, sequences, "local recognizer: sherpa-onnx");
                return Ok(Arc::new(recognizer));
            }
            None => return Err(SpeechError::new("model_not_found", format!("{} 不是识别模型。", entry.component_id))),
        }
        let onnx = entry
            .files
            .iter()
            .find(|f| f.name.ends_with(".onnx"))
            .map(|f| f.name.as_str())
            .ok_or_else(|| SpeechError::new("model_not_found", "本地识别模型没有 ONNX 文件。"))?;
        let model = file(onnx)?;
        let tokens = file("tokens.txt")?;
        if opts.local_hotwords() {
            // A non-empty dictionary: ort + prefix beam search with hotword biasing, on the same
            // onnxruntime sherpa-onnx loaded. sherpa's own CTC recognizer is not created, so the
            // model is resident once.
            let onnxruntime = rt
                .onnxruntime_path()
                .ok_or_else(|| SpeechError::new("onnxruntime_load_failed", "语音识别运行库目录中没有 onnxruntime。"))?
                .to_path_buf();
            let recognizer =
                HotwordCtcRecognizer::new(&HotwordCtcConfig::new(model, tokens, onnxruntime, opts.num_threads.max(1)))?;
            let sequences = recognizer.set_hotwords(&opts.hotwords);
            tracing::info!(terms = opts.hotwords.len(), sequences, "local recognizer: hotword beam search");
            return Ok(Arc::new(recognizer));
        }
        let recognizer = CtcRecognizer::new(
            &rt,
            &CtcModelConfig { model, tokens, num_threads: opts.num_threads.max(1) as i32 },
        )?;
        tracing::info!("local recognizer: sherpa-onnx greedy");
        Ok(Arc::new(recognizer))
    })
}

/// The sherpa-onnx files of a non-CTC local model, by catalog file name.
fn local_offline_model(
    model_type: LocalModelType,
    language: &str,
    file: &dyn Fn(&str) -> Result<PathBuf, SpeechError>,
) -> Result<OfflineModel, SpeechError> {
    Ok(match model_type {
        LocalModelType::NemoTransducer => OfflineModel::NemoTransducer {
            encoder: file("encoder.int8.onnx")?,
            decoder: file("decoder.int8.onnx")?,
            joiner: file("joiner.int8.onnx")?,
        },
        LocalModelType::Transducer => OfflineModel::Transducer {
            encoder: file("encoder.int8.onnx")?,
            decoder: file("decoder.onnx")?,
            joiner: file("joiner.int8.onnx")?,
        },
        LocalModelType::SenseVoice => OfflineModel::SenseVoice {
            model: file("model.int8.onnx")?,
            language: kiku_core::local_language(language).into(),
            use_itn: true,
        },
        LocalModelType::FireRedCtc => OfflineModel::FireRedCtc { model: file("model.int8.onnx")? },
        LocalModelType::NemoCtc => unreachable!("NeMo CTC is loaded by the caller"),
    })
}

fn make_vad_factory(sherpa: Arc<SherpaSlot>, model: PathBuf, vad: VadParams, threads: i32) -> VadFactory {
    Arc::new(move || {
        let rt = sherpa.get()?;
        let detector = SileroVad::new(
            &rt,
            &VadConfig {
                model: model.clone(),
                threshold: vad.threshold,
                min_silence_ms: vad.min_silence_ms,
                min_speech_ms: vad.min_speech_ms,
                max_speech_seconds: vad.max_speech_seconds,
                num_threads: threads.max(1),
            },
        )?;
        Ok(Box::new(detector) as Box<dyn VoiceActivityDetector>)
    })
}

fn load_speaker(sherpa: &SherpaSlot, model: PathBuf, threads: i32, threshold: f32, max_speakers: usize) -> Result<SpeakerConfig, SpeechError> {
    let rt = sherpa.get()?;
    let embedder = SherpaSpeaker::new(&rt, &SpeakerEmbedderConfig { model, num_threads: threads.max(1) })?;
    let mut config = SpeakerConfig::new(Arc::new(embedder) as Arc<dyn SpeakerEmbedder>);
    config.threshold = threshold;
    config.max_speakers = max_speakers.max(1);
    Ok(config)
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
            ui_language: "zh-CN".into(),
            ..UserSettings::default()
        };
        apply_user_settings(&mut api, &s, false);
        assert!(!api.enabled);
        assert_eq!(api.model, "gpt-x", "a blank model keeps the configured one");
        assert_eq!(api.api_version, "2025-01-01");
        assert_eq!(api.auth_mode, AuthMode::ApiKeyHeader);
        assert_eq!(api.header_name, "api-key");
        assert_eq!((api.timeout_seconds, api.max_retries), (42, 1));
        assert_eq!(api.target_language, "zh", "the target follows the UI language, not TranslationTargetLanguage");
        let english_ui = UserSettings { ui_language: "en-US".into(), ..s };
        apply_user_settings(&mut api, &english_ui, false);
        assert_eq!(api.target_language, "en");

        // appsettings.json can force translation on regardless of the user toggle.
        apply_user_settings(&mut api, &english_ui, true);
        assert!(api.enabled);
    }

    #[test]
    fn asr_settings_follow_the_user_settings_and_endpoint() {
        let s = UserSettings {
            asr_api_model: " gpt-4o-audio ".into(),
            asr_api_auth_mode: "ApiKeyHeader".into(),
            asr_api_header_name: "api-key".into(),
            asr_api_proxy: "http://127.0.0.1:9".into(),
            asr_api_timeout_seconds: 90,
            asr_api_max_retries: 4,
            asr_api_max_concurrency: 3,
            ..UserSettings::default()
        };
        let api = asr_settings_from(&s, " https://asr.example/v1/chat/completions ");
        assert_eq!(api.endpoint, "https://asr.example/v1/chat/completions");
        assert_eq!(api.model, "gpt-4o-audio");
        assert_eq!(api.auth_mode, AuthMode::ApiKeyHeader);
        assert_eq!(api.header_name, "api-key");
        assert_eq!(api.proxy, "http://127.0.0.1:9");
        assert_eq!((api.timeout_seconds, api.max_retries, api.max_concurrency), (90, 4, 3));
        assert!(api.api_version.is_empty());
    }

    #[test]
    fn asr_preflight_requires_https_model_and_a_readable_key() {
        assert!(asr_config_ok("https://asr.example/v1", "m"));
        assert!(!asr_config_ok("http://asr.example/v1", "m"));
        assert!(!asr_config_ok("https://asr.example/v1", "  "));
        assert!(asr_key_ok("None", false));
        assert!(!asr_key_ok("Bearer", false));
        assert!(asr_key_ok("ApiKeyHeader", true));
    }
}
