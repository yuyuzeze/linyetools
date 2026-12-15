//! Real sherpa-onnx captioning, gated by `KIKU_SHERPA_REAL=1`.
//! Models stay where the bench already put them; nothing is copied.

use kiku_sherpa::{
    CtcModelConfig, CtcRecognizer, SherpaRuntime, SileroVad, SpeakerEmbedder as SherpaSpeaker, SpeakerEmbedderConfig, VadConfig,
};
use kiku_speech::{
    CaptionEngine, CaptionEvent, LocalVadPipeline, OfflineTranscriber, SpeakerConfig, SpeakerEmbedder, VadFactory,
    VoiceActivityDetector,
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

/// The full `asr-bench/data/136_5min.wav` (5 min), in 100 ms chunks as fast as the pipeline
/// accepts them, through `CaptionEngine::Local`. Finals are scored with `asr-bench/common/score.py`.
#[tokio::test]
async fn local_vad_captions_match_the_bench_cer() {
    if std::env::var("KIKU_SHERPA_REAL").ok().as_deref() != Some("1") {
        eprintln!("KIKU_SHERPA_REAL is not 1; skipping the real sherpa caption acceptance test");
        return;
    }
    let root = repo_root();
    let runtime = root.join("tools/sherpa-onnx");
    let model_dir = root.join("asr-bench/parakeet/models/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8");
    let model = model_dir.join("model.int8.onnx");
    let tokens = model_dir.join("tokens.txt");
    let vad_model = root.join("asr-bench/common/silero_vad.onnx");
    let speaker = root.join("asr-bench/speaker/3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx");
    let wav = root.join("asr-bench/data/136_5min.wav");
    let reference = root.join("asr-bench/data/reference_5min.txt");
    let python = root.join("asr-bench/common/.venv/Scripts/python.exe");
    let score_py = root.join("asr-bench/common/score.py");
    for path in [
        &runtime.join("sherpa-onnx-c-api.dll"),
        &runtime.join("onnxruntime.dll"),
        &model,
        &tokens,
        &vad_model,
        &speaker,
        &wav,
        &reference,
        &python,
        &score_py,
    ] {
        assert!(path.is_file(), "missing {}", path.display());
    }

    let load_started = Instant::now();
    let rt = SherpaRuntime::load(&runtime).expect("sherpa runtime");
    let ctc = CtcRecognizer::new(&rt, &CtcModelConfig { model, tokens, num_threads: 4 }).expect("ctc model");
    let embedder = SherpaSpeaker::new(&rt, &SpeakerEmbedderConfig { model: speaker, num_threads: 4 }).expect("speaker model");
    let load_ms = load_started.elapsed().as_millis();
    eprintln!("acceptance: loaded sherpa {} in {load_ms} ms", rt.version());

    let vad_cfg = VadConfig {
        model: vad_model,
        threshold: 0.5,
        min_silence_ms: 500,
        min_speech_ms: 250,
        max_speech_seconds: 15.0,
        num_threads: 4,
    };
    let vad: VadFactory = Arc::new(move || {
        let detector = SileroVad::new(&rt, &vad_cfg)?;
        Ok(Box::new(detector) as Box<dyn VoiceActivityDetector>)
    });
    let transcriber: Arc<dyn OfflineTranscriber> = Arc::new(ctc);
    let mut speakers = SpeakerConfig::new(Arc::new(embedder) as Arc<dyn SpeakerEmbedder>);
    speakers.threshold = 0.6;
    speakers.max_speakers = 8;
    let engine = CaptionEngine::Local(LocalVadPipeline::new(transcriber, vad).with_speakers(speakers));

    let pcm = kiku_speech::read_pcm16_mono(&wav).expect("wav");
    let audio_seconds = pcm.len() as f64 / 16_000.0;
    assert!(audio_seconds > 290.0, "expected about 5 min of audio, got {audio_seconds:.1} s");

    let (audio_tx, audio_rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(64);
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let running = engine.start(audio_rx, "ja", event_tx).await.expect("start local captions");
    let started = Instant::now();
    let feed = tokio::spawn(async move {
        for chunk in pcm.chunks(1_600) {
            if audio_tx.send(Ok(Arc::<[i16]>::from(chunk))).await.is_err() {
                break;
            }
        }
    });
    let collect = tokio::spawn(async move {
        let mut finals = Vec::new();
        let mut partial_at = Vec::new();
        while let Some(event) = event_rx.recv().await {
            match event {
                CaptionEvent::Final { text, start, end, speaker, .. } => finals.push((start, end, speaker, text)),
                CaptionEvent::Partial { .. } => partial_at.push(Instant::now()),
                _ => {}
            }
        }
        (finals, partial_at)
    });
    feed.await.expect("feed");
    let deadline = Instant::now() + Duration::from_secs(180);
    while !running.is_finished() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let metrics = running.metrics();
    running.stop().await;
    let elapsed = started.elapsed();
    let (finals, partial_at) = collect.await.expect("events");

    let hypothesis: String = finals.iter().map(|(_, _, _, text)| text.as_str()).collect();
    let out = std::env::temp_dir().join("kiku-local-vad-5min.json");
    let body = serde_json::json!({
        "model": "kiku-app local VAD Parakeet-ja CTC",
        "hypothesis": hypothesis,
    });
    std::fs::write(&out, serde_json::to_vec_pretty(&body).unwrap()).expect("write results");
    let scored = std::process::Command::new(&python).arg(&score_py).arg(&out).output().expect("run score.py");
    assert!(scored.status.success(), "score.py failed: {}", String::from_utf8_lossy(&scored.stderr));
    let scored_json: serde_json::Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    let cer = scored_json["score"]["cer"].as_f64().expect("cer");
    let cer_kana = scored_json["score"]["cer_kana"].as_f64().expect("cer_kana");
    let mean_final_ms = metrics.final_latency_total_ms.checked_div(metrics.final_count).unwrap_or(0);
    let mut gaps = Vec::new();
    for pair in partial_at.windows(2) {
        gaps.push(pair[1].saturating_duration_since(pair[0]).as_secs_f64());
    }
    let partial_gap = if gaps.is_empty() { None } else { Some(gaps.iter().sum::<f64>() / gaps.len() as f64) };

    eprintln!(
        "acceptance: {} finals, {} partials in {:.1}s (audio {:.1}s, pipeline rtf {:.3}, mean final latency {mean_final_ms} ms, last inference {} ms, skipped {})",
        finals.len(),
        partial_at.len(),
        elapsed.as_secs_f64(),
        metrics.audio_received_seconds,
        metrics.rtf,
        metrics.last_inference_ms,
        metrics.skipped_cycles
    );
    match partial_gap {
        Some(gap) => eprintln!("acceptance: mean gap between partials {gap:.2} s ({} gaps)", gaps.len()),
        None => eprintln!("acceptance: fewer than 2 partials; segments closed faster than the 1 s interval under a fast feed"),
    }
    eprintln!(
        "acceptance: CER {:.2}%  CER-kana {:.2}%  results {}",
        cer * 100.0,
        cer_kana * 100.0,
        out.display()
    );
    eprintln!("{}", String::from_utf8_lossy(&scored.stdout));
    for (start, end, speaker, text) in finals.iter().take(8) {
        eprintln!(
            "  [{:.2}-{:.2}] {} {}",
            start.as_secs_f64(),
            end.as_secs_f64(),
            speaker.as_deref().unwrap_or("-"),
            text
        );
    }

    assert!(!finals.is_empty(), "no final captions");
    assert!(finals.len() >= 8, "expected VAD segments, got {}", finals.len());
    assert!(finals.last().unwrap().1 > Duration::from_secs(240), "finals do not cover the 5 min file");
    assert!(finals.iter().any(|(_, _, _, text)| has_kana(text)), "no Japanese kana in the finals");
    assert!(
        finals.iter().any(|(_, _, speaker, _)| speaker.as_deref().is_some_and(is_speaker_label)),
        "no speaker labels"
    );
    // The stand-alone VAD-segment bench scored Parakeet-ja CTC at about 15.9% CER.
    assert!(cer < 0.22, "CER {:.2}% is outside the VAD-segment range (bench ≈ 15.9%)", cer * 100.0);
}
