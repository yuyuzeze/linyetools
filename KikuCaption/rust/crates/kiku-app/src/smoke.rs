//! Real sherpa-onnx captioning, gated by `KIKU_SHERPA_REAL=1`.
//! Models stay where the bench already put them; nothing is copied.

use kiku_sherpa::{CtcModelConfig, CtcRecognizer, SherpaRuntime, SpeakerEmbedder as SherpaSpeaker, SpeakerEmbedderConfig};
use kiku_speech::{
    CaptionEngine, CaptionEvent, LocalCtcRecognizer, OfflineTranscriber, ProgressiveCaptionOptions, RealtimeCaptionPipeline,
    SpeakerConfig, SpeakerEmbedder, SpeechOptions, SpeechOptionsProvider,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().expect("repo root")
}

fn has_kana(text: &str) -> bool {
    text.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c))
}

fn is_speaker_label(label: &str) -> bool {
    let Some(rest) = label.strip_prefix('S') else { return false };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
}

/// First 60 s of `asr-bench/data/136_5min.wav`, in 100 ms chunks, through `CaptionEngine::Local`
/// with the bench Parakeet CTC model and the bench speaker model.
#[tokio::test]
async fn local_captions_on_bench_wav() {
    if std::env::var("KIKU_SHERPA_REAL").ok().as_deref() != Some("1") {
        eprintln!("KIKU_SHERPA_REAL is not 1; skipping the real sherpa caption smoke test");
        return;
    }
    let root = repo_root();
    let runtime = root.join("tools/sherpa-onnx");
    let model_dir = root.join("asr-bench/parakeet/models/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8");
    let model = model_dir.join("model.int8.onnx");
    let tokens = model_dir.join("tokens.txt");
    let speaker = root.join("asr-bench/speaker/3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx");
    let wav = root.join("asr-bench/data/136_5min.wav");
    for path in [&runtime.join("sherpa-onnx-c-api.dll"), &runtime.join("onnxruntime.dll"), &model, &tokens, &speaker, &wav] {
        assert!(path.is_file(), "missing {}", path.display());
    }

    let load_started = Instant::now();
    let rt = SherpaRuntime::load(&runtime).expect("sherpa runtime");
    let ctc = CtcRecognizer::new(&rt, &CtcModelConfig { model, tokens, num_threads: 4 }).expect("ctc model");
    let embedder = SherpaSpeaker::new(&rt, &SpeakerEmbedderConfig { model: speaker, num_threads: 4 }).expect("speaker model");
    let load_ms = load_started.elapsed().as_millis();
    eprintln!("smoke: loaded sherpa {} in {load_ms} ms", rt.version());

    let pcm = kiku_speech::read_pcm16_mono(&wav).expect("wav");
    let samples = 60 * 16_000;
    assert!(pcm.len() > samples, "wav is shorter than 60 s ({} samples)", pcm.len());
    let pcm = pcm[..samples].to_vec();

    let transcriber: Arc<dyn OfflineTranscriber> = Arc::new(ctc);
    let factory = Arc::new(move |_: &SpeechOptions| {
        Box::new(LocalCtcRecognizer::with_transcriber(transcriber.clone())) as Box<dyn kiku_speech::SpeechRecognizer>
    });
    let mut speakers = SpeakerConfig::new(Arc::new(embedder) as Arc<dyn SpeakerEmbedder>);
    speakers.threshold = 0.6;
    speakers.max_speakers = 8;
    let pipeline = RealtimeCaptionPipeline::new(factory, ProgressiveCaptionOptions::default(), SpeechOptionsProvider::new(SpeechOptions::default()))
        .with_speakers(speakers);
    let engine = CaptionEngine::Local(pipeline);

    let (audio_tx, audio_rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(8);
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let running = engine.start(audio_rx, "ja", event_tx).await.expect("start local captions");
    let started = Instant::now();
    let feed = tokio::spawn(async move {
        for chunk in pcm.chunks(1_600) {
            if audio_tx.send(Ok(Arc::<[i16]>::from(chunk))).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let collect = tokio::spawn(async move {
        let mut finals = Vec::new();
        while let Some(event) = event_rx.recv().await {
            if let CaptionEvent::Final { text, start, end, speaker, .. } = event {
                finals.push((start, end, speaker, text));
            }
        }
        finals
    });
    feed.await.expect("feed");
    let metrics = running.metrics();
    running.stop().await;
    let elapsed = started.elapsed();
    let finals = collect.await.expect("events");

    eprintln!(
        "smoke: {} finals in {:.1}s (pipeline rtf {:.3}, last inference {} ms, received {:.1}s)",
        finals.len(),
        elapsed.as_secs_f64(),
        metrics.rtf,
        metrics.last_inference_ms,
        metrics.audio_received_seconds
    );
    for (start, end, speaker, text) in &finals {
        eprintln!(
            "  [{:.2}-{:.2}] {} {}",
            start.as_secs_f64(),
            end.as_secs_f64(),
            speaker.as_deref().unwrap_or("-"),
            text
        );
    }

    assert!(!finals.is_empty(), "no final captions");
    assert!(finals.iter().any(|(_, _, _, text)| has_kana(text)), "no Japanese kana in the finals");
    assert!(
        finals.iter().any(|(_, _, speaker, _)| speaker.as_deref().is_some_and(is_speaker_label)),
        "no speaker labels"
    );
}
