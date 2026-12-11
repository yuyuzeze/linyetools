//! The shapes the UI receives (camelCase JSON). Domain types stay in the crates.

use kiku_ai::TranslationOutcome;
use kiku_core::time::to_iso;
use kiku_core::{id_n, StoredSegment, StoredSession, TranscriptStatus};
use serde::Serialize;

/// A live caption. `partial` lines replace each other; `final` lines carry the stored segment id so
/// a later translation can attach to them.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CaptionView {
    pub kind: &'static str,
    pub text: String,
    pub segment_id: Option<String>,
    pub start_ms: u64,
    pub end_ms: u64,
    pub created_at: Option<String>,
    /// A translation was queued for this line.
    pub translating: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TranslationView {
    pub segment_id: String,
    /// `Succeeded`, `Failed`, `Cancelled`, … (the job state).
    pub state: String,
    pub translation: Option<String>,
    pub error: String,
}

impl From<&TranslationOutcome> for TranslationView {
    fn from(o: &TranslationOutcome) -> Self {
        Self {
            segment_id: id_n(&o.segment_id),
            state: o.state.as_str().to_string(),
            translation: o.translation.clone(),
            error: o.error.as_str().to_string(),
        }
    }
}

/// The meeting being shown (live or loaded from history).
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MeetingView {
    pub id: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub language: String,
    pub directory: String,
    pub recording_path: Option<String>,
    pub has_recording: bool,
    pub state: String,
    pub segment_count: i64,
    pub summary_exists: bool,
    pub summary_path: String,
    pub translation_enabled: bool,
    pub translation_target: Option<String>,
    pub is_live: bool,
}

impl MeetingView {
    pub fn from_stored(s: &StoredSession, is_live: bool) -> Self {
        let m = &s.session;
        let recording = m.recording_path.clone().filter(|p| !p.trim().is_empty());
        Self {
            id: id_n(&m.id),
            started_at: to_iso(&m.started_at),
            ended_at: m.ended_at.as_ref().map(to_iso),
            language: m.recognition_language.clone(),
            directory: m.output_directory.clone(),
            has_recording: recording.as_deref().is_some_and(|p| std::path::Path::new(p).is_file()),
            recording_path: recording,
            state: s.state.clone(),
            segment_count: s.segment_count,
            summary_exists: kiku_ai::summary_exists(std::path::Path::new(&m.output_directory)),
            summary_path: std::path::Path::new(&m.output_directory).join(kiku_ai::summary::DEFAULT_FILE_NAME).display().to_string(),
            translation_enabled: m.translation_enabled.unwrap_or(false),
            translation_target: m.translation_target.clone(),
            is_live,
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SegmentView {
    pub id: String,
    pub sequence: i64,
    pub start_ms: u64,
    pub end_ms: u64,
    pub created_at: String,
    pub text: String,
    pub translation: Option<String>,
    /// `none`, `translated` or `failed` — what the timeline shows under the line.
    pub translation_state: &'static str,
}

impl From<&StoredSegment> for SegmentView {
    fn from(s: &StoredSegment) -> Self {
        let seg = &s.segment;
        let translated = seg.translation.as_deref().is_some_and(|t| !t.trim().is_empty());
        let translation_state = match seg.status {
            TranscriptStatus::Translated if translated => "translated",
            TranscriptStatus::TranslationFailed => "failed",
            _ => "none",
        };
        Self {
            id: id_n(&seg.id),
            sequence: s.sequence_number,
            start_ms: seg.start.as_millis() as u64,
            end_ms: seg.end.as_millis() as u64,
            created_at: to_iso(&seg.created_at),
            text: seg.text.clone(),
            translation: seg.translation.clone(),
            translation_state,
        }
    }
}

/// History segments for the timeline: confirmed lines only, in order.
pub fn timeline_segments(stored: &[StoredSegment]) -> Vec<SegmentView> {
    let mut rows: Vec<&StoredSegment> = stored.iter().filter(|s| s.segment.status != TranscriptStatus::Partial).collect();
    rows.sort_by_key(|s| s.sequence_number);
    rows.into_iter().map(SegmentView::from).collect()
}
