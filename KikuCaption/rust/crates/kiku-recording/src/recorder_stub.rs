//! Neither Windows nor macOS: the same public API as `recorder`, but starting a recording fails
//! with a clear error.

use crate::source::{RecorderState, RecordingAudio};
use crate::timeline::AudioTimelineMetrics;
use crate::{RecordingError, RecordingOptions, RecordingResult};

/// Never constructed on this platform: [`ScreenRecorder::start`] always fails.
pub struct ScreenRecorder {
    never: std::convert::Infallible,
}

impl ScreenRecorder {
    pub fn start(_options: RecordingOptions, _audio: RecordingAudio) -> Result<Self, RecordingError> {
        Err(RecordingError::new("recording_unsupported", "此平台不支持屏幕录制（仅 Windows 和 macOS 支持）。"))
    }

    pub fn state(&self) -> RecorderState {
        match self.never {}
    }

    pub fn is_running(&mut self) -> bool {
        match self.never {}
    }

    pub fn audio_metrics(&self) -> Option<AudioTimelineMetrics> {
        match self.never {}
    }

    pub fn stop(self) -> RecordingResult {
        match self.never {}
    }
}
