//! Pre-meeting materials: the terms taken from them, and how a meeting's temporary dictionary
//! layers onto the active one.
//!
//! A meeting's terms are *temporary*: they never change the user's dictionaries. They are layered
//! after the active dictionary for this meeting only, under the same limits as a dictionary
//! ([`MAX_COUNT`], [`MAX_TERM_LENGTH`], [`MAX_TOTAL_CHARACTERS`]). The active dictionary always
//! wins: a term it already has is not added again, and nothing over the limit is dropped
//! silently — [`MergePlan::states`] says what happened to every candidate.
//!
//! The heard forms of a term are **hints**, not rules: they are kept with the term so the minutes
//! and the translation can recognise a misrecognition and write the listed spelling. Nothing here
//! ever rewrites caption text.

use crate::hotwords::{MAX_COUNT, MAX_TERM_LENGTH, MAX_TOTAL_CHARACTERS, bare, fold_key, utf16_len};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// One term of a meeting's temporary dictionary: the correct spelling plus the forms a recognizer
/// is likely to produce instead (hints for the minutes and the translation, never applied to the
/// captions).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MeetingTerm {
    pub name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub heard: Vec<String>,
}

/// What happens to one candidate term when the meeting's terms are merged into the active
/// dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TermState {
    /// The active dictionary already has it: nothing to add.
    Present,
    /// An earlier candidate of the same list already covers it.
    Duplicate,
    /// Fits: part of this meeting's temporary dictionary.
    Accepted,
    /// Valid, but no room left under the dictionary limits. Never truncated silently.
    OverLimit,
    /// Empty, multi-line or longer than a term may be.
    Invalid,
}

/// The active dictionary with the meeting's terms layered after it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergePlan {
    /// The active hotwords followed by the accepted ones, in order.
    pub hotwords: Vec<String>,
    /// One entry per candidate, in input order.
    pub states: Vec<TermState>,
    /// The accepted terms with their heard hints. This is what a meeting stores and what later
    /// reads (minutes, translation) merge again.
    pub temp: Vec<MeetingTerm>,
    /// Free term slots after the merge (`0` when the dictionary is full).
    pub remaining: usize,
    /// How many candidates do not take effect because the dictionary is full.
    pub over_limit: usize,
}

impl MergePlan {
    /// The state of the candidate at `index`.
    pub fn state(&self, index: usize) -> TermState {
        self.states.get(index).copied().unwrap_or(TermState::Invalid)
    }
}

/// Layers `terms` after the active dictionary: the active entries win, duplicates are dropped and
/// a term is only accepted when it fits the limits as a whole. The heard forms never take a
/// hotword slot — they are hints, not entries. `terms` is never modified and nothing is ever
/// truncated.
pub fn merge(active_hotwords: &[String], terms: &[MeetingTerm]) -> MergePlan {
    let mut hotwords = active_hotwords.to_vec();
    let in_dictionary: HashSet<String> = hotwords.iter().map(|h| fold_key(bare(h))).filter(|k| !k.is_empty()).collect();
    let mut known = in_dictionary.clone();
    let mut chars: usize = hotwords.iter().map(|h| utf16_len(h)).sum();

    let mut states = Vec::with_capacity(terms.len());
    let mut temp = Vec::new();
    let mut over_limit = 0;
    for term in terms {
        let name = term.name.trim();
        let key = fold_key(name);
        if name.is_empty() || name.contains(['\n', '\r']) || utf16_len(name) > MAX_TERM_LENGTH {
            states.push(TermState::Invalid);
            continue;
        }
        if in_dictionary.contains(&key) {
            states.push(TermState::Present);
            continue;
        }
        if known.contains(&key) {
            states.push(TermState::Duplicate);
            continue;
        }
        if hotwords.len() + 1 > MAX_COUNT || chars + utf16_len(name) > MAX_TOTAL_CHARACTERS {
            over_limit += 1;
            states.push(TermState::OverLimit);
            continue;
        }
        // The hints: the heard forms that are not the term itself, without duplicates. Over-long
        // or multi-line forms are dropped; they are prompt material, not entries.
        let mut hints: Vec<String> = Vec::new();
        for heard in term.heard.iter().map(|h| h.trim()).filter(|h| !h.is_empty()) {
            let heard_key = fold_key(heard);
            if heard_key.is_empty()
                || heard_key == key
                || heard.contains(['\n', '\r'])
                || utf16_len(heard) > MAX_TERM_LENGTH
                || hints.iter().any(|kept| fold_key(kept) == heard_key)
            {
                continue;
            }
            hints.push(heard.to_string());
        }
        known.insert(key);
        chars += utf16_len(name);
        hotwords.push(name.to_string());
        temp.push(MeetingTerm { name: name.to_string(), heard: hints });
        states.push(TermState::Accepted);
    }

    let remaining = MAX_COUNT.saturating_sub(hotwords.len());
    MergePlan { hotwords, states, temp, remaining, over_limit }
}

/// Parses one manual line (`hotword`, `hotword<TAB>replacement` or `hotword = replacement`) into a
/// term: a line with a replacement is the heard form and its replacement is the name.
pub fn parse_line(line: &str) -> Option<MeetingTerm> {
    let (hotword, replacement) = crate::hotwords::split_entry_line(line)?;
    match replacement {
        Some(replacement) => Some(MeetingTerm { name: replacement, heard: vec![bare(&hotword).to_string()] }),
        None => Some(MeetingTerm { name: bare(&hotword).to_string(), heard: Vec::new() }),
    }
}

fn null_as_default<'de, D: serde::Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(name: &str, heard: &[&str]) -> MeetingTerm {
        MeetingTerm { name: name.into(), heard: heard.iter().map(|h| h.to_string()).collect() }
    }

    fn active() -> Vec<String> {
        vec!["Kubernetes".to_string(), "ジェミニ :2.5".to_string()]
    }

    #[test]
    fn active_dictionary_wins_and_terms_layer_after_it() {
        let plan = merge(&active(), &[term("Gemini", &[]), term("Claude", &["クロード"]), term("kubernetes", &[])]);
        assert_eq!(plan.states, vec![TermState::Accepted, TermState::Accepted, TermState::Present]);
        // Only the term itself is a hotword; the heard form is a hint, not an entry.
        assert_eq!(plan.hotwords, vec!["Kubernetes", "ジェミニ :2.5", "Gemini", "Claude"]);
        assert_eq!(plan.temp, vec![term("Gemini", &[]), term("Claude", &["クロード"])]);
        assert_eq!(plan.remaining, MAX_COUNT - 4);
        assert_eq!(plan.over_limit, 0);
    }

    #[test]
    fn width_and_case_insensitive_comparison() {
        let plan = merge(&active(), &[term("ＫＵＢＥＲＮＥＴＥＳ", &[]), term("claude", &[]), term("Claude", &[])]);
        assert_eq!(plan.states, vec![TermState::Present, TermState::Accepted, TermState::Duplicate]);
        assert_eq!(plan.temp.len(), 1);
    }

    #[test]
    fn heard_hints_drop_the_term_itself_and_duplicates() {
        // `ジェミニ` is an active hotword, but as a hint it still tells the models that it means
        // Gemini — only the term itself and repeated forms are dropped.
        let plan = merge(&active(), &[term("Gemini X", &["gemini x", "ジェミニ", "ジェミニエックス", " ジェミニ "])]);
        assert_eq!(plan.states, vec![TermState::Accepted]);
        assert_eq!(plan.temp, vec![term("Gemini X", &["ジェミニ", "ジェミニエックス"])]);
        assert_eq!(plan.hotwords.last().map(String::as_str), Some("Gemini X"));
    }

    #[test]
    fn over_the_limit_terms_are_reported_never_truncated() {
        let full: Vec<String> = (0..MAX_COUNT).map(|i| format!("t{i}")).collect();
        let plan = merge(&full, &[term("new one", &["にゅー"]), term("another", &[])]);
        assert_eq!(plan.states, vec![TermState::OverLimit, TermState::OverLimit]);
        assert_eq!(plan.over_limit, 2);
        assert_eq!(plan.remaining, 0);
        assert_eq!(plan.hotwords.len(), MAX_COUNT, "nothing is dropped from the active dictionary");
        assert!(plan.temp.is_empty());

        // One slot left: the hints do not need a slot, so both terms fit one after the other.
        let almost: Vec<String> = (0..MAX_COUNT - 1).map(|i| format!("t{i}")).collect();
        let plan = merge(&almost, &[term("with heard", &["きこえ"]), term("bare", &[])]);
        assert_eq!(plan.states, vec![TermState::Accepted, TermState::OverLimit]);
        assert_eq!(plan.over_limit, 1);
        assert_eq!(plan.remaining, 0);
        assert_eq!(plan.temp, vec![term("with heard", &["きこえ"])]);
    }

    #[test]
    fn invalid_terms_are_reported() {
        let plan = merge(&[], &[term("  ", &[]), term("two\nlines", &[]), term(&"x".repeat(41), &[]), term("ok", &["bad\nheard"])]);
        assert_eq!(plan.states, vec![TermState::Invalid, TermState::Invalid, TermState::Invalid, TermState::Accepted]);
        assert_eq!(plan.temp, vec![term("ok", &[])]);
    }

    #[test]
    fn total_character_budget_counts_the_terms() {
        // 30 hotwords of 36 characters fill 1080 of the 1000-character budget after 20 more.
        let full: Vec<String> = (0..30).map(|i| format!("{i:02}{}", "y".repeat(36))).collect();
        let plan = merge(&full, &[term("short", &[])]);
        assert_eq!(plan.states, vec![TermState::OverLimit]);
        // A dictionary already past the budget accepts nothing.
        let over: Vec<String> = (0..40).map(|i| format!("{i:02}{}", "y".repeat(36))).collect();
        assert_eq!(merge(&over, &[term("short", &[])]).states, vec![TermState::OverLimit]);
    }

    #[test]
    fn manual_lines_follow_the_dictionary_paste_formats() {
        assert_eq!(parse_line("施策"), Some(term("施策", &[])));
        assert_eq!(parse_line("ジェミニ = Gemini"), Some(term("Gemini", &["ジェミニ"])));
        assert_eq!(parse_line("クロードコード\tClaude Code"), Some(term("Claude Code", &["クロードコード"])));
        assert_eq!(parse_line(" クロード :2.5 "), Some(term("クロード", &[])));
        assert_eq!(parse_line("# comment"), None);
        assert_eq!(parse_line("   "), None);
    }
}
