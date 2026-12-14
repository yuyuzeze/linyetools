//! One entry point for the host to start either caption mode.

use crate::api::{ApiCaptionSession, SegmentedApiPipeline};
use crate::options::CaptionMode;
use crate::pipeline::{CaptionEvent, CaptionMetrics, CaptionSession, RealtimeCaptionPipeline};
use crate::SpeechError;
use std::sync::Arc;
use tokio::sync::mpsc;

/// The configured caption engine for one meeting. Cheap to clone.
#[derive(Clone)]
pub enum CaptionEngine {
    Local(RealtimeCaptionPipeline),
    Api(SegmentedApiPipeline),
}

impl CaptionEngine {
    pub fn mode(&self) -> CaptionMode {
        match self {
            Self::Local(_) => CaptionMode::LocalCtc,
            Self::Api(_) => CaptionMode::LlmApi,
        }
    }

    /// Starts captioning `audio` (16 kHz mono i16 chunks) in `language`. Model / VAD load
    /// failures are returned here and nothing keeps running.
    pub async fn start<E>(
        &self,
        audio: mpsc::Receiver<Result<Arc<[i16]>, E>>,
        language: &str,
        events: mpsc::UnboundedSender<CaptionEvent>,
    ) -> Result<RunningCaptions, SpeechError>
    where
        E: std::fmt::Display + Send + 'static,
    {
        Ok(match self {
            Self::Local(p) => RunningCaptions::Local(p.start(audio, language, events).await?),
            Self::Api(p) => RunningCaptions::Api(p.start(audio, language, events).await?),
        })
    }
}

/// A running session of either mode. Call `stop` on every path.
pub enum RunningCaptions {
    Local(CaptionSession),
    Api(ApiCaptionSession),
}

impl RunningCaptions {
    pub fn mode(&self) -> CaptionMode {
        match self {
            Self::Local(_) => CaptionMode::LocalCtc,
            Self::Api(_) => CaptionMode::LlmApi,
        }
    }

    pub fn metrics(&self) -> CaptionMetrics {
        match self {
            Self::Local(s) => s.metrics(),
            Self::Api(s) => s.metrics(),
        }
    }

    /// True once the session has ended on its own (source ended or fault).
    pub fn is_finished(&self) -> bool {
        match self {
            Self::Local(s) => s.is_finished(),
            Self::Api(s) => s.is_finished(),
        }
    }

    /// Requests a stop and waits until the session has fully ended (bounded flush).
    pub async fn stop(self) {
        match self {
            Self::Local(s) => s.stop().await,
            Self::Api(s) => s.stop().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests::ThresholdVad;
    use crate::local::LocalCtcRecognizer;
    use crate::{OfflineTranscriber, ProgressiveCaptionOptions, SpeechOptions, SpeechOptionsProvider};
    use crate::{SegmentTranscriber, TranscribeContext};
    use async_trait::async_trait;

    struct Fixed;
    impl OfflineTranscriber for Fixed {
        fn transcribe(&self, _: &[f32]) -> Result<String, SpeechError> {
            Ok("ローカル".into())
        }
    }
    #[async_trait]
    impl SegmentTranscriber for Fixed {
        async fn transcribe(&self, _: &[i16], _: &TranscribeContext) -> Result<String, SpeechError> {
            Ok("API".into())
        }
    }

    async fn run(engine: CaptionEngine) -> Vec<String> {
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(4);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let running = engine.start(rx, "ja", ev_tx).await.unwrap();
        assert_eq!(running.mode(), engine.mode());
        tx.send(Ok(vec![8000i16; 24_000].into())).await.unwrap();
        drop(tx);
        running.stop().await;
        let mut texts = Vec::new();
        while let Some(e) = ev_rx.recv().await {
            if let CaptionEvent::Final { text, .. } = e {
                texts.push(text);
            }
        }
        texts
    }

    #[tokio::test(start_paused = true)]
    async fn both_modes_start_through_one_entry_point() {
        let provider = SpeechOptionsProvider::new(SpeechOptions::default());
        let local = RealtimeCaptionPipeline::new(
            Arc::new(|_| Box::new(LocalCtcRecognizer::with_transcriber(Arc::new(Fixed)))),
            ProgressiveCaptionOptions { partial_interval_ms: 500, ..Default::default() },
            provider.clone(),
        );
        assert_eq!(run(CaptionEngine::Local(local)).await, ["ローカル"]);
        let api = SegmentedApiPipeline::new(Arc::new(Fixed), ThresholdVad::factory(), provider);
        assert_eq!(run(CaptionEngine::Api(api)).await, ["API"]);
    }
}
