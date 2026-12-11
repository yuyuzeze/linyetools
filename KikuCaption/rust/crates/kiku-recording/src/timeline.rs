//! The recording's audio timeline: real PCM is buffered (bounded jitter buffer) and the output side
//! emits exactly the samples due per the monotonic clock — real audio when available, digital
//! silence otherwise — so the audio track stays aligned with the video and never drifts.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

pub const SAMPLE_RATE: u64 = 16_000;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AudioTimelineMetrics {
    pub written_samples: u64,
    pub expected_samples: u64,
    pub inserted_silence_samples: u64,
    pub dropped_late_samples: u64,
    pub real_samples_written: u64,
    pub max_buffer_depth_samples: u64,
    /// How far the written audio lags the clock, in ms (negative = ahead).
    pub clock_error_ms: f64,
}

#[derive(Default)]
struct State {
    jitter: VecDeque<i16>,
    written: u64,
    silence: u64,
    dropped: u64,
    real: u64,
    max_depth: u64,
}

pub struct AudioTimeline {
    frame_samples: u64,
    max_jitter: usize,
    s: Mutex<State>,
}

pub fn expected_samples(elapsed: Duration) -> u64 {
    (elapsed.as_secs_f64() * SAMPLE_RATE as f64) as u64
}

impl AudioTimeline {
    pub fn new(frame_ms: u32, max_jitter: Duration) -> Self {
        Self {
            frame_samples: SAMPLE_RATE * frame_ms as u64 / 1000,
            max_jitter: (max_jitter.as_secs_f64() * SAMPLE_RATE as f64) as usize,
            s: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.s.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Non-blocking append from the capture side; the oldest samples are dropped past the jitter cap.
    pub fn append(&self, pcm: &[i16]) {
        if pcm.is_empty() {
            return;
        }
        let mut s = self.lock();
        s.jitter.extend(pcm.iter().copied());
        let over = s.jitter.len().saturating_sub(self.max_jitter);
        if over > 0 {
            s.jitter.drain(..over);
            s.dropped += over as u64;
        }
        s.max_depth = s.max_depth.max(s.jitter.len() as u64);
    }

    /// Whole frames due up to `now`; empty when less than one frame is due.
    pub fn produce_up_to(&self, now: Duration) -> Vec<i16> {
        let mut s = self.lock();
        let due = expected_samples(now).saturating_sub(s.written);
        if due < self.frame_samples {
            return Vec::new();
        }
        let frames = due / self.frame_samples;
        let total = (frames * self.frame_samples) as usize;
        let mut out = Vec::with_capacity(total);
        let frame = self.frame_samples as usize;
        for _ in 0..frames {
            if s.jitter.len() >= frame {
                out.extend(s.jitter.drain(..frame));
                s.real += frame as u64;
            } else {
                out.resize(out.len() + frame, 0);
                s.silence += frame as u64;
            }
        }
        s.written += total as u64;
        out
    }

    /// Pads the timeline exactly to `end` (sample granularity) at stop.
    pub fn flush(&self, end: Duration) -> Vec<i16> {
        let mut s = self.lock();
        let due = expected_samples(end).saturating_sub(s.written) as usize;
        if due == 0 {
            return Vec::new();
        }
        let real = due.min(s.jitter.len());
        let mut out: Vec<i16> = s.jitter.drain(..real).collect();
        out.resize(due, 0);
        s.real += real as u64;
        s.silence += (due - real) as u64;
        s.written += due as u64;
        out
    }

    pub fn reset(&self) {
        *self.lock() = State::default();
    }

    pub fn metrics(&self, now: Duration) -> AudioTimelineMetrics {
        let s = self.lock();
        let expected = expected_samples(now);
        AudioTimelineMetrics {
            written_samples: s.written,
            expected_samples: expected,
            inserted_silence_samples: s.silence,
            dropped_late_samples: s.dropped,
            real_samples_written: s.real,
            max_buffer_depth_samples: s.max_depth,
            clock_error_ms: (expected as f64 - s.written as f64) / 16.0,
        }
    }
}

/// Little-endian s16 bytes, the pipe's wire format.
pub fn to_le_bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_when_starved_real_when_fed() {
        let t = AudioTimeline::new(20, Duration::from_secs(1));
        assert!(t.produce_up_to(Duration::from_millis(10)).is_empty());
        let out = t.produce_up_to(Duration::from_millis(40));
        assert_eq!(out.len(), 640);
        assert!(out.iter().all(|&s| s == 0));
        t.append(&vec![7i16; 400]);
        let out = t.produce_up_to(Duration::from_millis(80));
        assert_eq!(out.len(), 640);
        assert!(out[..320].iter().all(|&s| s == 7));
        assert!(out[320..].iter().all(|&s| s == 0)); // 80 left < one frame → silence
        let m = t.metrics(Duration::from_millis(80));
        assert_eq!((m.real_samples_written, m.inserted_silence_samples), (320, 960));
        assert_eq!(m.clock_error_ms, 0.0);
    }

    #[test]
    fn jitter_cap_drops_oldest_and_flush_pads_exactly() {
        let t = AudioTimeline::new(20, Duration::from_millis(100));
        t.append(&(0..2000).map(|i| i as i16).collect::<Vec<_>>());
        let m = t.metrics(Duration::ZERO);
        assert_eq!(m.dropped_late_samples, 400);
        let tail = t.flush(Duration::from_millis(150));
        assert_eq!(tail.len(), 2400);
        assert_eq!(tail[0], 400);
        assert_eq!(tail[1599], 1999);
        assert!(tail[1600..].iter().all(|&s| s == 0));
        assert!(t.flush(Duration::from_millis(150)).is_empty());
        assert_eq!(to_le_bytes(&[1, -2]), vec![1, 0, 0xFE, 0xFF]);
    }
}
