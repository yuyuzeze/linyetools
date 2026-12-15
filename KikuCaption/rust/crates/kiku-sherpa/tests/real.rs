//! Tests against the real sherpa-onnx runtime and models. Skipped unless `KIKU_SHERPA_REAL=1`.
//! Needs `tools/sherpa-onnx` (scripts/fetch-sherpa-onnx.sh) and the dev assets in `asr-bench/`:
//! the Parakeet CTC ja model, `common/silero_vad.onnx`, `speaker/3dspeaker_..._common.onnx`,
//! `data/136_5min.wav`, `data/en_5min.wav` and `data/zh_meeting_5min.wav`
//! (`asr-bench/multilang/README.md`). The English and Chinese models are read from
//! `KIKU_MODEL_DIR` in the app's catalog layout (`<app>/models/sherpa`); those tests are skipped
//! when it is not set. Run with `-- --nocapture` to see timings.

use kiku_sherpa::{
    CtcModelConfig, CtcRecognizer, OfflineModel, OfflineModelConfig, OfflineRecognizer, SHERPA_ONNX_VERSION, SherpaRuntime,
    SileroVad, SpeakerEmbedder, SpeakerEmbedderConfig, VadConfig, cosine_similarity,
};
use kiku_speech::{OfflineTranscriber, SpeechSegment, VoiceActivityDetector};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const SR: usize = 16_000;

fn enabled() -> bool {
    std::env::var("KIKU_SHERPA_REAL").is_ok_and(|v| v == "1")
}

/// The KikuCaption checkout (`KIKU_SHERPA_REPO` overrides it, e.g. when building a copy of the crate).
fn repo() -> PathBuf {
    match std::env::var_os("KIKU_SHERPA_REPO") {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap(),
    }
}

fn bench(rel: &str) -> PathBuf {
    repo().join("asr-bench").join(rel)
}

fn runtime() -> Arc<SherpaRuntime> {
    static RT: OnceLock<Arc<SherpaRuntime>> = OnceLock::new();
    RT.get_or_init(|| {
        let t = Instant::now();
        let rt =
            SherpaRuntime::load(&SherpaRuntime::default_dir(&repo())).expect("load sherpa-onnx");
        eprintln!(
            "runtime load: {:?} (sherpa-onnx {}, onnxruntime {})",
            t.elapsed(),
            rt.version(),
            rt.onnxruntime_version()
        );
        rt
    })
    .clone()
}

/// Reads a 16-bit mono PCM WAV as floats, optionally only `[from, to)` seconds.
fn wav(rel: &str, from: f64, to: f64) -> Vec<f32> {
    let bytes = std::fs::read(bench(rel)).unwrap();
    let mut pos = 12;
    let data = loop {
        let id = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if id == b"data" {
            break &bytes[pos + 8..(pos + 8 + len).min(bytes.len())];
        }
        pos += 8 + len + (len & 1);
    };
    let pcm: Vec<i16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    let a = ((from * SR as f64) as usize).min(pcm.len());
    let b = ((to * SR as f64) as usize).min(pcm.len());
    kiku_speech::i16_to_f32(&pcm[a..b])
}

fn parakeet() -> CtcModelConfig {
    let dir = bench("parakeet/models/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8");
    CtcModelConfig {
        model: dir.join("model.int8.onnx"),
        tokens: dir.join("tokens.txt"),
        num_threads: 4,
    }
}

fn vad_config() -> VadConfig {
    VadConfig {
        model: bench("common/silero_vad.onnx"),
        threshold: 0.5,
        min_silence_ms: 500,
        min_speech_ms: 250,
        max_speech_seconds: 15.0,
        num_threads: 1,
    }
}

fn speaker_model() -> SpeakerEmbedderConfig {
    SpeakerEmbedderConfig {
        model: bench("speaker/3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx"),
        num_threads: 4,
    }
}

macro_rules! skip_unless_real {
    () => {
        if !enabled() {
            eprintln!("skipped: set KIKU_SHERPA_REAL=1");
            return;
        }
    };
}

#[test]
fn runtime_reports_pinned_version() {
    skip_unless_real!();
    assert_eq!(runtime().version(), SHERPA_ONNX_VERSION);
}

#[test]
fn ctc_recognizes_japanese() {
    skip_unless_real!();
    let rt = runtime();
    let t = Instant::now();
    let ctc = CtcRecognizer::new(&rt, &parakeet()).unwrap();
    eprintln!("CTC model load: {:?}", t.elapsed());

    // 2-12 s: "今日はですね、今井さんをゲストにお呼びして…". (From 0 s the CTC branch keeps only
    // the opening line "深掘りFMの第136回です" — pip sherpa-onnx 2.0.4 gives the same output.)
    let audio = wav("data/136_5min.wav", 2.0, 12.0);
    let t = Instant::now();
    let text = ctc.transcribe(&audio).unwrap();
    let took = t.elapsed();
    eprintln!(
        "CTC 10 s: {took:?}, RTF {:.3}: {text}",
        took.as_secs_f64() / 10.0
    );
    assert!(text.contains("今井") || text.contains("ゲスト"), "{text}");
    assert_eq!(
        text, "今日はですね今井さんをゲストにお呼びして収録していきたいと思います。",
        "same as pip sherpa-onnx"
    );

    let opening = ctc
        .transcribe(&wav("data/136_5min.wav", 0.0, 10.0))
        .unwrap();
    eprintln!("CTC 0-10 s: {opening}");
    assert!(opening.contains("136"), "{opening}");

    // 0-15 s still contains the guest intro and a full next sentence (pip sherpa-onnx 2.0.4 agrees).
    let transcriber: &dyn OfflineTranscriber = &ctc;
    let fifteen = transcriber
        .transcribe(&wav("data/136_5min.wav", 0.0, 15.0))
        .unwrap();
    eprintln!("CTC 0-15 s ({} chars): {fifteen}", fifteen.chars().count());
    assert!(
        fifteen.contains("今井") || fifteen.contains("ゲスト"),
        "{fifteen}"
    );
    assert!(fifteen.chars().count() > 50, "{fifteen}");

    // RTF on 4 threads. This export collapses past ~25 s (pip returns the same short string);
    // the pipeline never sends more than its 20 s max wait.
    let audio = wav("data/136_5min.wav", 0.0, 30.0);
    let t = Instant::now();
    let text = transcriber.transcribe(&audio).unwrap();
    let took = t.elapsed();
    eprintln!(
        "CTC 30 s: {took:?}, RTF {:.3}, {} chars: {text}",
        took.as_secs_f64() / 30.0,
        text.chars().count()
    );
    assert!(!text.is_empty());
    assert_eq!(ctc.transcribe(&[]).unwrap(), "");
}

#[test]
fn ctc_decodes_concurrently_from_two_threads() {
    skip_unless_real!();
    let ctc = Arc::new(CtcRecognizer::new(&runtime(), &parakeet()).unwrap());
    let audio = Arc::new(wav("data/136_5min.wav", 2.0, 12.0));
    let expected = ctc.transcribe(&audio).unwrap();
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let (ctc, audio) = (ctc.clone(), audio.clone());
            std::thread::spawn(move || ctc.transcribe(&audio).unwrap())
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap(), expected);
    }
}

/// `<KIKU_MODEL_DIR>/<install dir>` (the catalog layout), or `None` to skip.
fn catalog_model(install_dir: &str) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("KIKU_MODEL_DIR")?).join(install_dir);
    if dir.is_dir() {
        Some(dir)
    } else {
        eprintln!("skipped: {} not found", dir.display());
        None
    }
}

fn parakeet_en(dir: &Path, hotwords: bool) -> OfflineModelConfig {
    let mut cfg = OfflineModelConfig::new(
        OfflineModel::NemoTransducer {
            encoder: dir.join("encoder.int8.onnx"),
            decoder: dir.join("decoder.int8.onnx"),
            joiner: dir.join("joiner.int8.onnx"),
        },
        dir.join("tokens.txt"),
        4,
    );
    cfg.hotwords = hotwords;
    cfg.bpe_vocab = Some(dir.join("bpe.vocab"));
    cfg
}

fn xasr_zh(dir: &Path, hotwords: bool) -> OfflineModelConfig {
    let mut cfg = OfflineModelConfig::new(
        OfflineModel::Transducer {
            encoder: dir.join("encoder.int8.onnx"),
            decoder: dir.join("decoder.onnx"),
            joiner: dir.join("joiner.int8.onnx"),
        },
        dir.join("tokens.txt"),
        4,
    );
    cfg.hotwords = hotwords;
    cfg
}

#[test]
fn parakeet_v3_recognizes_english_and_decodes_hotwords() {
    skip_unless_real!();
    let Some(dir) = catalog_model("parakeet-tdt-0.6b-v3-int8") else { return };
    let rt = runtime();
    let t = Instant::now();
    let greedy = OfflineRecognizer::new(&rt, &parakeet_en(&dir, false)).unwrap();
    eprintln!("Parakeet v3 load: {:?}", t.elapsed());
    assert!(!greedy.uses_hotwords());
    assert_eq!(greedy.set_hotwords(&["Soyuz"]), 0, "a greedy recognizer ignores hotwords");
    // 0-17 s: the show's opening line (asr-bench/data/en_reference_5min.txt).
    let intro = wav("data/en_5min.wav", 0.0, 17.0);
    let t = Instant::now();
    let text = greedy.transcribe(&intro).unwrap();
    eprintln!("v3 greedy 17 s: {:?}: {text}", t.elapsed());
    assert!(text.contains("podcast") && text.contains("NASA"), "{text}");
    assert!(text.starts_with("Houston"), "punctuation and casing: {text}");

    // 53.2-71.9 s: "...at the Brigham and Women's Hospital..."; without hotwords v3 writes "Bringham".
    let hospital = wav("data/en_5min.wav", 53.2, 71.9);
    let beam = OfflineRecognizer::new(&rt, &parakeet_en(&dir, true)).unwrap();
    assert!(beam.uses_hotwords());
    let unbiased = beam.transcribe(&hospital).unwrap();
    // "空间站" has characters no English piece covers: skipped, so the rest still applies.
    let sequences = beam.set_hotwords(&["Brigham", "Dana Farber :2.0", "Kubernetes", "空间站"]);
    assert_eq!(sequences, 3);
    let t = Instant::now();
    let biased = beam.transcribe(&hospital).unwrap();
    eprintln!("v3 beam: {unbiased}\nv3 beam + hotwords ({:?}): {biased}", t.elapsed());
    assert!(biased.contains("Brigham and Women"), "{biased}");
    assert!(!biased.contains("Kubernetes"), "an unrelated hotword is not inserted: {biased}");
    assert!(biased.contains("Cancer Institute in Boston"), "the rest of the segment is kept: {biased}");
    beam.set_hotwords::<&str>(&[]);
    assert_eq!(beam.transcribe(&hospital).unwrap(), unbiased, "clearing the list restores plain beam search");
    assert_eq!(beam.transcribe(&[]).unwrap(), "");
}

#[test]
fn xasr_recognizes_chinese_with_punctuation_and_decodes_hotwords() {
    skip_unless_real!();
    let Some(dir) = catalog_model("x-asr-zh-en-punct-int8") else { return };
    let rt = runtime();
    let t = Instant::now();
    let greedy = OfflineRecognizer::new(&rt, &xasr_zh(&dir, false)).unwrap();
    eprintln!("X-ASR load: {:?}", t.elapsed());
    // AISHELL-4 meeting clip, first segment: "其实有好多的老年人，他们是……出门儿是特别不方便的".
    let audio = wav("data/zh_meeting_5min.wav", 0.0, 14.0);
    let t = Instant::now();
    let text = greedy.transcribe(&audio).unwrap();
    eprintln!("X-ASR greedy 14 s: {:?}: {text}", t.elapsed());
    assert!(text.contains("老年人") && text.contains("不方便"), "{text}");
    assert!(text.contains('，') || text.contains('。'), "punctuation: {text}");

    let beam = OfflineRecognizer::new(&rt, &xasr_zh(&dir, true)).unwrap();
    let sequences = beam.set_hotwords(&["老年人", "订菜 :2.0", "量子纠缠"]);
    assert_eq!(sequences, 3, "one sequence per Chinese term (▁-marked characters)");
    let biased = beam.transcribe(&audio).unwrap();
    eprintln!("X-ASR beam + hotwords: {biased}");
    assert!(biased.contains("老年人"), "{biased}");
    assert!(!biased.contains("量子纠缠"), "{biased}");
}

#[test]
fn missing_model_is_reported() {
    skip_unless_real!();
    let cfg = CtcModelConfig {
        model: bench("nope.onnx"),
        ..parakeet()
    };
    let err = CtcRecognizer::new(&runtime(), &cfg).err().unwrap();
    assert_eq!(err.code(), "model_not_found");
}

fn run_vad(vad: &mut SileroVad, audio: &[f32], chunk: usize) -> Vec<SpeechSegment> {
    let mut segments = Vec::new();
    for piece in audio.chunks(chunk) {
        vad.accept(piece);
        while let Some(s) = vad.pop() {
            segments.push(s);
        }
    }
    vad.flush();
    while let Some(s) = vad.pop() {
        segments.push(s);
    }
    segments
}

#[test]
fn vad_finds_ordered_segments() {
    skip_unless_real!();
    let t = Instant::now();
    let mut vad = SileroVad::new(&runtime(), &vad_config()).unwrap();
    eprintln!("VAD load: {:?}", t.elapsed());
    let audio = wav("data/136_5min.wav", 0.0, 60.0);
    let t = Instant::now();
    let segments = run_vad(&mut vad, &audio, SR / 10);
    eprintln!("VAD 60 s: {:?}", t.elapsed());
    for s in &segments {
        eprintln!(
            "  {:7.3} .. {:7.3}",
            s.start.as_secs_f64(),
            s.end().as_secs_f64()
        );
    }
    assert!(segments.len() >= 4, "{} segments", segments.len());
    assert_eq!(vad.samples_fed(), audio.len() as u64);
    for pair in segments.windows(2) {
        assert!(pair[1].start > pair[0].start);
        assert!(
            pair[1].start + Duration::from_millis(600) >= pair[0].end(),
            "overlap"
        );
    }
    for s in &segments {
        assert!(s.end() <= Duration::from_secs(60) + Duration::from_millis(50));
        assert!(
            s.samples.len() >= SR / 4 && s.samples.len() <= SR * 16,
            "length {}",
            s.samples.len()
        );
    }
    // The first speech starts within the first second (asr-bench reference: 0.358 s).
    assert!(segments[0].start < Duration::from_secs(1));
    assert!(!vad.is_speech());

    // Feeding in large chunks gives the same segmentation (accept() works window by window).
    let mut vad2 = SileroVad::new(&runtime(), &vad_config()).unwrap();
    let again = run_vad(&mut vad2, &audio, SR * 7);
    assert_eq!(
        again.iter().map(|s| s.start).collect::<Vec<_>>(),
        segments.iter().map(|s| s.start).collect::<Vec<_>>()
    );

    // Three minutes is well past the 60 s circular buffer. Segment starts stay absolute
    // (sherpa's head/tail are int64 and are not reset), so speech late in the file is not
    // reported near t = 0.
    let mut vad_long = SileroVad::new(&runtime(), &vad_config()).unwrap();
    let long = wav("data/136_5min.wav", 0.0, 180.0);
    let t = Instant::now();
    let long_segments = run_vad(&mut vad_long, &long, SR);
    let last = long_segments
        .last()
        .map(|s| s.start.as_secs_f64())
        .unwrap_or(0.0);
    let longest = long_segments
        .iter()
        .map(|s| s.samples.len())
        .max()
        .unwrap_or(0);
    eprintln!(
        "VAD 180 s: {:?}, {} segments, last start {last:.3}, longest {:.2} s",
        t.elapsed(),
        long_segments.len(),
        longest as f64 / SR as f64
    );
    assert!(
        long_segments.len() > segments.len(),
        "longer audio yields more segments"
    );
    assert!(
        long_segments
            .iter()
            .any(|s| s.start > Duration::from_secs(90)),
        "start stayed absolute past the buffer: last {last:.3}"
    );
    assert_eq!(vad_long.samples_fed(), long.len() as u64);
    let fully_inside = |segs: &[SpeechSegment]| {
        segs.iter()
            .filter(|s| s.end() < Duration::from_secs(55))
            .map(|s| s.start)
            .collect::<Vec<_>>()
    };
    assert_eq!(fully_inside(&long_segments), fully_inside(&segments));
    for pair in long_segments.windows(2) {
        assert!(pair[1].start > pair[0].start);
        assert!(
            pair[1].start + Duration::from_millis(600) >= pair[0].end(),
            "overlap"
        );
    }
    for s in &long_segments {
        assert!(s.end() <= Duration::from_secs(180) + Duration::from_millis(50));
        // max_speech_duration only raises the threshold; a returned segment cannot exceed the
        // 60 s circular buffer the samples were copied from.
        assert!(s.samples.len() <= SR * 60, "length {}", s.samples.len());
        assert!(s.samples.len() >= SR / 4, "length {}", s.samples.len());
    }
}

#[test]
fn speaker_embeddings_separate_host_and_guest() {
    skip_unless_real!();
    let t = Instant::now();
    let embedder = SpeakerEmbedder::new(&runtime(), &speaker_model()).unwrap();
    eprintln!(
        "speaker model load: {:?}, dim {}",
        t.elapsed(),
        embedder.dim()
    );
    assert_eq!(embedder.dim(), 192);

    // en_5min.wav: the host Dane reads the intro alone until ~77 s; the guest Chris answers at
    // 126.6-136.1 s and 137-150.8 s (asr-bench/data/segments_en.json + en_reference_5min.txt).
    let trait_obj: &dyn kiku_speech::SpeakerEmbedder = &embedder;
    let t = Instant::now();
    let dane_a = trait_obj
        .embed(&wav("data/en_5min.wav", 25.0, 33.0))
        .unwrap();
    eprintln!("embedding of 8 s: {:?}", t.elapsed());
    let dane_b = embedder
        .embed(&wav("data/en_5min.wav", 36.0, 50.0))
        .unwrap();
    let chris_a = embedder
        .embed(&wav("data/en_5min.wav", 127.0, 135.0))
        .unwrap();
    let chris_b = embedder
        .embed(&wav("data/en_5min.wav", 138.0, 150.0))
        .unwrap();

    let same_dane = cosine_similarity(&dane_a, &dane_b);
    let same_chris = cosine_similarity(&chris_a, &chris_b);
    let diff = [
        cosine_similarity(&dane_a, &chris_a),
        cosine_similarity(&dane_a, &chris_b),
        cosine_similarity(&dane_b, &chris_a),
        cosine_similarity(&dane_b, &chris_b),
    ];
    eprintln!("same speaker: dane {same_dane:.3}, chris {same_chris:.3}; different: {diff:.3?}");
    let max_diff = diff.iter().copied().fold(f32::MIN, f32::max);
    assert!(
        same_dane.min(same_chris) > max_diff + 0.15,
        "same {same_dane}/{same_chris} vs diff {max_diff}"
    );
    assert!(same_dane > 0.7 && same_chris > 0.7);

    // Too short / silent input fails instead of returning NaNs.
    assert_eq!(embedder.embed(&[]).unwrap_err().code(), "embedding_failed");
    assert_eq!(
        embedder.embed(&[0.0; 100]).unwrap_err().code(),
        "embedding_failed"
    );
}
