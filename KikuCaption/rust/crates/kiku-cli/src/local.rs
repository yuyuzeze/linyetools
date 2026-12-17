//! The local recognizer for one language (the model the app's catalog assigns to it):
//! Japanese is sherpa-onnx greedy CTC, or ort + hotword beam search when `--hotwords` is set;
//! English is a sherpa-onnx transducer (modified beam search with `--hotwords`); Chinese is
//! sherpa-onnx without hotword decoding. Lines of the hotword file are `hotword`, optionally with
//! a ` :score` suffix; the old two-part form (`hotword<TAB>replacement`, `hotword = replacement`)
//! imports the replacement value as the term. Results are never rewritten: a term only biases
//! decoding.

use crate::config::NUM_THREADS;
use crate::error::CliError;
use kiku_components::{LocalModelType, ModelCatalog};
use kiku_core::hotwords::import_term;
use kiku_ctc::{HotwordCtcConfig, HotwordCtcRecognizer};
use kiku_sherpa::{CtcModelConfig, CtcRecognizer, OfflineModel, OfflineModelConfig, OfflineRecognizer, SherpaRuntime};
use kiku_speech::OfflineTranscriber;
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
    let Some(file) = &hotwords.file else {
        return match model_type {
            LocalModelType::NemoCtc => Ok(Arc::new(CtcRecognizer::new(
                runtime,
                &CtcModelConfig { model: models.ja_model.clone(), tokens: models.ja_tokens.clone(), num_threads: NUM_THREADS },
            )?)),
            _ => Ok(Arc::new(sherpa_offline(runtime, models, language, model_type, false, None)?)),
        };
    };
    let lines = read_hotwords(file)?;
    let recognizer: Arc<dyn OfflineTranscriber> = match model_type {
        LocalModelType::NemoCtc => {
            let onnxruntime = runtime
                .onnxruntime_path()
                .ok_or_else(|| CliError::new("运行库目录中没有 onnxruntime，无法使用热词。"))?
                .to_path_buf();
            let mut cfg = HotwordCtcConfig::new(models.ja_model.clone(), models.ja_tokens.clone(), onnxruntime, NUM_THREADS as usize);
            cfg.hotword_score = hotwords.score.unwrap_or(kiku_ctc::DEFAULT_HOTWORD_SCORE);
            let recognizer = HotwordCtcRecognizer::new(&cfg)?;
            let sequences = recognizer.set_hotwords(&lines);
            eprintln!("hotwords {} terms -> {sequences} token sequences (ort prefix beam, score {})", lines.len(), cfg.hotword_score);
            Arc::new(recognizer)
        }
        t if t.supports_hotwords() => {
            let recognizer = sherpa_offline(runtime, models, language, t, true, hotwords.score)?;
            let sequences = recognizer.set_hotwords(&lines);
            eprintln!(
                "hotwords {} terms -> {sequences} token sequences (sherpa modified beam search, score {})",
                lines.len(),
                hotwords.score.unwrap_or(kiku_sherpa::DEFAULT_HOTWORD_SCORE)
            );
            Arc::new(recognizer)
        }
        t => {
            eprintln!("hotwords {} terms: {} has no hotword decoding, the terms are ignored", lines.len(), entry.component_id);
            Arc::new(sherpa_offline(runtime, models, language, t, false, None)?)
        }
    };
    Ok(recognizer)
}

/// A non-CTC model from the model directory.
fn sherpa_offline(
    runtime: &Arc<SherpaRuntime>,
    models: &LocalModels,
    language: &str,
    model_type: LocalModelType,
    hotwords: bool,
    score: Option<f32>,
) -> Result<OfflineRecognizer, CliError> {
    let entry = ModelCatalog::local_model_for(language);
    let dir = models.model_dir.join(&entry.install_dir);
    let file = |name: &str| dir.join(name);
    let model = offline_model(model_type, language, &file);
    let mut cfg = OfflineModelConfig::new(model, file("tokens.txt"), NUM_THREADS);
    cfg.hotwords = hotwords;
    cfg.bpe_vocab = entry.file("bpe.vocab").map(|f| file(&f.name));
    if let Some(score) = score {
        cfg.hotword_score = score;
    }
    Ok(OfflineRecognizer::new(runtime, &cfg)?)
}

/// The sherpa-onnx files of a non-CTC catalog model (same names as the app's catalog).
fn offline_model(model_type: LocalModelType, language: &str, file: &dyn Fn(&str) -> PathBuf) -> OfflineModel {
    match model_type {
        LocalModelType::NemoTransducer => OfflineModel::NemoTransducer {
            encoder: file("encoder.int8.onnx"),
            decoder: file("decoder.int8.onnx"),
            joiner: file("joiner.int8.onnx"),
        },
        LocalModelType::Transducer => OfflineModel::Transducer {
            encoder: file("encoder.int8.onnx"),
            decoder: file("decoder.onnx"),
            joiner: file("joiner.int8.onnx"),
        },
        LocalModelType::SenseVoice => OfflineModel::SenseVoice {
            model: file("model.int8.onnx"),
            language: kiku_core::local_language(language).into(),
            use_itn: true,
        },
        LocalModelType::FireRedCtc => OfflineModel::FireRedCtc { model: file("model.int8.onnx") },
        LocalModelType::NemoCtc => unreachable!("NeMo CTC is loaded as a CtcRecognizer"),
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
        let OfflineModel::NemoTransducer { encoder, decoder, joiner } = offline_model(LocalModelType::NemoTransducer, "en", &file) else {
            panic!("transducer");
        };
        for (path, name) in [(encoder, "encoder.int8.onnx"), (decoder, "decoder.int8.onnx"), (joiner, "joiner.int8.onnx")] {
            assert!(entry.file(name).is_some(), "{name} is in the catalog");
            assert_eq!(path, Path::new("M").join(&entry.install_dir).join(name));
        }
    }
}
