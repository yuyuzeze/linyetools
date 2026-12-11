//! End-to-end with the repository's tools/ffmpeg. Gated: set KIKU_REAL_FFMPEG=1.

#![cfg(windows)]

use kiku_recording::{probe, resolve, CaptureTargetType, RecordingAudio, RecordingOptions, ScreenRecorder};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn enabled() -> bool {
    std::env::var("KIKU_REAL_FFMPEG").is_ok_and(|v| v == "1")
}

#[test]
fn records_screen_with_mixed_audio_and_validates() {
    if !enabled() {
        return;
    }
    let r = resolve(None, Path::new(env!("CARGO_MANIFEST_DIR")));
    let ffmpeg = r.ffmpeg.expect("tools/ffmpeg/ffmpeg.exe");
    let caps = probe::probe_capabilities(&ffmpeg);
    assert_ne!(caps.version, "unknown");

    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("录制 test.mp4");
    let mut o = RecordingOptions::new(CaptureTargetType::Screen, out.clone(), ffmpeg);
    o.encoder = caps.preferred_encoder().into();

    // A fake meeting mix: a 440 Hz tone fed in 20 ms chunks.
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let feeder = std::thread::spawn(move || {
        let mut n = 0u64;
        for _ in 0..150 {
            let chunk: Vec<i16> = (0..320)
                .map(|_| {
                    n += 1;
                    ((n as f64 * 440.0 * std::f64::consts::TAU / 16000.0).sin() * 8000.0) as i16
                })
                .collect();
            if tx.blocking_send(Ok(Arc::from(chunk))).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });

    let rec = ScreenRecorder::start(o, RecordingAudio::Mixed(rx)).expect("start");
    std::thread::sleep(Duration::from_secs(3));
    let m = rec.audio_metrics().unwrap();
    assert!(m.real_samples_written > 0, "{m:?}");
    let result = rec.stop();
    feeder.join().unwrap();

    assert!(result.is_complete, "{result:?}");
    assert!(result.file_size_bytes > 0);
    let p = probe::ffprobe(&resolve(None, Path::new(env!("CARGO_MANIFEST_DIR"))).ffprobe.unwrap(), &out).unwrap();
    assert!(p.has_video() && p.has_audio(), "{p:?}");
    let (v, a) = (result.video_duration.unwrap().as_secs_f64(), result.audio_duration.unwrap().as_secs_f64());
    // Audio covers the recording clock (~3 s); the video may run on through the shutdown sequence
    // (a short tail after the audio ends), never shorter.
    assert!(a > 2.7 && a < 3.6, "audio {a}");
    assert!(v + 0.2 >= a, "video {v} vs audio {a}");
}
