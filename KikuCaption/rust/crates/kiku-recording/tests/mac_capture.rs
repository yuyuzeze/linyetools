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
            ) + &format!(" | boxes: {}", describe_tracks(&std::fs::read(&path).unwrap_or_default()));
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

/// Diagnostic: per track the handler, `mdhd` timescale/duration, the edit list and the first and
/// last `stts` runs (count × delta), plus the `mvhd` duration.
fn describe_tracks(file: &[u8]) -> String {
    fn boxes(mut d: &[u8]) -> Vec<([u8; 4], &[u8])> {
        let mut out = Vec::new();
        while d.len() >= 8 {
            let size = u32::from_be_bytes(d[0..4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = d[4..8].try_into().unwrap();
            let (size, head) = match size {
                0 => (d.len(), 8),
                1 if d.len() >= 16 => (u64::from_be_bytes(d[8..16].try_into().unwrap()) as usize, 16),
                n => (n, 8),
            };
            if size < head || size > d.len() {
                break;
            }
            out.push((kind, &d[head..size]));
            d = &d[size..];
        }
        out
    }
    fn child<'a>(d: &'a [u8], k: &[u8; 4]) -> Option<&'a [u8]> {
        boxes(d).into_iter().find(|(kind, _)| kind == k).map(|(_, b)| b)
    }
    fn u32_at(b: &[u8], i: usize) -> u64 {
        b.get(i..i + 4).map(|x| u32::from_be_bytes(x.try_into().unwrap()) as u64).unwrap_or(0)
    }
    fn u64_at(b: &[u8], i: usize) -> u64 {
        b.get(i..i + 8).map(|x| u64::from_be_bytes(x.try_into().unwrap())).unwrap_or(0)
    }
    fn header(b: &[u8]) -> (u64, u64) {
        if b.first() == Some(&1) { (u32_at(b, 20), u64_at(b, 24)) } else { (u32_at(b, 12), u32_at(b, 16)) }
    }
    let Some(moov) = child(file, b"moov") else {
        return "no moov".into();
    };
    let mut out = String::new();
    if let Some(mvhd) = child(moov, b"mvhd") {
        out += &format!("mvhd {:?}", header(mvhd));
    }
    for (kind, trak) in boxes(moov) {
        if &kind != b"trak" {
            continue;
        }
        let Some(mdia) = child(trak, b"mdia") else { continue };
        let handler = child(mdia, b"hdlr").and_then(|h| h.get(8..12)).map(|h| String::from_utf8_lossy(h).to_string()).unwrap_or_default();
        let mdhd = child(mdia, b"mdhd").map(header).unwrap_or_default();
        let mut elst = Vec::new();
        if let Some(e) = child(trak, b"edts").and_then(|e| child(e, b"elst")) {
            let v1 = e.first() == Some(&1);
            let n = u32_at(e, 4) as usize;
            for i in 0..n.min(4) {
                elst.push(if v1 { (u64_at(e, 8 + i * 20), u64_at(e, 16 + i * 20) as i64) } else { (u32_at(e, 8 + i * 12), u32_at(e, 12 + i * 12) as u32 as i32 as i64) });
            }
        }
        let mut stts = Vec::new();
        if let Some(t) = child(mdia, b"minf").and_then(|m| child(m, b"stbl")).and_then(|s| child(s, b"stts")) {
            let n = u32_at(t, 4) as usize;
            for i in 0..n {
                if i < 3 || i + 3 >= n {
                    stts.push((u32_at(t, 8 + i * 8), u32_at(t, 12 + i * 8)));
                }
            }
            out += &format!("; {handler} mdhd {mdhd:?} elst {elst:?} stts[{n}] {stts:?}");
        }
    }
    out
}
