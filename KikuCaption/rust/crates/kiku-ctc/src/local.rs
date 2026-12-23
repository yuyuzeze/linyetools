//! The local recognizer for one catalog model, shared by the app and the CLI: sherpa-onnx for
//! every model type, or this crate's hotword beam search for a NeMo CTC model when hotwords are on.

use crate::{HotwordCtcConfig, HotwordCtcRecognizer};
use kiku_core::LocalModelType;
use kiku_sherpa::{CtcModelConfig, CtcRecognizer, OfflineModel, OfflineModelConfig, OfflineRecognizer, SherpaRuntime};
use kiku_speech::{OfflineTranscriber, SpeechError};
use std::path::PathBuf;
use std::sync::Arc;

/// What to load. File names are the catalog's (`model.int8.onnx`, `encoder.int8.onnx`, …).
pub struct LocalModelSpec<'a> {
    pub model_type: LocalModelType,
    /// Path of one file of the model, by catalog file name.
    pub file: &'a dyn Fn(&str) -> Result<PathBuf, SpeechError>,
    /// The model's `bpe.vocab`, when the catalog lists one.
    pub bpe_vocab: Option<PathBuf>,
    pub num_threads: usize,
    /// `Some`: decode with these hotwords. `None`: greedy, no hotword decoding.
    pub hotwords: Option<&'a [String]>,
    /// Boost per hotword token; `None` keeps the decoder's default.
    pub hotword_score: Option<f32>,
}

/// Which decoder was built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalDecoder {
    /// sherpa-onnx greedy CTC.
    CtcGreedy,
    /// ort + CTC prefix beam search with hotword biasing ([`HotwordCtcRecognizer`]).
    CtcHotwords,
    /// sherpa-onnx transducer: greedy, or modified beam search when `hotwords`.
    Transducer { hotwords: bool },
}

pub struct LocalRecognizer {
    pub transcriber: Arc<dyn OfflineTranscriber>,
    pub decoder: LocalDecoder,
    /// Token sequences the hotwords encoded to (0 without hotwords).
    pub sequences: usize,
    /// The boost the hotword decoder uses (meaningful only with hotwords).
    pub hotword_score: f32,
}

/// Loads the recognizer. Blocking (seconds).
pub fn build_local_recognizer(rt: &Arc<SherpaRuntime>, spec: &LocalModelSpec) -> Result<LocalRecognizer, SpeechError> {
    let file = spec.file;
    let threads = spec.num_threads.max(1);
    if spec.model_type != LocalModelType::NemoCtc {
        let mut cfg = OfflineModelConfig::new(offline_model(spec.model_type, file)?, file("tokens.txt")?, threads as i32);
        cfg.hotwords = spec.hotwords.is_some();
        cfg.bpe_vocab = spec.bpe_vocab.clone();
        if let Some(score) = spec.hotword_score {
            cfg.hotword_score = score;
        }
        let recognizer = OfflineRecognizer::new(rt, &cfg)?;
        let sequences = spec.hotwords.map_or(0, |terms| recognizer.set_hotwords(terms));
        return Ok(LocalRecognizer {
            transcriber: Arc::new(recognizer),
            decoder: LocalDecoder::Transducer { hotwords: cfg.hotwords },
            sequences,
            hotword_score: cfg.hotword_score,
        });
    }
    let model = file("model.int8.onnx")?;
    let tokens = file("tokens.txt")?;
    let Some(terms) = spec.hotwords else {
        let recognizer = CtcRecognizer::new(rt, &CtcModelConfig { model, tokens, num_threads: threads as i32 })?;
        return Ok(LocalRecognizer {
            transcriber: Arc::new(recognizer),
            decoder: LocalDecoder::CtcGreedy,
            sequences: 0,
            hotword_score: crate::DEFAULT_HOTWORD_SCORE,
        });
    };
    // ort + prefix beam search on the same onnxruntime sherpa-onnx loaded. sherpa's own CTC
    // recognizer is not created, so the model is resident once.
    let onnxruntime = rt
        .onnxruntime_path()
        .ok_or_else(|| SpeechError::new("onnxruntime_load_failed", "语音识别运行库目录中没有 onnxruntime。"))?
        .to_path_buf();
    let mut cfg = HotwordCtcConfig::new(model, tokens, onnxruntime, threads);
    if let Some(score) = spec.hotword_score {
        cfg.hotword_score = score;
    }
    let recognizer = HotwordCtcRecognizer::new(&cfg)?;
    let sequences = recognizer.set_hotwords(terms);
    Ok(LocalRecognizer {
        transcriber: Arc::new(recognizer),
        decoder: LocalDecoder::CtcHotwords,
        sequences,
        hotword_score: cfg.hotword_score,
    })
}

/// The sherpa-onnx files of a transducer model, by catalog file name.
pub fn offline_model(
    model_type: LocalModelType,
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
        LocalModelType::NemoCtc => {
            return Err(SpeechError::new("model_not_found", "NeMo CTC 模型不是 sherpa-onnx 离线模型。"));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn transducer_files_follow_the_catalog_names() {
        let file = |name: &str| Ok(Path::new("M").join(name));
        let OfflineModel::Transducer { encoder, decoder, joiner } = offline_model(LocalModelType::Transducer, &file).unwrap() else {
            panic!("transducer");
        };
        assert_eq!(
            [encoder, decoder, joiner],
            ["encoder.int8.onnx", "decoder.onnx", "joiner.int8.onnx"].map(|n| Path::new("M").join(n))
        );
        assert!(offline_model(LocalModelType::NemoCtc, &file).is_err());
    }
}
