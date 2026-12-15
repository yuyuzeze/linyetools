//! Engine-neutral building blocks shared by the two caption modes.
//!
//! * Local mode: an [`OfflineTranscriber`] (a CTC model such as Parakeet-ja, run through
//!   sherpa-onnx in `kiku-sherpa`) recognizes whole 16 kHz buffers synchronously.
//! * API mode: a [`SegmentTranscriber`] (a multimodal LLM behind an OpenAI-compatible endpoint,
//!   implemented in `kiku-ai`) transcribes one VAD segment per request.
//! * Both modes may use a local [`VoiceActivityDetector`] and a local [`SpeakerEmbedder`]
//!   (implemented in `kiku-sherpa`). Speaker embeddings never leave the machine and are never stored.
//!
//! This crate only defines the traits; it does not depend on sherpa-onnx or on the HTTP client.

use crate::SpeechError;
use async_trait::async_trait;
use kiku_core::replace::Replacer;
use std::sync::Arc;
use std::time::Duration;

/// Converts 16-bit PCM to the `[-1, 1]` float samples the ONNX models expect.
pub fn i16_to_f32(pcm: &[i16]) -> Vec<f32> {
    pcm.iter().map(|&s| s as f32 / 32768.0).collect()
}

/// Inverse of [`i16_to_f32`] (exact for samples produced by it; clamps anything else).
pub fn f32_to_i16(samples: &[f32]) -> Vec<i16> {
    samples.iter().map(|&x| (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16).collect()
}

/// A loaded local model that recognizes one complete 16 kHz mono buffer.
/// Implementations are CPU-bound and blocking: call them from `spawn_blocking`.
pub trait OfflineTranscriber: Send + Sync {
    fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError>;

    /// Replaces the hotword list of a model that biases decoding (local mode with a non-empty
    /// dictionary). Called when a warm model is handed to a new session. Models without hotword
    /// support ignore it.
    fn set_hotwords(&self, _hotwords: &[String]) {}
}

/// Shows recognized hotwords in their dictionary display form (`ジェミニ` → `Gemini`) for a local
/// model. Wraps one session's model; the cached model underneath is not changed.
pub struct ReplacingTranscriber {
    inner: Arc<dyn OfflineTranscriber>,
    replacer: Arc<Replacer>,
}

impl ReplacingTranscriber {
    /// `model` itself when there is nothing to replace.
    pub fn wrap(model: Arc<dyn OfflineTranscriber>, replacer: Option<Arc<Replacer>>) -> Arc<dyn OfflineTranscriber> {
        match replacer {
            Some(replacer) => Arc::new(Self { inner: model, replacer }),
            None => model,
        }
    }
}

impl OfflineTranscriber for ReplacingTranscriber {
    fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError> {
        self.inner.transcribe(samples).map(|t| self.replacer.apply(&t))
    }

    fn set_hotwords(&self, hotwords: &[String]) {
        self.inner.set_hotwords(hotwords);
    }
}

/// Context for one API transcription request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscribeContext {
    /// "ja", "zh", "en", ...
    pub language: String,
    /// Domain hint from the active dictionary profile.
    pub prompt: Option<String>,
    /// Terms that should be spelled exactly as given: the dictionary's display forms (the
    /// replacement where there is one), without score suffixes.
    pub hotwords: Vec<String>,
    /// Applied to every result so the API and local modes spell hotwords the same way.
    pub replacer: Option<Arc<Replacer>>,
}

impl TranscribeContext {
    /// A transcription result in display form.
    pub fn finish(&self, text: String) -> String {
        match &self.replacer {
            Some(r) => r.apply(&text),
            None => text,
        }
    }
}

/// Transcribes one complete speech segment (16 kHz mono i16) remotely.
#[async_trait]
pub trait SegmentTranscriber: Send + Sync {
    async fn transcribe(&self, pcm: &[i16], context: &TranscribeContext) -> Result<String, SpeechError>;
}

/// One detected speech segment. `start` is relative to the first sample fed to the detector.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechSegment {
    pub start: Duration,
    pub samples: Vec<f32>,
}

impl SpeechSegment {
    pub fn end(&self) -> Duration {
        self.start + Duration::from_secs_f64(self.samples.len() as f64 / crate::SAMPLE_RATE as f64)
    }
}

/// A streaming voice activity detector (16 kHz mono). Feed audio in any chunk size; completed
/// segments become available from [`VoiceActivityDetector::pop`].
pub trait VoiceActivityDetector: Send {
    fn accept(&mut self, samples: &[f32]);
    /// Closes any open segment (end of stream).
    fn flush(&mut self);
    fn pop(&mut self) -> Option<SpeechSegment>;
    /// True while the detector is inside speech.
    fn is_speech(&self) -> bool;
}

/// Creates a fresh detector (one per meeting / file).
pub type VadFactory = std::sync::Arc<dyn Fn() -> Result<Box<dyn VoiceActivityDetector>, SpeechError> + Send + Sync>;

/// Computes a speaker embedding (voiceprint) for one segment. Blocking, CPU-bound.
pub trait SpeakerEmbedder: Send + Sync {
    fn embed(&self, samples: &[f32]) -> Result<Vec<f32>, SpeechError>;
}
