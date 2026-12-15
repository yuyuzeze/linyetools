//! Dictionary terms as sherpa-onnx hotword text for transducer models.
//!
//! sherpa-onnx encodes hotwords itself, but for BPE models it needs a `bpe.vocab` that most
//! exports do not ship. A line whose first piece starts with the word marker `▁` and whose pieces
//! are all in `tokens.txt` is used as is, and so is a line of single characters (`cjkchar`). So
//! each term is cut into pieces here (fewest pieces first): as written, lower case and capitalised,
//! each also with every CJK character as its own word (`▁自 ▁制 ▁力` for models that mark CJK
//! characters), always with a leading `▁`. Only when no such cut exists is the term sent as
//! single characters without a marker.

use crate::SherpaError;
use std::collections::HashSet;
use std::path::Path;

const WORD_START: char = '\u{2581}';
/// Upper bound on token sequences per term (all spellings together).
const MAX_SEQUENCES_PER_TERM: usize = 8;

/// The pieces of one model's `tokens.txt`.
#[derive(Debug, Clone)]
pub struct HotwordEncoder {
    pieces: HashSet<String>,
    max_chars: usize,
}

/// Hotword text for `SherpaOnnxCreateOfflineStreamWithHotwords`: one sequence per line, lines
/// joined by `/`, each line `piece piece … [:score]`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EncodedHotwords {
    pub text: String,
    pub sequences: usize,
    /// Terms no cut could spell.
    pub skipped: Vec<String>,
}

impl HotwordEncoder {
    pub fn load(tokens: &Path) -> Result<Self, SherpaError> {
        let text = std::fs::read_to_string(tokens).map_err(|_| SherpaError::ModelNotFound(tokens.to_path_buf()))?;
        Ok(Self::parse(&text))
    }

    /// `<piece> <id>` per line; `<...>` symbols are not pieces.
    pub fn parse(tokens: &str) -> Self {
        let mut pieces = HashSet::new();
        let mut max_chars = 1;
        for line in tokens.lines() {
            let Some((piece, _)) = line.rsplit_once(' ') else { continue };
            if piece.is_empty() || (piece.starts_with('<') && piece.ends_with('>')) {
                continue;
            }
            max_chars = max_chars.max(piece.chars().count());
            pieces.insert(piece.to_string());
        }
        Self { pieces, max_chars }
    }

    /// Dictionary lines (`term` or `term :score`) to hotword text.
    pub fn encode<S: AsRef<str>>(&self, lines: &[S]) -> EncodedHotwords {
        let mut out: Vec<String> = Vec::new();
        let mut skipped = Vec::new();
        for line in lines {
            let line = line.as_ref().trim();
            if line.is_empty() {
                continue;
            }
            let (term, score) = kiku_core::hotwords::split_score(line);
            let term = term.trim();
            if term.contains('/') {
                skipped.push(term.to_string());
                continue;
            }
            let suffix = score.map(|s| format!(" :{s}")).unwrap_or_default();
            let forms = spellings(term);
            let mut seen: Vec<String> = Vec::new();
            for marked in [true, false] {
                for form in &forms {
                    let text = if marked { format!("{WORD_START}{form}") } else { form.clone() };
                    let Some(pieces) = self.cut(&text) else { continue };
                    let verbatim =
                        if marked { pieces[0].starts_with(WORD_START) } else { pieces.iter().all(|p| p.chars().count() == 1) };
                    let joined = pieces.join(" ");
                    if verbatim && !seen.contains(&joined) {
                        seen.push(joined);
                    }
                }
                if !seen.is_empty() {
                    break;
                }
            }
            if seen.is_empty() {
                skipped.push(term.to_string());
            }
            out.extend(seen.into_iter().take(MAX_SEQUENCES_PER_TERM).map(|s| s + &suffix));
        }
        EncodedHotwords { sequences: out.len(), text: out.join("/"), skipped }
    }

    /// Dictionary lines as plain terms for a model with a `bpe.vocab`: sherpa-onnx cuts them with
    /// the model's own SentencePiece vocabulary, which matches the pieces the model emits (a cut
    /// of `tokens.txt` may not, and a hotword whose tail never matches can hold the beam and drop
    /// the rest of the segment). sherpa-onnx drops the **whole** list when one term encodes to
    /// `<unk>`, so a term with a character that no piece covers is skipped here.
    pub fn encode_plain<S: AsRef<str>>(&self, lines: &[S]) -> EncodedHotwords {
        let mut out = Vec::new();
        let mut skipped = Vec::new();
        for line in lines {
            let line = line.as_ref().trim();
            if line.is_empty() {
                continue;
            }
            let (term, score) = kiku_core::hotwords::split_score(line);
            let term = term.split_whitespace().collect::<Vec<_>>().join(" ");
            let covered = term.chars().all(|c| {
                c == ' '
                    || self.pieces.contains(c.encode_utf8(&mut [0; 4]) as &str)
                    || self.pieces.contains(&format!("{WORD_START}{c}"))
            });
            if term.is_empty() || term.contains('/') || term.starts_with([':', '#', '@']) || !covered {
                skipped.push(term);
                continue;
            }
            out.push(match score {
                Some(s) => format!("{term} :{s}"),
                None => term,
            });
        }
        EncodedHotwords { sequences: out.len(), text: out.join("/"), skipped }
    }

    /// The cut of `text` into the fewest pieces (ties: longer first piece), or `None`.
    fn cut(&self, text: &str) -> Option<Vec<String>> {
        let chars: Vec<char> = text.chars().collect();
        let n = chars.len();
        if n == 0 {
            return None;
        }
        let mut best: Vec<Option<Vec<String>>> = vec![None; n + 1];
        best[n] = Some(Vec::new());
        for i in (0..n).rev() {
            for len in (1..=self.max_chars.min(n - i)).rev() {
                let piece: String = chars[i..i + len].iter().collect();
                if !self.pieces.contains(&piece) {
                    continue;
                }
                let Some(tail) = &best[i + len] else { continue };
                if best[i].as_ref().is_none_or(|b| tail.len() + 1 < b.len()) {
                    let mut seq = Vec::with_capacity(tail.len() + 1);
                    seq.push(piece);
                    seq.extend_from_slice(tail);
                    best[i] = Some(seq);
                }
            }
        }
        best.swap_remove(0)
    }
}

/// Spellings tried for a term, without the leading marker: as written, lower case and capitalised,
/// then the same with every CJK character as its own word. Spaces become word markers.
fn spellings(term: &str) -> Vec<String> {
    let marker = WORD_START.to_string();
    let words = term.split_whitespace().collect::<Vec<_>>().join(&marker);
    let mut split = String::new();
    for c in term.chars() {
        if is_cjk(c) {
            split.push(' ');
            split.push(c);
            split.push(' ');
        } else {
            split.push(c);
        }
    }
    let split = split.split_whitespace().collect::<Vec<_>>().join(&marker);
    let mut out: Vec<String> = Vec::new();
    for base in [words, split] {
        let lower = base.to_lowercase();
        let mut chars = lower.chars();
        let capital: String = chars.next().map(|f| f.to_uppercase().chain(chars).collect()).unwrap_or_default();
        for form in [base, lower, capital] {
            if !form.is_empty() && !out.contains(&form) {
                out.push(form);
            }
        }
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bpe() -> HotwordEncoder {
        HotwordEncoder::parse(
            "<unk> 0\n\u{2581}So 1\nyuz 2\n\u{2581}Da 3\nna 4\n\u{2581}Far 5\nber 6\n\u{2581}so 7\n\u{2581}d 8\na 9\nn 10\n\u{2581} 11\n<blk> 12\n",
        )
    }

    #[test]
    fn bpe_terms_start_with_a_word_marker_and_keep_scores() {
        let e = bpe();
        let enc = e.encode(&["Soyuz :2.5", "Dana Farber"]);
        let lines: Vec<&str> = enc.text.split('/').collect();
        assert!(lines.contains(&"\u{2581}So yuz :2.5"), "{lines:?}");
        assert!(lines.contains(&"\u{2581}so yuz :2.5"), "{lines:?}");
        assert!(lines.contains(&"\u{2581}Da na \u{2581}Far ber"), "{lines:?}");
        assert!(lines.iter().all(|l| l.starts_with('\u{2581}')), "{lines:?}");
        assert_eq!(enc.sequences, lines.len());
        assert!(enc.skipped.is_empty());
    }

    #[test]
    fn fewest_pieces_win() {
        let e = bpe();
        assert_eq!(e.cut("\u{2581}Dana").unwrap(), vec!["\u{2581}Da", "na"]);
    }

    #[test]
    fn cjk_terms_are_single_characters() {
        let e = HotwordEncoder::parse("深 0\n度 1\n学 2\n习 3\n<blk> 4\n");
        let enc = e.encode(&["深度学习"]);
        assert_eq!(enc.text, "深 度 学 习");
        assert_eq!(enc.sequences, 1);
    }

    #[test]
    fn marked_cjk_pieces_get_one_word_per_character() {
        // X-ASR style: every CJK character is a word-start piece, English is cased BPE.
        let e = HotwordEncoder::parse("<blk> 0\n\u{2581}自 1\n\u{2581}制 2\n\u{2581}力 3\n\u{2581}U 4\nS 5\nT 6\n\u{2581}AI 7\n");
        assert_eq!(e.encode(&["自制力"]).text, "\u{2581}自 \u{2581}制 \u{2581}力");
        assert_eq!(e.encode(&["UST"]).text, "\u{2581}U S T");
        assert_eq!(e.encode(&["AI自制力 :2"]).text, "\u{2581}AI \u{2581}自 \u{2581}制 \u{2581}力 :2");
    }

    #[test]
    fn plain_terms_keep_scores_and_skip_uncovered_characters() {
        let e = HotwordEncoder::parse("<unk> 0\n\u{2581}D 1\na 2\nn 3\ne 4\n\u{2581}T 5\nu 6\nr 7\n\u{2581}S 8\no 9\ny 10\nz 11\n<blk> 12\n");
        let enc = e.encode_plain(&["  Dane   Turner ", "Soyuz :2.5", "Sojus", "空间站", "a/b", "#x"]);
        assert_eq!(enc.text, "Dane Turner/Soyuz :2.5");
        assert_eq!(enc.sequences, 2);
        assert_eq!(enc.skipped, vec!["Sojus", "空间站", "a/b", "#x"]);
    }

    #[test]
    fn no_upper_case_letter_by_letter_variants() {
        let e = HotwordEncoder::parse("<blk> 0\n\u{2581}ma 1\nster 2\n\u{2581}M 3\nA 4\nS 5\nT 6\nE 7\nR 8\n\u{2581}Ma 9\n");
        let enc = e.encode(&["master"]);
        assert_eq!(enc.text, "\u{2581}ma ster/\u{2581}Ma ster");
    }

    #[test]
    fn unspellable_and_slash_terms_are_skipped() {
        let e = bpe();
        let enc = e.encode(&["xyz", "a/b", "  "]);
        assert_eq!(enc.skipped, vec!["xyz", "a/b"]);
        assert_eq!((enc.text.as_str(), enc.sequences), ("", 0));
    }

    #[test]
    fn multi_char_pieces_without_word_marker_are_not_sent() {
        // sherpa would split "ab" into characters (cjkchar) and look up "a", "b" separately.
        let e = HotwordEncoder::parse("ab 0\ncd 1\n<blk> 2\n");
        assert_eq!(e.encode(&["abcd"]).skipped, vec!["abcd"]);
    }
}
