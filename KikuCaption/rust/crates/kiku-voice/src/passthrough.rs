//! What the virtual microphone (CABLE Input) hears: translated speech, in order, one utterance
//! after another; and, when no translation is being recorded or played, the real microphone
//! ("passthrough") so the user can still talk normally without holding the key.
//!
//! Switching rules:
//! * While the key is held, the output is silent (the original voice must not leak into the
//!   meeting before its translation).
//! * While translated speech plays, and for an [`ECHO_GUARD`] tail afterwards, the microphone is
//!   muted and its buffered audio dropped: if the user listens on speakers, the mic would pick up
//!   the translation and send it again.
//! * Changes are faded over a few milliseconds to avoid clicks.
//!
//! All methods are short and non-blocking: they are called from the capture and render threads
//! under one mutex.

use std::collections::VecDeque;
use std::time::Duration;

/// Mic muted for this long after translated speech ends.
pub const ECHO_GUARD: Duration = Duration::from_millis(400);
/// Passthrough latency cap: older mic audio is dropped.
pub const MAX_PASSTHROUGH: Duration = Duration::from_millis(200);
/// Fade length when switching sources.
const FADE: Duration = Duration::from_millis(5);

/// One utterance's translated speech, played in commit order.
#[derive(Debug)]
struct Track {
    id: u64,
    samples: VecDeque<i16>,
    /// No more audio will arrive for this track.
    ended: bool,
    started: bool,
}

/// Utterance audio queues, in order. Shared shape for the main output and the monitor.
#[derive(Debug, Default)]
pub struct TrackQueue {
    tracks: VecDeque<Track>,
}

impl TrackQueue {
    /// Adds an (empty) track at the end; audio arrives later.
    pub fn open(&mut self, id: u64) {
        if !self.tracks.iter().any(|t| t.id == id) {
            self.tracks.push_back(Track { id, samples: VecDeque::new(), ended: false, started: false });
        }
    }

    pub fn push(&mut self, id: u64, samples: &[i16]) {
        if let Some(t) = self.tracks.iter_mut().find(|t| t.id == id) {
            t.samples.extend(samples.iter().copied());
        }
    }

    pub fn end(&mut self, id: u64) {
        if let Some(t) = self.tracks.iter_mut().find(|t| t.id == id) {
            t.ended = true;
        }
    }

    pub fn remove(&mut self, id: u64) {
        self.tracks.retain(|t| t.id != id);
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// The head track has audio ready now.
    pub fn has_audio(&self) -> bool {
        self.tracks.front().is_some_and(|t| !t.samples.is_empty())
    }

    /// Fills `out` from the head track(s); returns samples written and the ids of tracks that
    /// finished (ended and fully played). Ended empty tracks at the head are skipped.
    pub fn pull(&mut self, out: &mut [i16], finished: &mut Vec<u64>) -> usize {
        let mut n = 0;
        while n < out.len() {
            let Some(head) = self.tracks.front_mut() else { break };
            if head.samples.is_empty() {
                if head.ended {
                    finished.push(head.id);
                    self.tracks.pop_front();
                    continue;
                }
                break;
            }
            head.started = true;
            let take = head.samples.len().min(out.len() - n);
            for (o, s) in out[n..n + take].iter_mut().zip(head.samples.drain(..take)) {
                *o = s;
            }
            n += take;
        }
        // A head that just drained and is ended finishes now, not at the next pull.
        while let Some(head) = self.tracks.front() {
            if head.samples.is_empty() && head.ended {
                finished.push(head.id);
                self.tracks.pop_front();
            } else {
                break;
            }
        }
        n
    }
}

/// The main output: translated tracks plus passthrough.
#[derive(Debug)]
pub struct OutputMixer {
    rate: u32,
    pub tracks: TrackQueue,
    passthrough_enabled: bool,
    pass: VecDeque<i16>,
    /// The key is held (output silent).
    held: bool,
    /// Samples left of the echo guard.
    guard_left: usize,
    /// Current gain of the passthrough path (0..=1), ramped.
    pass_gain: f32,
    /// Ids finished since the last [`OutputMixer::take_finished`].
    finished: Vec<u64>,
    /// Translated speech was written in the last fill.
    playing: bool,
}

impl OutputMixer {
    pub fn new(rate: u32, passthrough: bool) -> Self {
        Self {
            rate,
            tracks: TrackQueue::default(),
            passthrough_enabled: passthrough,
            pass: VecDeque::new(),
            held: false,
            guard_left: 0,
            pass_gain: 0.0,
            finished: Vec::new(),
            playing: false,
        }
    }

    fn samples(&self, d: Duration) -> usize {
        (d.as_micros() as u64 * self.rate as u64 / 1_000_000) as usize
    }

    pub fn set_passthrough(&mut self, on: bool) {
        self.passthrough_enabled = on;
        if !on {
            self.pass.clear();
        }
    }

    pub fn set_held(&mut self, held: bool) {
        self.held = held;
        if held {
            self.pass.clear();
        }
    }

    /// The passthrough path may play now.
    fn pass_open(&self) -> bool {
        self.passthrough_enabled && !self.held && self.guard_left == 0 && self.tracks.is_empty()
    }

    /// Microphone audio already at the output rate.
    pub fn push_mic(&mut self, samples: &[i16]) {
        if !self.pass_open() {
            // Echo guard / held key: never queue what the mic hears now.
            self.pass.clear();
            return;
        }
        self.pass.extend(samples.iter().copied());
        let cap = self.samples(MAX_PASSTHROUGH).max(1);
        if self.pass.len() > cap {
            let drop = self.pass.len() - cap;
            self.pass.drain(..drop);
        }
    }

    /// The render callback: fills `out` completely.
    pub fn fill(&mut self, out: &mut [i16]) {
        let mut done = std::mem::take(&mut self.finished);
        let n = self.tracks.pull(out, &mut done);
        self.finished = done;
        self.playing = n > 0;
        if n > 0 {
            self.guard_left = self.samples(ECHO_GUARD);
            self.pass.clear();
            self.pass_gain = 0.0;
        } else {
            self.guard_left = self.guard_left.saturating_sub(out.len());
        }
        let rest = &mut out[n..];
        let step = 1.0 / self.samples(FADE).max(1) as f32;
        let open = self.pass_open();
        for o in rest.iter_mut() {
            let target = if open { 1.0 } else { 0.0 };
            if self.pass_gain < target {
                self.pass_gain = (self.pass_gain + step).min(1.0);
            } else if self.pass_gain > target {
                self.pass_gain = (self.pass_gain - step).max(0.0);
            }
            let s = if open { self.pass.pop_front().unwrap_or(0) } else { 0 };
            *o = (s as f32 * self.pass_gain) as i16;
        }
        if !open {
            self.pass.clear();
        }
    }

    /// Translated speech is playing now.
    pub fn is_playing(&self) -> bool {
        self.playing || self.tracks.has_audio()
    }

    pub fn take_finished(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.finished)
    }

    /// Cancel: all queued translations go away.
    pub fn clear_tracks(&mut self) {
        self.tracks.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000; // 1 sample per ms keeps the numbers readable

    fn fill(m: &mut OutputMixer, n: usize) -> Vec<i16> {
        let mut out = vec![-1; n];
        m.fill(&mut out);
        out
    }

    #[test]
    fn tracks_play_in_order_and_report_when_finished() {
        let mut q = TrackQueue::default();
        q.open(1);
        q.open(2);
        q.push(2, &[20, 21]);
        q.push(1, &[10]);
        let mut done = vec![];
        let mut out = [0i16; 4];
        // Track 1 is not ended: track 2 must wait.
        assert_eq!(q.pull(&mut out, &mut done), 1);
        assert_eq!(out[0], 10);
        assert!(done.is_empty());
        q.end(1);
        let mut out = [0i16; 4];
        assert_eq!(q.pull(&mut out, &mut done), 2);
        assert_eq!(&out[..2], &[20, 21]);
        assert_eq!(done, vec![1]);
        q.end(2);
        assert_eq!(q.pull(&mut out, &mut done), 0);
        assert_eq!(done, vec![1, 2]);
        assert!(q.is_empty());
    }

    #[test]
    fn passthrough_plays_when_idle_and_is_capped() {
        let mut m = OutputMixer::new(RATE, true);
        m.push_mic(&vec![1000; 50]);
        let out = fill(&mut m, 50);
        // Fades in over 5 samples, then full level.
        assert!(out[0] < 1000 && out[0] >= 0);
        assert_eq!(out[10], 1000);
        // Underrun gives silence, never stale audio.
        assert!(fill(&mut m, 10).iter().all(|&s| s == 0));
        // Latency cap: only the last 200 ms are kept.
        m.push_mic(&vec![7; 1000]);
        assert_eq!(m.pass.len(), 200);
    }

    #[test]
    fn holding_the_key_silences_the_mic() {
        let mut m = OutputMixer::new(RATE, true);
        m.set_held(true);
        m.push_mic(&[1000; 20]);
        assert!(fill(&mut m, 20).iter().all(|&s| s == 0));
        m.set_held(false);
        m.push_mic(&[1000; 20]);
        assert!(fill(&mut m, 20)[19] > 0);
    }

    #[test]
    fn translated_speech_replaces_the_mic_and_guards_against_echo() {
        let mut m = OutputMixer::new(RATE, true);
        m.tracks.open(7);
        // An open track (translation pending) already mutes passthrough.
        m.push_mic(&[1000; 10]);
        assert!(fill(&mut m, 10).iter().all(|&s| s == 0));
        m.tracks.push(7, &[500; 30]);
        m.tracks.end(7);
        let out = fill(&mut m, 40);
        assert_eq!(&out[..30], &[500; 30]);
        assert!(out[30..].iter().all(|&s| s == 0));
        assert_eq!(m.take_finished(), vec![7]);
        // The mic stays muted for the echo guard (400 ms), then comes back.
        m.push_mic(&[1000; 100]);
        assert!(fill(&mut m, 100).iter().all(|&s| s == 0));
        for _ in 0..4 {
            fill(&mut m, 100);
        }
        m.push_mic(&[1000; 20]);
        assert!(fill(&mut m, 20)[19] > 0);
    }

    #[test]
    fn passthrough_off_is_silent_and_clear_drops_tracks() {
        let mut m = OutputMixer::new(RATE, false);
        m.push_mic(&[1000; 20]);
        assert!(fill(&mut m, 20).iter().all(|&s| s == 0));
        m.tracks.open(1);
        m.tracks.push(1, &[1; 10]);
        assert!(m.is_playing());
        m.clear_tracks();
        assert!(!m.is_playing());
        assert!(fill(&mut m, 10).iter().all(|&s| s == 0));
    }
}
