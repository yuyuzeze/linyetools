//! App-side gate for meeting summaries. The model call stays in [`crate::summary`]; this module
//! only decides when a summary is allowed and which confirmed captions go into the request.

use crate::summary::{self, MeetingType, SummaryRequest, SummarySegment, PROMPT_VERSION};
use kiku_core::{SessionState, StoredSegment, TranscriptStatus};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct SummaryContext {
    pub session_id: Uuid,
    pub session_directory: PathBuf,
    pub source_language: String,
    pub session_date: kiku_core::time::Instant,
    pub state: SessionState,
    pub final_count: usize,
}

/// A summary is allowed only after the session has left the busy states and has a final caption.
pub fn can_generate(state: SessionState, final_count: usize) -> bool {
    let busy = matches!(state, SessionState::Preflight | SessionState::Starting | SessionState::Running | SessionState::Stopping);
    !busy && final_count > 0
}

pub fn is_confirmed_original(status: TranscriptStatus) -> bool {
    matches!(status, TranscriptStatus::Final | TranscriptStatus::Translated | TranscriptStatus::TranslationFailed)
}

/// Confirmed originals in sequence order, with their neutral speaker labels. Translations are never sent.
pub fn confirmed_segments(stored: &[StoredSegment]) -> Vec<SummarySegment> {
    let mut rows: Vec<_> = stored.iter().filter(|s| is_confirmed_original(s.segment.status)).collect();
    rows.sort_by_key(|s| s.sequence_number);
    rows.into_iter()
        .map(|s| SummarySegment {
            sequence: s.sequence_number,
            start: s.segment.start,
            end: s.segment.end,
            text: s.segment.text.clone(),
            speaker: s.segment.speaker.clone(),
        })
        .collect()
}

pub fn load_stats(stored: &[StoredSegment]) -> (usize, Duration, Duration) {
    let segments = confirmed_segments(stored);
    let (start, end) = summary::time_range(&segments);
    (segments.len(), start, end)
}

pub fn build_request(
    context: &SummaryContext,
    meeting_type: MeetingType,
    output_language: &str,
    model: &str,
    stored: &[StoredSegment],
) -> Result<SummaryRequest, crate::chat::ApiError> {
    if !can_generate(context.state, context.final_count) {
        return Err(crate::chat::ApiError::new(kiku_core::TranslationErrorCode::BadRequest, "当前会话状态不允许生成会议要点。"));
    }
    let segments = confirmed_segments(stored);
    if segments.is_empty() {
        return Err(crate::chat::ApiError::new(kiku_core::TranslationErrorCode::BadRequest, "该会话没有可用于生成要点的原文字幕。"));
    }
    Ok(SummaryRequest {
        session_id: context.session_id,
        session_directory: context.session_directory.clone(),
        meeting_type,
        output_language: output_language.into(),
        model: model.into(),
        prompt_version: PROMPT_VERSION,
        session_date: context.session_date,
        segments,
    })
}

pub fn summary_path(session_directory: &Path) -> Result<PathBuf, crate::chat::ApiError> {
    summary::safe_path(session_directory, summary::DEFAULT_FILE_NAME)
}

pub fn summary_exists(session_directory: &Path) -> bool {
    summary_path(session_directory).is_ok_and(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiku_core::time::now_utc;
    use kiku_core::{TranscriptSegment, TranscriptStatus};

    fn stored(status: TranscriptStatus, text: &str, seq: i64) -> StoredSegment {
        StoredSegment {
            sequence_number: seq,
            segment: TranscriptSegment {
                id: Uuid::nil(),
                session_id: Uuid::nil(),
                start: Duration::from_secs(seq as u64),
                end: Duration::from_secs(seq as u64 + 1),
                language: "ja".into(),
                text: text.into(),
                translation: Some("译文".into()),
                status,
                confidence: None,
                speaker: None,
                created_at: now_utc(),
            },
        }
    }

    fn context(state: SessionState, final_count: usize) -> SummaryContext {
        SummaryContext {
            session_id: Uuid::nil(),
            session_directory: PathBuf::from("meetings"),
            source_language: "ja".into(),
            session_date: now_utc(),
            state,
            final_count,
        }
    }

    #[test]
    fn busy_sessions_and_empty_originals_are_rejected() {
        assert!(!can_generate(SessionState::Running, 3));
        assert!(can_generate(SessionState::Completed, 1));
        let rows = vec![stored(TranscriptStatus::Partial, "途中", 1)];
        let err = build_request(&context(SessionState::Completed, 1), MeetingType::SinglePresenter, "zh", "m", &rows).unwrap_err();
        assert!(err.to_string().contains("原文字幕"));
        let err = build_request(&context(SessionState::Running, 1), MeetingType::GroupDiscussion, "zh", "m", &rows).unwrap_err();
        assert!(err.to_string().contains("状态"));
    }

    #[test]
    fn request_uses_original_text_of_terminal_captions() {
        let rows = vec![
            stored(TranscriptStatus::Translated, "原文", 2),
            stored(TranscriptStatus::Partial, "忽略", 3),
            stored(TranscriptStatus::Final, "先", 1),
        ];
        let (count, start, end) = load_stats(&rows);
        assert_eq!((count, start, end), (2, Duration::from_secs(1), Duration::from_secs(3)));
        let request = build_request(&context(SessionState::Idle, 2), MeetingType::SinglePresenter, "zh", "live", &rows).unwrap();
        assert_eq!(request.segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["先", "原文"]);
        assert!(!request.segments.iter().any(|s| s.text.contains("译文")));
    }

    #[test]
    fn speaker_labels_are_carried_into_the_request() {
        let mut labelled = stored(TranscriptStatus::Final, "提案", 1);
        labelled.segment.speaker = Some("S2".into());
        let rows = vec![labelled, stored(TranscriptStatus::Final, "了解", 2)];
        let segments = confirmed_segments(&rows);
        assert_eq!(segments.iter().map(|s| s.speaker.as_deref()).collect::<Vec<_>>(), [Some("S2"), None]);
    }
}
