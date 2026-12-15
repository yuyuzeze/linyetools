use crate::decode::{BeamOptions, greedy, prefix_beam_search};
use crate::hotwords::{encode_hotwords, parse_hotword};
use crate::{ContextGraph, CtcError, CtcModel, DEFAULT_HOTWORD_SCORE, TokenTable, init_onnxruntime};
use kiku_speech::{OfflineTranscriber, SpeechError};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, PartialEq)]
pub struct HotwordCtcConfig {
    pub model: PathBuf,
    pub tokens: PathBuf,
    /// The onnxruntime library sherpa-onnx uses (full path).
    pub onnxruntime: PathBuf,
    pub num_threads: usize,
    /// Boost per hotword token for terms without their own `:score`.
    pub hotword_score: f32,
    pub beam: BeamOptions,
}

impl HotwordCtcConfig {
    pub fn new(model: PathBuf, tokens: PathBuf, onnxruntime: PathBuf, num_threads: usize) -> Self {
        Self { model, tokens, onnxruntime, num_threads, hotword_score: DEFAULT_HOTWORD_SCORE, beam: BeamOptions::default() }
    }
}

/// Offline CTC recognition through ort. With an empty hotword list it greedy-decodes; otherwise it
/// runs prefix beam search biased by the hotword graph. `Send + Sync`.
pub struct HotwordCtcRecognizer {
    model: CtcModel,
    tokens: TokenTable,
    hotword_score: f32,
    beam: BeamOptions,
    graph: RwLock<Option<Arc<ContextGraph>>>,
}

impl HotwordCtcRecognizer {
    /// Opens onnxruntime (once per process) and loads the model. Blocking (seconds).
    pub fn new(cfg: &HotwordCtcConfig) -> Result<Self, CtcError> {
        if !cfg.tokens.is_file() {
            return Err(CtcError::ModelNotFound(cfg.tokens.clone()));
        }
        let tokens = TokenTable::load(&cfg.tokens)?;
        init_onnxruntime(&cfg.onnxruntime)?;
        let model = CtcModel::load(&cfg.model, cfg.num_threads)?;
        Ok(Self { model, tokens, hotword_score: cfg.hotword_score, beam: cfg.beam, graph: RwLock::new(None) })
    }

    /// Replaces the hotword list (dictionary lines, `term` or `term :score`). Cheap: builds a small
    /// graph. Returns the number of token sequences in the graph.
    pub fn set_hotwords<S: AsRef<str>>(&self, lines: &[S]) -> usize {
        let entries: Vec<_> = lines.iter().filter_map(|l| parse_hotword(l.as_ref())).collect();
        let (seqs, skipped) = encode_hotwords(&entries, &self.tokens);
        if !skipped.is_empty() {
            tracing::warn!(count = skipped.len(), "hotwords that the model cannot spell were skipped");
        }
        let graph = (!seqs.is_empty()).then(|| Arc::new(ContextGraph::new(&seqs, self.hotword_score)));
        tracing::info!(terms = entries.len(), sequences = seqs.len(), "hotword graph updated");
        *self.graph.write().unwrap_or_else(|e| e.into_inner()) = graph;
        seqs.len()
    }

    pub fn has_hotwords(&self) -> bool {
        self.graph.read().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Recognizes one complete 16 kHz mono buffer. Blocking, CPU-bound.
    pub fn transcribe(&self, samples: &[f32]) -> Result<String, CtcError> {
        let Some(lp) = self.model.log_probs(samples)? else { return Ok(String::new()) };
        let graph = self.graph.read().unwrap_or_else(|e| e.into_inner()).clone();
        let blank = self.tokens.blank();
        let ids = match graph {
            Some(g) => prefix_beam_search(&lp.data, lp.frames, lp.vocab, blank, Some(&g), &self.beam),
            None => greedy(&lp.data, lp.frames, lp.vocab, blank),
        };
        Ok(self.tokens.text(&ids))
    }
}

impl OfflineTranscriber for HotwordCtcRecognizer {
    fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError> {
        HotwordCtcRecognizer::transcribe(self, samples).map_err(Into::into)
    }

    fn set_hotwords(&self, hotwords: &[String]) {
        HotwordCtcRecognizer::set_hotwords(self, hotwords);
    }
}
