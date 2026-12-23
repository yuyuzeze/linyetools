//! The local recognizer for one language (the model the app's catalog assigns to it):
//! Japanese is sherpa-onnx greedy CTC, or ort + hotword beam search when `--hotwords` is set;
//! English and Chinese are sherpa-onnx transducers (modified beam search with `--hotwords`). The
//! loading itself is `kiku_ctc::build_local_recognizer`, shared with the app. Lines of the hotword file are `hotword`, optionally with
//! a ` :score` suffix; the old two-part form (`hotword<TAB>replacement`, `hotword = replacement`)
//! imports the replacement value as the term. Results are never rewritten: a term only biases
//! decoding.

use crate::config::NUM_THREADS;
use crate::error::CliError;
use kiku_components::{LocalModelType, ModelCatalog};
use kiku_core::hotwords::import_term;
use kiku_ctc::{build_local_recognizer, LocalDecoder, LocalModelSpec};
use kiku_sherpa::SherpaRuntime;
use kiku_speech::{OfflineTranscriber, SpeechError};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `--hotwords` / `--hotword-score`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LocalHotwords {
    pub file: Option<PathBuf>,
    /// `None`: the decoder's default (3.0 for Japanese CTC, 1.5 for transducers).
    pub score: Option<f32>,
}

/// Where the local models are: the model directory (catalog layout) and the Japanese CTC files,
/// which `--model` / `--tokens` may override.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LocalModels {
    pub model_dir: PathBuf,
    pub ja_model: PathBuf,
    pub ja_tokens: PathBuf,
}

/// Loads the local model for `language` (`ja`, `en`, `zh`). Blocking (seconds).
pub(crate) fn local_transcriber(
    runtime: &Arc<SherpaRuntime>,
    models: &LocalModels,
    language: &str,
    hotwords: &LocalHotwords,
) -> Result<Arc<dyn OfflineTranscriber>, CliError> {
    let entry = ModelCatalog::local_model_for(language);
    let model_type = entry.model_type.ok_or_else(|| CliError::new(format!("{} 不是识别模型。", entry.component_id)))?;
    let dir = models.model_dir.join(&entry.install_dir);
    let file = |name: &str| Ok::<_, SpeechError>(model_file(models, &dir, model_type, name));
    let lines = hotwords.file.as_deref().map(read_hotwords).transpose()?;
    let local = build_local_recognizer(
        runtime,
        &LocalModelSpec {
            model_type,
            file: &file,
            bpe_vocab: entry.file("bpe.vocab").map(|f| dir.join(&f.name)),
            num_threads: NUM_THREADS as usize,
            hotwords: lines.as_deref(),
            hotword_score: hotwords.score,
        },
    )?;
    if let Some(lines) = &lines {
        let decoder = match local.decoder {
            LocalDecoder::CtcHotwords => "ort prefix beam",
            _ => "sherpa modified beam search",
        };
        eprintln!("hotwords {} terms -> {} token sequences ({decoder}, score {})", lines.len(), local.sequences, local.hotword_score);
    }
    Ok(local.transcriber)
}

/// A file of the catalog model in the model directory; the Japanese CTC model and tokens follow
/// `--model` / `--tokens`.
fn model_file(models: &LocalModels, dir: &Path, model_type: LocalModelType, name: &str) -> PathBuf {
    match name {
        "model.int8.onnx" if model_type == LocalModelType::NemoCtc => models.ja_model.clone(),
        "tokens.txt" if model_type == LocalModelType::NemoCtc => models.ja_tokens.clone(),
        _ => dir.join(name),
    }
}

/// The terms of a hotword file, with any score suffix. A line in the old two-part form imports
/// its replacement value (`ジェミニ = Gemini` imports `Gemini`).
fn read_hotwords(file: &Path) -> Result<Vec<String>, CliError> {
    let text = std::fs::read_to_string(file).map_err(|e| CliError::new(format!("无法读取热词文件 {}：{e}", file.display())))?;
    Ok(text.lines().filter_map(import_term).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotword_file_skips_comments_blanks_and_bom_and_imports_old_two_part_lines() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("h.txt");
        std::fs::write(&p, "\u{feff}施策\n\n# note\n GitHub :2.5 \nジェミニ :2\tGemini\nクロード = Claude\n").unwrap();
        assert_eq!(read_hotwords(&p).unwrap(), vec!["施策", "GitHub :2.5", "Gemini", "Claude"]);
        assert!(read_hotwords(&dir.path().join("none.txt")).is_err());
    }

    #[test]
    fn english_files_follow_the_catalog_layout() {
        let file = |name: &str| Path::new("M").join("parakeet-tdt-0.6b-v3-int8").join(name);
        let entry = ModelCatalog::local_model_for("en");
        assert_eq!(entry.model_type, Some(LocalModelType::NemoTransducer));
        let file = |name: &str| Ok::<_, SpeechError>(file(name));
        let Ok(kiku_sherpa::OfflineModel::NemoTransducer { encoder, decoder, joiner }) = kiku_ctc::offline_model(LocalModelType::NemoTransducer, &file) else {
            panic!("transducer");
        };
        for (path, name) in [(encoder, "encoder.int8.onnx"), (decoder, "decoder.int8.onnx"), (joiner, "joiner.int8.onnx")] {
            assert!(entry.file(name).is_some(), "{name} is in the catalog");
            assert_eq!(path, Path::new("M").join(&entry.install_dir).join(name));
        }
    }
}
