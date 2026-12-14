use crate::ctc::sample_count;
use crate::ffi::{self, VadModelConfig};
use crate::runtime::model_path;
use crate::{SAMPLE_RATE, SherpaError, SherpaRuntime};
use kiku_speech::{SpeechSegment, VoiceActivityDetector};
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Silero VAD v4/v5 window: 512 samples (32 ms) at 16 kHz.
pub const VAD_WINDOW_SIZE: usize = 512;

/// Silero VAD settings (`appsettings.json` `Speech.Vad*`).
#[derive(Debug, Clone, PartialEq)]
pub struct VadConfig {
    pub model: PathBuf,
    /// Speech probability threshold, e.g. 0.5.
    pub threshold: f32,
    /// Silence that ends a segment, e.g. 500 ms.
    pub min_silence_ms: u32,
    /// Shorter speech is dropped, e.g. 250 ms.
    pub min_speech_ms: u32,
    /// Longer speech is cut (sherpa then lowers the silence needed to end it), e.g. 15 s.
    pub max_speech_seconds: f32,
    pub num_threads: i32,
}

/// A streaming Silero VAD for one meeting / file.
///
/// `Send` but not `Sync`: the native detector is mutable state (model state, sample buffer,
/// segment queue) and must be used from one thread at a time; create one per stream.
pub struct SileroVad {
    rt: Arc<SherpaRuntime>,
    handle: *const ffi::VoiceActivityDetector,
    /// Samples handed to the detector so far (absolute stream position).
    fed: u64,
}

// SAFETY: the detector has no thread affinity; `&mut self` serialises every call that mutates it.
unsafe impl Send for SileroVad {}

fn vad_config(model: &CString, provider: &CString, cfg: &VadConfig) -> VadModelConfig {
    // SAFETY: all-zero is valid for this plain C struct (NULL pointers / 0 = defaults).
    let mut c: VadModelConfig = unsafe { std::mem::zeroed() };
    c.silero_vad.model = model.as_ptr();
    c.silero_vad.threshold = cfg.threshold;
    c.silero_vad.min_silence_duration = cfg.min_silence_ms as f32 / 1000.0;
    c.silero_vad.min_speech_duration = cfg.min_speech_ms as f32 / 1000.0;
    c.silero_vad.window_size = VAD_WINDOW_SIZE as i32;
    c.silero_vad.max_speech_duration = cfg.max_speech_seconds;
    c.sample_rate = SAMPLE_RATE as i32;
    c.num_threads = cfg.num_threads.max(1);
    c.provider = provider.as_ptr();
    c
}

/// Seconds of audio the detector buffers; must hold the longest segment plus its lead-in.
fn buffer_seconds(cfg: &VadConfig) -> f32 {
    (cfg.max_speech_seconds * 2.0 + 10.0).max(60.0)
}

/// Converts the detector's absolute sample index to a start time, clamped to what was fed.
fn segment_start(start: i64, fed: u64) -> Duration {
    let start = (start.max(0) as u64).min(fed);
    Duration::from_secs_f64(start as f64 / SAMPLE_RATE as f64)
}

impl SileroVad {
    pub fn new(rt: &Arc<SherpaRuntime>, cfg: &VadConfig) -> Result<Self, SherpaError> {
        let model = model_path(&cfg.model)?;
        let provider: CString = c"cpu".into();
        let config = vad_config(&model, &provider, cfg);
        // SAFETY: `config` and its strings are alive for the call; sherpa copies them.
        let handle = unsafe { (rt.api.create_vad)(&config, buffer_seconds(cfg)) };
        if handle.is_null() {
            return Err(SherpaError::ModelLoadFailed {
                kind: "VAD",
                path: cfg.model.clone(),
            });
        }
        Ok(Self {
            rt: rt.clone(),
            handle,
            fed: 0,
        })
    }

    /// Total samples fed so far.
    pub fn samples_fed(&self) -> u64 {
        self.fed
    }
}

impl VoiceActivityDetector for SileroVad {
    /// Feeds one window at a time: sherpa ORs the speech flags of all windows in one call, so
    /// large chunks would blur segment boundaries.
    fn accept(&mut self, samples: &[f32]) {
        for chunk in samples.chunks(VAD_WINDOW_SIZE) {
            let n = sample_count(chunk.len()).expect("chunk fits in i32");
            // SAFETY: live handle, valid slice.
            unsafe { (self.rt.api.vad_accept_waveform)(self.handle, chunk.as_ptr(), n) };
            self.fed += chunk.len() as u64;
        }
    }

    fn flush(&mut self) {
        // SAFETY: live handle.
        unsafe { (self.rt.api.vad_flush)(self.handle) };
    }

    /// `start` comes from sherpa's segment start, an absolute index into everything fed since
    /// creation (its circular buffer counts head/tail as int64 and is never reset here).
    fn pop(&mut self) -> Option<SpeechSegment> {
        let api = &self.rt.api;
        // SAFETY: live handle; `front` is only read while the queue is non-empty, copied, freed.
        unsafe {
            if (api.vad_empty)(self.handle) != 0 {
                return None;
            }
            let front = (api.vad_front)(self.handle);
            let segment = if front.is_null() {
                None
            } else {
                let f = &*front;
                let samples = if f.samples.is_null() || f.n <= 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(f.samples, f.n as usize).to_vec()
                };
                let start = segment_start(f.start, self.fed);
                (api.destroy_speech_segment)(front);
                Some(SpeechSegment { start, samples })
            };
            (api.vad_pop)(self.handle);
            segment
        }
    }

    fn is_speech(&self) -> bool {
        // SAFETY: live handle; read-only query.
        unsafe { (self.rt.api.vad_detected)(self.handle) != 0 }
    }
}

impl Drop for SileroVad {
    fn drop(&mut self) {
        // SAFETY: created in `new`, freed exactly once.
        unsafe { (self.rt.api.destroy_vad)(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> VadConfig {
        VadConfig {
            model: "silero_vad.onnx".into(),
            threshold: 0.5,
            min_silence_ms: 500,
            min_speech_ms: 250,
            max_speech_seconds: 15.0,
            num_threads: 0,
        }
    }

    #[test]
    fn config_converts_milliseconds_to_seconds() {
        let model: CString = c"m.onnx".into();
        let provider: CString = c"cpu".into();
        let c = vad_config(&model, &provider, &cfg());
        assert_eq!(c.silero_vad.threshold, 0.5);
        assert_eq!(c.silero_vad.min_silence_duration, 0.5);
        assert_eq!(c.silero_vad.min_speech_duration, 0.25);
        assert_eq!(c.silero_vad.max_speech_duration, 15.0);
        assert_eq!(c.silero_vad.window_size, 512);
        assert_eq!((c.sample_rate, c.num_threads), (16_000, 1));
        assert!(c.ten_vad.model.is_null());
    }

    #[test]
    fn buffer_holds_long_segments() {
        assert_eq!(buffer_seconds(&cfg()), 60.0);
        assert_eq!(
            buffer_seconds(&VadConfig {
                max_speech_seconds: 40.0,
                ..cfg()
            }),
            90.0
        );
    }

    #[test]
    fn segment_start_is_absolute_and_clamped() {
        assert_eq!(
            segment_start(16_000 * 3600, u64::MAX),
            Duration::from_secs(3600)
        );
        assert_eq!(segment_start(8_000, 100_000), Duration::from_millis(500));
        assert_eq!(segment_start(-5, 100), Duration::ZERO);
        assert_eq!(segment_start(32_000, 16_000), Duration::from_secs(1));
    }
}
