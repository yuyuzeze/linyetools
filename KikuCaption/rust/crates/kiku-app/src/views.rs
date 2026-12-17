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
    /// "S1", "S2", … when speaker labels are on.
    pub speaker: Option<String>,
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
            // The meeting minutes (minutes.json / meeting-minutes.md).
            summary_exists: kiku_ai::minutes::minutes_path(std::path::Path::new(&m.output_directory)).is_file(),
            summary_path: kiku_ai::minutes::markdown_path(std::path::Path::new(&m.output_directory)).display().to_string(),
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
    /// "S1", "S2", … when the line has a speaker.
    pub speaker: Option<String>,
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
            speaker: seg.speaker.clone(),
        }
    }
}

/// History segments for the timeline: confirmed lines only, in order.
pub fn timeline_segments(stored: &[StoredSegment]) -> Vec<SegmentView> {
    let mut rows: Vec<&StoredSegment> = stored.iter().filter(|s| s.segment.status != TranscriptStatus::Partial).collect();
    rows.sort_by_key(|s| s.sequence_number);
    rows.into_iter().map(SegmentView::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiku_core::time::now_local;
    use kiku_core::{MeetingSession, TranscriptSegment, TranslationErrorCode, TranslationJobState};
    use std::time::Duration;
    use uuid::Uuid;

    fn segment(seq: i64, status: TranscriptStatus, translation: Option<&str>) -> StoredSegment {
        StoredSegment {
            segment: TranscriptSegment {
                id: Uuid::new_v4(),
                session_id: Uuid::nil(),
                start: Duration::from_millis(1_500),
                end: Duration::from_millis(3_250),
                language: "ja".into(),
                text: format!("line {seq}"),
                translation: translation.map(str::to_string),
                status,
                confidence: None,
                speaker: None,
                created_at: now_local(),
            },
            sequence_number: seq,
        }
    }

    fn session(dir: &str, recording: Option<&str>) -> StoredSession {
        StoredSession {
            session: MeetingSession {
                id: Uuid::new_v4(),
                started_at: now_local(),
                ended_at: None,
                recognition_language: "ja".into(),
                output_directory: dir.into(),
                recording_path: recording.map(str::to_string),
                translation_enabled: None,
                translation_source: None,
                translation_target: Some("zh".into()),
                translation_model: None,
            },
            state: "Completed".into(),
            segment_count: 3,
        }
    }

    #[test]
    fn segment_translation_state_follows_status_and_text() {
        assert_eq!(SegmentView::from(&segment(1, TranscriptStatus::Translated, Some("译文"))).translation_state, "translated");
        // Translated without text (a legacy row) shows nothing rather than an empty translation.
        assert_eq!(SegmentView::from(&segment(1, TranscriptStatus::Translated, Some("  "))).translation_state, "none");
        assert_eq!(SegmentView::from(&segment(1, TranscriptStatus::TranslationFailed, None)).translation_state, "failed");
        assert_eq!(SegmentView::from(&segment(1, TranscriptStatus::Final, None)).translation_state, "none");
    }

    #[test]
    fn segment_view_uses_milliseconds_and_n_format_ids() {
        let stored = segment(7, TranscriptStatus::Final, None);
        let view = SegmentView::from(&stored);
        assert_eq!((view.start_ms, view.end_ms, view.sequence), (1_500, 3_250, 7));
        assert_eq!(view.id.len(), 32);
        assert!(!view.id.contains('-'));
    }

    #[test]
    fn timeline_drops_partials_and_sorts_by_sequence() {
        let rows = vec![
            segment(3, TranscriptStatus::Final, None),
            segment(1, TranscriptStatus::Final, None),
            segment(2, TranscriptStatus::Partial, None),
        ];
        let seqs: Vec<i64> = timeline_segments(&rows).iter().map(|s| s.sequence).collect();
        assert_eq!(seqs, vec![1, 3]);
    }

    #[test]
    fn meeting_view_reports_only_existing_recordings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        let file = dir.path().join("meeting.mp4");
        std::fs::write(&file, b"x").unwrap();

        let with = MeetingView::from_stored(&session(&root, Some(&file.display().to_string())), false);
        assert!(with.has_recording);
        let missing = MeetingView::from_stored(&session(&root, Some(&dir.path().join("gone.mp4").display().to_string())), false);
        assert!(!missing.has_recording);
        let blank = MeetingView::from_stored(&session(&root, Some("  ")), true);
        assert!(!blank.has_recording && blank.recording_path.is_none() && blank.is_live);
        assert!(!with.summary_exists);
        assert!(with.summary_path.starts_with(&root));
        assert_eq!(with.translation_target.as_deref(), Some("zh"));
    }

    #[test]
    fn views_serialize_in_camel_case() {
        let outcome = TranslationOutcome {
            segment_id: Uuid::new_v4(),
            state: TranslationJobState::Succeeded,
            translation: Some("你好".into()),
            error: TranslationErrorCode::None,
        };
        let json = serde_json::to_value(TranslationView::from(&outcome)).unwrap();
        assert_eq!(json["state"], "Succeeded");
        assert_eq!(json["error"], "None");
        assert_eq!(json["segmentId"].as_str().unwrap().len(), 32);
        let caption = serde_json::to_value(CaptionView {
            kind: "final",
            text: "t".into(),
            segment_id: None,
            start_ms: 0,
            end_ms: 1,
            created_at: None,
            translating: true,
            speaker: Some("S1".into()),
        })
        .unwrap();
        assert!(caption.get("startMs").is_some() && caption.get("segmentId").is_some());
        assert_eq!(caption["speaker"], "S1");
    }

    #[test]
    fn segment_view_keeps_the_speaker_label() {
        let mut stored = segment(1, TranscriptStatus::Final, None);
        stored.segment.speaker = Some("S2".into());
        let view = SegmentView::from(&stored);
        assert_eq!(view.speaker.as_deref(), Some("S2"));
        assert_eq!(serde_json::to_value(&view).unwrap()["speaker"], "S2");
    }
}
