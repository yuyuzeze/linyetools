use crate::ctc::{Guard, sample_count};
use crate::ffi::{self, OfflineRecognizerConfig};
use crate::hotwords::HotwordEncoder;
use crate::runtime::{c_string, model_path};
use crate::{FEATURE_DIM, SAMPLE_RATE, SherpaError, SherpaRuntime};
use kiku_speech::{OfflineTranscriber, SpeechError};
use std::ffi::{CString, c_char};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

/// Fbank dimension of the NeMo Parakeet TDT models (sherpa-onnx also reads it from the model).
const NEMO_TRANSDUCER_FEATURE_DIM: i32 = 128;
/// Hypotheses kept by modified beam search (the sherpa-onnx default).
const MAX_ACTIVE_PATHS: i32 = 4;

/// The model files of one offline sherpa-onnx recognizer (16 kHz input).
#[derive(Debug, Clone, PartialEq)]
pub enum OfflineModel {
    /// NVIDIA NeMo transducer, e.g. Parakeet TDT 0.6B v3 (`nemo_transducer`).
    NemoTransducer { encoder: PathBuf, decoder: PathBuf, joiner: PathBuf },
    /// icefall / k2 transducer, e.g. a Zipformer (`transducer`).
    Transducer { encoder: PathBuf, decoder: PathBuf, joiner: PathBuf },
    /// SenseVoice. `language` is `zh`, `en`, `ja`, `ko`, `yue` or empty for automatic detection.
    SenseVoice { model: PathBuf, language: String, use_itn: bool },
    /// FireRedASR CTC branch.
    FireRedCtc { model: PathBuf },
    /// Paraformer (non-autoregressive).
    Paraformer { model: PathBuf },
}

impl OfflineModel {
    /// Transducers decode per-stream hotwords with modified beam search; the others ignore them.
    pub fn supports_hotwords(&self) -> bool {
        matches!(self, Self::NemoTransducer { .. } | Self::Transducer { .. })
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::NemoTransducer { .. } => "NeMo transducer",
            Self::Transducer { .. } => "transducer",
            Self::SenseVoice { .. } => "SenseVoice",
            Self::FireRedCtc { .. } => "FireRedASR CTC",
            Self::Paraformer { .. } => "Paraformer",
        }
    }

    /// The file a load failure is reported against.
    fn main_file(&self) -> &PathBuf {
        match self {
            Self::NemoTransducer { encoder, .. } | Self::Transducer { encoder, .. } => encoder,
            Self::SenseVoice { model, .. } | Self::FireRedCtc { model } | Self::Paraformer { model } => model,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OfflineModelConfig {
    pub model: OfflineModel,
    pub tokens: PathBuf,
    pub num_threads: i32,
    /// Decode with modified beam search so the terms from [`OfflineRecognizer::set_hotwords`]
    /// bias recognition. Only for models where [`OfflineModel::supports_hotwords`]; greedy
    /// otherwise.
    pub hotwords: bool,
    /// Boost per hotword token for terms without their own `:score`.
    pub hotword_score: f32,
    /// The model's SentencePiece vocabulary (`bpe.vocab`). With it, sherpa-onnx cuts the hotwords
    /// itself (`modeling_unit = bpe`); without it they are cut over `tokens.txt` here.
    pub bpe_vocab: Option<PathBuf>,
}

impl OfflineModelConfig {
    pub fn new(model: OfflineModel, tokens: PathBuf, num_threads: i32) -> Self {
        Self { model, tokens, num_threads, hotwords: false, hotword_score: DEFAULT_HOTWORD_SCORE, bpe_vocab: None }
    }

    fn beam(&self) -> bool {
        self.hotwords && self.model.supports_hotwords()
    }
}

/// Default boost for transducer hotwords (`asr-bench/multilang/REPORT.md`).
pub const DEFAULT_HOTWORD_SCORE: f32 = 1.5;

/// An offline (whole-buffer) recognizer for the non-CTC sherpa-onnx models. `Send + Sync` for
/// the same reason as [`crate::CtcRecognizer`]: every call decodes its own stream.
pub struct OfflineRecognizer {
    rt: Arc<SherpaRuntime>,
    handle: *const ffi::OfflineRecognizer,
    encoder: Option<HotwordEncoder>,
    /// sherpa-onnx encodes the hotwords with the model's `bpe.vocab`.
    plain_hotwords: bool,
    hotwords: RwLock<Option<CString>>,
}

// SAFETY: see the type docs; the handle is only freed in `Drop`, which needs `&mut self`.
unsafe impl Send for OfflineRecognizer {}
unsafe impl Sync for OfflineRecognizer {}

/// The C strings a config points into; must outlive the create call.
struct Strings {
    files: Vec<CString>,
    tokens: CString,
    provider: CString,
    model_type: CString,
    decoding_method: CString,
    language: CString,
    bpe_vocab: Option<CString>,
}

impl Strings {
    fn new(cfg: &OfflineModelConfig) -> Result<Self, SherpaError> {
        let (files, model_type, language) = match &cfg.model {
            OfflineModel::NemoTransducer { encoder, decoder, joiner } => {
                (vec![model_path(encoder)?, model_path(decoder)?, model_path(joiner)?], "nemo_transducer", "")
            }
            OfflineModel::Transducer { encoder, decoder, joiner } => {
                (vec![model_path(encoder)?, model_path(decoder)?, model_path(joiner)?], "transducer", "")
            }
            OfflineModel::SenseVoice { model, language, .. } => (vec![model_path(model)?], "", language.as_str()),
            OfflineModel::FireRedCtc { model } | OfflineModel::Paraformer { model } => (vec![model_path(model)?], "", ""),
        };
        Ok(Self {
            files,
            tokens: model_path(&cfg.tokens)?,
            provider: c"cpu".into(),
            model_type: CString::new(model_type).expect("no NUL"),
            decoding_method: if cfg.beam() { c"modified_beam_search".into() } else { c"greedy_search".into() },
            language: CString::new(language).map_err(|_| SherpaError::InvalidInput("language".into()))?,
            bpe_vocab: match &cfg.bpe_vocab {
                Some(path) if cfg.beam() => Some(model_path(path)?),
                _ => None,
            },
        })
    }
}

fn recognizer_config(strings: &Strings, cfg: &OfflineModelConfig) -> OfflineRecognizerConfig {
    // SAFETY: all-zero is valid for this plain C struct (NULL pointers / 0 = defaults).
    let mut c: OfflineRecognizerConfig = unsafe { std::mem::zeroed() };
    c.feat_config.sample_rate = SAMPLE_RATE as i32;
    c.feat_config.feature_dim = FEATURE_DIM;
    let m = &mut c.model_config;
    let f = |i: usize| strings.files[i].as_ptr();
    match &cfg.model {
        OfflineModel::NemoTransducer { .. } | OfflineModel::Transducer { .. } => {
            m.transducer.encoder = f(0);
            m.transducer.decoder = f(1);
            m.transducer.joiner = f(2);
            if matches!(cfg.model, OfflineModel::NemoTransducer { .. }) {
                c.feat_config.feature_dim = NEMO_TRANSDUCER_FEATURE_DIM;
            }
        }
        OfflineModel::SenseVoice { use_itn, .. } => {
            m.sense_voice.model = f(0);
            m.sense_voice.language = strings.language.as_ptr();
            m.sense_voice.use_itn = i32::from(*use_itn);
        }
        OfflineModel::FireRedCtc { .. } => m.fire_red_asr_ctc.model = f(0),
        OfflineModel::Paraformer { .. } => m.paraformer.model = f(0),
    }
    m.tokens = strings.tokens.as_ptr();
    m.num_threads = cfg.num_threads.max(1);
    m.provider = strings.provider.as_ptr();
    if !strings.model_type.as_bytes().is_empty() {
        m.model_type = strings.model_type.as_ptr();
    }
    if let Some(vocab) = &strings.bpe_vocab {
        m.modeling_unit = c"bpe".as_ptr();
        m.bpe_vocab = vocab.as_ptr();
    }
    c.decoding_method = strings.decoding_method.as_ptr();
    c.max_active_paths = MAX_ACTIVE_PATHS;
    c.hotwords_score = cfg.hotword_score;
    c
}

impl OfflineRecognizer {
    /// Loads the model (seconds for a 0.6B int8 model). Blocking.
    pub fn new(rt: &Arc<SherpaRuntime>, cfg: &OfflineModelConfig) -> Result<Self, SherpaError> {
        let strings = Strings::new(cfg)?;
        let config = recognizer_config(&strings, cfg);
        let encoder = if cfg.beam() { Some(HotwordEncoder::load(&cfg.tokens)?) } else { None };
        // SAFETY: `config` and the strings it points to are alive for the call; sherpa copies them.
        let handle = unsafe { (rt.api.create_offline_recognizer)(&config) };
        if handle.is_null() {
            return Err(SherpaError::ModelLoadFailed { kind: cfg.model.kind(), path: cfg.model.main_file().clone() });
        }
        Ok(Self { rt: rt.clone(), handle, encoder, plain_hotwords: strings.bpe_vocab.is_some(), hotwords: RwLock::new(None) })
    }

    /// True when this recognizer was created for hotword decoding.
    pub fn uses_hotwords(&self) -> bool {
        self.encoder.is_some()
    }

    /// Replaces the hotword list (dictionary lines, `term` or `term :score`). Returns the number
    /// of token sequences passed to sherpa-onnx (0 when the recognizer decodes greedily).
    pub fn set_hotwords<S: AsRef<str>>(&self, lines: &[S]) -> usize {
        let Some(encoder) = &self.encoder else { return 0 };
        let encoded = if self.plain_hotwords { encoder.encode_plain(lines) } else { encoder.encode(lines) };
        if !encoded.skipped.is_empty() {
            tracing::warn!(count = encoded.skipped.len(), "hotwords that the model cannot spell were skipped");
        }
        let text = (!encoded.text.is_empty()).then(|| CString::new(encoded.text).ok()).flatten();
        *self.hotwords.write().unwrap_or_else(|e| e.into_inner()) = text;
        encoded.sequences
    }

    /// Recognizes one complete 16 kHz mono buffer (`[-1, 1]` floats). Blocking, CPU-bound.
    pub fn transcribe(&self, samples: &[f32]) -> Result<String, SherpaError> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        let n = sample_count(samples.len())?;
        let api = &self.rt.api;
        let stream = {
            let hotwords = self.hotwords.read().unwrap_or_else(|e| e.into_inner());
            // SAFETY: `self.handle` is a live recognizer; sherpa copies the hotword text.
            match hotwords.as_ref() {
                Some(h) => unsafe { (api.create_offline_stream_with_hotwords)(self.handle, h.as_ptr()) },
                None => unsafe { (api.create_offline_stream)(self.handle) },
            }
        };
        if stream.is_null() {
            return Err(SherpaError::DecodeFailed("could not create a stream".into()));
        }
        let _stream_guard = Guard(|| unsafe { (api.destroy_offline_stream)(stream) });
        unsafe {
            (api.accept_waveform_offline)(stream, SAMPLE_RATE as i32, samples.as_ptr(), n);
            (api.decode_offline_stream)(self.handle, stream);
        }
        let result = unsafe { (api.get_offline_stream_result)(stream) };
        if result.is_null() {
            return Err(SherpaError::DecodeFailed("no result".into()));
        }
        let _result_guard = Guard(|| unsafe { (api.destroy_offline_recognizer_result)(result) });
        let text: *const c_char = unsafe { (*result).text };
        Ok(tidy_spaces(unsafe { c_string(text) }.trim()))
    }
}

/// Drops the spaces sherpa-onnx leaves around full-width punctuation (`老年人， 他们` →
/// `老年人，他们`; pieces like `▁，` decode with a leading space). Spaces between words, and
/// between Chinese and English, stay.
fn tidy_spaces(text: &str) -> String {
    let full_width = |c: char| matches!(c, '\u{3000}'..='\u{303F}' | '\u{FF00}'..='\u{FFEF}');
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' && (i.checked_sub(1).is_some_and(|p| full_width(chars[p])) || chars.get(i + 1).is_some_and(|&n| full_width(n))) {
            continue;
        }
        out.push(c);
    }
    out
}

impl Drop for OfflineRecognizer {
    fn drop(&mut self) {
        // SAFETY: created in `new`, freed exactly once.
        unsafe { (self.rt.api.destroy_offline_recognizer)(self.handle) };
    }
}

impl OfflineTranscriber for OfflineRecognizer {
    fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError> {
        OfflineRecognizer::transcribe(self, samples).map_err(Into::into)
    }

    fn set_hotwords(&self, hotwords: &[String]) {
        OfflineRecognizer::set_hotwords(self, hotwords);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    fn file(dir: &tempfile::TempDir, name: &str) -> PathBuf {
        let p = dir.path().join(name);
        std::fs::write(&p, b"x").unwrap();
        p
    }

    fn s(p: *const c_char) -> String {
        unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string()
    }

    fn transducer(dir: &tempfile::TempDir, nemo: bool) -> OfflineModelConfig {
        let (encoder, decoder, joiner) = (file(dir, "e.onnx"), file(dir, "d.onnx"), file(dir, "j.onnx"));
        let model = if nemo {
            OfflineModel::NemoTransducer { encoder, decoder, joiner }
        } else {
            OfflineModel::Transducer { encoder, decoder, joiner }
        };
        OfflineModelConfig::new(model, file(dir, "tokens.txt"), 4)
    }

    #[test]
    fn nemo_transducer_is_greedy_with_128_dim_features_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = transducer(&dir, true);
        let strings = Strings::new(&cfg).unwrap();
        let c = recognizer_config(&strings, &cfg);
        assert_eq!((c.feat_config.sample_rate, c.feat_config.feature_dim), (16_000, 128));
        assert_eq!(s(c.model_config.model_type), "nemo_transducer");
        assert_eq!(s(c.decoding_method), "greedy_search");
        assert!(s(c.model_config.transducer.joiner).ends_with("j.onnx"));
        assert!(c.model_config.nemo_ctc.model.is_null() && c.hotwords_file.is_null());
        assert_eq!(c.model_config.num_threads, 4);
    }

    #[test]
    fn hotwords_switch_transducers_to_modified_beam_search() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = transducer(&dir, false);
        cfg.hotwords = true;
        cfg.hotword_score = 2.0;
        let strings = Strings::new(&cfg).unwrap();
        let c = recognizer_config(&strings, &cfg);
        assert_eq!(s(c.decoding_method), "modified_beam_search");
        assert_eq!(s(c.model_config.model_type), "transducer");
        assert_eq!((c.max_active_paths, c.hotwords_score, c.feat_config.feature_dim), (4, 2.0, 80));
        assert!(c.model_config.modeling_unit.is_null() && c.model_config.bpe_vocab.is_null());
    }

    #[test]
    fn a_bpe_vocab_lets_sherpa_encode_hotwords_but_only_for_beam_search() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = transducer(&dir, true);
        cfg.bpe_vocab = Some(file(&dir, "bpe.vocab"));
        let strings = Strings::new(&cfg).unwrap();
        assert!(strings.bpe_vocab.is_none(), "greedy decoding has no hotwords");
        cfg.hotwords = true;
        let strings = Strings::new(&cfg).unwrap();
        let c = recognizer_config(&strings, &cfg);
        assert_eq!(s(c.model_config.modeling_unit), "bpe");
        assert!(s(c.model_config.bpe_vocab).ends_with("bpe.vocab"));
        cfg.bpe_vocab = Some(dir.path().join("missing.vocab"));
        assert_eq!(Strings::new(&cfg).err().unwrap().code(), "model_not_found");
    }

    #[test]
    fn sense_voice_sets_language_and_itn_and_stays_greedy_with_hotwords() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = OfflineModelConfig::new(
            OfflineModel::SenseVoice { model: file(&dir, "m.onnx"), language: "zh".into(), use_itn: true },
            file(&dir, "tokens.txt"),
            0,
        );
        cfg.hotwords = true;
        assert!(!cfg.model.supports_hotwords());
        let strings = Strings::new(&cfg).unwrap();
        let c = recognizer_config(&strings, &cfg);
        assert_eq!(s(c.model_config.sense_voice.language), "zh");
        assert_eq!(c.model_config.sense_voice.use_itn, 1);
        assert_eq!(s(c.decoding_method), "greedy_search");
        assert!(c.model_config.model_type.is_null());
        assert_eq!(c.model_config.num_threads, 1);
    }

    #[test]
    fn fire_red_ctc_and_paraformer_use_their_own_fields() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = file(&dir, "tokens.txt");
        let fr = OfflineModelConfig::new(OfflineModel::FireRedCtc { model: file(&dir, "f.onnx") }, tokens.clone(), 2);
        let strings = Strings::new(&fr).unwrap();
        assert!(s(recognizer_config(&strings, &fr).model_config.fire_red_asr_ctc.model).ends_with("f.onnx"));
        let pf = OfflineModelConfig::new(OfflineModel::Paraformer { model: file(&dir, "p.onnx") }, tokens, 2);
        let strings = Strings::new(&pf).unwrap();
        assert!(s(recognizer_config(&strings, &pf).model_config.paraformer.model).ends_with("p.onnx"));
    }

    #[test]
    fn spaces_next_to_full_width_punctuation_are_dropped() {
        assert_eq!(tidy_spaces("老年人， 他们是 呃。 然后"), "老年人，他们是 呃。然后");
        assert_eq!(tidy_spaces("现在的 AI 比如说在 Self-driving 方面， 自动驾驶"), "现在的 AI 比如说在 Self-driving 方面，自动驾驶");
        assert_eq!(tidy_spaces("Houston, we have a podcast."), "Houston, we have a podcast.");
        assert_eq!(tidy_spaces("一 （二） 三"), "一（二）三");
    }

    #[test]
    fn a_missing_file_is_model_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = transducer(&dir, true);
        if let OfflineModel::NemoTransducer { joiner, .. } = &mut cfg.model {
            joiner.set_file_name("nope.onnx");
        }
        assert_eq!(Strings::new(&cfg).err().unwrap().code(), "model_not_found");
    }
}
