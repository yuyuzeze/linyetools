//! Language tags shared by captions, translation and the CLI.
//!
//! UI languages are `zh-CN` / `ja-JP` / `en-US`. Caption languages are short codes: `ja`, `zh`,
//! `en`, `ko`, `auto` (no hint) and `und` (script detection found nothing).

use crate::CaptionMode;

/// `zh-CN`, `ja-JP`, `en-US` and the short codes all collapse to `zh` / `ja` / `en` / `ko`.
pub fn language_tag(code: &str) -> String {
    let trimmed = code.trim().to_ascii_lowercase();
    let head = trimmed.split(['_', '-']).next().unwrap_or(trimmed.as_str());
    match head {
        "" | "auto" => "auto".into(),
        "und" => "und".into(),
        "zh" | "cmn" => "zh".into(),
        "ja" | "jp" => "ja".into(),
        "en" => "en".into(),
        "ko" => "ko".into(),
        other => other.to_string(),
    }
}

/// True when both sides are a concrete language and they match (`ja` and `ja-JP` match).
pub fn same_language(a: &str, b: &str) -> bool {
    let a = language_tag(a);
    let b = language_tag(b);
    !matches!(a.as_str(), "" | "auto" | "und") && a == b
}

/// Translation target for a UI language. Unknown values follow the default UI, Chinese.
pub fn ui_target_language(ui_language: &str) -> &'static str {
    match language_tag(ui_language).as_str() {
        "en" => "en",
        "ja" => "ja",
        _ => "zh",
    }
}

/// Languages the local caption mode has a model for, in UI order.
pub const LOCAL_LANGUAGES: [&str; 3] = ["ja", "en", "zh"];

/// The local recognition language for a stored value: `ja`, `en` or `zh`; anything else
/// (empty, `auto`, unknown) is Japanese, the local default.
pub fn local_language(configured: &str) -> &'static str {
    let tag = language_tag(configured);
    LOCAL_LANGUAGES.into_iter().find(|l| *l == tag).unwrap_or("ja")
}

/// Language the caption engine should be asked for. Local mode uses `local` (see
/// [`local_language`]); API mode keeps `api`, including `auto`.
pub fn effective_recognition_language(mode: CaptionMode, api: &str, local: &str) -> String {
    if mode == CaptionMode::LocalCtc {
        return local_language(local).into();
    }
    let tag = language_tag(api);
    if tag == "auto" { "auto".into() } else { tag }
}

/// True when the caller asked not to force a recognition language.
pub fn is_auto_language(code: &str) -> bool {
    language_tag(code) == "auto"
}

/// Script heuristic for one caption. Hiragana or katakana means Japanese even when kanji
/// outnumber the kana. Hangul is Korean. Ideographs without kana are Chinese. Latin is English.
pub fn detect_language(text: &str) -> Option<&'static str> {
    let mut kana = 0u32;
    let mut hangul = 0u32;
    let mut han = 0u32;
    let mut latin = 0u32;
    for c in text.chars() {
        match c {
            '\u{3040}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF66}'..='\u{FF9D}' => kana += 1,
            '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7AF}' => hangul += 1,
            '\u{4E00}'..='\u{9FFF}' => han += 1,
            'A'..='Z' | 'a'..='z' => latin += 1,
            _ => {}
        }
    }
    if kana > 0 && kana >= hangul {
        return Some("ja");
    }
    if hangul > 0 {
        return Some("ko");
    }
    if han > 0 && han >= latin {
        return Some("zh");
    }
    if latin > 0 {
        return Some("en");
    }
    None
}

/// Language stored on one API caption: the script when it is obvious, otherwise the requested
/// language, or `und` when the request was `auto` and the script was not obvious.
pub fn segment_language(requested: &str, text: &str) -> String {
    if let Some(found) = detect_language(text) {
        return found.into();
    }
    let tag = language_tag(requested);
    if tag == "auto" { "und".into() } else { tag }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_ui_targets() {
        assert_eq!(language_tag(" ja-JP "), "ja");
        assert_eq!(language_tag("zh-CN"), "zh");
        assert_eq!(language_tag("en-US"), "en");
        assert_eq!(language_tag("AUTO"), "auto");
        assert!(same_language("ja", "ja-JP"));
        assert!(!same_language("auto", "ja"));
        assert!(!same_language("und", "zh"));
        assert_eq!(ui_target_language("en-US"), "en");
        assert_eq!(ui_target_language("ja-JP"), "ja");
        assert_eq!(ui_target_language("zh-CN"), "zh");
        assert_eq!(ui_target_language("nope"), "zh");
    }

    #[test]
    fn local_mode_uses_its_own_language_and_api_keeps_auto() {
        assert_eq!(effective_recognition_language(CaptionMode::LocalCtc, "auto", "ja"), "ja");
        assert_eq!(effective_recognition_language(CaptionMode::LocalCtc, "ja", "en"), "en");
        assert_eq!(effective_recognition_language(CaptionMode::LocalCtc, "auto", "zh-CN"), "zh");
        assert_eq!(effective_recognition_language(CaptionMode::LlmApi, "auto", "en"), "auto");
        assert_eq!(effective_recognition_language(CaptionMode::LlmApi, "zh-CN", "ja"), "zh");
        assert_eq!(effective_recognition_language(CaptionMode::LlmApi, "  ", "ja"), "auto");
    }

    #[test]
    fn unknown_local_languages_fall_back_to_japanese() {
        assert_eq!(local_language(""), "ja");
        assert_eq!(local_language("auto"), "ja");
        assert_eq!(local_language("ko"), "ja");
        assert_eq!(local_language(" EN-us "), "en");
        assert_eq!(LOCAL_LANGUAGES, ["ja", "en", "zh"]);
    }

    #[test]
    fn script_detection_prefers_kana_then_hangul_then_han_then_latin() {
        assert_eq!(detect_language("今日は会議です"), Some("ja"));
        assert_eq!(detect_language("OKです"), Some("ja"));
        assert_eq!(detect_language("안녕하세요"), Some("ko"));
        assert_eq!(detect_language("今天的会议"), Some("zh"));
        assert_eq!(detect_language("Hello"), Some("en"));
        assert_eq!(detect_language("了解"), Some("zh"));
        assert_eq!(detect_language("……"), None);
        assert_eq!(segment_language("auto", "Hello"), "en");
        assert_eq!(segment_language("auto", "……"), "und");
        assert_eq!(segment_language("ja", "……"), "ja");
    }
}
