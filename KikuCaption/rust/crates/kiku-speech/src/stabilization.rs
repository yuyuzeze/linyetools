//! Turning repeated full re-transcriptions into stable captions: local agreement between recent
//! candidates, finalization rules, and a short hold for unpunctuated fragments.

use kiku_core::time::now_utc;
use kiku_core::{TranscriptSegment, TranscriptStatus, TranscriptUpdate};
use std::collections::VecDeque;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq)]
pub struct ProgressiveCaptionOptions {
    pub partial_interval_ms: u64,
    pub recent_candidates: usize,
    pub silence_final_ms: u64,
    pub max_sentence_seconds: f64,
    pub max_wait_seconds: f64,
    pub stable_repeat_count: u32,
    pub short_fragment_max_runes: usize,
    pub short_fragment_hold_ms: u64,
    pub max_lines: u32,
    pub silence_rms_threshold: f64,
}

impl Default for ProgressiveCaptionOptions {
    fn default() -> Self {
        Self {
            partial_interval_ms: 2000,
            recent_candidates: 2,
            silence_final_ms: 700,
            max_sentence_seconds: 12.0,
            max_wait_seconds: 20.0,
            stable_repeat_count: 2,
            short_fragment_max_runes: 4,
            short_fragment_hold_ms: 500,
            max_lines: 4,
            silence_rms_threshold: 0.012,
        }
    }
}

impl ProgressiveCaptionOptions {
    pub fn validate(&self) -> Result<(), String> {
        fn range(v: f64, min: f64, max: f64, name: &str) -> Result<(), String> {
            if v < min || v > max { Err(format!("{name} must be in [{min}, {max}].")) } else { Ok(()) }
        }
        range(self.partial_interval_ms as f64, 500.0, 3000.0, "PartialIntervalMs")?;
        range(self.recent_candidates as f64, 2.0, 3.0, "RecentCandidates")?;
        range(self.silence_final_ms as f64, 500.0, 1500.0, "SilenceFinalMs")?;
        range(self.max_lines as f64, 1.0, 5.0, "MaxLines")?;
        range(self.short_fragment_max_runes as f64, 0.0, 10.0, "ShortFragmentMaxRunes")?;
        range(self.short_fragment_hold_ms as f64, 0.0, 2000.0, "ShortFragmentHoldMs")?;
        if self.stable_repeat_count < 1 {
            return Err("StableRepeatCount must be at least 1.".into());
        }
        if self.max_sentence_seconds <= 0.0 {
            return Err("MaxSentenceSeconds must be positive.".into());
        }
        if self.max_wait_seconds < self.max_sentence_seconds {
            return Err("MaxWaitSeconds must be at least MaxSentenceSeconds.".into());
        }
        range(self.silence_rms_threshold, 0.0, 1.0, "SilenceRmsThreshold")
    }
}

/// Character helpers that ignore whitespace ("significant" characters).
pub mod caption_text {
    const SENTENCE_ENDERS: [char; 8] = ['。', '．', '！', '？', '…', '.', '!', '?'];

    pub fn significant(text: &str) -> impl Iterator<Item = char> + '_ {
        text.chars().filter(|c| !c.is_whitespace())
    }

    pub fn significant_count(text: &str) -> usize {
        significant(text).count()
    }

    pub fn significant_starts_with(text: &str, prefix: &str) -> bool {
        let mut t = significant(text);
        significant(prefix).all(|p| t.next() == Some(p))
    }

    pub fn common_significant_prefix_count(candidates: &[&str]) -> usize {
        let seqs: Vec<Vec<char>> = candidates.iter().map(|c| significant(c).collect()).collect();
        let Some(min) = seqs.iter().map(Vec::len).min() else { return 0 };
        (0..min).take_while(|&k| seqs.iter().all(|s| s[k] == seqs[0][k])).count()
    }

    pub fn take_significant_prefix(text: &str, k: usize) -> String {
        if k == 0 {
            return String::new();
        }
        let mut out = String::new();
        let mut count = 0;
        for c in text.chars() {
            out.push(c);
            if !c.is_whitespace() {
                count += 1;
                if count == k {
                    break;
                }
            }
        }
        out
    }

    pub fn skip_significant_prefix(text: &str, k: usize) -> String {
        if k == 0 {
            return text.to_string();
        }
        let mut skipped = 0;
        let mut out = String::new();
        for c in text.chars() {
            if skipped < k {
                if !c.is_whitespace() {
                    skipped += 1;
                }
                continue;
            }
            out.push(c);
        }
        out.trim_start().to_string()
    }

    pub fn ends_with_sentence_punctuation(text: &str) -> bool {
        text.chars().rev().find(|c| !c.is_whitespace()).is_some_and(|c| SENTENCE_ENDERS.contains(&c))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum FinalizeReason {
    None,
    Silence,
    PunctuationStable,
    MaxSentenceLength,
    MaxWait,
    FlushRequested,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FinalizerSignals {
    pub has_pending_text: bool,
    pub ends_with_sentence_punctuation: bool,
    pub stable_unchanged_count: u32,
    pub silence_ms: u64,
    pub utterance_seconds: f64,
    pub wait_seconds: f64,
    pub flush_requested: bool,
}

pub fn evaluate(o: &ProgressiveCaptionOptions, s: &FinalizerSignals) -> FinalizeReason {
    if !s.has_pending_text {
        FinalizeReason::None
    } else if s.flush_requested {
        FinalizeReason::FlushRequested
    } else if s.utterance_seconds >= o.max_sentence_seconds {
        FinalizeReason::MaxSentenceLength
    } else if s.wait_seconds >= o.max_wait_seconds {
        FinalizeReason::MaxWait
    } else if s.silence_ms >= o.silence_final_ms {
        FinalizeReason::Silence
    } else if s.ends_with_sentence_punctuation && s.stable_unchanged_count >= o.stable_repeat_count {
        FinalizeReason::PunctuationStable
    } else {
        FinalizeReason::None
    }
}

/// Briefly holds short unpunctuated fragments so continuing speech can merge into them, while a
/// genuine short reply is still emitted once the hold elapses.
#[derive(Debug, Default)]
pub struct ShortFragmentGate {
    hold_start_ms: Option<u64>,
}

impl ShortFragmentGate {
    pub fn is_holding(&self) -> bool {
        self.hold_start_ms.is_some()
    }

    pub fn should_finalize(
        &mut self,
        o: &ProgressiveCaptionOptions,
        reason: FinalizeReason,
        significant_runes: usize,
        ends_with_punctuation: bool,
        now_ms: u64,
    ) -> bool {
        if matches!(reason, FinalizeReason::FlushRequested | FinalizeReason::MaxSentenceLength | FinalizeReason::MaxWait) {
            self.reset();
            return true;
        }
        let short = significant_runes > 0 && significant_runes <= o.short_fragment_max_runes && !ends_with_punctuation;
        if !short {
            self.reset();
            return true;
        }
        match self.hold_start_ms {
            None => {
                self.hold_start_ms = Some(now_ms);
                false
            }
            Some(start) if now_ms.saturating_sub(start) >= o.short_fragment_hold_ms => {
                self.reset();
                true
            }
            Some(_) => false,
        }
    }

    pub fn reset(&mut self) {
        self.hold_start_ms = None;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StabilizationResult {
    pub stable_text: String,
    pub partial_text: String,
    pub stable_advanced: bool,
    pub start: Duration,
    pub end: Duration,
}

/// Local agreement over the most recent candidates: the committed prefix only grows, and the
/// display text never shows less than it.
pub struct TranscriptStabilizer {
    recent_candidates: usize,
    session_id: Uuid,
    language: String,
    recent: VecDeque<String>,
    committed: String,
    last_partial: String,
    start: Duration,
    end: Duration,
    has_start: bool,
}

impl TranscriptStabilizer {
    pub fn new(options: &ProgressiveCaptionOptions, session_id: Uuid, language: &str) -> Self {
        Self {
            recent_candidates: options.recent_candidates,
            session_id,
            language: language.to_string(),
            recent: VecDeque::new(),
            committed: String::new(),
            last_partial: String::new(),
            start: Duration::ZERO,
            end: Duration::ZERO,
            has_start: false,
        }
    }

    pub fn process(&mut self, update: &TranscriptUpdate) -> StabilizationResult {
        use caption_text::*;
        let text = update.text.trim();
        if !self.has_start {
            self.start = update.start;
            self.has_start = true;
        }
        self.end = update.end;

        self.recent.push_back(text.to_string());
        while self.recent.len() > self.recent_candidates {
            self.recent.pop_front();
        }
        if text.is_empty() {
            return self.result(false);
        }

        let candidates: Vec<&str> = self.recent.iter().map(String::as_str).filter(|c| !c.is_empty()).collect();
        let common = if candidates.len() >= 2 { common_significant_prefix_count(&candidates) } else { 0 };
        let common_text = take_significant_prefix(text, common);

        let mut advanced = false;
        if significant_starts_with(&common_text, &self.committed)
            && significant_count(&common_text) > significant_count(&self.committed)
        {
            self.committed = common_text;
            advanced = true;
        }
        self.last_partial =
            if significant_starts_with(text, &self.committed) { text.to_string() } else { self.committed.clone() };
        self.result(advanced)
    }

    fn result(&self, advanced: bool) -> StabilizationResult {
        StabilizationResult {
            stable_text: self.committed.clone(),
            partial_text: self.last_partial.clone(),
            stable_advanced: advanced,
            start: self.start,
            end: self.end,
        }
    }

    /// Emits the fullest known text (the latest candidate, never the more conservative agreed
    /// prefix, so a hard finalize never drops an already-transcribed tail) and resets.
    pub fn flush(&mut self, end: Duration) -> Vec<TranscriptSegment> {
        let text = if self.last_partial.is_empty() { &self.committed } else { &self.last_partial }.trim().to_string();
        let mut segments = Vec::new();
        if !text.is_empty() {
            segments.push(TranscriptSegment {
                id: Uuid::new_v4(),
                session_id: self.session_id,
                start: if self.has_start { self.start } else { Duration::ZERO },
                end,
                language: self.language.clone(),
                text,
                translation: None,
                status: TranscriptStatus::Final,
                confidence: None,
                speaker: None,
                created_at: now_utc(),
            });
        }
        self.recent.clear();
        self.committed.clear();
        self.last_partial.clear();
        self.start = Duration::ZERO;
        self.end = Duration::ZERO;
        self.has_start = false;
        segments
    }
}

#[cfg(test)]
mod tests {
    use super::caption_text::*;
    use super::*;
    use kiku_core::TranscriptUpdateKind;

    fn update(text: &str, end_s: u64) -> TranscriptUpdate {
        TranscriptUpdate {
            session_id: Uuid::nil(),
            kind: TranscriptUpdateKind::FinalCandidate,
            start: Duration::from_secs(1),
            end: Duration::from_secs(end_s),
            text: text.into(),
            confidence: None,
            sequence: 0,
        }
    }

    #[test]
    fn caption_text_ignores_whitespace() {
        assert_eq!(significant_count(" a b\tc "), 3);
        assert!(significant_starts_with("a b c", "ab"));
        assert!(!significant_starts_with("ab", "abc"));
        assert_eq!(common_significant_prefix_count(&["今日は 会議", "今日は会話"]), 4);
        assert_eq!(common_significant_prefix_count(&[]), 0);
        assert_eq!(take_significant_prefix("a b c", 2), "a b");
        assert_eq!(skip_significant_prefix("a b c", 2), "c");
        assert!(ends_with_sentence_punctuation("です。 "));
        assert!(!ends_with_sentence_punctuation("です"));
        assert!(!ends_with_sentence_punctuation("  "));
    }

    #[test]
    fn stabilizer_commits_only_agreed_prefix_and_flushes_latest_text() {
        let o = ProgressiveCaptionOptions::default();
        let mut s = TranscriptStabilizer::new(&o, Uuid::nil(), "ja");
        let r = s.process(&update("今日は", 2));
        assert_eq!((r.stable_text.as_str(), r.partial_text.as_str(), r.stable_advanced), ("", "今日は", false));
        let r = s.process(&update("今日はいい天気", 3));
        assert_eq!((r.stable_text.as_str(), r.partial_text.as_str(), r.stable_advanced), ("今日は", "今日はいい天気", true));
        // An empty candidate leaves the state alone.
        let r = s.process(&update("  ", 4));
        assert_eq!(r.partial_text, "今日はいい天気");
        // A contradicting candidate never shows less than the committed prefix.
        let r = s.process(&update("京都", 5));
        assert_eq!(r.partial_text, "今日は");
        let r = s.process(&update("今日はいい天気です", 6));
        let segs = s.flush(Duration::from_secs(7));
        assert_eq!(r.partial_text, "今日はいい天気です");
        assert_eq!(segs.len(), 1);
        assert_eq!((segs[0].text.as_str(), segs[0].start, segs[0].end), ("今日はいい天気です", Duration::from_secs(1), Duration::from_secs(7)));
        assert!(s.flush(Duration::from_secs(8)).is_empty());
    }

    #[test]
    fn finalizer_priorities() {
        let o = ProgressiveCaptionOptions::default();
        let base = FinalizerSignals {
            has_pending_text: true,
            ends_with_sentence_punctuation: false,
            stable_unchanged_count: 0,
            silence_ms: 0,
            utterance_seconds: 1.0,
            wait_seconds: 1.0,
            flush_requested: false,
        };
        assert_eq!(evaluate(&o, &base), FinalizeReason::None);
        assert_eq!(evaluate(&o, &FinalizerSignals { has_pending_text: false, flush_requested: true, ..base }), FinalizeReason::None);
        assert_eq!(evaluate(&o, &FinalizerSignals { flush_requested: true, utterance_seconds: 99.0, ..base }), FinalizeReason::FlushRequested);
        assert_eq!(evaluate(&o, &FinalizerSignals { utterance_seconds: 12.0, ..base }), FinalizeReason::MaxSentenceLength);
        assert_eq!(evaluate(&o, &FinalizerSignals { wait_seconds: 20.0, ..base }), FinalizeReason::MaxWait);
        assert_eq!(evaluate(&o, &FinalizerSignals { silence_ms: 700, ..base }), FinalizeReason::Silence);
        let punct = FinalizerSignals { ends_with_sentence_punctuation: true, stable_unchanged_count: 2, ..base };
        assert_eq!(evaluate(&o, &punct), FinalizeReason::PunctuationStable);
    }

    #[test]
    fn short_fragments_are_held_then_released() {
        let o = ProgressiveCaptionOptions::default();
        let mut g = ShortFragmentGate::default();
        assert!(!g.should_finalize(&o, FinalizeReason::Silence, 2, false, 1000));
        assert!(g.is_holding());
        assert!(!g.should_finalize(&o, FinalizeReason::Silence, 2, false, 1400));
        assert!(g.should_finalize(&o, FinalizeReason::Silence, 2, false, 1500));
        assert!(g.should_finalize(&o, FinalizeReason::Silence, 2, true, 0));
        assert!(g.should_finalize(&o, FinalizeReason::Silence, 5, false, 0));
        assert!(!g.should_finalize(&o, FinalizeReason::Silence, 1, false, 0));
        assert!(g.should_finalize(&o, FinalizeReason::MaxWait, 1, false, 1));
        assert!(!g.is_holding());
    }

    #[test]
    fn options_validation() {
        assert!(ProgressiveCaptionOptions::default().validate().is_ok());
        let bad = ProgressiveCaptionOptions { max_wait_seconds: 5.0, ..Default::default() };
        assert!(bad.validate().is_err());
        assert!(ProgressiveCaptionOptions { partial_interval_ms: 100, ..Default::default() }.validate().is_err());
    }
}
