//! Local mode: a [`SpeechRecognizer`] over an in-process [`OfflineTranscriber`] (a CTC model
//! loaded by `kiku-sherpa`). It plugs into the existing progressive pipeline and prewarmer.

use crate::engines::{i16_to_f32, OfflineTranscriber};
use crate::{SpeechError, SpeechOptions, SpeechRecognizer, SAMPLE_RATE};
use async_trait::async_trait;
use kiku_core::{TranscriptUpdate, TranscriptUpdateKind};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Loads the local model for a set of options. Blocking (model load); called on a blocking thread.
pub type TranscriberLoader =
    Arc<dyn Fn(&SpeechOptions) -> Result<Arc<dyn OfflineTranscriber>, SpeechError> + Send + Sync>;

pub struct LocalCtcRecognizer {
    loader: TranscriberLoader,
    transcriber: Option<Arc<dyn OfflineTranscriber>>,
}

impl LocalCtcRecognizer {
    pub fn new(loader: TranscriberLoader) -> Self {
        Self { loader, transcriber: None }
    }

    /// A recognizer over an already loaded model (`initialize` then does nothing).
    pub fn with_transcriber(transcriber: Arc<dyn OfflineTranscriber>) -> Self {
        let loader: TranscriberLoader = Arc::new(|_| Err(SpeechError::new("not_loaded", "No model loader configured.")));
        Self { loader, transcriber: Some(transcriber) }
    }
}

fn not_initialized() -> SpeechError {
    SpeechError::new("not_initialized", "The local speech model is not loaded.")
}

fn join_error(e: tokio::task::JoinError) -> SpeechError {
    SpeechError::new("internal", format!("Local recognition task failed: {e}"))
}

#[async_trait]
impl SpeechRecognizer for LocalCtcRecognizer {
    async fn initialize(&mut self, options: &SpeechOptions) -> Result<(), SpeechError> {
        if self.transcriber.is_some() {
            return Ok(());
        }
        let loader = self.loader.clone();
        let options = options.clone();
        let transcriber = tokio::task::spawn_blocking(move || loader(&options)).await.map_err(join_error)??;
        self.transcriber = Some(transcriber);
        Ok(())
    }

    /// One `FinalCandidate` spanning the whole buffer.
    async fn recognize(&mut self, pcm: &[i16]) -> Result<Vec<TranscriptUpdate>, SpeechError> {
        let transcriber = self.transcriber.clone().ok_or_else(not_initialized)?;
        let samples = i16_to_f32(pcm);
        let text = tokio::task::spawn_blocking(move || transcriber.transcribe(&samples)).await.map_err(join_error)??;
        Ok(vec![TranscriptUpdate {
            session_id: Uuid::nil(),
            kind: TranscriptUpdateKind::FinalCandidate,
            start: Duration::ZERO,
            end: Duration::from_secs_f64(pcm.len() as f64 / f64::from(SAMPLE_RATE)),
            text: text.trim().to_string(),
            confidence: None,
            sequence: 0,
        }])
    }

    /// Drops this recognizer's handle on the model (freed once no other holder remains).
    async fn shutdown(&mut self) {
        self.transcriber = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::final_text;

    struct Echo;
    impl OfflineTranscriber for Echo {
        fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError> {
            Ok(format!(" {} ", samples.len()))
        }
    }

    #[tokio::test]
    async fn loads_on_initialize_and_returns_one_final_candidate() {
        let loader: TranscriberLoader = Arc::new(|o| {
            assert_eq!(o.language, "ja");
            Ok(Arc::new(Echo) as Arc<dyn OfflineTranscriber>)
        });
        let mut r = LocalCtcRecognizer::new(loader);
        assert_eq!(r.recognize(&[0; 10]).await.unwrap_err().code, "not_initialized");
        r.initialize(&SpeechOptions::default()).await.unwrap();
        let updates = r.recognize(&[0; 8_000]).await.unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(final_text(&updates), "8000");
        assert_eq!(updates[0].end, Duration::from_millis(500));
        r.shutdown().await;
        assert!(r.recognize(&[0; 10]).await.is_err());
    }

    #[tokio::test]
    async fn loader_failure_is_returned_from_initialize() {
        let loader: TranscriberLoader = Arc::new(|_| Err(SpeechError::new("model_not_found", "missing model.int8.onnx")));
        let mut r = LocalCtcRecognizer::new(loader);
        let e = r.initialize(&SpeechOptions::default()).await.unwrap_err();
        assert_eq!(e.code, "model_not_found");
        assert_eq!(r.recognize(&[0; 10]).await.unwrap_err().code, "not_initialized");
    }
}
