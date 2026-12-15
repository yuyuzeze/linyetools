//! Keeps at most one local CTC model warm, handed to the next meeting whose options match.

use crate::engines::OfflineTranscriber;
use crate::local::TranscriberLoader;
use crate::{SpeechError, SpeechOptions};
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct SpeechRecognizerPrewarmer {
    loader: TranscriberLoader,
    cached: Mutex<Option<(Arc<dyn OfflineTranscriber>, SpeechOptions)>>,
}

impl SpeechRecognizerPrewarmer {
    pub fn new(loader: TranscriberLoader) -> Self {
        Self { loader, cached: Mutex::new(None) }
    }

    async fn load(&self, options: &SpeechOptions) -> Result<Arc<dyn OfflineTranscriber>, SpeechError> {
        let loader = self.loader.clone();
        let options = options.clone();
        match tokio::task::spawn_blocking(move || loader(&options)).await {
            Ok(result) => result,
            Err(e) => Err(SpeechError::new("internal", format!("model load task failed: {e}"))),
        }
    }

    pub async fn prewarm(&self, options: &SpeechOptions) -> Result<(), SpeechError> {
        let mut cached = self.cached.lock().await;
        if let Some((model, cached_options)) = cached.as_mut()
            && cached_options.equivalent(options)
        {
            if cached_options.hotwords != options.hotwords {
                model.set_hotwords(&options.hotwords);
                cached_options.hotwords = options.hotwords.clone();
            }
            return Ok(());
        }
        // Drop the previous model before loading, so two copies are not resident together.
        *cached = None;
        let model = self.load(options).await?;
        tracing::info!(language = %options.language, "local speech model prewarmed");
        *cached = Some((model, options.clone()));
        Ok(())
    }

    /// The warm model when its options match, otherwise a freshly loaded one. A warm model gets
    /// the current hotword list (the dictionary may have changed since it was warmed); the list is
    /// a snapshot for the session that acquires it.
    pub async fn acquire(&self, options: &SpeechOptions) -> Result<Arc<dyn OfflineTranscriber>, SpeechError> {
        let mut cached = self.cached.lock().await;
        if let Some((model, cached_options)) = cached.take()
            && cached_options.equivalent(options)
        {
            if cached_options.hotwords != options.hotwords {
                model.set_hotwords(&options.hotwords);
            }
            return Ok(model);
        }
        drop(cached);
        self.load(options).await
    }

    pub async fn is_warm(&self) -> bool {
        self.cached.lock().await.is_some()
    }

    pub async fn clear(&self) {
        *self.cached.lock().await = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counted {
        shut: Arc<AtomicUsize>,
    }

    impl Drop for Counted {
        fn drop(&mut self) {
            self.shut.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl OfflineTranscriber for Counted {
        fn transcribe(&self, _: &[f32]) -> Result<String, SpeechError> {
            Ok(String::new())
        }
    }

    #[tokio::test]
    async fn hands_over_only_equivalent_models() {
        let created = Arc::new(AtomicUsize::new(0));
        let shut = Arc::new(AtomicUsize::new(0));
        let (c, s) = (created.clone(), shut.clone());
        let loader: TranscriberLoader = Arc::new(move |o| {
            c.fetch_add(1, Ordering::SeqCst);
            if o.local_model == "bad" {
                Err(SpeechError::new("model_not_found", "x"))
            } else {
                Ok(Arc::new(Counted { shut: s.clone() }) as Arc<dyn OfflineTranscriber>)
            }
        });
        let p = SpeechRecognizerPrewarmer::new(loader);
        let ja = SpeechOptions::default();
        p.prewarm(&ja).await.unwrap();
        p.prewarm(&ja).await.unwrap();
        assert_eq!(created.load(Ordering::SeqCst), 1);
        let held = p.acquire(&ja).await.unwrap();
        assert_eq!(created.load(Ordering::SeqCst), 1);
        assert!(!p.is_warm().await);

        p.prewarm(&ja).await.unwrap();
        let zh = SpeechOptions { language: "zh".into(), ..ja.clone() };
        let held_zh = p.acquire(&zh).await.unwrap();
        // The cached Japanese model did not match and was dropped; Chinese was loaded fresh.
        assert_eq!(created.load(Ordering::SeqCst), 3);
        assert_eq!(shut.load(Ordering::SeqCst), 1);

        let bad = SpeechOptions { local_model: "bad".into(), ..ja };
        assert_eq!(p.prewarm(&bad).await.unwrap_err().code, "model_not_found");
        assert!(!p.is_warm().await);
        drop(held);
        drop(held_zh);
        assert_eq!(shut.load(Ordering::SeqCst), 3);
    }

    struct Biased {
        terms: std::sync::Mutex<Vec<String>>,
    }

    impl OfflineTranscriber for Biased {
        fn transcribe(&self, _: &[f32]) -> Result<String, SpeechError> {
            Ok(self.terms.lock().unwrap().join(","))
        }
        fn set_hotwords(&self, hotwords: &[String]) {
            *self.terms.lock().unwrap() = hotwords.to_vec();
        }
    }

    #[tokio::test]
    async fn warm_model_gets_the_current_hotwords_and_mode_switch_reloads() {
        let created = Arc::new(AtomicUsize::new(0));
        let c = created.clone();
        let loader: TranscriberLoader = Arc::new(move |o| {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(Biased { terms: std::sync::Mutex::new(o.hotwords.clone()) }) as Arc<dyn OfflineTranscriber>)
        });
        let p = SpeechRecognizerPrewarmer::new(loader);
        let a = SpeechOptions { hotwords: vec!["a".into()], ..SpeechOptions::default() };
        let b = SpeechOptions { hotwords: vec!["b".into(), "c".into()], ..SpeechOptions::default() };
        p.prewarm(&a).await.unwrap();
        let held = p.acquire(&b).await.unwrap();
        assert_eq!(created.load(Ordering::SeqCst), 1);
        assert_eq!(held.transcribe(&[]).unwrap(), "b,c");
        drop(held);
        // empty dictionary: a different recognizer type, loaded fresh
        p.prewarm(&a).await.unwrap();
        let plain = p.acquire(&SpeechOptions::default()).await.unwrap();
        assert_eq!(created.load(Ordering::SeqCst), 3);
        assert_eq!(plain.transcribe(&[]).unwrap(), "");
    }
}
