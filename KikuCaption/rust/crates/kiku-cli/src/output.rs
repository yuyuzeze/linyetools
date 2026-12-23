//! Transcript rendering. The speaker markup matches the desktop export
//! (`kiku-storage`): `[HH:mm:ss] [S1] text` in txt, `S1: text` in srt, and a `speaker`
//! field in JSON only when a label exists.

use crate::args::OutputFormat;
use kiku_core::time::{clock, seconds_3, srt_time};
use kiku_speech::FileCaption;
use std::fmt::Write as _;

pub(crate) fn render(captions: &[FileCaption], format: OutputFormat, language: &str) -> String {
    match format {
        OutputFormat::Txt => render_txt(captions),
        OutputFormat::Srt => render_srt(captions),
        OutputFormat::Json => render_json(captions, language),
    }
}

fn label(caption: &FileCaption) -> Option<&str> {
    caption
        .speaker
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn render_txt(captions: &[FileCaption]) -> String {
    let mut out = String::new();
    for caption in captions {
        let text = caption.text.trim();
        if text.is_empty() {
            continue;
        }
        let _ = match label(caption) {
            Some(speaker) => writeln!(out, "[{}] [{speaker}] {text}", clock(caption.start)),
            None => writeln!(out, "[{}] {text}", clock(caption.start)),
        };
    }
    out
}

fn render_srt(captions: &[FileCaption]) -> String {
    let mut out = String::new();
    let mut index = 0u32;
    for caption in captions {
        let text = caption.text.trim();
        if text.is_empty() {
            continue;
        }
        index += 1;
        let start = caption.start;
        let end = caption.end.max(start);
        let body = match label(caption) {
            Some(speaker) => format!("{speaker}: {text}"),
            None => text.to_string(),
        };
        let _ = write!(
            out,
            "{index}\r\n{} --> {}\r\n{body}\r\n\r\n",
            srt_time(start),
            srt_time(end)
        );
    }
    out
}

fn render_json(captions: &[FileCaption], language: &str) -> String {
    let items: Vec<serde_json::Value> = captions
        .iter()
        .filter(|c| !c.text.trim().is_empty())
        .map(|caption| {
            // The language the desktop app stores on an API caption (Cantonese is `yue`).
            let detected = if kiku_core::is_auto_language(language) {
                kiku_core::segment_language(language, &caption.text)
            } else {
                language.to_string()
            };
            let mut item = serde_json::json!({
                "start": num(seconds_3(caption.start)),
                "end": num(seconds_3(caption.end.max(caption.start))),
                "language": detected,
                "text": caption.text.trim(),
            });
            if let (Some(speaker), Some(map)) = (label(caption), item.as_object_mut()) {
                map.insert("speaker".into(), speaker.into());
            }
            item
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::Value::Array(items))
        .unwrap_or_default()
        .replace('\n', "\r\n")
}

/// Whole seconds are written as `3`, matching the desktop `transcript.json`.
fn num(value: f64) -> serde_json::Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        serde_json::Value::from(value as i64)
    } else {
        serde_json::Value::from(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn cap(start_ms: u64, end_ms: u64, text: &str, speaker: Option<&str>) -> FileCaption {
        FileCaption {
            start: Duration::from_millis(start_ms),
            end: Duration::from_millis(end_ms),
            text: text.into(),
            speaker: speaker.map(str::to_string),
        }
    }

    #[test]
    fn txt_matches_the_desktop_export() {
        let lines = [
            cap(2000, 3500, " こんにちは ", Some("S1")),
            cap(4000, 5000, "次です", None),
            cap(6000, 7000, "  ", Some("S2")),
        ];
        let txt = render(&lines, OutputFormat::Txt, "ja");
        assert_eq!(txt, "[00:00:02] [S1] こんにちは\n[00:00:04] 次です\n");
        assert!(!txt.contains('\r'));
    }

    #[test]
    fn srt_uses_crlf_and_speaker_prefix() {
        let lines = [cap(0, 1500, "あ", Some("S1")), cap(1500, 1000, "い", None)];
        let srt = render(&lines, OutputFormat::Srt, "ja");
        assert_eq!(
            srt,
            "1\r\n00:00:00,000 --> 00:00:01,500\r\nS1: あ\r\n\r\n2\r\n00:00:01,500 --> 00:00:01,500\r\nい\r\n\r\n"
        );
    }

    #[test]
    fn json_omits_a_missing_speaker_and_writes_whole_seconds_as_integers() {
        let lines = [
            cap(2000, 3500, "あ", Some("S1")),
            cap(4000, 5000, "い", Some("  ")),
        ];
        let json = render(&lines, OutputFormat::Json, "ja");
        assert!(json.contains("\r\n"), "{json}");
        assert!(json.contains("\"start\": 2"), "{json}");
        assert!(json.contains("\"end\": 3.5"), "{json}");
        assert!(json.contains("\"speaker\": \"S1\""), "{json}");
        assert!(json.contains("\"language\": \"ja\""), "{json}");
        let mixed = render(&[cap(0, 1000, "Hello", None), cap(1000, 2000, "今天", None)], OutputFormat::Json, "auto");
        let value: serde_json::Value = serde_json::from_str(&mixed).unwrap();
        assert_eq!(value[0]["language"], "en");
        assert_eq!(value[1]["language"], "zh");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(value[1].get("speaker").is_none(), "{json}");
        assert_eq!(value[1]["text"], "い");
    }

    #[test]
    fn empty_input_is_empty_output() {
        assert_eq!(render(&[], OutputFormat::Txt, "ja"), "");
        assert_eq!(render(&[], OutputFormat::Srt, "ja"), "");
        assert_eq!(render(&[], OutputFormat::Json, "ja"), "[]");
    }
}
