//! The ort hotword path against the real model, next to sherpa-onnx in one process.
//! Skipped unless `KIKU_SHERPA_REAL=1`. Needs `tools/sherpa-onnx` and:
//!
//! * `KIKU_CTC_MODEL_DIR` — the sherpa Parakeet CTC ja export (`model.int8.onnx`, `tokens.txt`);
//!   default `asr-bench/parakeet/models/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8`;
//! * `KIKU_VAD_MODEL` — `silero_vad.onnx`; default `asr-bench/common/silero_vad.onnx`;
//! * `KIKU_WAV_5MIN` — the 136_5min podcast clip; default `asr-bench/data/136_5min.wav`.
//!
//! Run with `-- --nocapture` to see the texts and timings.

use kiku_ctc::{HotwordCtcConfig, HotwordCtcRecognizer};
use kiku_sherpa::{CtcModelConfig, CtcRecognizer, SherpaRuntime, SileroVad, VadConfig};
use kiku_speech::VoiceActivityDetector;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn enabled() -> bool {
    std::env::var("KIKU_SHERPA_REAL").is_ok_and(|v| v == "1")
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap()
}

fn path_or(var: &str, rel: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| repo().join("asr-bench").join(rel))
}

fn wav(path: &Path, from: f64, to: f64) -> Vec<f32> {
    let bytes = std::fs::read(path).unwrap();
    let mut pos = 12;
    let data = loop {
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if &bytes[pos..pos + 4] == b"data" {
            break &bytes[pos + 8..(pos + 8 + len).min(bytes.len())];
        }
        pos += 8 + len + (len & 1);
    };
    let pcm: Vec<i16> = data.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
    let (a, b) = ((from * 16_000.0) as usize, ((to * 16_000.0) as usize).min(pcm.len()));
    kiku_speech::i16_to_f32(&pcm[a..b])
}

const PODCAST_TERMS: &[&str] = &[
    "今井智章", "エグジット", "GitHub", "マックアドレス", "CVS", "ライト", "バリバリ", "ポインター", "ヘッダー",
    "DNA", "深掘りFM", "コピーペースト",
];

#[test]
fn hotwords_bias_the_real_model_beside_sherpa() {
    if !enabled() {
        eprintln!("KIKU_SHERPA_REAL is not 1; skipping the real hotword CTC test");
        return;
    }
    let model_dir = path_or("KIKU_CTC_MODEL_DIR", "parakeet/models/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8");
    let clip = path_or("KIKU_WAV_5MIN", "data/136_5min.wav");
    let vad_model = path_or("KIKU_VAD_MODEL", "common/silero_vad.onnx");
    let (model, tokens) = (model_dir.join("model.int8.onnx"), model_dir.join("tokens.txt"));

    // sherpa first (VAD / speaker side), then ort on the very same onnxruntime file
    let rt = SherpaRuntime::load(&SherpaRuntime::default_dir(&repo())).expect("sherpa runtime");
    let onnxruntime = rt.onnxruntime_path().expect("onnxruntime next to sherpa").to_path_buf();
    let t = Instant::now();
    let ort = HotwordCtcRecognizer::new(&HotwordCtcConfig::new(model.clone(), tokens.clone(), onnxruntime, 4))
        .expect("ort recognizer");
    eprintln!("ort model load {:?}", t.elapsed());

    // segment 1 of the bench: "今井智章と申します"
    let seg1 = wav(&clip, 16.486, 17.996);
    let plain = ort.transcribe(&seg1).unwrap();
    assert!(!ort.has_hotwords());
    assert!(ort.set_hotwords(PODCAST_TERMS) > 0);
    let biased = ort.transcribe(&seg1).unwrap();
    eprintln!("greedy: {plain}\nbiased: {biased}");
    assert!(plain.contains("今井"), "{plain}");
    assert!(biased.contains("今井智章"), "{biased}");

    // sherpa keeps working in the same process (shared onnxruntime): VAD and its own CTC
    let mut vad = SileroVad::new(
        &rt,
        &VadConfig { model: vad_model, threshold: 0.5, min_silence_ms: 500, min_speech_ms: 250, max_speech_seconds: 15.0, num_threads: 1 },
    )
    .expect("vad");
    let speech = wav(&clip, 0.0, 20.0);
    vad.accept(&speech);
    vad.flush();
    let mut segments = 0;
    while vad.pop().is_some() {
        segments += 1;
    }
    assert!(segments >= 1);

    let sherpa = CtcRecognizer::new(&rt, &CtcModelConfig { model, tokens, num_threads: 4 }).expect("sherpa ctc");
    let seg0 = wav(&clip, 0.358, 15.772);
    ort.set_hotwords::<&str>(&[]);
    let (a, b) = (sherpa.transcribe(&seg0).unwrap(), ort.transcribe(&seg0).unwrap());
    eprintln!("sherpa: {a}\nort:    {b}");
    // The int8 model flips near-ties on tiny input differences; the texts agree closely, not exactly.
    let common = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    assert!(common >= 20 && b.chars().count().abs_diff(a.chars().count()) <= 6, "{a}\n{b}");

    // timings on the 15 s segment (best of 3), for the docs
    let best = |f: &dyn Fn()| {
        (0..3)
            .map(|_| {
                let t = Instant::now();
                f();
                t.elapsed()
            })
            .min()
            .unwrap()
    };
    let t_sherpa = best(&|| drop(sherpa.transcribe(&seg0)));
    let t_greedy = best(&|| drop(ort.transcribe(&seg0)));
    ort.set_hotwords(PODCAST_TERMS);
    let t_beam = best(&|| drop(ort.transcribe(&seg0)));
    eprintln!("15 s segment: sherpa greedy {t_sherpa:?}, ort greedy {t_greedy:?}, ort hotword beam {t_beam:?}");
}
