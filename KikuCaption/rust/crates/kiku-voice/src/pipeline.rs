//! The fallback engine for providers without a live-translation model: after release, speech
//! recognition (the ASR feature's protocol) → chat translation into the target language → TTS
//! (WAV, decoded with hound, resampled to the output rate). Reuses the kiku-ai clients; it does not
//! go through the caption [`kiku_ai::TranslationQueue`] (no storage, any target language).

use crate::engine::{collect_utterance, AudioIn, EngineEvent, EngineOutcome, VoiceEngine};
use crate::wav::{decode_wav, resample_linear};
use crate::{VoiceError, MIC_RATE, OUTPUT_RATE};
use async_trait::async_trait;
use kiku_ai::{ApiSegmentTranscriber, Glossary, SharedSettings, TranslationRequest, Translator, TtsClient};
use kiku_speech::TranscribeContext;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Recognition, translation and synthesis steps (traits so tests can fake them).
#[async_trait]
pub trait Recognize: Send + Sync {
    async fn recognize(&self, pcm: &[i16], language: &str) -> Result<String, VoiceError>;
}

#[async_trait]
pub trait Synthesize: Send + Sync {
    /// Audio file bytes (WAV expected).
    async fn synthesize(&self, text: &str) -> Result<Vec<u8>, VoiceError>;
}

#[async_trait]
impl Recognize for ApiSegmentTranscriber {
    async fn recognize(&self, pcm: &[i16], language: &str) -> Result<String, VoiceError> {
        let ctx = TranscribeContext { language: language.to_string(), ..TranscribeContext::default() };
        self.transcribe_with_retries(pcm, &ctx).await.map_err(VoiceError::from)
    }
}

#[async_trait]
impl Synthesize for TtsClient {
    async fn synthesize(&self, text: &str) -> Result<Vec<u8>, VoiceError> {
        let audio = TtsClient::synthesize(self, text).await.map_err(VoiceError::from)?;
        if audio.mime != "audio/wav" {
            return Err(VoiceError::Unsupported(format!("语音合成返回了 {}，按键同传需要 WAV 格式。", audio.mime)));
        }
        Ok(audio.bytes)
    }
}

pub struct Pipeline {
    pub recognizer: Arc<dyn Recognize>,
    pub translator: Arc<dyn Translator>,
    /// The translation feature's live settings (its model is read per utterance).
    pub translation_settings: SharedSettings,
    /// The spellings of the source language's active dictionary, resolved per utterance (there is
    /// no meeting here, so no temporary terms). An empty glossary leaves the prompt unchanged.
    pub glossary: Arc<dyn Fn(&str) -> Glossary + Send + Sync>,
    pub synthesizer: Arc<dyn Synthesize>,
    pub source_language: String,
    pub target_language: String,
}

impl Pipeline {
    async fn process(&self, pcm: Vec<i16>, target_language: &str, out: &mpsc::UnboundedSender<EngineEvent>) -> Result<EngineOutcome, VoiceError> {
        let target_language = kiku_core::resolve_voice_target(target_language, "en");
        // Under ~0.2 s there is nothing to recognize.
        if pcm.len() < (MIC_RATE as usize / 5) {
            return Err(VoiceError::NoSpeech);
        }
        let source_text = self.recognizer.recognize(&pcm, &self.source_language).await?;
        let source_text = source_text.trim().to_string();
        if source_text.is_empty() {
            return Err(VoiceError::NoSpeech);
        }
        let _ = out.send(EngineEvent::SourceText { text: source_text.clone(), is_final: true });

        let src = if kiku_core::is_auto_language(&self.source_language) { "auto".to_string() } else { self.source_language.clone() };
        let translated_text = if !kiku_core::is_auto_language(&src) && kiku_core::same_language(&src, target_language) {
            source_text.clone()
        } else {
            let model = self.translation_settings.read().unwrap_or_else(|p| p.into_inner()).model.clone();
            let req = TranslationRequest {
                text: source_text.clone(),
                source_language: src.clone(),
                target_language: target_language.to_string(),
                model,
                prompt_version: kiku_ai::prompt_version_for(&src, target_language),
                glossary: (self.glossary)(&src),
            };
            self.translator.translate(&req).await.map_err(VoiceError::from)?
        };
        let _ = out.send(EngineEvent::TranslatedText { text: translated_text.clone(), is_final: true });

        let wav = self.synthesizer.synthesize(&translated_text).await?;
        let (samples, rate) = decode_wav(&wav)?;
        let samples = resample_linear(&samples, rate, OUTPUT_RATE);
        let had_audio = !samples.is_empty();
        if had_audio {
            let _ = out.send(EngineEvent::Audio(samples));
        }
        Ok(EngineOutcome { source_text, translated_text, had_audio })
    }
}

#[async_trait]
impl VoiceEngine for Pipeline {
    fn name(&self) -> &'static str {
        "pipeline"
    }

    async fn run(
        &self,
        mut audio: mpsc::UnboundedReceiver<AudioIn>,
        out: mpsc::UnboundedSender<EngineEvent>,
        target_language: String,
    ) -> Result<EngineOutcome, VoiceError> {
        let pcm = collect_utterance(&mut audio).await?;
        self.process(pcm, &target_language, &out).await.inspect_err(|e| tracing::warn!(code = e.code(), "pipeline translation failed"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiku_ai::{ApiError, ApiSettings};
    use std::sync::{Mutex, RwLock};

    struct FakeAsr(&'static str);
    #[async_trait]
    impl Recognize for FakeAsr {
        async fn recognize(&self, _: &[i16], _: &str) -> Result<String, VoiceError> {
            Ok(self.0.into())
        }
    }
    struct FakeTr(Mutex<Vec<TranslationRequest>>);
    #[async_trait]
    impl Translator for FakeTr {
        async fn translate(&self, req: &TranslationRequest) -> Result<String, ApiError> {
            self.0.lock().unwrap().push(req.clone());
            Ok("Hello".into())
        }
    }
    struct FakeTts(Vec<u8>);
    #[async_trait]
    impl Synthesize for FakeTts {
        async fn synthesize(&self, _: &str) -> Result<Vec<u8>, VoiceError> {
            Ok(self.0.clone())
        }
    }

    fn pipeline(asr: &'static str, tts: Vec<u8>, source: &str, target: &str) -> (Pipeline, Arc<FakeTr>) {
        let tr = Arc::new(FakeTr(Mutex::new(vec![])));
        let settings = Arc::new(RwLock::new(ApiSettings { model: "gpt-x".into(), ..ApiSettings::default() }));
        (
            Pipeline {
                recognizer: Arc::new(FakeAsr(asr)),
                translator: tr.clone(),
                translation_settings: settings,
                glossary: Arc::new(|_| Glossary::default()),
                synthesizer: Arc::new(FakeTts(tts)),
                source_language: source.into(),
                target_language: target.into(),
            },
            tr,
        )
    }

    async fn run(p: &Pipeline, samples: usize) -> (Result<EngineOutcome, VoiceError>, Vec<EngineEvent>) {
        run_into(p, samples, &p.target_language).await
    }

    async fn run_into(p: &Pipeline, samples: usize, target: &str) -> (Result<EngineOutcome, VoiceError>, Vec<EngineEvent>) {
        let (atx, arx) = mpsc::unbounded_channel();
        let (otx, mut orx) = mpsc::unbounded_channel();
        atx.send(AudioIn::Pcm(vec![100; samples])).unwrap();
        atx.send(AudioIn::End).unwrap();
        let r = p.run(arx, otx, target.to_string()).await;
        let mut evs = vec![];
        while let Ok(e) = orx.try_recv() {
            evs.push(e);
        }
        (r, evs)
    }

    #[tokio::test]
    async fn recognizes_translates_and_synthesizes() {
        let wav = crate::wav::encode_wav(&[0, 1000, 2000, 3000], 12_000);
        let (p, tr) = pipeline("你好", wav, "auto", "en");
        let (r, evs) = run(&p, 16_000).await;
        let o = r.unwrap();
        assert_eq!((o.source_text.as_str(), o.translated_text.as_str(), o.had_audio), ("你好", "Hello", true));
        let req = tr.0.lock().unwrap()[0].clone();
        assert_eq!((req.source_language.as_str(), req.target_language.as_str(), req.model.as_str()), ("auto", "en", "gpt-x"));
        assert_eq!(req.prompt_version, kiku_ai::translation::PROMPT_VERSION);
        assert!(req.glossary.is_empty(), "no dictionary: the versioned prompt alone");
        // 12 kHz → 24 kHz doubles the length (about).
        let audio: Vec<i16> = evs.iter().filter_map(|e| if let EngineEvent::Audio(a) = e { Some(a.clone()) } else { None }).flatten().collect();
        assert!((7..=8).contains(&audio.len()), "{}", audio.len());
        assert!(matches!(evs[0], EngineEvent::SourceText { is_final: true, .. }));
    }

    #[tokio::test]
    async fn the_dictionary_glossary_reaches_the_translation_request() {
        let wav = crate::wav::encode_wav(&[0, 1000, 2000, 3000], 12_000);
        let (mut p, tr) = pipeline("ジェミニを使う", wav, "ja", "en");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        p.glossary = Arc::new(move |language: &str| {
            recorded.lock().unwrap().push(language.to_string());
            Glossary::new(vec!["Gemini".into()], vec![("ジェミニ".into(), "Gemini".into())])
        });
        let (r, _) = run(&p, 16_000).await;
        assert!(r.is_ok());
        assert_eq!(*seen.lock().unwrap(), vec!["ja"], "resolved per utterance, from the source language");
        let req = tr.0.lock().unwrap()[0].clone();
        assert_eq!(req.glossary.terms, vec!["Gemini"]);
        assert_eq!(req.glossary.corrections, vec![("ジェミニ".to_string(), "Gemini".to_string())]);
    }

    #[tokio::test]
    async fn same_language_skips_translation_and_silence_is_no_speech() {
        let wav = crate::wav::encode_wav(&[1, 2], 24_000);
        let (p, tr) = pipeline("hello", wav.clone(), "en", "en");
        let (r, _) = run(&p, 16_000).await;
        assert_eq!(r.unwrap().translated_text, "hello");
        assert!(tr.0.lock().unwrap().is_empty());

        let (p, _) = pipeline("", wav.clone(), "zh", "en");
        assert_eq!(run(&p, 16_000).await.0.unwrap_err(), VoiceError::NoSpeech);
        let (p, _) = pipeline("x", wav, "zh", "en");
        assert_eq!(run(&p, 100).await.0.unwrap_err(), VoiceError::NoSpeech);
    }

    #[tokio::test]
    async fn utterance_target_is_concrete_and_overrides_the_stored_language() {
        let wav = crate::wav::encode_wav(&[0, 1], 24_000);
        let (p, tr) = pipeline("你好", wav.clone(), "zh", "en");
        let (r, _) = run_into(&p, 16_000, "ja").await;
        assert!(r.is_ok());
        assert_eq!(tr.0.lock().unwrap()[0].target_language, "ja");

        let (p, tr) = pipeline("你好", wav.clone(), "zh", "en");
        let (r, _) = run_into(&p, 16_000, "auto").await;
        assert!(r.is_ok());
        assert_eq!(tr.0.lock().unwrap()[0].target_language, "en", "auto is never sent as the target");

        // A target equal to a concrete source is still accepted (the translation call is skipped).
        let (p, tr) = pipeline("こんにちは", wav, "ja", "en");
        let (r, _) = run_into(&p, 16_000, "ja").await;
        assert_eq!(r.unwrap().translated_text, "こんにちは");
        assert!(tr.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn non_wav_audio_is_refused() {
        let (p, _) = pipeline("你好", b"ID3\x04garbage".to_vec(), "zh", "en");
        assert!(matches!(run(&p, 16_000).await.0.unwrap_err(), VoiceError::Unsupported(_)));
    }
}
