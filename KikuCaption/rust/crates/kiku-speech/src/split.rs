//! Bounds the length of speech segments.
//!
//! Silero's own maximum speech length is soft: it only raises the speech threshold, so a speaker
//! who never pauses for the minimum silence (common in Japanese talks) still yields 20–30 s
//! segments. A caption (and, in API mode, the request and the translation) cannot appear before
//! its segment closes, so the captions fall a whole paragraph behind.
//!
//! [`SplittingVad`] wraps a detector and, while speech stays open, closes a segment itself:
//! past [`SplitOptions::soft`] at the first clear dip in loudness (a short breath between
//! phrases), and at [`SplitOptions::hard`] at the quietest point it has. The inner detector's
//! segments are trimmed so nothing is emitted twice. Callers already treat a segment closed while
//! speech continues as a max-length cut, so both pipelines work unchanged.
//!
//! A cut is held before it is emitted. When the speech after it ends within [`SplitOptions::merge`]
//! (a forced cut just before the last syllable: 思いま / す), the cut is undone and the two parts go
//! out as one segment, so no caption line holds a lone fragment. Speech that goes on past that
//! (plus the inner detector's closing silence) releases the held piece unchanged. The decision
//! rests on the length of the rest, not on when it closed, so a caller feeding large chunks (file
//! transcription) gets the same segments as live audio. While a piece is held the detector still
//! reports speech and emits nothing, so a caller's open window still starts before the cut.
//!
//! [`split_long_speech_switchable`] adds a switch the caller can flip while audio flows. Off, no
//! new cut is made and the inner detector's segments pass through (still trimmed by any cut made
//! before, so nothing is lost or repeated). Switched back on in the middle of speech, cutting
//! resumes with the next utterance (or after the inner detector's own cut), because the open
//! speech may already be longer than the audio kept for searching.

use crate::engines::{SpeechSegment, VadFactory, VoiceActivityDetector};
use crate::SAMPLE_RATE;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitOptions {
    /// Open speech longer than this is cut at the first clear dip in loudness.
    pub soft: Duration,
    /// Open speech longer than this is cut at its quietest point.
    pub hard: Duration,
    /// No piece is cut shorter than this.
    pub min_piece: Duration,
    /// A dip lasts at least this long...
    pub dip: Duration,
    /// ...below this fraction of the open speech's median loudness.
    pub dip_ratio: f32,
    /// Speech after a cut that ends within this is merged back into the piece before it.
    pub merge: Duration,
}

impl Default for SplitOptions {
    fn default() -> Self {
        Self {
            soft: Duration::from_secs(5),
            hard: Duration::from_secs(9),
            min_piece: Duration::from_secs(2),
            dip: Duration::from_millis(240),
            dip_ratio: 0.2,
            merge: Duration::from_millis(1000),
        }
    }
}

/// Wraps every detector the factory makes in a [`SplittingVad`].
pub fn split_long_speech(factory: VadFactory, options: SplitOptions) -> VadFactory {
    Arc::new(move || Ok(Box::new(SplittingVad::new(factory()?, options)) as Box<dyn VoiceActivityDetector>))
}

/// Like [`split_long_speech`], but splitting only happens while `enabled` is true. The flag is
/// read on every chunk, so flipping it affects detectors already running.
pub fn split_long_speech_switchable(factory: VadFactory, options: SplitOptions, enabled: Arc<AtomicBool>) -> VadFactory {
    Arc::new(move || {
        Ok(Box::new(SplittingVad::new(factory()?, options).with_switch(enabled.clone())) as Box<dyn VoiceActivityDetector>)
    })
}

/// Loudness frame (20 ms).
const FRAME: usize = (SAMPLE_RATE / 50) as usize;
/// The newest audio is not searched: the loudness there may still be falling into a word.
const SEARCH_GUARD: usize = (SAMPLE_RATE / 10) as usize;
/// How often the open speech is searched.
const CHECK_EVERY: u64 = (SAMPLE_RATE / 10) as u64;
/// Audio before the speech edge that the first piece starts with.
const PREROLL: u64 = (SAMPLE_RATE / 2) as u64;
/// How long a held cut also waits for the inner detector's closing silence (500 ms in the app).
const CLOSE_WAIT: u64 = (SAMPLE_RATE * 6 / 10) as u64;
/// A trimmed remainder shorter than this is dropped (it is the tail of an already cut piece).
const MIN_REMAINDER: usize = (SAMPLE_RATE * 3 / 10) as usize;

pub struct SplittingVad {
    inner: Box<dyn VoiceActivityDetector>,
    options: SplitOptions,
    /// Recent audio; `ring[0]` is absolute sample `ring_base`.
    ring: VecDeque<f32>,
    ring_base: u64,
    fed: u64,
    /// Everything before this absolute sample has been emitted by a cut of ours.
    cut: u64,
    /// Start of the open speech not yet emitted. `None` outside speech.
    open_from: Option<u64>,
    last_check: u64,
    ready: VecDeque<SpeechSegment>,
    /// Splitting happens only while this is true (always, when `None`).
    enabled: Option<Arc<AtomicBool>>,
    /// The switch was off during the open speech: it is left to the inner detector.
    held: bool,
    /// The piece before our last cut (at [`Self::cut`]), not emitted yet; see [`SplitOptions::merge`].
    pending: Option<SpeechSegment>,
}

fn samples(d: Duration) -> u64 {
    (d.as_secs_f64() * SAMPLE_RATE as f64).round() as u64
}

fn time(sample: u64) -> Duration {
    Duration::from_secs_f64(sample as f64 / SAMPLE_RATE as f64)
}

impl SplittingVad {
    pub fn new(inner: Box<dyn VoiceActivityDetector>, options: SplitOptions) -> Self {
        Self {
            inner,
            options,
            ring: VecDeque::new(),
            ring_base: 0,
            fed: 0,
            cut: 0,
            open_from: None,
            last_check: 0,
            ready: VecDeque::new(),
            enabled: None,
            held: false,
            pending: None,
        }
    }

    /// Splits only while `enabled` is true.
    pub fn with_switch(mut self, enabled: Arc<AtomicBool>) -> Self {
        self.enabled = Some(enabled);
        self
    }

    fn switched_on(&self) -> bool {
        self.enabled.as_ref().is_none_or(|e| e.load(Ordering::Relaxed))
    }

    /// Takes the inner detector's closed segments, minus what our cuts already emitted.
    /// Returns the end of the last one.
    fn take_inner(&mut self) -> Option<u64> {
        let mut last_end = None;
        while let Some(segment) = self.inner.pop() {
            let start = samples(segment.start);
            let end = start + segment.samples.len() as u64;
            last_end = Some(end);
            if start >= self.cut {
                self.ready.push_back(segment);
            } else if end > self.cut {
                let rest = segment.samples[(self.cut - start) as usize..].to_vec();
                if rest.len() >= MIN_REMAINDER {
                    self.ready.push_back(SpeechSegment { start: time(self.cut), samples: rest });
                }
            }
        }
        last_end
    }

    fn keep_ring(&mut self) {
        let keep = (samples(self.options.hard) * 2 + SAMPLE_RATE as u64 * 10) as usize;
        let excess = self.ring.len().saturating_sub(keep);
        self.ring.drain(..excess);
        self.ring_base += excess as u64;
    }

    fn slice(&self, from: u64, to: u64) -> Vec<f32> {
        let a = from.saturating_sub(self.ring_base) as usize;
        let b = (to.saturating_sub(self.ring_base) as usize).min(self.ring.len());
        self.ring.range(a.min(b)..b).copied().collect()
    }

    /// Cuts the open speech if it is long enough and has a place to cut.
    fn maybe_cut(&mut self) {
        let Some(from) = self.open_from else { return };
        let from = from.max(self.ring_base);
        let len = self.fed - from;
        if len < samples(self.options.soft) || self.fed - self.last_check < CHECK_EVERY {
            return;
        }
        self.last_check = self.fed;
        let audio = self.slice(from, self.fed);
        let rms: Vec<f32> = audio
            .chunks_exact(FRAME)
            .map(|f| (f.iter().map(|x| x * x).sum::<f32>() / FRAME as f32).sqrt())
            .collect();
        let dip_frames = ((samples(self.options.dip) as usize).div_ceil(FRAME)).max(1);
        let first = (samples(self.options.min_piece) as usize).div_ceil(FRAME);
        let last = audio.len().saturating_sub(SEARCH_GUARD) / FRAME; // exclusive frame bound
        if last < first + dip_frames {
            return;
        }
        let mut best = (f32::INFINITY, first);
        for i in first..=last - dip_frames {
            let mean = rms[i..i + dip_frames].iter().sum::<f32>() / dip_frames as f32;
            // Ties go to the later frame, so uniform speech is cut as late as possible.
            if mean <= best.0 {
                best = (mean, i);
            }
        }
        let mut sorted = rms.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let median = sorted[sorted.len() / 2];
        if !(best.0 < median * self.options.dip_ratio || len >= samples(self.options.hard)) {
            return;
        }
        // The quietest frame of the dip, so the cut sits in the gap rather than on a word's edge.
        let window = best.1..best.1 + dip_frames;
        let quietest = window.min_by(|&a, &b| rms[a].total_cmp(&rms[b])).unwrap_or(best.1);
        let at = from + (quietest * FRAME + FRAME / 2) as u64;
        let piece = audio[..(at - from) as usize].to_vec();
        self.pending = Some(SpeechSegment { start: time(from), samples: piece });
        self.cut = at;
        self.open_from = Some(at);
    }
}

impl SplittingVad {
    /// Settles a held piece: merged with the speech after the cut when that closed already, or
    /// released alone once the speech has gone on past [`SplitOptions::merge`] (or `now`).
    fn settle(&mut self, now: bool) {
        let Some(mut piece) = self.pending.take() else { return };
        // Segments of an earlier utterance not popped yet stay ahead of the piece.
        let at = self.ready.iter().position(|s| s.start >= piece.start).unwrap_or(self.ready.len());
        let limit = samples(self.options.merge);
        let short_rest = self.ready.get(at).is_some_and(|s| samples(s.start) == self.cut && s.samples.len() as u64 <= limit);
        if short_rest {
            if let Some(rest) = self.ready.remove(at) {
                piece.samples.extend(rest.samples);
            }
            self.ready.insert(at, piece);
        } else if now || at < self.ready.len() || self.fed - self.cut > limit + CLOSE_WAIT {
            self.ready.insert(at, piece);
        } else {
            self.pending = Some(piece);
        }
    }
}

impl VoiceActivityDetector for SplittingVad {
    fn accept(&mut self, chunk: &[f32]) {
        if chunk.is_empty() {
            return;
        }
        let chunk_start = self.fed;
        self.ring.extend(chunk.iter().copied());
        self.fed += chunk.len() as u64;
        self.keep_ring();
        self.inner.accept(chunk);
        let popped = self.take_inner();
        if self.inner.is_speech() {
            self.open_from = Some(match (popped, self.open_from) {
                // The inner detector cut while speech continues: the open part starts at its end.
                (Some(end), _) => end.max(self.cut),
                (None, Some(from)) => from,
                (None, None) => chunk_start.saturating_sub(PREROLL).max(self.cut),
            });
            if popped.is_some() {
                // A new open part, all of it still in the ring.
                self.held = false;
            }
            if !self.switched_on() {
                self.held = true;
            }
            if !self.held && self.pending.is_none() {
                self.maybe_cut();
            }
        } else {
            self.open_from = None;
            self.held = false;
        }
        self.settle(false);
    }

    fn flush(&mut self) {
        self.inner.flush();
        self.take_inner();
        self.settle(true);
        self.open_from = None;
        self.held = false;
    }

    fn pop(&mut self) -> Option<SpeechSegment> {
        self.take_inner();
        if let Some(piece) = &self.pending {
            // Nothing after the held piece may overtake it.
            if self.ready.front().is_none_or(|s| s.start >= piece.start) {
                return None;
            }
        }
        self.ready.pop_front()
    }

    fn is_speech(&self) -> bool {
        self.inner.is_speech()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speech while the amplitude is above 0.05; a segment from the first loud sample to the
    /// last one before `silence` quiet samples.
    struct EnergyVad {
        fed: u64,
        start: Option<u64>,
        quiet: u64,
        buf: Vec<f32>,
        out: VecDeque<SpeechSegment>,
        silence: u64,
    }

    impl EnergyVad {
        fn new(silence_ms: u64) -> Self {
            Self { fed: 0, start: None, quiet: 0, buf: Vec::new(), out: VecDeque::new(), silence: silence_ms * 16 }
        }
        fn close(&mut self) {
            if let Some(start) = self.start.take() {
                let keep = self.buf.len() - self.quiet as usize;
                self.out.push_back(SpeechSegment { start: time(start), samples: self.buf[..keep].to_vec() });
            }
            self.buf.clear();
            self.quiet = 0;
        }
    }

    impl VoiceActivityDetector for EnergyVad {
        fn accept(&mut self, samples: &[f32]) {
            for &s in samples {
                let loud = s.abs() > 0.05;
                if self.start.is_none() && loud {
                    self.start = Some(self.fed);
                }
                if self.start.is_some() {
                    self.buf.push(s);
                    self.quiet = if loud { 0 } else { self.quiet + 1 };
                    if self.quiet >= self.silence {
                        self.close();
                    }
                }
                self.fed += 1;
            }
        }
        fn flush(&mut self) {
            self.close();
        }
        fn pop(&mut self) -> Option<SpeechSegment> {
            self.out.pop_front()
        }
        fn is_speech(&self) -> bool {
            self.start.is_some()
        }
    }

    fn tone(seconds: f32, amp: f32) -> Vec<f32> {
        (0..(seconds * SAMPLE_RATE as f32) as usize).map(|i| if i % 2 == 0 { amp } else { -amp }).collect()
    }

    fn run(audio: &[f32]) -> Vec<SpeechSegment> {
        run_switched(audio, |_| true)
    }

    /// Runs with the switch set before each 20 ms chunk to `on(seconds fed so far)`.
    fn run_switched(audio: &[f32], on: impl Fn(f32) -> bool) -> Vec<SpeechSegment> {
        let switch = Arc::new(AtomicBool::new(true));
        let mut vad = SplittingVad::new(Box::new(EnergyVad::new(500)), SplitOptions::default()).with_switch(switch.clone());
        let mut out = Vec::new();
        for (i, chunk) in audio.chunks(320).enumerate() {
            switch.store(on(i as f32 * 0.02), Ordering::Relaxed);
            vad.accept(chunk);
            while let Some(s) = vad.pop() {
                out.push(s);
            }
        }
        vad.flush();
        while let Some(s) = vad.pop() {
            out.push(s);
        }
        out
    }

    fn secs(s: &SpeechSegment) -> (f32, f32) {
        (s.start.as_secs_f32(), s.end().as_secs_f32())
    }

    #[test]
    fn short_speech_passes_through() {
        let mut audio = tone(3.0, 0.5);
        audio.extend(tone(1.0, 0.0));
        let segs = run(&audio);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].samples.len(), 3 * 16_000);
    }

    #[test]
    fn long_speech_is_cut_at_a_breath_after_the_soft_limit() {
        // 4 s, a 200 ms breath (quiet but above the VAD's speech threshold), 8 s, silence.
        let mut audio = tone(6.0, 0.5);
        audio.extend(tone(0.2, 0.06));
        audio.extend(tone(8.0, 0.5));
        audio.extend(tone(1.0, 0.0));
        let segs = run(&audio);
        assert!(segs.len() >= 2, "{:?}", segs.iter().map(secs).collect::<Vec<_>>());
        let (_, first_end) = secs(&segs[0]);
        assert!((6.0..6.2).contains(&first_end), "cut inside the breath, got {first_end}");
        // Contiguous, nothing duplicated or lost.
        for w in segs.windows(2) {
            assert_eq!(w[0].end(), w[1].start);
        }
        // A cut may land in the trailing silence the detector waits through before it closes.
        let total = segs.iter().map(|s| s.samples.len()).sum::<usize>() as f32 / 16_000.0;
        assert!((14.2..14.7).contains(&total), "{total}");
    }

    #[test]
    fn speech_without_a_breath_is_cut_at_the_hard_limit() {
        let mut audio = tone(20.0, 0.5);
        audio.extend(tone(1.0, 0.0));
        let segs = run(&audio);
        assert!(segs.len() >= 3);
        for s in &segs[..segs.len() - 1] {
            let d = s.samples.len() as f32 / 16_000.0;
            assert!((2.0..=9.2).contains(&d), "piece of {d} s");
        }
        let total = segs.iter().map(|s| s.samples.len()).sum::<usize>() as f32 / 16_000.0;
        assert!((20.0..20.5).contains(&total), "{total}");
    }

    fn assert_whole(segs: &[SpeechSegment], seconds: std::ops::Range<f32>) {
        for w in segs.windows(2) {
            assert_eq!(w[0].end(), w[1].start, "{:?}", segs.iter().map(secs).collect::<Vec<_>>());
        }
        let total = segs.iter().map(|s| s.samples.len()).sum::<usize>() as f32 / 16_000.0;
        assert!(seconds.contains(&total), "{total}");
    }

    #[test]
    fn a_cut_just_before_the_end_of_speech_is_undone() {
        // No breath, and the speech ends 0.4 s after the hard limit: one segment, not 9 s + 0.4 s.
        let mut audio = tone(9.4, 0.5);
        audio.extend(tone(1.0, 0.0));
        let segs = run(&audio);
        assert_eq!(segs.len(), 1, "{:?}", segs.iter().map(secs).collect::<Vec<_>>());
        assert_whole(&segs, 9.4..9.41);
    }

    #[test]
    fn large_chunks_merge_only_a_short_rest() {
        // File transcription feeds 1 s at a time: the rest closes in the same chunk either way,
        // so only its length decides. 0.4 s after the cut merges; about 2 s does not.
        let feed = |speech: f32| {
            let mut vad = SplittingVad::new(Box::new(EnergyVad::new(500)), SplitOptions::default());
            let mut audio = tone(speech, 0.5);
            audio.extend(tone(1.5, 0.0));
            let mut out = Vec::new();
            for chunk in audio.chunks(16_000) {
                vad.accept(chunk);
                while let Some(s) = vad.pop() {
                    out.push(s);
                }
            }
            vad.flush();
            while let Some(s) = vad.pop() {
                out.push(s);
            }
            out
        };
        let short = feed(9.4);
        assert_eq!(short.len(), 1, "{:?}", short.iter().map(secs).collect::<Vec<_>>());
        let long = feed(11.0);
        assert_eq!(long.len(), 2, "{:?}", long.iter().map(secs).collect::<Vec<_>>());
        assert_whole(&long, 11.0..11.01);
    }

    #[test]
    fn a_held_cut_is_released_when_speech_goes_on() {
        // The first piece is out while the speech is still going (well before it ends at 14 s).
        let switch = Arc::new(AtomicBool::new(true));
        let mut vad = SplittingVad::new(Box::new(EnergyVad::new(500)), SplitOptions::default()).with_switch(switch);
        let audio = tone(14.0, 0.5);
        let mut first_at = None;
        for (i, chunk) in audio.chunks(320).enumerate() {
            vad.accept(chunk);
            if vad.pop().is_some() && first_at.is_none() {
                first_at = Some(i as f32 * 0.02);
                assert!(vad.is_speech());
            }
        }
        let t = first_at.expect("a piece before the end");
        assert!((9.0..10.5).contains(&t), "released at {t}");
    }

    #[test]
    fn flushing_releases_a_held_cut() {
        let switch = Arc::new(AtomicBool::new(true));
        let mut vad = SplittingVad::new(Box::new(EnergyVad::new(500)), SplitOptions::default()).with_switch(switch);
        for chunk in tone(9.5, 0.5).chunks(320) {
            vad.accept(chunk);
        }
        vad.flush();
        let mut segs = Vec::new();
        while let Some(s) = vad.pop() {
            segs.push(s);
        }
        assert_eq!(segs.len(), 1, "{:?}", segs.iter().map(secs).collect::<Vec<_>>());
        assert_whole(&segs, 9.5..9.51);
    }

    #[test]
    fn switched_off_speech_passes_through_whole() {
        let mut audio = tone(20.0, 0.5);
        audio.extend(tone(1.0, 0.0));
        let segs = run_switched(&audio, |_| false);
        assert_eq!(segs.len(), 1, "{:?}", segs.iter().map(secs).collect::<Vec<_>>());
        assert_eq!(segs[0].samples.len(), 20 * 16_000);
    }

    #[test]
    fn switching_off_mid_speech_neither_loses_nor_repeats_audio() {
        let mut audio = tone(20.0, 0.5);
        audio.extend(tone(1.0, 0.0));
        let segs = run_switched(&audio, |t| t < 12.0);
        // One cut at the hard limit before the switch, then the rest in one piece.
        assert_eq!(segs.len(), 2, "{:?}", segs.iter().map(secs).collect::<Vec<_>>());
        assert!(segs[0].samples.len() <= 9 * 16_000 + 3_200);
        assert_eq!(segs[0].start, Duration::ZERO);
        assert_whole(&segs, 20.0..20.01);
    }

    #[test]
    fn switching_on_mid_speech_applies_from_the_next_utterance() {
        // 30 s without a pause (longer than the search ring), silence, then 20 s more.
        let mut audio = tone(30.0, 0.5);
        audio.extend(tone(1.0, 0.0));
        audio.extend(tone(20.0, 0.5));
        audio.extend(tone(1.0, 0.0));
        let segs = run_switched(&audio, |t| t >= 25.0);
        let spans = segs.iter().map(secs).collect::<Vec<_>>();
        assert_eq!(segs[0].samples.len(), 30 * 16_000, "{spans:?}");
        assert!(segs.len() >= 4, "the second utterance is split: {spans:?}");
        // The first piece starts with up to 0.5 s of pre-roll from the silence before it.
        assert_whole(&segs[1..], 20.0..20.6);
    }
}
