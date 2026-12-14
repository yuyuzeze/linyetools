use crate::ctc::{Guard, sample_count};
use crate::ffi;
use crate::runtime::model_path;
use crate::{SAMPLE_RATE, SherpaError, SherpaRuntime};
use kiku_speech::{SpeakerEmbedder as SpeakerEmbedderTrait, SpeechError};
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::Arc;

/// A speaker-embedding model, e.g. `3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx` (16 kHz).
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakerEmbedderConfig {
    pub model: PathBuf,
    pub num_threads: i32,
}

/// Computes voiceprints for speech segments. Embeddings are returned to the caller only; nothing
/// is stored.
///
/// `Send + Sync`: the native extractor is immutable after creation and each call computes on its
/// own stream (onnxruntime `Run` is thread-safe).
pub struct SpeakerEmbedder {
    rt: Arc<SherpaRuntime>,
    handle: *const ffi::SpeakerEmbeddingExtractor,
    dim: usize,
}

// SAFETY: see the type docs; the handle is only freed in `Drop`.
unsafe impl Send for SpeakerEmbedder {}
unsafe impl Sync for SpeakerEmbedder {}

fn extractor_config(
    model: &CString,
    provider: &CString,
    num_threads: i32,
) -> ffi::SpeakerEmbeddingExtractorConfig {
    // SAFETY: all-zero is valid for this plain C struct.
    let mut c: ffi::SpeakerEmbeddingExtractorConfig = unsafe { std::mem::zeroed() };
    c.model = model.as_ptr();
    c.num_threads = num_threads.max(1);
    c.provider = provider.as_ptr();
    c
}

impl SpeakerEmbedder {
    pub fn new(rt: &Arc<SherpaRuntime>, cfg: &SpeakerEmbedderConfig) -> Result<Self, SherpaError> {
        let model = model_path(&cfg.model)?;
        let provider: CString = c"cpu".into();
        let config = extractor_config(&model, &provider, cfg.num_threads);
        // SAFETY: `config` and its strings are alive for the call; sherpa copies them.
        let handle = unsafe { (rt.api.create_speaker_extractor)(&config) };
        if handle.is_null() {
            return Err(SherpaError::ModelLoadFailed {
                kind: "speaker embedding",
                path: cfg.model.clone(),
            });
        }
        let dim = unsafe { (rt.api.speaker_extractor_dim)(handle) };
        let embedder = Self {
            rt: rt.clone(),
            handle,
            dim: dim.max(0) as usize,
        };
        if embedder.dim == 0 {
            return Err(SherpaError::ModelLoadFailed {
                kind: "speaker embedding",
                path: cfg.model.clone(),
            });
        }
        Ok(embedder)
    }

    /// Length of every embedding (192 for CAM++).
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// The voiceprint of one segment (16 kHz mono floats). Fails with `embedding_failed` when the
    /// segment is too short for the model.
    pub fn embed(&self, samples: &[f32]) -> Result<Vec<f32>, SherpaError> {
        let n = sample_count(samples.len())?;
        let api = &self.rt.api;
        // SAFETY: live extractor; the stream and the embedding are freed by the guards.
        unsafe {
            let stream = (api.speaker_extractor_create_stream)(self.handle);
            if stream.is_null() {
                return Err(SherpaError::EmbeddingFailed(
                    "could not create a stream".into(),
                ));
            }
            let _stream_guard = Guard(|| (api.destroy_online_stream)(stream));
            if n > 0 {
                (api.online_stream_accept_waveform)(
                    stream,
                    SAMPLE_RATE as i32,
                    samples.as_ptr(),
                    n,
                );
            }
            (api.online_stream_input_finished)(stream);
            if (api.speaker_extractor_is_ready)(self.handle, stream) == 0 {
                return Err(SherpaError::EmbeddingFailed(format!(
                    "segment too short ({} samples)",
                    samples.len()
                )));
            }
            let v = (api.speaker_extractor_compute)(self.handle, stream);
            if v.is_null() {
                return Err(SherpaError::EmbeddingFailed("no embedding".into()));
            }
            let _v_guard = Guard(|| (api.speaker_extractor_destroy_embedding)(v));
            checked_embedding(std::slice::from_raw_parts(v, self.dim))
        }
    }
}

impl Drop for SpeakerEmbedder {
    fn drop(&mut self) {
        // SAFETY: created in `new`, freed exactly once.
        unsafe { (self.rt.api.destroy_speaker_extractor)(self.handle) };
    }
}

impl SpeakerEmbedderTrait for SpeakerEmbedder {
    fn embed(&self, samples: &[f32]) -> Result<Vec<f32>, SpeechError> {
        SpeakerEmbedder::embed(self, samples).map_err(Into::into)
    }
}

/// The model returns NaNs for input too short to produce features; report that as an error.
fn checked_embedding(v: &[f32]) -> Result<Vec<f32>, SherpaError> {
    if v.iter().all(|x| x.is_finite()) {
        Ok(v.to_vec())
    } else {
        Err(SherpaError::EmbeddingFailed(
            "segment too short or silent (non-finite embedding)".into(),
        ))
    }
}

/// Cosine similarity of two embeddings (0 when either is all zeros or the lengths differ).
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (&x, &y) in a.iter().zip(b) {
        dot += x as f64 * y as f64;
        na += x as f64 * x as f64;
        nb += y as f64 * y as f64;
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        (dot / (na.sqrt() * nb.sqrt())) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_sets_model_threads_and_cpu() {
        let model: CString = c"spk.onnx".into();
        let provider: CString = c"cpu".into();
        let c = extractor_config(&model, &provider, 0);
        assert_eq!(c.model, model.as_ptr());
        assert_eq!(c.provider, provider.as_ptr());
        assert_eq!((c.num_threads, c.debug), (1, 0));
    }

    #[test]
    fn non_finite_embeddings_are_rejected() {
        assert_eq!(checked_embedding(&[0.5, -1.0]).unwrap(), vec![0.5, -1.0]);
        assert_eq!(
            checked_embedding(&[0.5, f32::NAN]).unwrap_err().code(),
            "embedding_failed"
        );
        assert_eq!(
            checked_embedding(&[f32::INFINITY]).unwrap_err().code(),
            "embedding_failed"
        );
    }

    #[test]
    fn cosine_similarity_basics() {
        assert!((cosine_similarity(&[1.0, 0.0], &[2.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 3.0]).abs() < 1e-6);
        assert!((cosine_similarity(&[1.0, 1.0], &[-1.0, -1.0]) + 1.0).abs() < 1e-6);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 0.0]), 0.0);
    }
}
