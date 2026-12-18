//! `minutes`: replays a finished transcript through the rolling minutes exactly as a live meeting
//! would run them, for tuning the prompt and the merge on real data.
//!
//! The meeting clock is simulated: a caption line becomes available at its end time, the rolling
//! task looks every [`ROLLING_POLL`] and runs [`minutes::advance`] once [`ROLLING_MIN_LINES`] new
//! lines wait or [`ROLLING_MAX_WAIT`] has passed with at least one, using the rolling (fast)
//! model. After the last line the closing pass runs with the summary model, as on stop.

use crate::error::CliError;
use kiku_ai::minutes::{self, Glossary, Minutes, MinutesJob, ROLLING_MAX_WAIT, ROLLING_MIN_LINES, ROLLING_POLL};
use kiku_ai::summary::{SummaryOptions, SummarySegment};
use kiku_ai::ChatClient;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) struct MinutesRun {
    pub transcript: PathBuf,
    pub out: PathBuf,
    /// Only lines starting in `[from, to)` seconds are used (their times are kept).
    pub from: f64,
    pub to: Option<f64>,
    pub language: String,
    pub meeting_type: String,
    pub model: String,
    pub fast_model: String,
    pub no_final: bool,
    pub trace: bool,
}

/// Lines of a `kiku-cli transcribe --format json` file or a meeting's `transcript.json`
/// (`start` / `end` in seconds or `startMs` / `endMs`, `text`, optional `speaker`). Sequence
/// numbers are the line order, starting at 1.
pub(crate) fn load_transcript(path: &Path) -> Result<Vec<SummarySegment>, CliError> {
    let text = std::fs::read_to_string(path).map_err(|e| CliError::new(format!("无法读取 {}：{e}", path.display())))?;
    let value: serde_json::Value =
        serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| CliError::new(format!("字幕 JSON 无效：{e}")))?;
    let items = value
        .as_array()
        .or_else(|| value.get("segments").and_then(|s| s.as_array()))
        .ok_or_else(|| CliError::new("字幕 JSON 应是数组，或含 segments 数组。"))?;
    let secs = |o: &serde_json::Value, s: &str, ms: &str| -> Option<Duration> {
        o.get(s).and_then(|v| v.as_f64()).map(Duration::from_secs_f64).or_else(|| o.get(ms).and_then(|v| v.as_u64()).map(Duration::from_millis))
    };
    let mut out = Vec::new();
    for item in items {
        let Some(text) = item.get("text").and_then(|t| t.as_str()).map(str::trim).filter(|t| !t.is_empty()) else { continue };
        let start = secs(item, "start", "startMs").unwrap_or_default();
        let end = secs(item, "end", "endMs").unwrap_or(start).max(start);
        let speaker = item.get("speaker").and_then(|s| s.as_str()).map(str::to_string);
        out.push(SummarySegment { sequence: out.len() as i64 + 1, start, end, text: text.to_string(), speaker });
    }
    Ok(out)
}

/// The number of lines available at each moment the rolling task would run (meeting clock).
/// Pure, so the schedule can be tested without a model.
pub(crate) fn rolling_schedule(lines: &[SummarySegment]) -> Vec<usize> {
    let Some(end) = lines.iter().map(|l| l.end).max() else { return Vec::new() };
    let mut out = Vec::new();
    let mut covered = 0usize;
    let mut last = Duration::ZERO;
    let mut t = Duration::ZERO;
    while t <= end {
        t += ROLLING_POLL;
        let available = lines.iter().filter(|l| l.end <= t).count();
        let pending = available.saturating_sub(covered);
        if pending == 0 || (pending < ROLLING_MIN_LINES && t.saturating_sub(last) < ROLLING_MAX_WAIT) {
            continue;
        }
        last = t;
        covered = available;
        out.push(available);
    }
    out
}

pub(crate) async fn run(job: MinutesRun, client: ChatClient) -> Result<(), CliError> {
    let all = load_transcript(&job.transcript)?;
    let from = Duration::from_secs_f64(job.from.max(0.0));
    let to = job.to.map(Duration::from_secs_f64);
    let lines: Vec<SummarySegment> = all
        .into_iter()
        .filter(|l| l.start >= from && to.is_none_or(|to| l.start < to))
        .collect();
    if lines.is_empty() {
        return Err(CliError::new("所选范围内没有字幕。"));
    }
    std::fs::create_dir_all(&job.out).map_err(|e| CliError::new(format!("无法创建 {}：{e}", job.out.display())))?;
    let trace = job.trace.then(|| job.out.join("trace.jsonl"));
    if let Some(t) = &trace {
        let _ = std::fs::remove_file(t);
    }
    let mjob = MinutesJob {
        client: &client,
        options: SummaryOptions::default(),
        dir: job.out.clone(),
        meeting_type: job.meeting_type.clone(),
        language: job.language.clone(),
        model: job.model.clone(),
        fast_model: job.fast_model.clone(),
        glossary: Glossary::default(),
        date: String::new(),
        trace,
    };
    eprintln!(
        "kiku-cli: {} 行（L{}–L{}），滚动模型 {}，收尾模型 {}",
        lines.len(),
        lines[0].sequence,
        lines[lines.len() - 1].sequence,
        mjob.model_for(false),
        mjob.model_for(true)
    );
    let mut current = Minutes::default();
    let mut requests = 0;
    // Shift the clock so the window starts at 0 (the trigger only depends on differences).
    let shifted: Vec<SummarySegment> = lines
        .iter()
        .map(|l| SummarySegment { start: l.start.saturating_sub(from), end: l.end.saturating_sub(from), ..l.clone() })
        .collect();
    for available in rolling_schedule(&shifted) {
        requests += minutes::advance(&mjob, &mut current, &lines[..available], false, |_| {}).await?;
        eprintln!(
            "  L{} 要点 {} 步骤 {} 问答 {}，请求 {requests}",
            lines[available - 1].sequence,
            current.points.len(),
            current.steps.len(),
            current.qa.len()
        );
    }
    if !job.no_final {
        requests += minutes::advance(&mjob, &mut current, &lines, true, |_| {}).await?;
    }
    eprintln!(
        "kiku-cli: 共 {requests} 次请求，{} 个要点，{} 个步骤，{} 个问答，{} 个章节：",
        current.points.len(),
        current.steps.len(),
        current.qa.len(),
        current.topics.len()
    );
    for t in &current.topics {
        println!("{}  L{}  {}{}", clock(t.start), t.start_line, t.title, if t.closed { "" } else { "（进行中）" });
    }
    eprintln!("kiku-cli: 已写入 {}", minutes::markdown_path(&job.out).display());
    Ok(())
}

fn clock(ms: u64) -> String {
    let t = ms / 1000;
    format!("{}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(seq: i64, end_s: u64) -> SummarySegment {
        SummarySegment { sequence: seq, start: Duration::from_secs(end_s.saturating_sub(2)), end: Duration::from_secs(end_s), text: "x".into(), speaker: None }
    }

    #[test]
    fn schedule_follows_the_live_triggers() {
        // 12 lines within the first 15 s poll: one run with all 12.
        let fast: Vec<_> = (1..=12).map(|i| line(i, 10)).collect();
        assert_eq!(rolling_schedule(&fast), vec![12]);
        // One line every 30 s: the 150 s wait triggers the runs.
        let slow: Vec<_> = (1..=12).map(|i| line(i, 30 * i as u64)).collect();
        let s = rolling_schedule(&slow);
        assert_eq!(s.first(), Some(&5));
        // The last two lines wait for the closing pass, as when the meeting stops.
        assert_eq!(s.last(), Some(&10));
        assert!(s.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn loads_cli_and_app_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.json");
        std::fs::write(&p, r#"[{"start":1.5,"end":3,"text":" a ","speaker":"S1"},{"start":4,"end":5,"text":""},{"start":6,"end":7,"text":"b"}]"#).unwrap();
        let l = load_transcript(&p).unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].sequence, l[0].text.as_str(), l[0].speaker.as_deref()), (1, "a", Some("S1")));
        assert_eq!((l[1].sequence, l[1].start), (2, Duration::from_secs(6)));
        std::fs::write(&p, r#"{"segments":[{"startMs":1000,"endMs":2000,"text":"c"}]}"#).unwrap();
        assert_eq!(load_transcript(&p).unwrap()[0].end, Duration::from_secs(2));
    }
}
