//! What the recorder's audio comes from, and the pump that feeds it into the [`AudioTimeline`].
//! Shared by the Windows (FFmpeg) and macOS (ScreenCaptureKit) recorders.

use kiku_audio::mixer::Chunk;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderState {
    Recording,
    Stopped,
}

/// Where the recording's audio comes from.
pub enum RecordingAudio {
    /// The session mixer's recording branch (system + microphone), so exactly one loopback exists
    /// and the recording hears the same mix as the live captions.
    Mixed(tokio::sync::mpsc::Receiver<Chunk>),
    /// Open a system loopback just for the recording.
    OwnLoopback,
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) use pump::{start_pump, stop_pump, Pump};

#[cfg(any(windows, target_os = "macos"))]
mod pump {
    use super::RecordingAudio;
    use crate::timeline::AudioTimeline;
    use crate::RecordingError;
    use kiku_audio::capture::{Capture, Source};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::Duration;

    pub(crate) enum Pump {
        Thread(JoinHandle<()>),
        Capture(Capture),
    }

    pub(crate) fn start_pump(audio: RecordingAudio, timeline: Arc<AudioTimeline>, stop: Arc<AtomicBool>) -> Result<Pump, RecordingError> {
        match audio {
            RecordingAudio::OwnLoopback => Capture::start(Source::System, move |pcm| timeline.append(pcm))
                .map(Pump::Capture)
                .map_err(|e| RecordingError::new("audio_start_failed", format!("无法打开系统声音：{e}"))),
            RecordingAudio::Mixed(mut rx) => Ok(Pump::Thread(
                std::thread::Builder::new()
                    .name("kiku-rec-pump".into())
                    .spawn(move || {
                        use tokio::sync::mpsc::error::TryRecvError;
                        while !stop.load(Ordering::SeqCst) {
                            match rx.try_recv() {
                                Ok(Ok(pcm)) => timeline.append(&pcm),
                                Ok(Err(e)) => {
                                    tracing::warn!(error = %e, "recording audio source faulted");
                                    break;
                                }
                                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(10)),
                                Err(TryRecvError::Disconnected) => break,
                            }
                        }
                    })
                    .expect("spawn audio pump"),
            )),
        }
    }

    pub(crate) fn stop_pump(pump: Option<Pump>) {
        match pump {
            Some(Pump::Thread(t)) => {
                let _ = t.join();
            }
            Some(Pump::Capture(c)) => {
                let _ = c.stop();
            }
            None => {}
        }
    }
}
