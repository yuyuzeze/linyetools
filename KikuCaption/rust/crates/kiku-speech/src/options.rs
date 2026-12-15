//! Recognition options and the per-language options provider.

use crate::engines::TranscribeContext;
use kiku_config::DictionaryStore;
use std::path::PathBuf;
use std::sync::Arc;

/// The two realtime caption modes. This is [`kiku_core::CaptionMode`]: `LocalCtc` (default) cuts
/// speech with the local VAD and decodes each segment on a CTC model; `LlmApi` sends each VAD
/// segment to a multimodal LLM.
pub use kiku_core::CaptionMode;

#[derive(Debug, Clone, PartialEq)]
pub struct SpeechOptions {
    pub mode: CaptionMode,
    /// "ja", "zh", "en", ...
    pub language: String,
    /// Local model catalog id, e.g. `"parakeet-tdt_ctc-0.6b-ja"`.
    pub local_model: String,
    /// Directory holding the local model files (`<app>/models/sherpa` or an override).
    pub model_dir: Option<PathBuf>,
    /// CPU threads for local inference.
    pub num_threads: usize,
    /// Domain hint from the active dictionary profile (API mode).
    pub initial_prompt: Option<String>,
    /// Terms to spell exactly (API mode).
    pub hotwords: Vec<String>,
}

impl Default for SpeechOptions {
    fn default() -> Self {
        Self {
            mode: CaptionMode::LocalCtc,
            language: "ja".into(),
            local_model: "parakeet-tdt_ctc-0.6b-ja".into(),
            model_dir: None,
            num_threads: 4,
            initial_prompt: None,
            hotwords: Vec::new(),
        }
    }
}

impl SpeechOptions {
    /// Two option sets that would load the same local model identically. The dictionary context
    /// is ignored: a CTC model does not use it, so a warm model stays reusable across edits.
    pub fn equivalent(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.language == other.language
            && self.local_model == other.local_model
            && self.model_dir == other.model_dir
            && self.num_threads == other.num_threads
    }

    /// The API request context: language plus this language's prompt and hotwords.
    pub fn transcribe_context(&self) -> TranscribeContext {
        TranscribeContext {
            language: self.language.clone(),
            prompt: self.initial_prompt.clone(),
            hotwords: self.hotwords.clone(),
        }
    }
}

/// Builds the full options for one language: shared base options plus ONLY that language's
/// prompt and hotwords, snapshotted at call time from the active dictionary.
#[derive(Clone)]
pub struct SpeechOptionsProvider {
    base: SpeechOptions,
    store: Option<Arc<DictionaryStore>>,
}

impl SpeechOptionsProvider {
    pub fn new(base: SpeechOptions) -> Self {
        Self { base, store: None }
    }

    pub fn with_dictionaries(mut self, store: Arc<DictionaryStore>) -> Self {
        self.store = Some(store);
        self
    }

    pub fn base(&self) -> &SpeechOptions {
        &self.base
    }

    pub fn for_language(&self, language: &str) -> SpeechOptions {
        let mut options = SpeechOptions {
            language: language.to_string(),
            initial_prompt: None,
            hotwords: Vec::new(),
            ..self.base.clone()
        };
        if let Some(store) = &self.store
            && kiku_config::dictionary::is_supported_language(language)
        {
            let active = store.active_profile(language);
            options.initial_prompt = active.initial_prompt.filter(|p| !p.trim().is_empty());
            options.hotwords = active.hotwords;
        }
        options
    }

    /// Shorthand for `for_language(language).transcribe_context()`.
    pub fn transcribe_context(&self, language: &str) -> TranscribeContext {
        self.for_language(language).transcribe_context()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_context_applies_per_language() {
        let dir = tempfile::tempdir().unwrap();
        let mut seeds = std::collections::BTreeMap::new();
        seeds.insert(
            "ja".to_string(),
            kiku_config::SpeechContext { initial_prompt: Some("会議".into()), hotwords: vec!["施策".into()] },
        );
        let store = Arc::new(DictionaryStore::open(dir.path(), seeds).unwrap());
        let p = SpeechOptionsProvider::new(SpeechOptions::default()).with_dictionaries(store);
        let ja = p.transcribe_context("ja");
        assert_eq!(
            ja,
            TranscribeContext { language: "ja".into(), prompt: Some("会議".into()), hotwords: vec!["施策".into()] }
        );
        let zh = p.for_language("zh");
        assert_eq!((zh.initial_prompt, zh.hotwords.len()), (None, 0));
    }

    #[test]
    fn equivalence_ignores_dictionary_context() {
        let a = SpeechOptions { hotwords: vec!["x".into()], initial_prompt: Some("p".into()), ..Default::default() };
        assert!(a.equivalent(&SpeechOptions::default()));
        assert!(!a.equivalent(&SpeechOptions { language: "zh".into(), ..Default::default() }));
        assert!(!a.equivalent(&SpeechOptions { num_threads: 2, ..Default::default() }));
    }
}
