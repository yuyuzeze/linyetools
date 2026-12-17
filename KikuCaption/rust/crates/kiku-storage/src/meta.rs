//! Small per-meeting facts chosen at start that the database does not hold:
//! `<meeting dir>/meeting-meta.json`, e.g. `{"meetingType":"group"}`.

use std::path::Path;

pub const META_FILE: &str = "meeting-meta.json";

/// `single` (one presenter) or `group` (discussion). Meetings without the file are `group`.
pub fn load_meeting_type(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(META_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.get("meetingType").and_then(|x| x.as_str()).map(normalize_meeting_type))
        .unwrap_or_else(|| "group".into())
}

pub fn normalize_meeting_type(value: &str) -> String {
    if value.trim().eq_ignore_ascii_case("single") { "single".into() } else { "group".into() }
}

pub fn save_meeting_type(dir: &Path, meeting_type: &str) -> std::io::Result<()> {
    let v = serde_json::json!({ "meetingType": normalize_meeting_type(meeting_type) });
    crate::write_atomic(&dir.join(META_FILE), &serde_json::to_string_pretty(&v).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_group() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_meeting_type(dir.path()), "group");
        save_meeting_type(dir.path(), "single").unwrap();
        assert_eq!(load_meeting_type(dir.path()), "single");
        save_meeting_type(dir.path(), "whatever").unwrap();
        assert_eq!(load_meeting_type(dir.path()), "group");
    }
}
