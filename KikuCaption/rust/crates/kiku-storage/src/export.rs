//! Readable per-session files: transcript.json/.txt/.srt, translation.srt and session.json.

use crate::{StorageError, TranscriptStore};
use kiku_core::time::{clock, seconds_3, srt_time, to_iso};
use kiku_core::{id_n, StoredSegment, StoredSession, TranscriptStatus};
use serde_json::json;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use uuid::Uuid;

pub const DATA_FORMAT_VERSION: i32 = 2;

/// Writes `content` to `path.tmp`, flushes it to disk, then renames over `path`.
pub fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

pub struct Exporter {
    app_version: String,
}

impl Exporter {
    pub fn new(app_version: impl Into<String>) -> Self {
        Self { app_version: app_version.into() }
    }

    pub fn export(&self, store: &TranscriptStore, session_id: Uuid, output_directory: &Path) -> Result<(), StorageError> {
        let stored = store
            .get_session(session_id)?
            .ok_or_else(|| StorageError::msg("session_not_found", "找不到会话，无法导出。"))?;
        // A confirmed line stays through its translation lifecycle; only Partial is excluded.
        let segments: Vec<StoredSegment> = store
            .get_segments(session_id)?
            .into_iter()
            .filter(|s| s.segment.status != TranscriptStatus::Partial && !s.segment.text.trim().is_empty())
            .collect();
        let translated: Vec<&StoredSegment> = segments
            .iter()
            .filter(|s| {
                s.segment.status == TranscriptStatus::Translated
                    && s.segment.translation.as_deref().is_some_and(|t| !t.trim().is_empty())
            })
            .collect();

        std::fs::create_dir_all(output_directory)?;
        // Display names live in speakers.json. JSON keeps the stored label (S1); txt/srt show the name.
        let names = crate::load_speaker_names(output_directory);
        write_atomic(&output_directory.join("transcript.json"), &transcript_json(&segments))?;
        write_atomic(&output_directory.join("transcript.txt"), &transcript_txt(&segments, &names))?;
        let originals: Vec<String> = segments.iter().map(|s| with_speaker(s, &names)).collect();
        write_atomic(
            &output_directory.join("transcript.srt"),
            &srt(segments.iter().zip(originals.iter().map(String::as_str))),
        )?;
        if !translated.is_empty() {
            write_atomic(
                &output_directory.join("translation.srt"),
                &srt(translated.iter().map(|s| (*s, s.segment.translation.as_deref().unwrap_or("").trim()))),
            )?;
        }
        write_atomic(
            &output_directory.join("session.json"),
            &self.session_json(&stored, segments.len(), translated.len()),
        )?;
        Ok(())
    }

    fn session_json(&self, stored: &StoredSession, segment_count: usize, translated_count: usize) -> String {
        let s = &stored.session;
        // Legacy sessions (pre-v3) have no direction snapshot: infer the historical ja→zh behaviour.
        let any = translated_count > 0;
        let enabled = s.translation_enabled.unwrap_or(any);
        let source = s
            .translation_source
            .clone()
            .unwrap_or_else(|| if any { "ja".into() } else { s.recognition_language.clone() });
        let target = s.translation_target.clone().or_else(|| any.then(|| "zh".to_string()));
        let v = json!({
            "sessionId": id_n(&s.id),
            "startedAt": to_iso(&s.started_at),
            "endedAt": s.ended_at.as_ref().map(to_iso),
            "recognitionLanguage": s.recognition_language,
            "state": stored.state,
            "outputDirectory": s.output_directory,
            "recordingPath": s.recording_path,
            "segmentCount": segment_count,
            "translatedCount": translated_count,
            "translationEnabled": enabled,
            "translationSource": source,
            "translationTarget": target,
            "translationModel": s.translation_model,
            "appVersion": self.app_version,
            "dataFormatVersion": DATA_FORMAT_VERSION,
        });
        pretty(&v)
    }
}

fn transcript_json(segments: &[StoredSegment]) -> String {
    let items: Vec<_> = segments
        .iter()
        .map(|s| {
            let g = &s.segment;
            let mut item = json!({
                "id": id_n(&g.id),
                "sessionId": id_n(&g.session_id),
                "sequenceNumber": s.sequence_number,
                "start": num(seconds_3(g.start)),
                "end": num(seconds_3(g.end)),
                "language": g.language,
                "text": g.text,
                "translation": g.translation,
                "status": g.status.as_str(),
                "confidence": g.confidence.map(num),
                "createdAt": to_iso(&g.created_at),
            });
            // Only present when known, so files without speakers stay identical to older ones.
            if let (Some(speaker), Some(map)) = (g.speaker.as_deref(), item.as_object_mut()) {
                map.insert("speaker".into(), speaker.into());
            }
            item
        })
        .collect();
    pretty(&serde_json::Value::Array(items))
}

/// The display name from `speakers.json` when one is set; otherwise the stored label.
fn speaker_name<'a>(label: &'a str, names: &'a HashMap<String, String>) -> &'a str {
    names.get(label).map(String::as_str).filter(|name| !name.trim().is_empty()).unwrap_or(label)
}

/// "[HH:mm:ss] text" per line (or "[HH:mm:ss] [S1] text" with a speaker), LF endings.
fn transcript_txt(segments: &[StoredSegment], names: &HashMap<String, String>) -> String {
    let mut b = String::new();
    for s in segments {
        let text = s.segment.text.trim();
        let _ = match s.segment.speaker.as_deref() {
            Some(speaker) => writeln!(b, "[{}] [{}] {text}", clock(s.segment.start), speaker_name(speaker, names)),
            None => writeln!(b, "[{}] {text}", clock(s.segment.start)),
        };
    }
    b
}

/// "S1: text" when the segment has a speaker; used for the original-language SRT only.
fn with_speaker(s: &StoredSegment, names: &HashMap<String, String>) -> String {
    let text = s.segment.text.trim();
    match s.segment.speaker.as_deref() {
        Some(speaker) => format!("{}: {text}", speaker_name(speaker, names)),
        None => text.to_string(),
    }
}

/// SRT with CRLF endings, contiguous numbering, end clamped to start.
fn srt<'a>(items: impl Iterator<Item = (&'a StoredSegment, &'a str)>) -> String {
    let mut b = String::new();
    for (i, (s, text)) in items.enumerate() {
        let start = s.segment.start;
        let end = s.segment.end.max(start);
        let _ = write!(b, "{}\r\n{} --> {}\r\n{}\r\n\r\n", i + 1, srt_time(start), srt_time(end), text);
    }
    b
}

/// Matches System.Text.Json's indented output on Windows: two-space indent, CRLF line breaks, CJK
/// unescaped. Raw newlines only come from the formatter (newlines inside strings are escaped).
fn pretty(v: &serde_json::Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default().replace('\n', "\r\n")
}

/// .NET writes a whole double as `3`, not `3.0`.
fn num(x: f64) -> serde_json::Value {
    if x.fract() == 0.0 && x.abs() < 9.0e15 {
        serde_json::Value::from(x as i64)
    } else {
        serde_json::Value::from(x)
    }
}
