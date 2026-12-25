//! macOS capture on system frameworks: ScreenCaptureKit (displays, windows, thumbnails, the video
//! stream), AVAssetWriter (H.264 through VideoToolbox, AAC) and Core Graphics (display geometry,
//! the Screen Recording permission). All `unsafe` Objective-C / CoreMedia calls of this crate live
//! in this module.

pub(crate) mod content;
pub(crate) mod recorder;
mod writer;

use crate::RecordingError;
use std::sync::mpsc;
use std::time::Duration;

pub(crate) const PERMISSION_DENIED: &str = "screen_recording_denied";

/// The Screen Recording permission, without prompting.
pub(crate) fn screen_capture_allowed() -> bool {
    objc2_core_graphics::CGPreflightScreenCaptureAccess()
}

/// Checks the Screen Recording permission. Without it, asks macOS to show its consent prompt (only
/// the first time per app; later calls just return) and fails with a Chinese explanation.
pub(crate) fn require_screen_capture() -> Result<(), RecordingError> {
    if screen_capture_allowed() {
        return Ok(());
    }
    let granted = objc2_core_graphics::CGRequestScreenCaptureAccess();
    if granted {
        return Ok(());
    }
    Err(permission_error())
}

pub(crate) fn permission_error() -> RecordingError {
    RecordingError::new(
        PERMISSION_DENIED,
        "未获得“屏幕录制”权限，无法录屏。请打开 系统设置 → 隐私与安全性 → 屏幕与系统录音（旧版为“屏幕录制”），\
         允许 KikuCaption，然后退出并重新打开应用。字幕识别不受影响。",
    )
}

/// Moves a value into a completion handler's thread. Only used for retained Objective-C objects
/// handed from a ScreenCaptureKit callback to the waiting thread, which then owns them alone.
pub(crate) struct SendBox<T>(pub T);
// SAFETY: the boxed object is produced on the callback thread and consumed on the receiving thread
// only; it is never accessed from two threads at once. The ScreenCaptureKit / CoreMedia objects
// moved this way (shareable content, sample buffers, errors) are immutable once delivered.
unsafe impl<T> Send for SendBox<T> {}

/// Waits for a completion handler's result.
pub(crate) fn wait<T>(rx: &mpsc::Receiver<SendBox<T>>, timeout: Duration, what: &str) -> Result<T, RecordingError> {
    rx.recv_timeout(timeout)
        .map(|b| b.0)
        .map_err(|_| RecordingError::new("capture_timeout", format!("{what}超时（{} 秒）。", timeout.as_secs())))
}

/// A Chinese-prefixed message for an `NSError`.
pub(crate) fn ns_error_text(error: &objc2_foundation::NSError) -> String {
    format!("{}（{} {}）", error.localizedDescription(), error.domain(), error.code())
}
