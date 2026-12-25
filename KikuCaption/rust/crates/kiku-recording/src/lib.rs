//! Screen recording. Windows: FFmpeg (gdigrab) captures the desktop or one window, and the meeting
//! audio is streamed to it as raw 16 kHz PCM over a named pipe only the current user can open.
//! macOS: ScreenCaptureKit captures one display or one window and AVAssetWriter writes H.264
//! (VideoToolbox) + AAC, all system frameworks (no FFmpeg). On both, the audio track is driven by
//! a monotonic clock (real PCM when available, digital silence otherwise) so it never drifts from
//! the video.

pub mod args;
pub mod capture_plan;
pub mod job;
#[cfg(target_os = "macos")]
mod mac;
pub mod mp4;
#[cfg(windows)]
pub mod pipe;
pub mod preview;
pub mod probe;
pub mod process;
#[cfg(windows)]
pub mod recorder;
pub mod resolve;
pub mod source;
pub mod timeline;
pub mod windows;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[cfg(windows)]
pub use recorder::ScreenRecorder;
#[cfg(target_os = "macos")]
pub use mac::recorder::ScreenRecorder;
#[cfg(not(any(windows, target_os = "macos")))]
mod recorder_stub;
#[cfg(not(any(windows, target_os = "macos")))]
pub use recorder_stub::ScreenRecorder;
pub use source::{RecorderState, RecordingAudio};
pub use resolve::{FFmpegResolution, resolve};
pub use timeline::{AudioTimeline, AudioTimelineMetrics};

/// Recording needs no external tool here: macOS records with ScreenCaptureKit + AVAssetWriter.
/// Windows needs FFmpeg (see [`resolve`]).
pub const USES_SYSTEM_RECORDER: bool = cfg!(target_os = "macos");

/// macOS: the Screen Recording permission is granted (checked without prompting). Elsewhere no
/// such permission exists and this is always true.
pub fn screen_capture_allowed() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::screen_capture_allowed()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// macOS: like [`screen_capture_allowed`], but when not granted asks macOS to show its consent
/// prompt (the first time only; it does not wait for the answer). Elsewhere always true.
pub fn request_screen_capture() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::require_screen_capture().is_ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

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
    /// FFmpeg executable (Windows only; macOS records with system frameworks and ignores it).
    pub ffmpeg_path: PathBuf,
    pub frame_rate: u32,
    /// Effective H.264 encoder: on Windows resolved by the capability probe (`h264_qsv` or
    /// `libx264`); on macOS always [`capture_plan::MAC_ENCODER`].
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

/// Outcome of a recording. `is_complete` is true only when the recorder ended cleanly (FFmpeg exit,
/// or AVAssetWriter finished) and the file is a playable MP4 — never claimed for a broken file.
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
