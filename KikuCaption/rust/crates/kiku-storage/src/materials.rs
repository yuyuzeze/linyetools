//! The terms a meeting took from its pre-meeting materials: `<meeting dir>/materials.json`.
//!
//! Only the terms are stored, never the pasted or extracted text (that would keep meeting content
//! the user did not ask to keep). They are read again when the minutes are regenerated, so a
//! finished meeting keeps spelling its terms the way it was recorded.

use kiku_core::materials::MeetingTerm;
use std::path::Path;

pub const MATERIALS_FILE: &str = "materials.json";
const VERSION: i64 = 1;

/// The meeting's temporary terms (empty when it had none, or the file is unreadable).
pub fn load_terms(dir: &Path) -> Vec<MeetingTerm> {
    std::fs::read_to_string(dir.join(MATERIALS_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')).ok())
        .and_then(|value| serde_json::from_value::<Vec<MeetingTerm>>(value.get("terms")?.clone()).ok())
        .unwrap_or_default()
}

/// Writes the terms; an empty list removes the file, so a meeting without materials has none.
pub fn save_terms(dir: &Path, terms: &[MeetingTerm]) -> std::io::Result<()> {
    let path = dir.join(MATERIALS_FILE);
    if terms.is_empty() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        };
    }
    let value = serde_json::json!({ "version": VERSION, "terms": terms });
    crate::write_atomic(&path, &serde_json::to_string_pretty(&value).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(name: &str, heard: &[&str]) -> MeetingTerm {
        MeetingTerm { name: name.into(), heard: heard.iter().map(|h| h.to_string()).collect() }
    }

    #[test]
    fn terms_round_trip_and_nothing_is_stored_for_a_meeting_without_them() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_terms(dir.path()).is_empty());
        save_terms(dir.path(), &[]).unwrap();
        assert!(!dir.path().join(MATERIALS_FILE).exists(), "no file without terms");

        save_terms(dir.path(), &[term("Claude", &["クロード"]), term("KIKU", &[])]).unwrap();
        assert_eq!(load_terms(dir.path()), vec![term("Claude", &["クロード"]), term("KIKU", &[])]);
        // The raw text of the materials is never part of the file.
        let text = std::fs::read_to_string(dir.path().join(MATERIALS_FILE)).unwrap();
        assert!(text.contains("\"version\": 1") && !text.contains("MATERIALS"), "{text}");

        save_terms(dir.path(), &[]).unwrap();
        assert!(load_terms(dir.path()).is_empty());
    }

    #[test]
    fn a_broken_file_reads_as_no_terms() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MATERIALS_FILE), "{ not json").unwrap();
        assert!(load_terms(dir.path()).is_empty());
        std::fs::write(dir.path().join(MATERIALS_FILE), "{\"terms\":\"nope\"}").unwrap();
        assert!(load_terms(dir.path()).is_empty());
        // A term without a name is dropped by the merge, and an absent `heard` defaults to none.
        std::fs::write(dir.path().join(MATERIALS_FILE), "{\"terms\":[{\"name\":\"A\"}]}").unwrap();
        assert_eq!(load_terms(dir.path()), vec![term("A", &[])]);
    }
}
