//! Bounds a recognition glossary before it reaches a recognizer or a prompt, and the pieces of a
//! dictionary entry: `hotword`, an optional per-word score (`ジェミニ :2.5`, local decoding only)
//! and an optional replacement shown instead of the hotword (`Gemini`).

use serde::{Deserialize, Serialize};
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

/// A dictionary entry's display form: what to show when `hotword` (as the model writes it,
/// without the score suffix) is recognized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Replacement {
    pub hotword: String,
    pub replacement: String,
}

/// Splits `term :score` (sherpa-onnx hotword syntax) into the term and its score. A malformed or
/// non-positive score is not a score: the whole text is the term.
pub fn split_score(term: &str) -> (&str, Option<f32>) {
    let term = term.trim();
    if let Some((text, score)) = term.rsplit_once(" :")
        && let Ok(score) = score.trim().parse::<f32>()
        && score.is_finite()
        && score > 0.0
        && !text.trim().is_empty()
    {
        return (text.trim(), Some(score));
    }
    (term, None)
}

/// The term without its score suffix.
pub fn bare(term: &str) -> &str {
    split_score(term).0
}

/// One line of a hotword list: `hotword`, `hotword<TAB>replacement` or `hotword = replacement`
/// (the hotword may carry ` :score`). `None` for blank and `#` comment lines.
pub fn parse_entry_line(line: &str) -> Option<(String, Option<String>)> {
    let line = line.trim_start_matches('\u{feff}').trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (hotword, replacement) = match line.split_once('\t').or_else(|| line.split_once('=')) {
        Some((h, r)) => (h.trim(), Some(r.trim()).filter(|r| !r.is_empty())),
        None => (line, None),
    };
    (!hotword.is_empty()).then(|| (hotword.to_string(), replacement.map(str::to_string)))
}

/// Keeps the replacements of `hotwords` (already normalized): trims, drops blank replacements and
/// those whose hotword is not in the list, keeps the first per hotword, and enforces the limits
/// (each replacement one line, at most [`MAX_TERM_LENGTH`]; all together at most
/// [`MAX_TOTAL_CHARACTERS`]). The score suffix never reaches a replacement or its key.
pub fn normalize_replacements(hotwords: &[String], replacements: &[Replacement]) -> Result<Vec<Replacement>, String> {
    let known: HashSet<&str> = hotwords.iter().map(|h| bare(h)).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut total = 0usize;
    for r in replacements {
        let hotword = bare(&r.hotword).to_string();
        let replacement = r.replacement.trim();
        if replacement.is_empty() || !known.contains(hotword.as_str()) || !seen.insert(hotword.clone()) {
            continue;
        }
        if replacement.contains(['\n', '\r']) {
            return Err(format!("「{}」的替换文本只能是一行。", truncate(&hotword)));
        }
        let len = utf16_len(replacement);
        if len > MAX_TERM_LENGTH {
            return Err(format!("替换文本「{}」长度 {len} 超过上限 {MAX_TERM_LENGTH}。", truncate(replacement)));
        }
        total += len;
        if total > MAX_TOTAL_CHARACTERS {
            return Err(format!("替换文本总字符数 {total} 超过上限 {MAX_TOTAL_CHARACTERS}。"));
        }
        out.push(Replacement { hotword, replacement: replacement.to_string() });
    }
    Ok(out)
}

/// What the dictionary should look like in text (the API prompt's vocabulary): each hotword's
/// replacement if it has one, else the hotword; no score suffix; de-duplicated, in order.
pub fn display_terms(hotwords: &[String], replacements: &[Replacement]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for h in hotwords {
        let h = bare(h);
        let shown = replacements.iter().find(|r| r.hotword == h).map_or(h, |r| r.replacement.as_str());
        if !shown.is_empty() && !out.iter().any(|o| o == shown) {
            out.push(shown.to_string());
        }
    }
    out
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Case- and width-insensitive key used to tell whether two terms are the same: full-width ASCII
/// folded to half-width, the ideographic space to a space, letters lower-cased, whitespace removed.
pub fn fold_key(s: &str) -> String {
    s.chars()
        .map(|c| match c as u32 {
            0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            0x3000 => ' ',
            _ => c,
        })
        .flat_map(char::to_lowercase)
        .filter(|c| !c.is_whitespace())
        .collect()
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

    fn rep(h: &str, r: &str) -> Replacement {
        Replacement { hotword: h.into(), replacement: r.into() }
    }

    #[test]
    fn score_suffix_is_split_only_when_it_is_a_score() {
        assert_eq!(split_score(" ジェミニ :2.5 "), ("ジェミニ", Some(2.5)));
        assert_eq!(split_score("a :x"), ("a :x", None));
        assert_eq!(split_score("a :-1"), ("a :-1", None));
        assert_eq!(split_score(":2"), (":2", None));
        assert_eq!(bare("GitHub"), "GitHub");
    }

    #[test]
    fn entry_lines_accept_tab_and_equals() {
        assert_eq!(parse_entry_line("ジェミニ\tGemini"), Some(("ジェミニ".into(), Some("Gemini".into()))));
        assert_eq!(parse_entry_line(" クロードコード = Claude Code "), Some(("クロードコード".into(), Some("Claude Code".into()))));
        assert_eq!(parse_entry_line("\u{feff}ジェミニ :2.5 = Gemini"), Some(("ジェミニ :2.5".into(), Some("Gemini".into()))));
        assert_eq!(parse_entry_line("施策"), Some(("施策".into(), None)));
        assert_eq!(parse_entry_line("施策 ="), Some(("施策".into(), None)));
        assert_eq!(parse_entry_line("# c"), None);
        assert_eq!(parse_entry_line("  "), None);
        assert_eq!(parse_entry_line("= x"), None);
    }

    #[test]
    fn replacements_are_validated_and_keyed_by_the_bare_hotword() {
        let hot = vec!["ジェミニ :2.5".to_string(), "クロード".to_string()];
        let out = normalize_replacements(
            &hot,
            &[rep("ジェミニ :2.5", " Gemini "), rep("クロード", " "), rep("ないもの", "X"), rep("ジェミニ", "Other")],
        )
        .unwrap();
        assert_eq!(out, vec![rep("ジェミニ", "Gemini")]);
        assert!(normalize_replacements(&hot, &[rep("クロード", "a\nb")]).unwrap_err().contains("一行"));
        assert!(normalize_replacements(&hot, &[rep("クロード", &"x".repeat(41))]).unwrap_err().contains("上限"));
    }

    #[test]
    fn display_terms_use_replacements_without_scores() {
        let hot: Vec<String> = ["チャットGPT :2", "chatgpt", "施策", "クロード"].map(String::from).to_vec();
        let reps = [rep("チャットGPT", "ChatGPT"), rep("chatgpt", "ChatGPT"), rep("クロード", "Claude")];
        assert_eq!(display_terms(&hot, &reps), vec!["ChatGPT", "施策", "Claude"]);
        assert_eq!(display_terms(&["施策 :3".to_string()], &[]), vec!["施策"]);
    }

    #[test]
    fn trims_dedups_and_bounds() {
        assert_eq!(normalize([" a ", "", "a", "b"]).unwrap(), vec!["a", "b"]);
        assert!(normalize(["x".repeat(41)]).is_err());
        let many: Vec<String> = (0..65).map(|i| format!("t{i}")).collect();
        assert!(normalize(&many).unwrap_err().contains("条目数"));
        let long: Vec<String> = (0..30).map(|i| format!("{i:02}{}", "y".repeat(36))).collect();
        assert!(normalize(&long).unwrap_err().contains("总字符数"));
    }

    #[test]
    fn fold_key_ignores_case_width_and_spaces() {
        assert_eq!(fold_key(" ＧＥＭＩＮＩ "), "gemini");
        assert_eq!(fold_key("クロード コード"), "クロードコード");
        assert_eq!(fold_key(""), "");
    }
}
