//! Bounds a recognition glossary before it reaches a recognizer or a prompt.

use std::collections::HashSet;

pub const MAX_COUNT: usize = 64;
pub const MAX_TERM_LENGTH: usize = 40;
pub const MAX_TOTAL_CHARACTERS: usize = 1000;

/// Trims, drops empties, de-duplicates (ordinal) and enforces the limits. Lengths count UTF-16 code
/// units like .NET `string.Length`.
pub fn normalize<I, S>(terms: I) -> Result<Vec<String>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut total = 0usize;
    for raw in terms {
        let term = raw.as_ref().trim();
        if term.is_empty() || !seen.insert(term.to_string()) {
            continue;
        }
        let len = utf16_len(term);
        if len > MAX_TERM_LENGTH {
            return Err(format!("术语「{}」长度 {len} 超过上限 {MAX_TERM_LENGTH}。", truncate(term)));
        }
        out.push(term.to_string());
        total += len;
        if out.len() > MAX_COUNT {
            return Err(format!("术语表条目数 {} 超过上限 {MAX_COUNT}。", out.len()));
        }
        if total > MAX_TOTAL_CHARACTERS {
            return Err(format!("术语表总字符数 {total} 超过上限 {MAX_TOTAL_CHARACTERS}。"));
        }
    }
    Ok(out)
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn truncate(s: &str) -> String {
    if utf16_len(s) <= 12 {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(12).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_dedups_and_bounds() {
        assert_eq!(normalize([" a ", "", "a", "b"]).unwrap(), vec!["a", "b"]);
        assert!(normalize(["x".repeat(41)]).is_err());
        let many: Vec<String> = (0..65).map(|i| format!("t{i}")).collect();
        assert!(normalize(&many).unwrap_err().contains("条目数"));
        let long: Vec<String> = (0..30).map(|i| format!("{i:02}{}", "y".repeat(36))).collect();
        assert!(normalize(&long).unwrap_err().contains("总字符数"));
    }
}
