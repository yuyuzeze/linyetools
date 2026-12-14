//! Real local transcription of the first 30 s of the Japanese bench clip.
//! Skipped unless `KIKU_SHERPA_REAL=1`. Needs `tools/sherpa-onnx` and the asr-bench assets.

use kiku_speech::correction::write_test_wav;
use kiku_speech::read_pcm16_mono;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

fn enabled() -> bool {
    std::env::var("KIKU_SHERPA_REAL").is_ok_and(|v| v == "1")
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

/// `kiku-cli` built beside this test. `CARGO_BIN_EXE_*` is not set for this
/// target, so walk up from the test executable until the binary appears
/// (`target/debug/kiku-cli.exe`, including when the harness lives under `build/`).
fn cli_exe() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_kiku_cli") {
        return PathBuf::from(path);
    }
    let name = if cfg!(windows) {
        "kiku-cli.exe"
    } else {
        "kiku-cli"
    };
    let mut dir = std::env::current_exe().expect("current_exe");
    for _ in 0..8 {
        dir.pop();
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!(
        "kiku-cli binary not found above {}",
        std::env::current_exe().expect("current_exe").display()
    );
}

#[test]
fn transcribe_local_on_the_first_30_seconds() {
    let cli = cli_exe();
    if !enabled() {
        eprintln!("skipped: set KIKU_SHERPA_REAL=1 ({})", cli.display());
        return;
    }
    let root = repo();
    let src = root.join("asr-bench/data/136_5min.wav");
    let pcm = read_pcm16_mono(&src).unwrap_or_else(|e| panic!("read {}: {e}", src.display()));
    let samples = (16_000 * 30).min(pcm.len());
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("clip30.wav");
    write_test_wav(&wav, &pcm[..samples]).unwrap();

    let model_dir =
        root.join("asr-bench/parakeet/models/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-int8");
    let started = Instant::now();
    let output = Command::new(&cli)
        .arg("transcribe")
        .arg(&wav)
        .args(["--mode", "local", "--language", "ja", "--format", "txt"])
        .arg("--runtime-dir")
        .arg(root.join("tools/sherpa-onnx"))
        .arg("--model")
        .arg(model_dir.join("model.int8.onnx"))
        .arg("--tokens")
        .arg(model_dir.join("tokens.txt"))
        .arg("--vad")
        .arg(root.join("asr-bench/common/silero_vad.onnx"))
        .arg("--speaker-model")
        .arg(root.join("asr-bench/speaker/3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx"))
        .output()
        .expect("spawn kiku-cli");
    let elapsed = started.elapsed();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "status {:?}\nstderr:\n{stderr}\nstdout:\n{stdout}",
        output.status
    );
    assert!(stderr.contains("progress"), "{stderr}");
    assert!(stderr.contains("done"), "{stderr}");
    assert!(stdout.contains("[S"), "expected a speaker label:\n{stdout}");
    assert!(
        stdout.lines().any(|line| line.starts_with("[00:")),
        "{stdout}"
    );
    eprintln!(
        "real transcribe {:.1}s\nstderr:\n{stderr}\n--- stdout ---\n{stdout}",
        elapsed.as_secs_f64()
    );
}
