//! Screen recording: FFmpeg (gdigrab) captures the desktop or one window, and the meeting audio is
//! streamed to it as raw 16 kHz PCM over a named pipe only the current user can open. The audio
//! track is driven by a monotonic clock (real PCM when available, digital silence otherwise) so it
//! never drifts from the video.

pub mod args;
pub mod job;
pub mod mp4;
#[cfg(windows)]
pub mod pipe;
pub mod preview;
pub mod probe;
pub mod process;
#[cfg(windows)]
pub mod recorder;
pub mod resolve;
pub mod timeline;
pub mod windows;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[cfg(windows)]
pub use recorder::{RecorderState, RecordingAudio, ScreenRecorder};
#[cfg(not(windows))]
mod recorder_stub;
#[cfg(not(windows))]
pub use recorder_stub::{RecorderState, RecordingAudio, ScreenRecorder};
pub use resolve::{FFmpegResolution, resolve};
pub use timeline::{AudioTimeline, AudioTimelineMetrics};

/// A recording failure with a stable code (used by the UI and diagnostics) and a Chinese message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct RecordingError {
    pub code: &'static str,
    pub message: String,
}

impl RecordingError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CaptureTargetType {
    #[default]
    Screen,
    Window,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingOptions {
    pub capture_type: CaptureTargetType,
    /// Window title to capture (required for [`CaptureTargetType::Window`]).
    /// For a screen, a `display:` monitor id (see [`preview::screen_region`]); empty means the whole desktop.
    pub target_title: Option<String>,
    /// One monitor, in virtual-screen pixels. `None` captures the whole desktop.
    pub region: Option<preview::CaptureRegion>,
    pub output_path: PathBuf,
    pub ffmpeg_path: PathBuf,
    pub frame_rate: u32,
    /// Effective H.264 encoder (resolved by the capability probe): `h264_qsv` or `libx264`.
    pub encoder: String,
    pub include_system_audio: bool,
    pub audio_sample_rate: u32,
    pub audio_channels: u32,
}

impl RecordingOptions {
    pub fn new(
        capture_type: CaptureTargetType,
        output_path: PathBuf,
        ffmpeg_path: PathBuf,
    ) -> Self {
        Self {
            capture_type,
            target_title: None,
            region: None,
            output_path,
            ffmpeg_path,
            frame_rate: 15,
            encoder: "libx264".into(),
            include_system_audio: true,
            audio_sample_rate: 16_000,
            audio_channels: 1,
        }
    }
}

/// Outcome of a recording. `is_complete` is true only when FFmpeg ended cleanly and the file is a
/// playable MP4 — never claimed for a broken file.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordingResult {
    pub output_path: PathBuf,
    pub is_complete: bool,
    pub encoder: String,
    pub exit_code: Option<i32>,
    pub file_size_bytes: u64,
    pub video_duration: Option<Duration>,
    pub audio_duration: Option<Duration>,
    pub message: String,
}
