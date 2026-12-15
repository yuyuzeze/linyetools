//! Dictionary terms to token-id sequences over `tokens.txt`.
//!
//! The export ships no SentencePiece model, so a term is cut into pieces of `tokens.txt` directly.
//! The model may emit a different cut than a greedy longest match (sherpa-onnx #4088), so each
//! term contributes a few of its cheapest cuts (fewest pieces first), for its original, lower- and
//! upper-case spelling, with and without a leading word marker `▁`. All of them go into the graph.

use crate::TokenTable;
use crate::tokens::WORD_START;

/// Cheapest cuts kept per spelling.
const CUTS_PER_FORM: usize = 2;
/// Upper bound on sequences per term (all spellings together).
const MAX_SEQUENCES_PER_TERM: usize = 12;

/// One dictionary line: the term and an optional per-term score (`施策 :2.5`).
#[derive(Debug, Clone, PartialEq)]
pub struct HotwordEntry {
    pub text: String,
    pub score: Option<f32>,
}

/// Parses `term` or `term :score` (sherpa-onnx hotword file syntax). A malformed or non-positive
/// score is ignored and the whole line is the term. `None` for a blank line.
pub fn parse_hotword(line: &str) -> Option<HotwordEntry> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    if let Some((text, score)) = line.rsplit_once(" :")
        && let Ok(score) = score.trim().parse::<f32>()
        && score.is_finite()
        && score > 0.0
        && !text.trim().is_empty()
    {
        return Some(HotwordEntry { text: text.trim().to_string(), score: Some(score) });
    }
    Some(HotwordEntry { text: line.to_string(), score: None })
}

/// Token sequences and their scores (`0.0` = the graph's default score), plus the terms that
/// could not be written with the model's pieces at all.
pub fn encode_hotwords(entries: &[HotwordEntry], table: &TokenTable) -> (Vec<(Vec<u32>, f32)>, Vec<String>) {
    let mut out: Vec<(Vec<u32>, f32)> = Vec::new();
    let mut skipped = Vec::new();
    for entry in entries {
        let mut seqs: Vec<Vec<u32>> = Vec::new();
        let base = entry.text.replace(' ', &WORD_START.to_string());
        let mut forms: Vec<String> = Vec::new();
        for spelling in [base.clone(), base.to_lowercase(), base.to_uppercase()] {
            for form in [spelling.clone(), format!("{WORD_START}{}", spelling.trim_start_matches(WORD_START))] {
                if !forms.contains(&form) {
                    forms.push(form);
                }
            }
        }
        for form in &forms {
            for seq in cuts(form, table, CUTS_PER_FORM) {
                if !seqs.contains(&seq) && seqs.len() < MAX_SEQUENCES_PER_TERM {
                    seqs.push(seq);
                }
            }
        }
        if seqs.is_empty() {
            skipped.push(entry.text.clone());
        }
        let score = entry.score.unwrap_or(0.0);
        out.extend(seqs.into_iter().map(|s| (s, score)));
    }
    (out, skipped)
}

/// Up to `k` ways to write `text` with pieces, fewest pieces first (ties: longer first piece).
fn cuts(text: &str, table: &TokenTable, k: usize) -> Vec<Vec<u32>> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    if n == 0 {
        return Vec::new();
    }
    let max = table.max_piece_chars();
    let mut best: Vec<Vec<Vec<u32>>> = vec![Vec::new(); n + 1];
    best[n].push(Vec::new());
    for i in (0..n).rev() {
        let mut cand: Vec<Vec<u32>> = Vec::new();
        for len in (1..=max.min(n - i)).rev() {
            let piece: String = chars[i..i + len].iter().collect();
            let Some(id) = table.id(&piece) else { continue };
            for tail in &best[i + len] {
                let mut seq = Vec::with_capacity(tail.len() + 1);
                seq.push(id);
                seq.extend_from_slice(tail);
                cand.push(seq);
            }
        }
        cand.sort_by_key(Vec::len); // stable: longer first piece wins ties
        cand.truncate(k);
        best[i] = cand;
    }
    std::mem::take(&mut best[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TokenTable {
        TokenTable::parse(include_str!("../tests/fixtures/parakeet_ja_tokens.txt")).unwrap()
    }

    #[test]
    fn parses_optional_scores() {
        assert_eq!(parse_hotword(" 施策 "), Some(HotwordEntry { text: "施策".into(), score: None }));
        assert_eq!(parse_hotword("施策 :2.5"), Some(HotwordEntry { text: "施策".into(), score: Some(2.5) }));
        assert_eq!(parse_hotword("a :x"), Some(HotwordEntry { text: "a :x".into(), score: None }));
        assert_eq!(parse_hotword("a :-1"), Some(HotwordEntry { text: "a :-1".into(), score: None }));
        assert_eq!(parse_hotword(""), None);
        assert_eq!(parse_hotword("# note"), None);
    }

    #[test]
    fn japanese_terms_get_cheap_cuts_with_and_without_word_marker() {
        let t = table();
        let (seqs, skipped) = encode_hotwords(&[parse_hotword("今井智章").unwrap()], &t);
        assert!(skipped.is_empty());
        assert!(!seqs.is_empty() && seqs.len() <= MAX_SEQUENCES_PER_TERM);
        // every sequence spells the term back
        for (s, score) in &seqs {
            assert_eq!(t.text(s), "今井智章");
            assert_eq!(*score, 0.0);
        }
        // the fewest-pieces cut comes first
        let min = seqs.iter().map(|(s, _)| s.len()).min().unwrap();
        assert_eq!(seqs[0].0.len(), min);
    }

    #[test]
    fn latin_terms_cover_case_variants() {
        let t = table();
        let (seqs, _) = encode_hotwords(&[parse_hotword("GitHub :1.5").unwrap()], &t);
        let texts: Vec<String> = seqs.iter().map(|(s, _)| t.text(s)).collect();
        assert!(texts.iter().any(|x| x == "github"), "{texts:?}");
        assert!(seqs.iter().all(|(_, score)| *score == 1.5));
    }

    #[test]
    fn unwritable_terms_are_reported() {
        let t = TokenTable::parse("a 0\n<blk> 1\n").unwrap();
        let (seqs, skipped) = encode_hotwords(&[parse_hotword("ab").unwrap()], &t);
        assert!(seqs.is_empty());
        assert_eq!(skipped, vec!["ab"]);
    }
}
