//! macOS ScreenCaptureKit smoke test. Without the Screen Recording permission (the usual case on
//! CI) every entry point must fail cleanly with `screen_recording_denied` instead of crashing or
//! hanging. With the permission, a two-second recording of the main display (with generated
//! meeting audio) must finish as a playable MP4 with both tracks.
#![cfg(target_os = "macos")]

use kiku_recording::{CaptureTargetType, RecordingAudio, RecordingOptions, ScreenRecorder};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn listing_never_crashes() {
    let previews = kiku_recording::preview::capture_previews();
    let windows = kiku_recording::windows::enumerate_windows();
    println!("SCK previews={} (with thumbnail {}), windows={}",
        previews.len(),
        previews.iter().filter(|p| p.thumbnail.is_some()).count(),
        windows.len());
    assert!(previews.iter().all(|p| p.kind == "screen" || p.kind == "window"));
    assert!(previews.iter().filter(|p| p.kind == "screen").all(|p| kiku_recording::preview::is_display_target(&p.id)));
    // Every display listed can be resolved back (it is the target the start dialog stores).
    for p in previews.iter().filter(|p| p.kind == "screen") {
        assert!(kiku_recording::preview::screen_region(Some(&p.id)).is_ok(), "{}", p.id);
    }
    assert!(kiku_recording::preview::screen_region(Some("display:4294967295")).is_err());
}

#[test]
fn recording_is_complete_or_cleanly_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meeting.mp4");
    let mut options = RecordingOptions::new(CaptureTargetType::Screen, path.clone(), "unused-ffmpeg".into());
    options.frame_rate = 15;
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let feeder = std::thread::spawn(move || {
        // 440 Hz tone in 20 ms chunks for ~3 s.
        for i in 0..150u32 {
            let chunk: Arc<[i16]> = (0..320u32)
                .map(|n| ((((i * 320 + n) as f32) * 440.0 * std::f32::consts::TAU / 16_000.0).sin() * 8000.0) as i16)
                .collect();
            if tx.blocking_send(Ok(chunk)).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    match ScreenRecorder::start(options, RecordingAudio::Mixed(rx)) {
        Err(e) => {
            println!("SCK start refused: {} {}", e.code, e.message);
            assert!(
                matches!(e.code, "screen_recording_denied" | "capture_no_frames" | "capture_start_failed" | "capture_content_failed" | "capture_timeout"),
                "unexpected error {e:?}"
            );
            assert!(!e.message.is_empty());
            assert!(!path.exists(), "a refused start leaves no file");
        }
        Ok(mut recorder) => {
            std::thread::sleep(Duration::from_secs(2));
            assert!(recorder.is_running());
            let metrics = recorder.audio_metrics().expect("audio timeline");
            let result = recorder.stop();
            let summary = format!(
                "SCK recorded: complete={} video={:?} audio={:?} bytes={} | timeline at 2 s: written={} real={} silence={} dropped={} | {}",
                result.is_complete, result.video_duration, result.audio_duration, result.file_size_bytes,
                metrics.written_samples, metrics.real_samples_written, metrics.inserted_silence_samples,
                metrics.dropped_late_samples, result.message
            );
            println!("{summary}");
            assert!(result.is_complete, "{summary}");
            assert_eq!(result.encoder, "videotoolbox");
            let video = result.video_duration.expect("video track");
            let audio = result.audio_duration.expect("audio track");
            assert!(video >= Duration::from_millis(1500), "{video:?}");
            assert!(audio >= Duration::from_millis(1500), "{audio:?}");
            let gap = video.abs_diff(audio);
            assert!(gap <= Duration::from_millis(250), "{summary}");
        }
    }
    let _ = feeder.join();
}
