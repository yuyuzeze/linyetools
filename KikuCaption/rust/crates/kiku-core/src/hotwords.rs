//! Bounds a recognition glossary before it reaches a recognizer or a prompt, and the pieces of a
//! dictionary entry: a term and an optional per-word score (`ジェミニ :2.5`, local decoding only).
//!
//! There are no replacement rules any more: a term biases recognition and tells the models how to
//! spell it, but nothing ever rewrites caption text. The old paste format (`hotword = replacement`
//! or `hotword<TAB>replacement`) still imports — as the replacement value.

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

/// One line of a dictionary paste: the hotword and, in the old two-part format, the replacement
/// (`hotword<TAB>replacement` or `hotword = replacement`; the hotword may carry ` :score`). `None`
/// for blank and `#` comment lines.
pub fn split_entry_line(line: &str) -> Option<(String, Option<String>)> {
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

/// The term a pasted line contributes. A two-part line imports its replacement value (`ジェミニ =
/// Gemini` imports `Gemini`); anything else imports the term itself, score suffix included.
pub fn import_term(line: &str) -> Option<String> {
    split_entry_line(line).map(|(hotword, replacement)| replacement.unwrap_or(hotword))
}

/// What the dictionary should look like in text (the API prompt's vocabulary): the terms without
/// their score suffixes, de-duplicated, in order.
pub fn display_terms(hotwords: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for h in hotwords {
        let h = bare(h);
        if !h.is_empty() && !out.iter().any(|o| o == h) {
            out.push(h.to_string());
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

    #[test]
    fn score_suffix_is_split_only_when_it_is_a_score() {
        assert_eq!(split_score(" ジェミニ :2.5 "), ("ジェミニ", Some(2.5)));
        assert_eq!(split_score("a :x"), ("a :x", None));
        assert_eq!(split_score("a :-1"), ("a :-1", None));
        assert_eq!(split_score(":2"), (":2", None));
        assert_eq!(bare("GitHub"), "GitHub");
    }

    #[test]
    fn old_two_part_lines_import_the_replacement_value() {
        assert_eq!(split_entry_line("ジェミニ\tGemini"), Some(("ジェミニ".into(), Some("Gemini".into()))));
        assert_eq!(split_entry_line(" クロードコード = Claude Code "), Some(("クロードコード".into(), Some("Claude Code".into()))));
        assert_eq!(split_entry_line("\u{feff}ジェミニ :2.5 = Gemini"), Some(("ジェミニ :2.5".into(), Some("Gemini".into()))));
        assert_eq!(split_entry_line("施策"), Some(("施策".into(), None)));
        assert_eq!(split_entry_line("施策 ="), Some(("施策".into(), None)));
        assert_eq!(split_entry_line("# c"), None);
        assert_eq!(split_entry_line("  "), None);
        assert_eq!(split_entry_line("= x"), None);

        assert_eq!(import_term("ジェミニ\tGemini").as_deref(), Some("Gemini"));
        assert_eq!(import_term(" クロードコード = Claude Code ").as_deref(), Some("Claude Code"));
        assert_eq!(import_term("ジェミニ :2.5 = Gemini").as_deref(), Some("Gemini"));
        assert_eq!(import_term("GitHub :2.5").as_deref(), Some("GitHub :2.5"));
        assert_eq!(import_term("施策").as_deref(), Some("施策"));
        assert_eq!(import_term("# c"), None);
    }

    #[test]
    fn display_terms_drop_scores_and_duplicates() {
        let hot: Vec<String> = ["チャットGPT :2", "chatgpt", "施策", "クロード"].map(String::from).to_vec();
        assert_eq!(display_terms(&hot), vec!["チャットGPT", "chatgpt", "施策", "クロード"]);
        assert_eq!(display_terms(&["施策 :3".to_string(), "施策".to_string()]), vec!["施策"]);
        assert!(display_terms(&[]).is_empty());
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
