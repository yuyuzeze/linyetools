//! Outside Windows: the same public API as `recorder`, but starting a recording fails with a
//! clear error. macOS screen recording is planned on ScreenCaptureKit (phase 2 of the port).

use crate::timeline::AudioTimelineMetrics;
use crate::{RecordingError, RecordingOptions, RecordingResult};
use kiku_audio::mixer::Chunk;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderState {
    Recording,
    Stopped,
}

/// Where the recording's audio comes from (kept for API parity with Windows).
pub enum RecordingAudio {
    Mixed(tokio::sync::mpsc::Receiver<Chunk>),
    OwnLoopback,
}

/// Never constructed on this platform: [`ScreenRecorder::start`] always fails.
pub struct ScreenRecorder {
    never: std::convert::Infallible,
}

impl ScreenRecorder {
    pub fn start(_options: RecordingOptions, _audio: RecordingAudio) -> Result<Self, RecordingError> {
        Err(RecordingError::new("recording_unsupported", "此平台暂不支持屏幕录制（macOS 版计划使用 ScreenCaptureKit）。"))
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
