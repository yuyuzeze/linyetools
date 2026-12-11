//! Clock-driven mixing of system audio and microphone into one 16 kHz mono track.
//!
//! Output is produced in whole frames as the monotonic clock advances, so the track length always
//! follows wall time: a silent or stalled source contributes digital silence instead of shortening
//! the recording. Each source queue holds at most `max_jitter` of audio (oldest dropped, counted).

use crate::SAMPLE_RATE;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MixMetrics {
    pub mixed_samples: u64,
    pub expected_samples: u64,
    pub system_real_samples: u64,
    pub mic_real_samples: u64,
    pub system_silence_samples: u64,
    pub mic_silence_samples: u64,
    pub system_dropped_samples: u64,
    pub mic_dropped_samples: u64,
    pub clipped_samples: u64,
    pub max_system_depth: usize,
    pub max_mic_depth: usize,
}

#[derive(Default)]
struct State {
    system: VecDeque<i16>,
    mic: VecDeque<i16>,
    m: MixMetrics,
}

pub struct MixTimeline {
    frame_samples: usize,
    max_jitter: usize,
    state: Mutex<State>,
}

pub fn expected_samples(elapsed: Duration) -> u64 {
    (elapsed.as_secs_f64() * SAMPLE_RATE as f64) as u64
}

impl MixTimeline {
    pub fn new(frame_ms: u32, max_jitter: Duration) -> Self {
        Self {
            frame_samples: (SAMPLE_RATE * frame_ms / 1000) as usize,
            max_jitter: (SAMPLE_RATE as f64 * max_jitter.as_secs_f64()) as usize,
            state: Mutex::new(State::default()),
        }
    }

    pub fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    pub fn append_system(&self, pcm: &[i16]) {
        self.append(pcm, true);
    }

    pub fn append_mic(&self, pcm: &[i16]) {
        self.append(pcm, false);
    }

    fn append(&self, pcm: &[i16], system: bool) {
        if pcm.is_empty() {
            return;
        }
        let mut s = self.state.lock().unwrap();
        let State { system: sq, mic: mq, m } = &mut *s;
        let (q, dropped, depth) = if system {
            (sq, &mut m.system_dropped_samples, &mut m.max_system_depth)
        } else {
            (mq, &mut m.mic_dropped_samples, &mut m.max_mic_depth)
        };
        q.extend(pcm.iter().copied());
        if q.len() > self.max_jitter {
            let excess = q.len() - self.max_jitter;
            q.drain(..excess);
            *dropped += excess as u64;
        }
        *depth = (*depth).max(q.len());
    }

    /// Mixed samples due at `now` (whole frames only).
    pub fn produce_up_to(&self, now: Duration) -> Vec<i16> {
        let mut s = self.state.lock().unwrap();
        let due = expected_samples(now).saturating_sub(s.m.mixed_samples) as usize;
        if due < self.frame_samples {
            return Vec::new();
        }
        let frames = due / self.frame_samples;
        let mut out = Vec::with_capacity(frames * self.frame_samples);
        for _ in 0..frames {
            let sys_has = s.system.len() >= self.frame_samples;
            let mic_has = s.mic.len() >= self.frame_samples;
            for _ in 0..self.frame_samples {
                let a = if sys_has { s.system.pop_front().unwrap_or(0) } else { 0 };
                let b = if mic_has { s.mic.pop_front().unwrap_or(0) } else { 0 };
                out.push(saturating_add(a, b, &mut s.m.clipped_samples));
            }
            let f = self.frame_samples as u64;
            if sys_has { s.m.system_real_samples += f } else { s.m.system_silence_samples += f }
            if mic_has { s.m.mic_real_samples += f } else { s.m.mic_silence_samples += f }
        }
        s.m.mixed_samples += out.len() as u64;
        out
    }

    /// Mixes everything up to `end` sample-by-sample (the final partial frame included).
    pub fn flush(&self, end: Duration) -> Vec<i16> {
        let mut s = self.state.lock().unwrap();
        let due = expected_samples(end).saturating_sub(s.m.mixed_samples) as usize;
        let mut out = Vec::with_capacity(due);
        for _ in 0..due {
            let a = s.system.pop_front().unwrap_or(0);
            let b = s.mic.pop_front().unwrap_or(0);
            if a != 0 { s.m.system_real_samples += 1 } else { s.m.system_silence_samples += 1 }
            if b != 0 { s.m.mic_real_samples += 1 } else { s.m.mic_silence_samples += 1 }
            out.push(saturating_add(a, b, &mut s.m.clipped_samples));
        }
        s.m.mixed_samples += due as u64;
        out
    }

    pub fn metrics(&self, now: Duration) -> MixMetrics {
        let s = self.state.lock().unwrap();
        MixMetrics { expected_samples: expected_samples(now), ..s.m }
    }
}

fn saturating_add(a: i16, b: i16, clipped: &mut u64) -> i16 {
    let sum = a as i32 + b as i32;
    if sum > i16::MAX as i32 || sum < i16::MIN as i32 {
        *clipped += 1;
    }
    sum.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn silence_fills_gaps_and_length_follows_the_clock() {
        let t = MixTimeline::new(20, Duration::from_secs(1));
        assert!(t.produce_up_to(ms(10)).is_empty());
        let out = t.produce_up_to(ms(100));
        assert_eq!(out.len(), 1600);
        assert!(out.iter().all(|s| *s == 0));
        let m = t.metrics(ms(100));
        assert_eq!((m.mixed_samples, m.system_silence_samples), (1600, 1600));
    }

    #[test]
    fn mixes_with_saturation_and_bounds_jitter() {
        let t = MixTimeline::new(20, Duration::from_millis(100));
        t.append_system(&[30_000; 320]);
        t.append_mic(&[10_000; 320]);
        let out = t.produce_up_to(ms(20));
        assert_eq!(out.len(), 320);
        assert!(out.iter().all(|s| *s == i16::MAX));
        assert_eq!(t.metrics(ms(20)).clipped_samples, 320);

        t.append_mic(&[1; 3000]); // > 1600 (100 ms) → oldest dropped
        let m = t.metrics(ms(20));
        assert_eq!(m.mic_dropped_samples, 1400);
        assert_eq!(m.max_mic_depth, 1600);
    }

    #[test]
    fn a_source_short_of_a_frame_counts_as_silence_but_flush_drains_it() {
        let t = MixTimeline::new(20, Duration::from_secs(1));
        t.append_system(&[5; 100]);
        let out = t.produce_up_to(ms(20));
        assert!(out.iter().all(|s| *s == 0));
        let tail = t.flush(ms(30));
        assert_eq!(tail.len(), 160);
        assert_eq!(&tail[..100], &[5; 100][..]);
    }
}
