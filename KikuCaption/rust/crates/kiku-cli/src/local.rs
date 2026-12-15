//! The local recognizer for one language (the model the app's catalog assigns to it):
//! Japanese is sherpa-onnx greedy CTC, or ort + hotword beam search when `--hotwords` is set;
//! English is a sherpa-onnx transducer (modified beam search with `--hotwords`); Chinese is
//! sherpa-onnx without hotword decoding. Lines of the hotword file are `hotword`,
//! `hotword<TAB>replacement` or `hotword = replacement`; the hotword may end in ` :score`.
//! Results show the replacement where one is given.

use crate::config::NUM_THREADS;
use crate::error::CliError;
use kiku_components::{LocalModelType, ModelCatalog};
use kiku_core::hotwords::{bare, parse_entry_line, Replacement};
use kiku_core::replace::Replacer;
use kiku_ctc::{HotwordCtcConfig, HotwordCtcRecognizer};
use kiku_sherpa::{CtcModelConfig, CtcRecognizer, OfflineModel, OfflineModelConfig, OfflineRecognizer, SherpaRuntime};
use kiku_speech::{OfflineTranscriber, ReplacingTranscriber};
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
    let (lines, replacements) = read_hotwords(file)?;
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
            eprintln!(
                "hotwords {} terms -> {sequences} token sequences (ort prefix beam, score {}), {} replacements",
                lines.len(),
                cfg.hotword_score,
                replacements.len()
            );
            Arc::new(recognizer)
        }
        t if t.supports_hotwords() => {
            let recognizer = sherpa_offline(runtime, models, language, t, true, hotwords.score)?;
            let sequences = recognizer.set_hotwords(&lines);
            eprintln!(
                "hotwords {} terms -> {sequences} token sequences (sherpa modified beam search, score {}), {} replacements",
                lines.len(),
                hotwords.score.unwrap_or(kiku_sherpa::DEFAULT_HOTWORD_SCORE),
                replacements.len()
            );
            Arc::new(recognizer)
        }
        t => {
            eprintln!(
                "hotwords {} terms: {} has no hotword decoding, the file only supplies {} replacements",
                lines.len(),
                entry.component_id,
                replacements.len()
            );
            Arc::new(sherpa_offline(runtime, models, language, t, false, None)?)
        }
    };
    let replacer = Replacer::new(&lines, &replacements).map(Arc::new);
    Ok(ReplacingTranscriber::wrap(recognizer, replacer))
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

/// The hotwords (with any score suffix) and the replacements of a hotword file.
fn read_hotwords(file: &Path) -> Result<(Vec<String>, Vec<Replacement>), CliError> {
    let text = std::fs::read_to_string(file).map_err(|e| CliError::new(format!("无法读取热词文件 {}：{e}", file.display())))?;
    let mut hotwords = Vec::new();
    let mut replacements = Vec::new();
    for (hotword, replacement) in text.lines().filter_map(parse_entry_line) {
        if let Some(replacement) = replacement {
            replacements.push(Replacement { hotword: bare(&hotword).to_string(), replacement });
        }
        hotwords.push(hotword);
    }
    Ok((hotwords, replacements))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotword_file_skips_comments_blanks_and_bom_and_reads_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("h.txt");
        std::fs::write(&p, "\u{feff}施策\n\n# note\n GitHub :2.5 \nジェミニ :2\tGemini\nクロード = Claude\n").unwrap();
        let (hot, reps) = read_hotwords(&p).unwrap();
        assert_eq!(hot, vec!["施策", "GitHub :2.5", "ジェミニ :2", "クロード"]);
        let rep = |h: &str, r: &str| Replacement { hotword: h.into(), replacement: r.into() };
        assert_eq!(reps, vec![rep("ジェミニ", "Gemini"), rep("クロード", "Claude")]);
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
