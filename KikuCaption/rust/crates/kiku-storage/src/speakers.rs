//! Per-meeting speaker names: `<meeting dir>/speakers.json`, `{"S1":"张三","S2":"李四"}`.
//! Captions and minutes keep the neutral labels; names are applied when something is shown.

use std::collections::HashMap;
use std::io;
use std::path::Path;

pub const SPEAKERS_FILE: &str = "speakers.json";

/// The name map of a meeting. A missing or invalid file is an empty map; blank names are dropped.
pub fn load_speaker_names(dir: &Path) -> HashMap<String, String> {
    let Ok(text) = std::fs::read_to_string(dir.join(SPEAKERS_FILE)) else {
        return HashMap::new();
    };
    let map: HashMap<String, String> = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_default();
    map.into_iter()
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .collect()
}

/// Writes the map atomically (pretty JSON, keys sorted).
pub fn save_speaker_names(dir: &Path, map: &HashMap<String, String>) -> io::Result<()> {
    let sorted: std::collections::BTreeMap<_, _> = map.iter().collect();
    let text = serde_json::to_string_pretty(&sorted).map_err(io::Error::other)?;
    crate::write_atomic(&dir.join(SPEAKERS_FILE), &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_speaker_names(dir.path()).is_empty());
        std::fs::write(dir.path().join(SPEAKERS_FILE), "not json").unwrap();
        assert!(load_speaker_names(dir.path()).is_empty());
        let map = HashMap::from([("S1".to_string(), "张三".to_string()), ("S2".to_string(), " ".to_string())]);
        save_speaker_names(dir.path(), &map).unwrap();
        let loaded = load_speaker_names(dir.path());
        assert_eq!(loaded.get("S1").map(String::as_str), Some("张三"));
        assert!(!loaded.contains_key("S2"));
    }
}
