//! Recognition options and the per-language options provider.

use crate::engines::TranscribeContext;
use kiku_config::DictionaryStore;
use kiku_core::hotwords::display_terms;
use kiku_core::materials::{MeetingTerm, merge};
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
    /// biases CTC decoding (`term` or `term :score`). Nothing here ever rewrites a result.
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

    /// The API request context: language, this language's prompt and its hotwords without score
    /// suffixes. The result is used as it comes: no dictionary rule rewrites it.
    pub fn transcribe_context(&self) -> TranscribeContext {
        TranscribeContext { language: self.language.clone(), prompt: self.initial_prompt.clone(), hotwords: display_terms(&self.hotwords) }
    }
}

/// Builds the full options for one language: shared base options plus ONLY that language's
/// prompt and hotwords, snapshotted at call time from the active dictionary. A meeting may add
/// its own temporary terms ([`SpeechOptionsProvider::with_meeting_terms`]), layered after the
/// active dictionary for that meeting only.
#[derive(Clone)]
pub struct SpeechOptionsProvider {
    base: SpeechOptions,
    store: Option<Arc<DictionaryStore>>,
    meeting_terms: Vec<MeetingTerm>,
}

impl SpeechOptionsProvider {
    pub fn new(base: SpeechOptions) -> Self {
        Self { base, store: None, meeting_terms: Vec::new() }
    }

    pub fn with_dictionaries(mut self, store: Arc<DictionaryStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// The terms of one meeting (from its pre-meeting materials): they reach every engine exactly
    /// like the active dictionary's, and are gone with the meeting.
    pub fn with_meeting_terms(mut self, terms: Vec<MeetingTerm>) -> Self {
        self.meeting_terms = terms;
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
        if !self.meeting_terms.is_empty() {
            // The active dictionary wins; duplicates and anything over the limits are dropped.
            let plan = merge(&options.hotwords, &self.meeting_terms);
            options.hotwords = plan.hotwords;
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
        assert_eq!(ja, TranscribeContext { language: "ja".into(), prompt: Some("会議".into()), hotwords: vec!["施策".into()] });
        let zh = p.for_language("zh");
        assert_eq!((zh.initial_prompt, zh.hotwords.len()), (None, 0));
    }

    #[test]
    fn api_context_sends_the_terms_without_scores() {
        let o = SpeechOptions {
            mode: CaptionMode::LlmApi,
            hotwords: vec!["ジェミニ :2.5".into(), "施策 :3".into(), "chatgpt".into(), "チャットGPT".into()],
            ..Default::default()
        };
        assert_eq!(o.transcribe_context().hotwords, vec!["ジェミニ", "施策", "chatgpt", "チャットGPT"]);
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

    #[test]
    fn meeting_terms_layer_after_the_active_dictionary() {
        let dir = tempfile::tempdir().unwrap();
        let mut seeds = std::collections::BTreeMap::new();
        seeds.insert(
            "ja".to_string(),
            kiku_config::SpeechContext { initial_prompt: Some("会議".into()), hotwords: vec!["施策".into()] },
        );
        let store = Arc::new(DictionaryStore::open(dir.path(), seeds).unwrap());
        let terms = vec![
            MeetingTerm { name: "施策".into(), heard: vec!["しさく".into()] },
            MeetingTerm { name: "Claude".into(), heard: vec!["クロード".into()] },
        ];
        let p = SpeechOptionsProvider::new(SpeechOptions::default()).with_dictionaries(store).with_meeting_terms(terms);
        let ja = p.for_language("ja");
        assert_eq!(ja.initial_prompt.as_deref(), Some("会議"), "the domain prompt stays the active dictionary's");
        // The term itself is a hotword; a heard form is a hint for the minutes and the translation
        // and never reaches the recognizer.
        assert_eq!(ja.hotwords, vec!["施策", "Claude"]);
        // Another language keeps its own dictionary (none here) and gets the same meeting terms.
        let zh = p.for_language("zh");
        assert_eq!(zh.hotwords, vec!["施策", "Claude"]);
        // A provider without meeting terms is unchanged.
        let plain = SpeechOptionsProvider::new(SpeechOptions::default());
        assert!(plain.for_language("ja").hotwords.is_empty());
    }
}
