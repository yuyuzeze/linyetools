//! Composition root: the long-lived services shared by the Tauri commands.

use kiku_ai::translation::QueueTiming;
use kiku_ai::{ApiSegmentTranscriber, ApiSettings, ChatClient, GlossaryProvider, KeySource, RealtimeAsr, SharedSettings, TranslationQueue};
use kiku_config::api::{resolve_feature, Feature, LegacyDefaults, ResolvedFeature};
use kiku_components::{
    model_directory, probe_sherpa_runtime, sherpa_runtime_dir, LocalModelType, ModelCatalog, ModelDownloadCoordinator,
    ModelDownloadOptions, ModelLease, ModelUsageRegistry, ReqwestTransport, SecureDownloader, SILERO_VAD, SPEAKER_CAMPPLUS,
};
use kiku_config::{user_data_dir, AppConfig, DictionaryStore, SecretStore, UserSettings, UserSettingsStore};
use kiku_core::session::SessionStateMachine;
use kiku_core::CaptionMode;
use kiku_ctc::{HotwordCtcConfig, HotwordCtcRecognizer};
use kiku_sherpa::{
    CtcModelConfig, CtcRecognizer, OfflineModel, OfflineModelConfig, OfflineRecognizer, SherpaRuntime, SileroVad,
    SpeakerEmbedder as SherpaSpeaker, SpeakerEmbedderConfig, VadConfig,
};
use kiku_speech::{
    ApiPipelineOptions, CaptionEngine, FileBackend, LocalVadOptions, LocalVadPipeline, SegmentTranscriber, SegmentedApiPipeline,
    SpeakerConfig, SpeakerEmbedder, SpeakerNotify, SpeechError, SpeechOptions, SpeechOptionsProvider, SpeechRecognizerPrewarmer,
    StreamingApiPipeline, TranscriberLoader, VadFactory, VoiceActivityDetector,
};
use kiku_storage::{Exporter, SessionRecorder, StorageOptions, TranscriptStore};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    /// Live settings of the translation feature (its provider's URL, model, auth, ...).
    pub api: SharedSettings,
    /// Live settings of the speech-recognition feature (cloud API caption mode). With a streaming
    /// protocol this is the realtime WebSocket address.
    pub asr: SharedSettings,
    /// The same provider's segmented (one request per VAD segment) recognition: file
    /// transcription and the push-to-talk pipeline always use it, and captions do when the
    /// chosen protocol is not streaming.
    pub asr_segments: SharedSettings,
    /// Live settings of the meeting-summary feature.
    pub summary: SharedSettings,
    /// Live settings of the TTS feature.
    pub tts: SharedSettings,
    /// Live settings of push-to-talk speech translation. The voice session reads them.
    pub speech: SharedSettings,
    /// `Translation.MaxConcurrency` / `SourceLanguage` from appsettings.json.
    translation_defaults: (usize, String),
    pub live: Mutex<Option<Live>>,
    /// Voiceprints of the latest group meeting that is allowed to remember them.
    /// Kept after the meeting stops so a rename still enrolls, until the next such meeting.
    pub voices: Mutex<Option<Arc<crate::voice_memory::MeetingVoices>>>,
    pub download_cancel: Mutex<CancellationToken>,
    pub meter: kiku_audio::meter::LevelMeter,
    pub minimum_free_gb: f64,
    pub app: AppSlot,
    pub exporter: Arc<Exporter>,
    /// `Translation.Enabled` from appsettings.json (an admin default on top of the user toggle).
    pub translation_enabled_by_config: bool,
    /// `SentenceSplitEnabled`, read by every running VAD so a settings save applies at once.
    split_enabled: Arc<AtomicBool>,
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
        let mut settings = settings_store.load().settings;
        let secrets = Arc::new(SecretStore::new(&SecretStore::default_dir()).map_err(|e| e.to_string())?);
        let legacy = LegacyDefaults {
            translation_endpoint: config.translation.endpoint.clone(),
            translation_model: config.translation.model.clone(),
            translation_api_version: config.translation.api_version.clone(),
        };
        match kiku_config::api::migrate_legacy(&settings_store, &mut settings, &secrets, &legacy) {
            Ok(r) if r.migrated => tracing::info!(
                providers = r.providers,
                backup = r.backup.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
                unreadable = ?r.unreadable,
                "API settings migrated to provider profiles"
            ),
            Ok(_) => {}
            // The legacy settings stay as they are; the next start tries again.
            Err(e) => tracing::error!(error = %e, "API settings migration failed"),
        }

        // No shipped dictionary. An existing dictionaries.json is left as the user saved it.
        let dictionaries = Arc::new(DictionaryStore::open(&data, Default::default()).map_err(|e| e.to_string())?);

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

        let translation_defaults = (config.translation.max_concurrency.max(1) as usize, config.translation.source_language.clone());
        let shared = |feature| -> SharedSettings {
            let mut live = live_feature_settings(&settings, &secrets, feature);
            if feature == Feature::Translation {
                apply_translation_settings(&mut live, &settings, config.translation.enabled, &translation_defaults);
            }
            Arc::new(RwLock::new(live))
        };
        let (api, asr, summary, tts, speech) = (
            shared(Feature::Translation),
            shared(Feature::Asr),
            shared(Feature::Summary),
            shared(Feature::Tts),
            shared(Feature::SpeechTranslation),
        );
        let asr_segments = Arc::new(RwLock::new(segmented_asr_settings(&settings, &secrets)));
        let split_enabled = Arc::new(AtomicBool::new(settings.sentence_split_enabled));
        let settings = Arc::new(Mutex::new(settings));
        let keys: Arc<dyn KeySource> = Arc::new(FeatureKeys { feature: Feature::Translation, settings: settings.clone(), secrets: secrets.clone() });
        let app: AppSlot = Arc::new(OnceLock::new());
        let sink_app = app.clone();
        // Each translation job gets the spellings of its own meeting (active dictionary + the
        // meeting's temporary terms), resolved when the job runs.
        let glossary: GlossaryProvider = {
            let (store, dictionaries, settings) = (store.clone(), dictionaries.clone(), settings.clone());
            Arc::new(move |session_id| crate::minutes::session_glossary(&store, &dictionaries, &settings, session_id))
        };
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
            glossary,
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
            settings,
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
            asr_segments,
            summary,
            tts,
            speech,
            translation_defaults,
            live: Mutex::new(None),
            voices: Mutex::new(None),
            download_cancel: Mutex::new(CancellationToken::new()),
            meter: kiku_audio::meter::LevelMeter::default(),
            minimum_free_gb: config.storage.minimum_free_space_gb,
            app,
            exporter,
            translation_enabled_by_config: config.translation.enabled,
            split_enabled,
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
    pub fn store_settings(&self, settings: UserSettings) -> Result<(), String> {
        self.settings_store.save(&settings).map_err(|e| e.to_string())?;
        *self.settings.lock().unwrap_or_else(|p| p.into_inner()) = settings.clone();
        self.split_enabled.store(settings.sentence_split_enabled, Ordering::Relaxed);
        self.sync_api_settings(&settings);
        self.schedule_prewarm();
        if let Some(app) = self.app.get() {
            let _ = app.emit("settings-changed", &settings);
            crate::tray::sync(app);
        }
        Ok(())
    }

    /// Recomputes the live settings of every feature from the saved providers, feature choices and
    /// the DPAPI base URLs. Requests already in flight keep the values they read.
    pub(crate) fn sync_api_settings(&self, settings: &UserSettings) {
        for feature in Feature::ALL {
            let mut live = live_feature_settings(settings, &self.secrets, feature);
            if feature == Feature::Translation {
                apply_translation_settings(&mut live, settings, self.translation_enabled_by_config, &self.translation_defaults);
            }
            *self.feature_shared(feature).write().unwrap_or_else(|p| p.into_inner()) = live;
        }
        *self.asr_segments.write().unwrap_or_else(|p| p.into_inner()) = segmented_asr_settings(settings, &self.secrets);
    }

    pub(crate) fn feature_shared(&self, feature: Feature) -> &SharedSettings {
        match feature {
            Feature::Asr => &self.asr,
            Feature::Translation => &self.api,
            Feature::Summary => &self.summary,
            Feature::Tts => &self.tts,
            Feature::SpeechTranslation => &self.speech,
        }
    }

    /// Reads the key of the provider `feature` uses at request time (so a provider change
    /// applies to the next request).
    pub(crate) fn feature_keys(&self, feature: Feature) -> Arc<dyn KeySource> {
        Arc::new(FeatureKeys { feature, settings: self.settings.clone(), secrets: self.secrets.clone() })
    }

    /// Provider, address, model and key are all usable for `feature`.
    pub(crate) fn feature_status(&self, settings: &UserSettings, feature: Feature) -> FeatureStatus {
        let Some(resolved) = resolve(settings, feature) else { return FeatureStatus::default() };
        let live = live_feature_settings(settings, &self.secrets, feature);
        let scheme = if feature == Feature::Asr && resolved.asr_protocol.is_streaming() { "wss://" } else { "https://" };
        let config_ok = live.config_error.is_none() && live.endpoint.starts_with(scheme) && resolved.model_ok();
        let key_ok = resolved.provider.auth_mode == "None"
            || (self.secrets.has_provider_key(&resolved.provider.id) && self.secrets.read_provider_key(&resolved.provider.id).is_ok());
        FeatureStatus { config_ok, key_ok }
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

    /// The engine for the current settings, with a meeting's temporary terms (会前资料): they
    /// reach every engine exactly like the active dictionary's, for this meeting only. Local mode
    /// keeps the prewarmer; API mode does not.
    pub(crate) async fn caption_engine_with(&self, terms: &[kiku_core::materials::MeetingTerm], notify: Option<SpeakerNotify>) -> Result<CaptionEngine, String> {
        let settings = self.settings();
        self.sync_api_settings(&settings);
        self.ensure_runtime().await?;
        let speakers = self.speakers_for(&settings, notify).await;
        let provider = self.provider_for(&settings).with_meeting_terms(terms.to_vec());
        match settings.caption_mode {
            CaptionMode::LocalCtc => Ok(CaptionEngine::Local(self.local_pipeline(provider, speakers)?)),
            CaptionMode::LlmApi if asr_streaming(&settings) => Ok(CaptionEngine::Stream(self.stream_pipeline(provider, speakers)?)),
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
        self.sync_api_settings(&settings);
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
        let speakers = self.speakers_for(&settings, None).await;
        let provider = self.provider_for(&settings);
        let backend = match settings.caption_mode {
            CaptionMode::LocalCtc => {
                let options = provider.for_language(&language);
                let loader = self.loader.clone();
                let transcriber = tokio::task::spawn_blocking(move || loader(&options))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.message)?;
                FileBackend::Local(transcriber)
            }
            CaptionMode::LlmApi => {
                let transcriber: Arc<dyn SegmentTranscriber> =
                    Arc::new(ApiSegmentTranscriber::new(self.asr_segments.clone(), self.feature_keys(Feature::Asr)));
                FileBackend::Api {
                    transcriber,
                    context: provider.transcribe_context(&language),
                    concurrency: asr_concurrency(&settings),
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

    pub(crate) fn provider_for(&self, settings: &UserSettings) -> SpeechOptionsProvider {
        SpeechOptionsProvider::new(SpeechOptions {
            mode: settings.caption_mode,
            language: settings.recognition_language.clone(),
            local_model: local_model_id(settings),
            model_dir: Some(self.model_directory.clone()),
            num_threads: self.num_threads.max(1) as usize,
            initial_prompt: None,
            hotwords: Vec::new(),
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
        let transcriber: Arc<dyn SegmentTranscriber> =
            Arc::new(ApiSegmentTranscriber::new(self.asr_segments.clone(), self.feature_keys(Feature::Asr)));
        let mut pipeline = SegmentedApiPipeline::new(transcriber, vad, provider).with_options(ApiPipelineOptions {
            max_concurrency: asr_concurrency(settings),
            stop_timeout: Duration::from_secs(15),
        });
        if let Some(speakers) = speakers {
            pipeline = pipeline.with_speakers(speakers);
        }
        pipeline
    }

    /// Streaming recognition over the provider's realtime WebSocket. Sentences are cut from the
    /// streamed text, so the VAD here only gates audio and marks pauses: it is never split
    /// ("长句自动断句" does not apply).
    fn stream_pipeline(&self, provider: SpeechOptionsProvider, speakers: Option<SpeakerConfig>) -> Result<StreamingApiPipeline, String> {
        let name = onnx_name(SILERO_VAD)?;
        let path = self.installed_named(SILERO_VAD, &name).ok_or_else(|| "VAD 模型未安装（环境页可下载）。".to_string())?;
        let vad = make_vad_factory(self.sherpa.clone(), path, self.vad, self.num_threads, Arc::new(AtomicBool::new(false)));
        let recognizer = Arc::new(RealtimeAsr::new(self.asr.clone(), self.feature_keys(Feature::Asr)));
        let mut pipeline = StreamingApiPipeline::new(recognizer, vad, provider);
        if let Some(speakers) = speakers {
            pipeline = pipeline.with_speakers(speakers);
        }
        Ok(pipeline)
    }

    fn vad_factory(&self) -> Result<VadFactory, String> {
        let name = onnx_name(SILERO_VAD)?;
        let path = self.installed_named(SILERO_VAD, &name).ok_or_else(|| "VAD 模型未安装（环境页可下载）。".to_string())?;
        Ok(make_vad_factory(self.sherpa.clone(), path, self.vad, self.num_threads, self.split_enabled.clone()))
    }

    /// Speaker labels when the setting is on and the model is on disk. A load failure is logged
    /// and captions continue without labels (preflight already warned).
    async fn speakers_for(&self, settings: &UserSettings, notify: Option<SpeakerNotify>) -> Option<SpeakerConfig> {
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
            Ok(Ok(mut config)) => {
                config.notify = notify;
                Some(config)
            }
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

/// Whether a feature can run: address and model ([`FeatureStatus::config_ok`]) and key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FeatureStatus {
    pub config_ok: bool,
    pub key_ok: bool,
}

impl FeatureStatus {
    pub fn ready(self) -> bool {
        self.config_ok && self.key_ok
    }
}

pub(crate) fn resolve(settings: &UserSettings, feature: Feature) -> Option<ResolvedFeature> {
    resolve_feature(&settings.api_providers, &settings.primary_provider_id, &settings.api_features, feature)
}

/// The live settings of `feature` from the saved choices and the provider's DPAPI address.
pub(crate) fn live_feature_settings(settings: &UserSettings, secrets: &SecretStore, feature: Feature) -> ApiSettings {
    match resolve(settings, feature) {
        Some(resolved) => {
            let base = secrets.read_provider_url(&resolved.provider.id).ok().flatten().unwrap_or_default();
            kiku_ai::settings_for(&resolved, &base)
        }
        None => ApiSettings { config_error: Some("未配置 API 服务商（设置 → API 设置）。".into()), ..ApiSettings::default() },
    }
}

/// The saved speech-recognition choice uses a streaming protocol (captions only).
pub(crate) fn asr_streaming(settings: &UserSettings) -> bool {
    resolve(settings, Feature::Asr).is_some_and(|r| r.asr_protocol.is_streaming())
}

/// Segmented recognition with the same provider: the chosen protocol, or the preset's segmented
/// protocol and model when the choice is streaming.
pub(crate) fn segmented_asr_settings(settings: &UserSettings, secrets: &SecretStore) -> ApiSettings {
    match resolve(settings, Feature::Asr) {
        Some(resolved) => {
            let base = secrets.read_provider_url(&resolved.provider.id).ok().flatten().unwrap_or_default();
            kiku_ai::settings_for(&resolved.segmented_asr(), &base)
        }
        None => live_feature_settings(settings, secrets, Feature::Asr),
    }
}

/// The translation queue's own fields: the user toggle (or the admin default), the target (the UI
/// language), and source/concurrency from appsettings.json.
fn apply_translation_settings(api: &mut ApiSettings, s: &UserSettings, enabled_by_config: bool, defaults: &(usize, String)) {
    api.enabled = s.translation_enabled || enabled_by_config;
    api.target_language = kiku_core::ui_target_language(&s.ui_language).into();
    api.max_concurrency = defaults.0;
    api.source_language = defaults.1.clone();
}

fn asr_concurrency(settings: &UserSettings) -> usize {
    resolve(settings, Feature::Asr).map_or(2, |r| r.max_concurrency.max(1) as usize)
}

/// The API key of the provider a feature currently uses.
struct FeatureKeys {
    feature: Feature,
    settings: Arc<Mutex<UserSettings>>,
    secrets: Arc<SecretStore>,
}

impl KeySource for FeatureKeys {
    fn api_key(&self) -> Result<String, String> {
        let provider = {
            let settings = self.settings.lock().unwrap_or_else(|p| p.into_inner());
            resolve(&settings, self.feature).map(|r| r.provider)
        };
        let provider = provider.ok_or_else(|| "未配置 API 服务商。".to_string())?;
        if !self.secrets.has_provider_key(&provider.id) {
            return Err(format!("服务商「{}」未配置 API Key。", provider.display_name()));
        }
        self.secrets
            .read_provider_key(&provider.id)
            .map_err(|_| format!("读取服务商「{}」的 API Key 失败（密文可能损坏）。", provider.display_name()))
    }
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

/// Silero segments, with long speech cut into caption-sized pieces (see `kiku_speech::split`)
/// while `split` is on. The flag is read live, so a running meeting follows the setting.
fn make_vad_factory(sherpa: Arc<SherpaSlot>, model: PathBuf, vad: VadParams, threads: i32, split: Arc<AtomicBool>) -> VadFactory {
    let silero: VadFactory = Arc::new(move || {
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
    });
    kiku_speech::split_long_speech_switchable(silero, kiku_speech::SplitOptions::default(), split)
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
    use kiku_config::api::{ApiProvider, FeatureSettings, PRESET_BAILIAN, PRESET_CUSTOM, PRESET_OPENAI};

    fn settings_with_providers() -> UserSettings {
        let mut s = UserSettings {
            api_providers: vec![
                ApiProvider { id: "oa".into(), preset: PRESET_OPENAI.into(), ..ApiProvider::default() },
                ApiProvider { id: "gw".into(), preset: PRESET_CUSTOM.into(), ..ApiProvider::default() },
            ],
            primary_provider_id: "oa".into(),
            ..UserSettings::default()
        };
        s.api_features.translation.model = "gpt-5.4-mini".into();
        s.api_features.asr = FeatureSettings { provider_id: "gw".into(), max_concurrency: 4, protocol: "openai-transcriptions".into(), ..FeatureSettings::default() };
        s
    }

    #[cfg(windows)]
    #[test]
    fn features_read_their_provider_address_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(SecretStore::new(dir.path()).unwrap());
        secrets.save_provider_url("oa", "https://api.openai.com/v1").unwrap();
        secrets.save_provider_url("gw", "https://gw.example/v1").unwrap();
        secrets.save_provider_key("gw", "gw-key").unwrap();
        let s = settings_with_providers();

        let tr = live_feature_settings(&s, &secrets, Feature::Translation);
        assert_eq!((tr.endpoint.as_str(), tr.model.as_str()), ("https://api.openai.com/v1/chat/completions", "gpt-5.4-mini"));
        let asr = live_feature_settings(&s, &secrets, Feature::Asr);
        assert_eq!(asr.endpoint, "https://gw.example/v1/audio/transcriptions");
        assert_eq!(asr_concurrency(&s), 4);

        let shared = Arc::new(Mutex::new(s.clone()));
        let asr_keys = FeatureKeys { feature: Feature::Asr, settings: shared.clone(), secrets: secrets.clone() };
        assert_eq!(asr_keys.api_key().unwrap(), "gw-key");
        let tr_keys = FeatureKeys { feature: Feature::Translation, settings: shared.clone(), secrets: secrets.clone() };
        assert!(tr_keys.api_key().unwrap_err().contains("未配置"));
        // Moving translation to the gateway provider applies to the next request.
        shared.lock().unwrap().api_features.translation.provider_id = "gw".into();
        assert_eq!(tr_keys.api_key().unwrap(), "gw-key");
    }

    #[cfg(windows)]
    #[test]
    fn streaming_captions_keep_segmented_recognition_for_files() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = SecretStore::new(dir.path()).unwrap();
        secrets.save_provider_url("bl", "https://dashscope.aliyuncs.com/compatible-mode/v1").unwrap();
        let mut s = UserSettings {
            api_providers: vec![ApiProvider { id: "bl".into(), preset: PRESET_BAILIAN.into(), region: "cn".into(), ..ApiProvider::default() }],
            primary_provider_id: "bl".into(),
            ..UserSettings::default()
        };
        s.api_features.asr = FeatureSettings {
            protocol: "qwen-asr-realtime".into(),
            model: "qwen3-asr-flash-realtime".into(),
            ..FeatureSettings::default()
        };
        assert!(asr_streaming(&s));
        let live = live_feature_settings(&s, &secrets, Feature::Asr);
        assert!(live.endpoint.starts_with("wss://"), "{}", live.endpoint);
        assert!(live.endpoint.ends_with("model=qwen3-asr-flash-realtime"), "{}", live.endpoint);
        let files = segmented_asr_settings(&s, &secrets);
        assert!(files.endpoint.starts_with("https://"), "{}", files.endpoint);
        assert_eq!(files.model, "qwen3-asr-flash");

        s.api_features.asr.protocol = "qwen-asr".into();
        s.api_features.asr.model = "qwen3-asr-flash".into();
        assert!(!asr_streaming(&s));
        assert_eq!(segmented_asr_settings(&s, &secrets).endpoint, live_feature_settings(&s, &secrets, Feature::Asr).endpoint);
    }

    #[test]
    fn no_provider_means_a_clear_config_error() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = SecretStore::new(dir.path()).unwrap();
        let live = live_feature_settings(&UserSettings::default(), &secrets, Feature::Asr);
        assert!(live.config_error.unwrap().contains("API 设置"));
        assert_eq!(asr_concurrency(&UserSettings::default()), 2);
    }

    #[test]
    fn translation_fields_follow_the_ui_and_admin_defaults() {
        let mut api = ApiSettings::default();
        let s = UserSettings { translation_enabled: false, ui_language: "en-US".into(), ..UserSettings::default() };
        apply_translation_settings(&mut api, &s, false, &(3, "ja".into()));
        assert!(!api.enabled);
        assert_eq!((api.target_language.as_str(), api.source_language.as_str(), api.max_concurrency), ("en", "ja", 3));
        apply_translation_settings(&mut api, &s, true, &(3, "ja".into()));
        assert!(api.enabled, "appsettings.json can force translation on");
    }
}
