//! Keeps at most one initialized recognizer warm, handed over to the next meeting whose options
//! are equivalent.

use crate::{SpeechError, SpeechOptions, SpeechRecognizer};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Creates the (uninitialized) recognizer for a set of options, e.g. a [`crate::LocalCtcRecognizer`].
pub type RecognizerFactory = Arc<dyn Fn(&SpeechOptions) -> Box<dyn SpeechRecognizer> + Send + Sync>;

pub struct SpeechRecognizerPrewarmer {
    factory: RecognizerFactory,
    cached: Mutex<Option<(Box<dyn SpeechRecognizer>, SpeechOptions)>>,
}

impl SpeechRecognizerPrewarmer {
    pub fn new(factory: RecognizerFactory) -> Self {
        Self { factory, cached: Mutex::new(None) }
    }

    pub fn factory(&self) -> &RecognizerFactory {
        &self.factory
    }

    async fn create(&self, options: &SpeechOptions) -> Result<Box<dyn SpeechRecognizer>, SpeechError> {
        let mut r = (self.factory)(options);
        match r.initialize(options).await {
            Ok(()) => Ok(r),
            Err(e) => {
                r.shutdown().await;
                Err(e)
            }
        }
    }

    pub async fn prewarm(&self, options: &SpeechOptions) -> Result<(), SpeechError> {
        let mut cached = self.cached.lock().await;
        if cached.as_ref().is_some_and(|(_, o)| o.equivalent(options)) {
            return Ok(());
        }
        if let Some((mut old, _)) = cached.take() {
            old.shutdown().await;
        }
        let r = self.create(options).await?;
        tracing::info!(language = %options.language, "speech recognizer prewarmed");
        *cached = Some((r, options.clone()));
        Ok(())
    }

    /// The warm recognizer when its options match, otherwise a freshly initialized one.
    pub async fn acquire(&self, options: &SpeechOptions) -> Result<Box<dyn SpeechRecognizer>, SpeechError> {
        let mut cached = self.cached.lock().await;
        if let Some((r, o)) = cached.take() {
            if o.equivalent(options) {
                return Ok(r);
            }
            let mut r = r;
            r.shutdown().await;
        }
        self.create(options).await
    }

    pub async fn is_warm(&self) -> bool {
        self.cached.lock().await.is_some()
    }

    pub async fn clear(&self) {
        if let Some((mut r, _)) = self.cached.lock().await.take() {
            r.shutdown().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use kiku_core::TranscriptUpdate;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake(Arc<AtomicUsize>);

    #[async_trait]
    impl SpeechRecognizer for Fake {
        async fn initialize(&mut self, o: &SpeechOptions) -> Result<(), SpeechError> {
            if o.local_model == "bad" { Err(SpeechError::new("model_not_found", "x")) } else { Ok(()) }
        }
        async fn recognize(&mut self, _: &[i16]) -> Result<Vec<TranscriptUpdate>, SpeechError> {
            Ok(Vec::new())
        }
        async fn shutdown(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn hands_over_only_equivalent_recognizers() {
        let created = Arc::new(AtomicUsize::new(0));
        let shut = Arc::new(AtomicUsize::new(0));
        let (c, s) = (created.clone(), shut.clone());
        let p = SpeechRecognizerPrewarmer::new(Arc::new(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            Box::new(Fake(s.clone()))
        }));
        let ja = SpeechOptions::default();
        p.prewarm(&ja).await.unwrap();
        p.prewarm(&ja).await.unwrap();
        assert_eq!(created.load(Ordering::SeqCst), 1);
        let _r = p.acquire(&ja).await.unwrap();
        assert_eq!(created.load(Ordering::SeqCst), 1);
        assert!(!p.is_warm().await);

        p.prewarm(&ja).await.unwrap();
        let zh = SpeechOptions { language: "zh".into(), ..ja.clone() };
        let _r = p.acquire(&zh).await.unwrap();
        assert_eq!((created.load(Ordering::SeqCst), shut.load(Ordering::SeqCst)), (3, 1));

        let bad = SpeechOptions { local_model: "bad".into(), ..ja };
        assert_eq!(p.prewarm(&bad).await.unwrap_err().code, "model_not_found");
        assert_eq!(shut.load(Ordering::SeqCst), 2);
        assert!(!p.is_warm().await);
    }
}
