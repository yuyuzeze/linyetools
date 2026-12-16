//! Client-side sentence cutting for streaming recognition: where confirmed text may be closed as
//! a caption (sentence-end punctuation, or a length limit preferring a comma or a space), and how
//! a completed transcript lines up with the text already emitted.

/// Sentence-end marks. ASCII `.` only counts when followed by whitespace (not `3.5`, not a
/// period whose next character has not arrived yet).
const STRONG_END: &[char] = &['。', '！', '？', '｡', '!', '?', '．', '…'];
/// Closing quotes and brackets stay with the sentence they end.
const CLOSERS: &[char] = &['」', '』', '）', ')', '"', '”', '’', '\'', '】', '》', '〉', ']'];
/// Preferred places for a length cut.
const SOFT_BREAK: &[char] = &['、', '，', ',', '；', ';', '：', ':', '・'];

/// Display width in half units: a CJK (non-ASCII) character is 2, an ASCII character 1 and
/// whitespace 0. So `max_units` 50 is ~50 Japanese characters or ~100 ASCII characters.
pub fn half_units(s: &str) -> usize {
    s.chars().map(|c| if c.is_whitespace() { 0 } else if c.is_ascii() { 1 } else { 2 }).sum()
}

/// Limits for [`next_cut`], in full units (see [`half_units`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutLimits {
    /// A punctuation-closed piece shorter than this waits to be joined with the next one.
    pub min_units: usize,
    /// Confirmed text without a sentence end is cut once it reaches this length.
    pub max_units: usize,
}

impl Default for CutLimits {
    fn default() -> Self {
        Self { min_units: 4, max_units: 50 }
    }
}

/// Why [`next_cut`] closed a piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CutKind {
    Punctuation,
    Length,
}

/// The byte length of the first piece of `text` that can be closed now, if any.
///
/// * The first sentence end (with its closers) whose piece is at least `min_units` long.
/// * Otherwise, when `text` is at least `max_units` long: after the last soft break (`、`, `,`,
///   ...) in the first `max_units`, if that keeps a third of the limit; else at the last space
///   (text with spaces); else exactly at `max_units`.
///
/// `final_text` is true for a completed transcript: a trailing `.` then counts as a sentence end.
pub fn next_cut(text: &str, limits: CutLimits, final_text: bool) -> Option<(usize, CutKind)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let min = limits.min_units * 2;
    let max = limits.max_units.max(limits.min_units + 1) * 2;
    let mut units = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let (_, c) = chars[i];
        units += half_units(c.encode_utf8(&mut [0u8; 4]));
        let is_end = STRONG_END.contains(&c)
            || (c == '.' && match chars.get(i + 1) {
                Some((_, n)) => n.is_whitespace(),
                None => final_text,
            });
        if is_end {
            let mut j = i + 1;
            // Repeated marks ("?!", "……") and closers belong to this sentence.
            while j < chars.len() && (STRONG_END.contains(&chars[j].1) || CLOSERS.contains(&chars[j].1) || chars[j].1 == '.') {
                j += 1;
            }
            if units >= min {
                let end = chars.get(j).map_or(text.len(), |(b, _)| *b);
                return Some((end, CutKind::Punctuation));
            }
            i = j;
            continue;
        }
        if units >= max {
            return Some((length_cut(text, &chars, i, max), CutKind::Length));
        }
        i += 1;
    }
    None
}

/// The cut for a piece that reached the length limit at char index `at`.
fn length_cut(text: &str, chars: &[(usize, char)], at: usize, max_half: usize) -> usize {
    let byte_after = |k: usize| chars.get(k + 1).map_or(text.len(), |(b, _)| *b);
    let prefix_units = |k: usize| half_units(&text[..byte_after(k)]);
    let keep = max_half / 3;
    if let Some(k) = (0..=at).rev().find(|&k| SOFT_BREAK.contains(&chars[k].1) && prefix_units(k) >= keep) {
        return byte_after(k);
    }
    if let Some(k) = (0..=at).rev().find(|&k| chars[k].1.is_whitespace() && half_units(&text[..chars[k].0]) >= keep) {
        return chars[k].0;
    }
    byte_after(at)
}

/// Splits a completed piece of text into captions with [`next_cut`]; the remainder (no sentence
/// end, under the limit) is the last piece. Empty pieces are dropped.
pub fn split_all(text: &str, limits: CutLimits) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some((cut, _)) = next_cut(rest, limits, true) {
        if cut == 0 {
            break;
        }
        push_piece(&mut out, &rest[..cut]);
        rest = &rest[cut..];
    }
    push_piece(&mut out, rest);
    out
}

fn push_piece(out: &mut Vec<String>, piece: &str) {
    let piece = piece.trim();
    if !piece.is_empty() {
        out.push(piece.to_string());
    }
}

/// The part of `full` after the already emitted `emitted` prefix.
///
/// Confirmed text is append-only, so this is normally `full[emitted.len()..]`. When the server
/// rewrote something (a completed transcript differing from the last confirmed text), the cut is
/// placed where `full` repeats the last few characters of `emitted`, nearest to the expected
/// position; failing that, at the same character count.
pub fn remainder<'a>(full: &'a str, emitted: &str) -> &'a str {
    if emitted.is_empty() {
        return full;
    }
    if let Some(rest) = full.strip_prefix(emitted) {
        return rest;
    }
    let expected = emitted.chars().count();
    let tail: String = {
        let t: Vec<char> = emitted.chars().filter(|c| !c.is_whitespace()).collect();
        t[t.len().saturating_sub(4)..].iter().collect()
    };
    let bounds: Vec<usize> = full.char_indices().map(|(b, _)| b).chain(std::iter::once(full.len())).collect();
    if !tail.is_empty() {
        let mut best: Option<(usize, usize)> = None; // (distance, byte)
        for (ci, &b) in bounds.iter().enumerate() {
            let head: String = full[..b].chars().filter(|c| !c.is_whitespace()).collect();
            if head.ends_with(&tail) {
                let d = ci.abs_diff(expected);
                if d <= 12 && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, b));
                }
            }
        }
        if let Some((_, b)) = best {
            return &full[b..];
        }
    }
    let b = bounds.get(expected).copied().unwrap_or(full.len());
    &full[b..]
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: CutLimits = CutLimits { min_units: 4, max_units: 20 };

    fn cut(s: &str, final_text: bool) -> Option<(&str, CutKind)> {
        next_cut(s, L, final_text).map(|(b, k)| (&s[..b], k))
    }

    #[test]
    fn punctuation_closes_sentences() {
        assert_eq!(cut("今日はいい天気です。明日は", false), Some(("今日はいい天気です。", CutKind::Punctuation)));
        assert_eq!(cut("本当ですか？」と聞いた", false), Some(("本当ですか？」", CutKind::Punctuation)));
        assert_eq!(cut("今日は", false), None);
        // too short alone: joined with the next sentence
        assert_eq!(cut("はい。そうですね。次", false), Some(("はい。そうですね。", CutKind::Punctuation)));
        assert_eq!(cut("我们开始吧！好", false), Some(("我们开始吧！", CutKind::Punctuation)));
    }

    #[test]
    fn ascii_period_needs_a_following_space() {
        assert_eq!(cut("It costs 3.5 dollars. Next", false), Some(("It costs 3.5 dollars.", CutKind::Punctuation)));
        assert_eq!(cut("It costs 3.5 dollars.", false), None, "the next character may be a digit");
        assert_eq!(cut("It costs 3.5 dollars.", true), Some(("It costs 3.5 dollars.", CutKind::Punctuation)));
        assert_eq!(cut("Really now? Yes", false), Some(("Really now?", CutKind::Punctuation)));
        assert_eq!(cut("Ok? Yes", false), None, "too short alone");
    }

    #[test]
    fn length_cut_prefers_commas_then_spaces() {
        let ja = "これはとても長い文章で、句点がまだ来ないまま続いていくのでどこかで切ります";
        let (piece, kind) = cut(ja, false).unwrap();
        assert_eq!((piece, kind), ("これはとても長い文章で、", CutKind::Length));
        let no_comma = "これはとても長い文章で句点がまだ来ないまま続いていくのでどこかで切ります";
        assert_eq!(cut(no_comma, false).unwrap().0.chars().count(), 20);
        let en = "so what we are going to do today is talk about the plan for next year and more";
        let (piece, kind) = cut(en, false).unwrap();
        assert_eq!(kind, CutKind::Length);
        assert!(half_units(piece) <= 40 && !piece.ends_with(' ') && en[piece.len()..].starts_with(' '), "{piece:?}");
    }

    #[test]
    fn split_all_keeps_the_tail() {
        assert_eq!(split_all("はい。そうですね。今日は会議です。終わり", L), ["はい。そうですね。", "今日は会議です。", "終わり"]);
        assert_eq!(split_all("  ", L), Vec::<String>::new());
        assert_eq!(split_all("Hello there. Bye.", L), ["Hello there.", "Bye."]);
    }

    #[test]
    fn remainder_after_emitted_text() {
        assert_eq!(remainder("今日は会議です。明日は休み。", "今日は会議です。"), "明日は休み。");
        // the completed transcript changed one character inside the emitted part
        assert_eq!(remainder("今日は會議です。明日は休み。", "今日は会議です。"), "明日は休み。");
        // punctuation added at the boundary
        assert_eq!(remainder("Hello there, friend. Bye.", "Hello there friend."), " Bye.");
        assert_eq!(remainder("abc", ""), "abc");
        assert_eq!(remainder("短い", "ずっと長い既出のテキスト"), "");
    }

    #[test]
    fn units() {
        assert_eq!(half_units("日本 ab"), 6);
    }
}
