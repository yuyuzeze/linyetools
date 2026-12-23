//! What a model is told about one meeting's spellings: the active dictionary plus the meeting's
//! own temporary terms, and the misrecognitions it may meet in the captions.
//!
//! Everything here is a **hint**. Nothing rewrites caption text: a heard form only tells the
//! minutes and the translation that the captions may contain it where the listed spelling is
//! meant, so the model writes the listed spelling.

use kiku_core::hotwords::{display_terms, fold_key};

/// The authoritative spellings of a meeting and its known misrecognitions.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Glossary {
    /// Authoritative spellings, without score suffixes and duplicates, in order.
    pub terms: Vec<String>,
    /// Known misrecognitions: (heard form, correct spelling).
    pub corrections: Vec<(String, String)>,
    /// Folded forms of every term, for [`Glossary::knows`].
    known: Vec<String>,
}

impl Glossary {
    /// `terms` may carry score suffixes (`ジェミニ :2.5`) and duplicates; a correction is dropped
    /// when its heard form is the term itself (folded) or the same pair comes again.
    pub fn new(terms: Vec<String>, corrections: Vec<(String, String)>) -> Self {
        let terms = display_terms(&terms);
        let known: Vec<String> = terms.iter().map(|t| fold_key(t)).filter(|k| !k.is_empty()).collect();
        let mut kept: Vec<(String, String)> = Vec::new();
        for (heard, name) in corrections {
            let (heard, name) = (heard.trim(), name.trim());
            let key = (fold_key(heard), fold_key(name));
            if key.0.is_empty() || key.1.is_empty() || key.0 == key.1 {
                continue;
            }
            if kept.iter().any(|(h, n)| (fold_key(h), fold_key(n)) == key) {
                continue;
            }
            kept.push((heard.to_string(), name.to_string()));
        }
        Self { terms, corrections: kept, known }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Whether `name` is one of the authoritative spellings (case- and width-insensitive).
    pub fn knows(&self, name: &str) -> bool {
        let key = fold_key(name);
        !key.is_empty() && self.known.contains(&key)
    }

    /// The block appended to the minutes prompt (empty without terms).
    pub fn prompt(&self) -> String {
        if self.terms.is_empty() {
            return String::new();
        }
        let mut out = format!("DICTIONARY (authoritative spellings): {}\n", self.terms.join(", "));
        out.push_str("Captions come from speech recognition, which often mishears names and terms, so a word that sounds the same or similar to a listed entry should be treated as that entry and written with the listed spelling.\n");
        out.push_str(&self.corrections_line("Known mishearings"));
        out
    }

    /// The block appended to the translation prompt (empty without terms).
    pub fn translation_prompt(&self) -> String {
        if self.terms.is_empty() {
            return String::new();
        }
        let mut out = format!(
            "GLOSSARY (spellings for this meeting): {}\n\
             Captions come from speech recognition, which often mishears names and terms, so if the source contains a misrecognized, phonetic (e.g. katakana), or similar-sounding form of one of these, treat it as that entry and write the listed spelling in the translation.\n",
            self.terms.join(", ")
        );
        out.push_str(&self.corrections_line("Known misrecognitions"));
        out
    }

    fn corrections_line(&self, label: &str) -> String {
        if self.corrections.is_empty() {
            return String::new();
        }
        let pairs: Vec<String> = self.corrections.iter().map(|(h, n)| format!("{h} → {n}")).collect();
        format!("{label}: {}\n", pairs.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glossary() -> Glossary {
        Glossary::new(
            vec!["Gemini :2.0".into(), "Kubernetes".into(), "Gemini".into()],
            vec![("ジェミニ".into(), "Gemini".into()), ("gemini".into(), "Gemini".into()), ("クバネティス".into(), "Kubernetes".into())],
        )
    }

    #[test]
    fn terms_lose_scores_and_duplicates_and_hints_lose_the_term_itself() {
        let g = glossary();
        assert_eq!(g.terms, vec!["Gemini", "Kubernetes"]);
        assert_eq!(g.corrections, vec![("ジェミニ".to_string(), "Gemini".to_string()), ("クバネティス".to_string(), "Kubernetes".to_string())]);
        assert!(g.knows("ＧＥＭＩＮＩ") && !g.knows("ジェミニ") && !g.knows(""));
        assert!(!Glossary::default().knows("x"));
        assert!(Glossary::new(vec!["  ".into()], vec![("a".into(), "b".into())]).is_empty());
    }

    #[test]
    fn minutes_block_lists_the_spellings_and_the_mishearings() {
        let block = glossary().prompt();
        assert_eq!(
            block,
            "DICTIONARY (authoritative spellings): Gemini, Kubernetes\n\
             Captions come from speech recognition, which often mishears names and terms, so a word that sounds the same or similar to a listed entry should be treated as that entry and written with the listed spelling.\n\
             Known mishearings: ジェミニ → Gemini; クバネティス → Kubernetes\n"
        );
        assert_eq!(
            Glossary::new(vec!["Gemini".into()], vec![]).prompt(),
            "DICTIONARY (authoritative spellings): Gemini\n\
             Captions come from speech recognition, which often mishears names and terms, so a word that sounds the same or similar to a listed entry should be treated as that entry and written with the listed spelling.\n"
        );
        assert_eq!(Glossary::default().prompt(), "");
    }

    #[test]
    fn translation_block_asks_for_the_listed_spelling() {
        let block = glossary().translation_prompt();
        assert_eq!(
            block,
            "GLOSSARY (spellings for this meeting): Gemini, Kubernetes\n\
             Captions come from speech recognition, which often mishears names and terms, so if the source contains a misrecognized, phonetic (e.g. katakana), or similar-sounding form of one of these, treat it as that entry and write the listed spelling in the translation.\n\
             Known misrecognitions: ジェミニ → Gemini; クバネティス → Kubernetes\n"
        );
        assert_eq!(Glossary::default().translation_prompt(), "");
    }
}
