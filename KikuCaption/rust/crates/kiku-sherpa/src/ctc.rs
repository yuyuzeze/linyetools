use crate::ffi::{self, OfflineRecognizerConfig};
use crate::runtime::{c_string, model_path};
use crate::{FEATURE_DIM, SAMPLE_RATE, SherpaError, SherpaRuntime};
use kiku_speech::{OfflineTranscriber, SpeechError};
use std::ffi::{CString, c_char};
use std::path::PathBuf;
use std::sync::Arc;

/// A NeMo CTC model exported for sherpa-onnx (e.g. Parakeet TDT-CTC 0.6B ja, CTC branch):
/// 16 kHz, 80-dim fbank, greedy decoding.
#[derive(Debug, Clone, PartialEq)]
pub struct CtcModelConfig {
    pub model: PathBuf,
    pub tokens: PathBuf,
    pub num_threads: i32,
}

/// An offline (whole-buffer) CTC recognizer.
///
/// `Send + Sync`: the native recognizer is immutable after creation and sherpa-onnx supports
/// decoding *different* streams on it from several threads at once (onnxruntime sessions are
/// thread-safe for `Run`); every [`CtcRecognizer::transcribe`] call creates its own stream.
pub struct CtcRecognizer {
    rt: Arc<SherpaRuntime>,
    handle: *const ffi::OfflineRecognizer,
}

// SAFETY: see the type docs; the handle is only freed in `Drop`, which needs `&mut self`.
unsafe impl Send for CtcRecognizer {}
unsafe impl Sync for CtcRecognizer {}

/// The C strings a config points into; must outlive the create call.
struct CtcStrings {
    model: CString,
    tokens: CString,
    provider: CString,
    model_type: CString,
    decoding_method: CString,
}

impl CtcStrings {
    fn new(cfg: &CtcModelConfig) -> Result<Self, SherpaError> {
        Ok(Self {
            model: model_path(&cfg.model)?,
            tokens: model_path(&cfg.tokens)?,
            provider: c"cpu".into(),
            model_type: c"nemo_ctc".into(),
            decoding_method: c"greedy_search".into(),
        })
    }
}

fn recognizer_config(strings: &CtcStrings, num_threads: i32) -> OfflineRecognizerConfig {
    // SAFETY: all-zero is valid for this plain C struct (NULL pointers / 0 = defaults).
    let mut c: OfflineRecognizerConfig = unsafe { std::mem::zeroed() };
    c.feat_config.sample_rate = SAMPLE_RATE as i32;
    c.feat_config.feature_dim = FEATURE_DIM;
    c.model_config.nemo_ctc.model = strings.model.as_ptr();
    c.model_config.tokens = strings.tokens.as_ptr();
    c.model_config.num_threads = num_threads.max(1);
    c.model_config.provider = strings.provider.as_ptr();
    c.model_config.model_type = strings.model_type.as_ptr();
    c.decoding_method = strings.decoding_method.as_ptr();
    c.max_active_paths = 4;
    c
}

impl CtcRecognizer {
    /// Loads the model (seconds for a 0.6B int8 model). Blocking.
    pub fn new(rt: &Arc<SherpaRuntime>, cfg: &CtcModelConfig) -> Result<Self, SherpaError> {
        let strings = CtcStrings::new(cfg)?;
        let config = recognizer_config(&strings, cfg.num_threads);
        // SAFETY: `config` and the strings it points to are alive for the call; sherpa copies them.
        let handle = unsafe { (rt.api.create_offline_recognizer)(&config) };
        if handle.is_null() {
            return Err(SherpaError::ModelLoadFailed {
                kind: "CTC",
                path: cfg.model.clone(),
            });
        }
        Ok(Self {
            rt: rt.clone(),
            handle,
        })
    }

    /// Recognizes one complete 16 kHz mono buffer (`[-1, 1]` floats). Blocking, CPU-bound.
    ///
    /// The Parakeet CTC export stays accurate up to roughly 20 s (the progressive pipeline's
    /// longest utterance) and, like upstream sherpa-onnx 2.0.4, collapses on much longer buffers.
    pub fn transcribe(&self, samples: &[f32]) -> Result<String, SherpaError> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        let n = sample_count(samples.len())?;
        let api = &self.rt.api;
        // SAFETY: `self.handle` is a live recognizer; the stream is destroyed by the guard.
        let stream = unsafe { (api.create_offline_stream)(self.handle) };
        if stream.is_null() {
            return Err(SherpaError::DecodeFailed(
                "could not create a stream".into(),
            ));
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
        Ok(unsafe { c_string(text) }.trim().to_string())
    }
}

impl Drop for CtcRecognizer {
    fn drop(&mut self) {
        // SAFETY: created in `new`, freed exactly once.
        unsafe { (self.rt.api.destroy_offline_recognizer)(self.handle) };
    }
}

impl OfflineTranscriber for CtcRecognizer {
    fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError> {
        CtcRecognizer::transcribe(self, samples).map_err(Into::into)
    }
}

/// The C API takes sample counts as `int32_t`.
pub(crate) fn sample_count(len: usize) -> Result<i32, SherpaError> {
    i32::try_from(len)
        .map_err(|_| SherpaError::InvalidInput(format!("{len} samples is too long for one call")))
}

/// Runs a closure on drop (frees a native object on every return path).
pub(crate) struct Guard<F: FnMut()>(pub F);

impl<F: FnMut()> Drop for Guard<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    fn files() -> (tempfile::TempDir, CtcModelConfig) {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("model.int8.onnx");
        let tokens = dir.path().join("tokens.txt");
        std::fs::write(&model, b"m").unwrap();
        std::fs::write(&tokens, b"t").unwrap();
        (
            dir,
            CtcModelConfig {
                model,
                tokens,
                num_threads: 4,
            },
        )
    }

    #[test]
    fn config_sets_nemo_ctc_greedy_16k_80dim() {
        let (_dir, cfg) = files();
        let strings = CtcStrings::new(&cfg).unwrap();
        let c = recognizer_config(&strings, cfg.num_threads);
        let s = |p: *const c_char| unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string();
        assert_eq!(
            (c.feat_config.sample_rate, c.feat_config.feature_dim),
            (16_000, 80)
        );
        assert_eq!(
            s(c.model_config.nemo_ctc.model),
            cfg.model.to_str().unwrap()
        );
        assert_eq!(s(c.model_config.tokens), cfg.tokens.to_str().unwrap());
        assert_eq!(s(c.model_config.model_type), "nemo_ctc");
        assert_eq!(s(c.model_config.provider), "cpu");
        assert_eq!(s(c.decoding_method), "greedy_search");
        assert_eq!(c.model_config.num_threads, 4);
        assert!(
            c.model_config.transducer.encoder.is_null() && c.model_config.whisper.encoder.is_null()
        );
        assert!(c.lm_config.model.is_null() && c.hotwords_file.is_null());
    }

    #[test]
    fn num_threads_is_at_least_one() {
        let (_dir, cfg) = files();
        let strings = CtcStrings::new(&cfg).unwrap();
        assert_eq!(recognizer_config(&strings, 0).model_config.num_threads, 1);
    }

    #[test]
    fn missing_tokens_is_model_not_found() {
        let (_dir, mut cfg) = files();
        cfg.tokens.set_file_name("nope.txt");
        assert_eq!(
            CtcStrings::new(&cfg).err().unwrap().code(),
            "model_not_found"
        );
    }

    #[test]
    fn sample_count_rejects_overflow() {
        assert_eq!(sample_count(16_000).unwrap(), 16_000);
        assert_eq!(
            sample_count(i32::MAX as usize + 1).unwrap_err().code(),
            "invalid_input"
        );
    }
}
