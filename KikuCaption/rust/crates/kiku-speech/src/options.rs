//! Recognition options and the per-language options provider.

use kiku_config::DictionaryStore;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeechEngine {
    /// The resident whisper.cpp worker (`kiku-worker`).
    #[default]
    Whisper,
    /// The native speech.cpp worker (`speech.exe`).
    SpeechCpp,
}

/// Why a model is being resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelPurpose {
    Realtime,
    WavRecognition,
    Prewarm,
    PostMeetingCorrection,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpeechOptions {
    pub engine: SpeechEngine,
    pub model: String,
    pub device: String,
    pub compute_type: String,
    pub beam_size: i32,
    /// speech.cpp only: `written=reading` keyword lines.
    pub keywords: Option<String>,
    /// speech.cpp only: request per-segment timestamps (file recognition).
    pub request_timestamps: bool,
    /// "ja" or "zh".
    pub language: String,
    pub model_cache_dir: Option<String>,
    pub initial_prompt: Option<String>,
    pub hotwords: Option<Vec<String>>,
    pub initialize_timeout: Duration,
}

impl Default for SpeechOptions {
    fn default() -> Self {
        Self {
            engine: SpeechEngine::Whisper,
            model: "small".into(),
            device: "cpu".into(),
            compute_type: "int8".into(),
            beam_size: 1,
            keywords: None,
            request_timestamps: false,
            language: "ja".into(),
            model_cache_dir: None,
            initial_prompt: None,
            hotwords: None,
            initialize_timeout: Duration::from_secs(180),
        }
    }
}

impl SpeechOptions {
    /// Two option sets that would load and drive the same worker identically (timeouts ignored).
    pub fn equivalent(&self, other: &Self) -> bool {
        self.engine == other.engine
            && self.model == other.model
            && self.device == other.device
            && self.compute_type == other.compute_type
            && self.language == other.language
            && self.beam_size == other.beam_size
            && self.model_cache_dir == other.model_cache_dir
            && self.initial_prompt == other.initial_prompt
            && self.hotwords.as_deref().unwrap_or_default() == other.hotwords.as_deref().unwrap_or_default()
            && self.keywords == other.keywords
            && self.request_timestamps == other.request_timestamps
    }
}

/// The effective engine: speech.cpp is reported only when it is selected and actually available.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineSelection {
    pub engine: SpeechEngine,
    pub speech_cpp_model: Option<String>,
}

/// Turns a model name into what the worker should load (an absolute GGML path for managed installs).
pub type ModelResolver = Arc<dyn Fn(&str, ModelPurpose) -> String + Send + Sync>;

/// Builds the full options for one language: shared base options plus ONLY that language's
/// prompt and hotwords, snapshotted at call time from the active dictionary.
#[derive(Clone)]
pub struct SpeechOptionsProvider {
    base: SpeechOptions,
    store: Option<Arc<DictionaryStore>>,
    resolver: Option<ModelResolver>,
    selection: EngineSelection,
}

impl SpeechOptionsProvider {
    pub fn new(base: SpeechOptions) -> Self {
        Self { base, store: None, resolver: None, selection: EngineSelection::default() }
    }

    pub fn with_dictionaries(mut self, store: Arc<DictionaryStore>) -> Self {
        self.store = Some(store);
        self
    }

    pub fn with_model_resolver(mut self, resolver: ModelResolver) -> Self {
        self.resolver = Some(resolver);
        self
    }

    pub fn with_engine(mut self, selection: EngineSelection) -> Self {
        self.selection = selection;
        self
    }

    pub fn base(&self) -> &SpeechOptions {
        &self.base
    }

    pub fn for_language(&self, language: &str, purpose: ModelPurpose) -> SpeechOptions {
        let mut options = SpeechOptions {
            language: language.to_string(),
            initial_prompt: None,
            hotwords: None,
            ..self.base.clone()
        };

        // speech.cpp ships Japanese-only models and never serves post-meeting correction.
        if self.selection.engine == SpeechEngine::SpeechCpp
            && language.eq_ignore_ascii_case("ja")
            && purpose != ModelPurpose::PostMeetingCorrection
            && let Some(model) = self.selection.speech_cpp_model.as_deref().filter(|m| !m.trim().is_empty())
        {
            options.engine = SpeechEngine::SpeechCpp;
            options.model = model.to_string();
            options.keywords = None;
            options.request_timestamps = purpose == ModelPurpose::WavRecognition;
            return options;
        }
        options.engine = SpeechEngine::Whisper;

        if let Some(resolver) = &self.resolver {
            options.model = resolver(&self.base.model, purpose);
        }

        if let Some(store) = &self.store
            && kiku_config::dictionary::is_supported_language(language)
        {
            let active = store.active_profile(language);
            options.initial_prompt = active.initial_prompt.filter(|p| !p.trim().is_empty());
            options.hotwords = (!active.hotwords.is_empty()).then_some(active.hotwords);
        }
        options
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_cpp_only_for_japanese_and_never_for_correction() {
        let p = SpeechOptionsProvider::new(SpeechOptions::default()).with_engine(EngineSelection {
            engine: SpeechEngine::SpeechCpp,
            speech_cpp_model: Some("haas-ja-v1.0".into()),
        });
        let ja = p.for_language("ja", ModelPurpose::Realtime);
        assert_eq!((ja.engine, ja.model.as_str(), ja.request_timestamps), (SpeechEngine::SpeechCpp, "haas-ja-v1.0", false));
        assert!(p.for_language("ja", ModelPurpose::WavRecognition).request_timestamps);
        assert_eq!(p.for_language("zh", ModelPurpose::Realtime).engine, SpeechEngine::Whisper);
        assert_eq!(p.for_language("ja", ModelPurpose::PostMeetingCorrection).engine, SpeechEngine::Whisper);
    }

    #[test]
    fn resolver_and_dictionary_context_apply_per_language() {
        let dir = tempfile::tempdir().unwrap();
        let mut seeds = std::collections::BTreeMap::new();
        seeds.insert(
            "ja".to_string(),
            kiku_config::SpeechContext { initial_prompt: Some("会議".into()), hotwords: vec!["施策".into()] },
        );
        let store = Arc::new(DictionaryStore::open(dir.path(), seeds).unwrap());
        let p = SpeechOptionsProvider::new(SpeechOptions::default())
            .with_dictionaries(store)
            .with_model_resolver(Arc::new(|m, _| format!("/abs/{m}.bin")));
        let ja = p.for_language("ja", ModelPurpose::Realtime);
        assert_eq!(ja.model, "/abs/small.bin");
        assert_eq!(ja.initial_prompt.as_deref(), Some("会議"));
        assert_eq!(ja.hotwords, Some(vec!["施策".to_string()]));
        let zh = p.for_language("zh", ModelPurpose::Realtime);
        assert_eq!(zh.initial_prompt, None);
        assert!(zh.hotwords.is_none());
    }

    #[test]
    fn equivalence_ignores_timeout_and_treats_empty_hotwords_as_none() {
        let a = SpeechOptions { hotwords: Some(vec![]), ..Default::default() };
        let b = SpeechOptions { initialize_timeout: Duration::from_secs(1), ..Default::default() };
        assert!(a.equivalent(&b));
        assert!(!a.equivalent(&SpeechOptions { language: "zh".into(), ..Default::default() }));
    }
}
