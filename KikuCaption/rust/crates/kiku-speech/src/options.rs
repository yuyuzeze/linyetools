//! Recognition options and the per-language options provider.

use crate::engines::TranscribeContext;
use kiku_config::DictionaryStore;
use kiku_core::hotwords::{display_terms, Replacement};
use kiku_core::replace::Replacer;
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
    /// Terms to spell exactly: the API prompt context, and in local mode the hotword list that
    /// biases CTC decoding (`term` or `term :score`).
    pub hotwords: Vec<String>,
    /// Display forms of some hotwords (`ジェミニ` → `Gemini`), applied to results in both modes.
    pub replacements: Vec<Replacement>,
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
            replacements: Vec::new(),
        }
    }
}

impl SpeechOptions {
    /// Local mode with a non-empty dictionary: the recognizer must support hotword biasing
    /// (ort + prefix beam search) instead of sherpa-onnx greedy decoding.
    pub fn local_hotwords(&self) -> bool {
        self.mode == CaptionMode::LocalCtc && self.hotwords.iter().any(|h| !h.trim().is_empty())
    }

    /// Two option sets that would load the same local model identically. Only whether local
    /// hotwords are on matters (it picks the recognizer type); the terms themselves and the prompt
    /// are ignored, so a warm model stays reusable across dictionary edits and gets the new terms
    /// through [`crate::OfflineTranscriber::set_hotwords`].
    pub fn equivalent(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.language == other.language
            && self.local_model == other.local_model
            && self.model_dir == other.model_dir
            && self.num_threads == other.num_threads
            && self.local_hotwords() == other.local_hotwords()
    }

    /// Rewrites recognized hotwords to their display forms; `None` without replacements.
    pub fn replacer(&self) -> Option<Arc<Replacer>> {
        Replacer::new(&self.hotwords, &self.replacements).map(Arc::new)
    }

    /// The API request context: language, this language's prompt, the display forms of its
    /// hotwords (no score suffixes) and the replacer for the results.
    pub fn transcribe_context(&self) -> TranscribeContext {
        TranscribeContext {
            language: self.language.clone(),
            prompt: self.initial_prompt.clone(),
            hotwords: display_terms(&self.hotwords, &self.replacements),
            replacer: self.replacer(),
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
            replacements: Vec::new(),
            ..self.base.clone()
        };
        if let Some(store) = &self.store
            && kiku_config::dictionary::is_supported_language(language)
        {
            let active = store.active_profile(language);
            options.initial_prompt = active.initial_prompt.filter(|p| !p.trim().is_empty());
            options.hotwords = active.hotwords;
            options.replacements = active.replacements;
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
            TranscribeContext {
                language: "ja".into(),
                prompt: Some("会議".into()),
                hotwords: vec!["施策".into()],
                replacer: None
            }
        );
        let zh = p.for_language("zh");
        assert_eq!((zh.initial_prompt, zh.hotwords.len()), (None, 0));
    }

    #[test]
    fn api_context_sends_display_forms_and_replaces_results() {
        let o = SpeechOptions {
            mode: CaptionMode::LlmApi,
            hotwords: vec!["ジェミニ :2.5".into(), "施策 :3".into(), "chatgpt".into(), "チャットGPT".into()],
            replacements: vec![
                Replacement { hotword: "ジェミニ".into(), replacement: "Gemini".into() },
                Replacement { hotword: "chatgpt".into(), replacement: "ChatGPT".into() },
                Replacement { hotword: "チャットGPT".into(), replacement: "ChatGPT".into() },
            ],
            ..Default::default()
        };
        let ctx = o.transcribe_context();
        assert_eq!(ctx.hotwords, vec!["Gemini", "施策", "ChatGPT"]);
        assert_eq!(ctx.finish("ジェミニとchatgpt".into()), "GeminiとChatGPT");
        assert!(SpeechOptions::default().transcribe_context().finish("ジェミニ".into()) == "ジェミニ");
    }

    #[test]
    fn equivalence_ignores_dictionary_terms_but_not_hotword_mode() {
        let a = SpeechOptions { hotwords: vec!["x".into()], initial_prompt: Some("p".into()), ..Default::default() };
        let b = SpeechOptions { hotwords: vec!["y".into()], ..Default::default() };
        assert!(a.equivalent(&b));
        assert!(SpeechOptions { initial_prompt: Some("p".into()), ..Default::default() }.equivalent(&SpeechOptions::default()));
        // local mode: hotwords on/off picks a different recognizer
        assert!(a.local_hotwords() && !SpeechOptions::default().local_hotwords());
        assert!(!a.equivalent(&SpeechOptions::default()));
        // API mode never uses local hotwords
        let api = |h: Vec<String>| SpeechOptions { mode: CaptionMode::LlmApi, hotwords: h, ..Default::default() };
        assert!(api(vec!["x".into()]).equivalent(&api(vec![])));
        assert!(!a.equivalent(&SpeechOptions { language: "zh".into(), ..Default::default() }));
        assert!(!a.equivalent(&SpeechOptions { num_threads: 2, ..Default::default() }));
    }
}
