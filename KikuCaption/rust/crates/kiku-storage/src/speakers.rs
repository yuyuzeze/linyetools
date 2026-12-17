//! Per-meeting display names for speaker labels (`S1`, `S2`, …).
//!
//! Stored as `<meeting dir>/speakers.json`, a JSON object of label → name.
//! Caption rows keep the original labels; this map is display-only.

use std::collections::HashMap;
use std::io;
use std::path::Path;

const FILE_NAME: &str = "speakers.json";

/// Reads `speakers.json`. A missing or invalid file is an empty map.
pub fn load_speaker_names(dir: &Path) -> HashMap<String, String> {
    let Ok(text) = std::fs::read_to_string(dir.join(FILE_NAME)) else {
        return HashMap::new();
    };
    let map = serde_json::from_str::<HashMap<String, String>>(text.trim_start_matches('\u{feff}')).unwrap_or_default();
    normalize(&map)
}

/// Writes `speakers.json` atomically. Blank labels and blank names are removed.
/// When nothing remains, the file is deleted.
pub fn save_speaker_names(dir: &Path, names: &HashMap<String, String>) -> io::Result<()> {
    let cleaned = normalize(names);
    let path = dir.join(FILE_NAME);
    if cleaned.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    crate::write_atomic(&path, &to_json(&cleaned)?)
}

fn normalize(names: &HashMap<String, String>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (key, value) in names {
        let key = key.trim();
        let value = normalize_name(value);
        if key.is_empty() || value.is_empty() {
            continue;
        }
        out.insert(key.to_string(), value);
    }
    out
}

fn normalize_name(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Stable key order so two saves of the same map write the same bytes.
fn to_json(names: &HashMap<String, String>) -> io::Result<String> {
    let mut keys: Vec<&String> = names.keys().collect();
    keys.sort();
    let mut map = serde_json::Map::new();
    for key in keys {
        map.insert(key.clone(), serde_json::Value::String(names[key].clone()));
    }
    serde_json::to_string(&map).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    }

    #[test]
    fn missing_or_invalid_file_is_an_empty_map() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_speaker_names(dir.path()).is_empty());

        for body in ["not json", "[\"S1\"]", "{\"S1\":1}", "null", ""] {
            std::fs::write(dir.path().join(FILE_NAME), body).unwrap();
            assert!(load_speaker_names(dir.path()).is_empty(), "{body}");
        }
    }

    #[test]
    fn save_drops_blank_names_overwrites_and_removes_an_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        save_speaker_names(dir.path(), &HashMap::new()).unwrap();
        assert!(!dir.path().join(FILE_NAME).exists());

        save_speaker_names(
            dir.path(),
            &names(&[("S2", "李四"), (" S1 ", " 张 三 "), ("", "x"), ("S3", " \n\t ")]),
        )
        .unwrap();
        let loaded = load_speaker_names(dir.path());
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get("S1").map(String::as_str), Some("张 三"));
        assert_eq!(loaded.get("S2").map(String::as_str), Some("李四"));
        assert!(!dir.path().join("speakers.json.tmp").exists());

        let raw = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        assert_eq!(raw, "{\"S1\":\"张 三\",\"S2\":\"李四\"}");

        save_speaker_names(dir.path(), &names(&[("S1", "王五")])).unwrap();
        let again = load_speaker_names(dir.path());
        assert_eq!(again.get("S1").map(String::as_str), Some("王五"));
        assert!(!again.contains_key("S2"));

        save_speaker_names(dir.path(), &names(&[("S1", "   ")])).unwrap();
        assert!(!dir.path().join(FILE_NAME).exists());
        assert!(load_speaker_names(dir.path()).is_empty());
    }
}
