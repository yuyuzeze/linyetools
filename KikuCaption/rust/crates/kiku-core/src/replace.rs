//! Shows dictionary hotwords in their display form: `ジェミニ` → `Gemini`, `chatgpt` → `ChatGPT`.
//!
//! Matching is left to right, longest hotword first, without overlaps, in one pass (a
//! replacement is never matched again). Latin letters and digits match case-insensitively and
//! full-width forms match their ASCII forms; everything else (kana, kanji, symbols) matches
//! exactly. A hotword that starts (ends) with a Latin letter or digit only matches where the text
//! before (after) it is not one, so `api` does not hit inside `rapid`. Hotwords without a
//! replacement also take part, so a longer unreplaced hotword (`クロードコード`) keeps a shorter
//! replaced one (`クロード`) from firing inside it.

use crate::hotwords::{bare, Replacement};

#[derive(Debug, Clone, PartialEq)]
struct Pattern {
    folded: Vec<char>,
    replacement: Option<String>,
    latin_start: bool,
    latin_end: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Replacer {
    /// Longest first.
    patterns: Vec<Pattern>,
}

impl Replacer {
    /// `None` when no hotword has a replacement (nothing would ever change).
    pub fn new(hotwords: &[String], replacements: &[Replacement]) -> Option<Self> {
        if replacements.iter().all(|r| r.replacement.trim().is_empty()) {
            return None;
        }
        let mut patterns: Vec<Pattern> = Vec::new();
        let terms = hotwords.iter().map(|h| bare(h)).chain(replacements.iter().map(|r| bare(&r.hotword)));
        for term in terms {
            let folded: Vec<char> = term.chars().map(fold).collect();
            let (Some(&first), Some(&last)) = (folded.first(), folded.last()) else { continue };
            let replacement = replacements
                .iter()
                .find(|r| bare(&r.hotword) == term)
                .map(|r| r.replacement.trim().to_string())
                .filter(|r| !r.is_empty());
            match patterns.iter_mut().find(|p| p.folded == folded) {
                Some(p) => {
                    if p.replacement.is_none() {
                        p.replacement = replacement;
                    }
                }
                None => patterns.push(Pattern {
                    latin_start: is_latin(first),
                    latin_end: is_latin(last),
                    folded,
                    replacement,
                }),
            }
        }
        patterns.sort_by_key(|p| std::cmp::Reverse(p.folded.len()));
        Some(Self { patterns })
    }

    /// The text with every matched hotword in its display form.
    pub fn apply(&self, text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let folded: Vec<char> = chars.iter().copied().map(fold).collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        'scan: while i < chars.len() {
            for p in &self.patterns {
                let end = i + p.folded.len();
                if end <= chars.len()
                    && folded[i..end] == p.folded[..]
                    && !(p.latin_start && i > 0 && is_latin(folded[i - 1]))
                    && !(p.latin_end && end < chars.len() && is_latin(folded[end]))
                {
                    match &p.replacement {
                        Some(r) => out.push_str(r),
                        None => out.extend(&chars[i..end]),
                    }
                    i = end;
                    continue 'scan;
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        out
    }
}

/// Case- and width-folds Latin letters and digits; other characters are left alone.
fn fold(c: char) -> char {
    let c = match c {
        '\u{FF10}'..='\u{FF19}' | '\u{FF21}'..='\u{FF3A}' | '\u{FF41}'..='\u{FF5A}' => {
            char::from_u32(c as u32 - 0xFEE0).unwrap_or(c)
        }
        _ => c,
    };
    if c < '\u{0250}' { c.to_lowercase().next().unwrap_or(c) } else { c }
}

/// A Latin letter or digit (after [`fold`]).
fn is_latin(c: char) -> bool {
    c.is_ascii_alphanumeric() || (('\u{00C0}'..'\u{0250}').contains(&c) && c.is_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replacer(entries: &[(&str, Option<&str>)]) -> Replacer {
        let hotwords: Vec<String> = entries.iter().map(|(h, _)| h.to_string()).collect();
        let reps: Vec<Replacement> = entries
            .iter()
            .filter_map(|(h, r)| r.map(|r| Replacement { hotword: h.to_string(), replacement: r.to_string() }))
            .collect();
        Replacer::new(&hotwords, &reps).expect("has replacements")
    }

    #[test]
    fn longest_match_wins_and_matches_do_not_overlap() {
        let r = replacer(&[("クロード", Some("Claude")), ("クロードコード", Some("Claude Code"))]);
        assert_eq!(r.apply("クロードコードとクロードを比べる"), "Claude CodeとClaudeを比べる");
        assert_eq!(r.apply("クロードクロード"), "ClaudeClaude");
    }

    #[test]
    fn an_unreplaced_longer_hotword_shields_a_shorter_one() {
        let r = replacer(&[("クロード", Some("Claude")), ("クロードコード", None)]);
        assert_eq!(r.apply("クロードコードとクロード"), "クロードコードとClaude");
    }

    #[test]
    fn several_hotwords_can_share_a_replacement() {
        let r = replacer(&[
            ("チャットGPT", Some("ChatGPT")),
            ("チャットジーピーティー", Some("ChatGPT")),
            ("chatgpt", Some("ChatGPT")),
            ("ジェミニ :2.5", Some("Gemini")),
        ]);
        assert_eq!(
            r.apply("チャットジーピーティーとチャットgptとchatgptとジェミニ"),
            "ChatGPTとChatGPTとChatGPTとGemini"
        );
    }

    #[test]
    fn latin_is_case_and_width_insensitive_with_word_edges() {
        let r = replacer(&[("api", Some("API")), ("chatgpt", Some("ChatGPT"))]);
        assert_eq!(r.apply("ChatGPTのapiとＡＰＩ"), "ChatGPTのAPIとAPI");
        assert_eq!(r.apply("rapid apis api."), "rapid apis API.");
        assert_eq!(r.apply("api"), "API");
        assert_eq!(r.apply("chat gpt"), "chat gpt");
    }

    #[test]
    fn japanese_matches_exactly_and_text_without_hotwords_is_unchanged() {
        let r = replacer(&[("ジェミニ", Some("Gemini")), ("施策", None)]);
        assert_eq!(r.apply("じぇみにと施策"), "じぇみにと施策");
        assert_eq!(r.apply(""), "");
        assert_eq!(r.apply("今日は晴れ"), "今日は晴れ");
    }

    #[test]
    fn no_replacement_means_no_replacer() {
        assert!(Replacer::new(&["施策".to_string()], &[]).is_none());
        let blank = [Replacement { hotword: "施策".into(), replacement: " ".into() }];
        assert!(Replacer::new(&["施策".to_string()], &blank).is_none());
    }
}
