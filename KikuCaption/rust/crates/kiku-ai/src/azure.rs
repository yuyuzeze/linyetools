//! Azure AI Speech (Microsoft Foundry Speech) over REST: addresses, locales, request bodies and
//! response parsing. Sources (read 2026-12-16, pages updated 2026-12-16):
//!
//! * Fast transcription — <https://learn.microsoft.com/en-us/azure/ai-services/speech-service/fast-transcription-create>:
//!   `POST {endpoint}/speechtotext/transcriptions:transcribe?api-version=2025-10-15`, multipart
//!   `audio` + `definition` (JSON: `locales`, `phraseList.phrases`, `profanityFilterMode`); no
//!   `locales` = the multilingual model identifies the language. Reply: `combinedPhrases[].text`.
//! * Short audio — <https://learn.microsoft.com/en-us/azure/ai-services/speech-service/rest-speech-to-text-short>:
//!   `POST …/speech/recognition/conversation/cognitiveservices/v1?language=…&format=simple`,
//!   body = the WAV, `Content-Type: audio/wav; codecs=audio/pcm; samplerate=16000`; ≤ 60 s; a
//!   language is required (no identification). Reply: `RecognitionStatus` + `DisplayText`.
//! * Text to speech — <https://learn.microsoft.com/en-us/azure/ai-services/speech-service/rest-text-to-speech>:
//!   `POST …/cognitiveservices/v1`, SSML, `X-Microsoft-OutputFormat`, `User-Agent`; the voice list
//!   `GET …/cognitiveservices/voices/list` is the connection test.
//!
//! Authentication is the resource key in `Ocp-Apim-Subscription-Key`. Addresses come from the
//! region (`https://{region}.stt.speech.microsoft.com/…`, `…tts.speech…`, `…api.cognitive…`) or,
//! when the provider stores one, from the resource endpoint
//! (`https://{name}.cognitiveservices.azure.com` and its `/stt/…`, `/tts/…` paths), which also
//! covers sovereign clouds and private endpoints.

use crate::chat::ApiError;
use kiku_core::TranslationErrorCode;
use std::fmt::Write as _;

/// Fast transcription API version (the one every example on the page uses; phrase lists need it).
pub const FAST_TRANSCRIPTION_API_VERSION: &str = "2025-10-15";
/// RIFF so the audio decodes like the other TTS protocols; 24 kHz is the playback rate.
pub const TTS_OUTPUT_FORMAT: &str = "riff-24khz-16bit-mono-pcm";
/// Required by the TTS REST API (< 255 characters). Generic on purpose.
pub const USER_AGENT: &str = "KikuCaption";
pub const SHORT_AUDIO_CONTENT_TYPE: &str = "audio/wav; codecs=audio/pcm; samplerate=16000";
/// The short-audio API takes at most 60 s.
pub const SHORT_AUDIO_MAX_SECONDS: usize = 60;
/// Phrase lists are for names and terms; a long dictionary is cut here.
const MAX_PHRASES: usize = 500;

/// An Azure Speech request target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AzureEndpoint {
    FastTranscription,
    ShortAudio,
    Tts,
    /// Voice list (`GET`): the provider connection test.
    Voices,
    /// Speech SDK translation (`wss://…/speech/universal/v2`): the endpoint the docs require for
    /// language identification with translation.
    Translation,
}

/// The URL of `endpoint` from the provider's region, or from its resource endpoint when one is
/// stored (`custom`, the DPAPI base URL; may be empty).
pub fn azure_url(region: &str, custom: &str, endpoint: AzureEndpoint) -> Result<String, String> {
    let custom = custom.trim();
    if !custom.is_empty() {
        let url = reqwest::Url::parse(custom).map_err(|_| "Azure 终结点地址无效。".to_string())?;
        let host = url.host_str().filter(|h| !h.is_empty()).ok_or_else(|| "Azure 终结点地址无效。".to_string())?;
        if !matches!(url.scheme(), "https" | "wss") {
            return Err("Azure 终结点必须是 https:// 地址。".into());
        }
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        return Ok(match endpoint {
            AzureEndpoint::FastTranscription => {
                format!("https://{authority}/speechtotext/transcriptions:transcribe?api-version={FAST_TRANSCRIPTION_API_VERSION}")
            }
            AzureEndpoint::ShortAudio => format!("https://{authority}/stt/speech/recognition/conversation/cognitiveservices/v1"),
            AzureEndpoint::Tts => format!("https://{authority}/tts/cognitiveservices/v1"),
            AzureEndpoint::Voices => format!("https://{authority}/tts/cognitiveservices/voices/list"),
            AzureEndpoint::Translation => format!("wss://{authority}/stt/speech/universal/v2"),
        });
    }
    let region = region.trim();
    if region.is_empty() {
        return Err("Azure 服务商需要填写区域（例如 eastus）或资源终结点。".into());
    }
    if !kiku_config::api::valid_azure_region(region) {
        return Err("Azure 区域名无效（只能是小写字母和数字，例如 japaneast）。".into());
    }
    Ok(match endpoint {
        AzureEndpoint::FastTranscription => {
            format!("https://{region}.api.cognitive.microsoft.com/speechtotext/transcriptions:transcribe?api-version={FAST_TRANSCRIPTION_API_VERSION}")
        }
        AzureEndpoint::ShortAudio => format!("https://{region}.stt.speech.microsoft.com/speech/recognition/conversation/cognitiveservices/v1"),
        AzureEndpoint::Tts => format!("https://{region}.tts.speech.microsoft.com/cognitiveservices/v1"),
        AzureEndpoint::Voices => format!("https://{region}.tts.speech.microsoft.com/cognitiveservices/voices/list"),
        AzureEndpoint::Translation => format!("wss://{region}.stt.speech.microsoft.com/speech/universal/v2"),
    })
}

// ----- languages ---------------------------------------------------------------------------------

/// The Azure locale for an app language code: `None` for `auto` / empty (language
/// identification). A code that already names a region (`en-GB`, `zh-TW`) keeps it; `zh-Hant` is
/// `zh-TW`; a bare language takes its usual locale (`ja` → `ja-JP`, `zh` → `zh-CN`).
pub fn azure_locale(language: &str) -> Option<String> {
    let code = language.trim().replace('_', "-");
    if code.is_empty() || kiku_core::is_auto_language(&code) {
        return None;
    }
    let mut parts = code.split('-');
    let lang = parts.next().unwrap_or("").to_ascii_lowercase();
    let rest: Vec<&str> = parts.collect();
    if let Some(sub) = rest.first() {
        if sub.eq_ignore_ascii_case("hant") {
            return Some("zh-TW".into());
        }
        if sub.eq_ignore_ascii_case("hans") {
            return Some("zh-CN".into());
        }
        if sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Some(format!("{lang}-{}", sub.to_ascii_uppercase()));
        }
    }
    let locale = match kiku_core::language_tag(&lang).as_str() {
        "ja" => "ja-JP",
        "en" => "en-US",
        "zh" => "zh-CN",
        "ko" => "ko-KR",
        "yue" => "zh-HK",
        "fr" => "fr-FR",
        "de" => "de-DE",
        "es" => "es-ES",
        "it" => "it-IT",
        "pt" => "pt-BR",
        "ru" => "ru-RU",
        "vi" => "vi-VN",
        "th" => "th-TH",
        "id" => "id-ID",
        "hi" => "hi-IN",
        "ar" => "ar-SA",
        "nl" => "nl-NL",
        "pl" => "pl-PL",
        "tr" => "tr-TR",
        _ => return None,
    };
    Some(locale.into())
}

/// The speech-translation target code (Translator codes): Chinese is `zh-Hans` / `zh-Hant`,
/// other languages their two-letter code.
pub fn translation_target(language: &str) -> String {
    match azure_locale(language).as_deref() {
        Some("zh-CN") | Some("zh-SG") => "zh-Hans".into(),
        Some("zh-TW") | Some("zh-HK") | Some("zh-MO") => "zh-Hant".into(),
        _ => kiku_core::language_tag(language),
    }
}

/// A neural voice for speech in `language` (verified on the language-support page, 2026-12-16).
/// Languages without an entry use the multilingual voice, which speaks the text's language.
pub fn default_voice(language: &str) -> &'static str {
    match azure_locale(language).as_deref() {
        Some("ja-JP") => "ja-JP-NanamiNeural",
        Some(l) if l.starts_with("en-") => "en-US-AvaNeural",
        Some("zh-CN") => "zh-CN-XiaoxiaoNeural",
        Some("zh-TW") | Some("zh-HK") => "zh-TW-HsiaoChenNeural",
        Some("ko-KR") => "ko-KR-SunHiNeural",
        Some("fr-FR") => "fr-FR-DeniseNeural",
        Some("de-DE") => "de-DE-KatjaNeural",
        Some("es-ES") => "es-ES-ElviraNeural",
        _ => "en-US-AvaMultilingualNeural",
    }
}

/// Candidate source locales for language identification in speech translation (`auto`): the
/// languages the app offers, then a few common ones (the SDK accepts up to 10).
pub const AUTO_DETECT_LOCALES: &[&str] = &["ja-JP", "en-US", "zh-CN", "ko-KR", "zh-TW", "fr-FR", "de-DE", "es-ES"];

// ----- requests ----------------------------------------------------------------------------------

/// The fast transcription `definition`: one locale, or none (language identification); the
/// dictionary terms as a phrase list; no profanity masking (captions keep what was said).
pub fn fast_transcription_definition(language: &str, phrases: &[String]) -> serde_json::Value {
    let mut def = serde_json::json!({ "profanityFilterMode": "None" });
    if let Some(locale) = azure_locale(language) {
        def["locales"] = serde_json::json!([locale]);
    }
    let mut list: Vec<&str> = Vec::new();
    for p in phrases.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        if !list.contains(&p) && list.len() < MAX_PHRASES {
            list.push(p);
        }
    }
    if !list.is_empty() {
        def["phraseList"] = serde_json::json!({ "phrases": list });
    }
    def
}

/// Query of a short-audio request.
pub fn short_audio_query(locale: &str) -> [(&'static str, String); 3] {
    [("language", locale.to_string()), ("format", "simple".into()), ("profanity", "raw".into())]
}

fn escape_xml(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters other than tab/newline are not allowed in XML 1.0.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => out.push(' '),
            c => out.push(c),
        }
    }
}

/// `ja-JP-NanamiNeural` → `ja-JP`; anything else → `en-US` (multilingual voices detect the text).
pub fn voice_locale(voice: &str) -> String {
    let mut parts = voice.trim().split('-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(l), Some(r), Some(_)) if (2..=3).contains(&l.len()) && r.len() == 2 && l.bytes().chain(r.bytes()).all(|b| b.is_ascii_alphabetic()) => {
            format!("{}-{}", l.to_ascii_lowercase(), r.to_ascii_uppercase())
        }
        _ => "en-US".into(),
    }
}

/// The SSML document for one phrase. Text and voice name are XML-escaped.
pub fn ssml(text: &str, voice: &str) -> String {
    let mut out = String::with_capacity(text.len() + 160);
    let _ = write!(out, "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='{}'><voice name='", voice_locale(voice));
    escape_xml(voice.trim(), &mut out);
    out.push_str("'>");
    escape_xml(text, &mut out);
    out.push_str("</voice></speak>");
    out
}

// ----- replies -----------------------------------------------------------------------------------

fn invalid(m: &str) -> ApiError {
    ApiError::new(TranslationErrorCode::InvalidResponse, m)
}

/// Fast transcription: the `combinedPhrases` texts (one per channel; mono audio has one). An
/// empty list is silence.
pub fn parse_fast_transcription(body: &[u8]) -> Result<String, ApiError> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| invalid("响应不是有效 JSON。"))?;
    let Some(phrases) = v.get("combinedPhrases").and_then(|p| p.as_array()) else {
        // A reply without phrases but with a duration is a transcription of silence.
        return if v.get("durationMilliseconds").is_some() { Ok(String::new()) } else { Err(invalid("响应结构无效。")) };
    };
    let texts: Vec<&str> = phrases.iter().filter_map(|p| p.get("text").and_then(|t| t.as_str())).map(str::trim).filter(|t| !t.is_empty()).collect();
    Ok(texts.join(" "))
}

/// Short audio (`format=simple`): `Success` → `DisplayText`; no speech → empty; `Error` fails.
pub fn parse_short_audio(body: &[u8]) -> Result<String, ApiError> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| invalid("响应不是有效 JSON。"))?;
    match v.get("RecognitionStatus").and_then(|s| s.as_str()) {
        Some("Success") => Ok(v.get("DisplayText").and_then(|t| t.as_str()).unwrap_or("").to_string()),
        Some("NoMatch") | Some("InitialSilenceTimeout") | Some("BabbleTimeout") => Ok(String::new()),
        Some("Error") => Err(ApiError::new(TranslationErrorCode::ServiceUnavailable, "识别服务返回错误。")),
        _ => Err(invalid("响应结构无效。")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_from_region_or_resource_endpoint() {
        assert_eq!(
            azure_url("eastus", "", AzureEndpoint::FastTranscription).unwrap(),
            "https://eastus.api.cognitive.microsoft.com/speechtotext/transcriptions:transcribe?api-version=2025-10-15"
        );
        assert_eq!(
            azure_url("japaneast", "", AzureEndpoint::ShortAudio).unwrap(),
            "https://japaneast.stt.speech.microsoft.com/speech/recognition/conversation/cognitiveservices/v1"
        );
        assert_eq!(azure_url("eastus", " ", AzureEndpoint::Tts).unwrap(), "https://eastus.tts.speech.microsoft.com/cognitiveservices/v1");
        assert_eq!(azure_url("eastus", "", AzureEndpoint::Voices).unwrap(), "https://eastus.tts.speech.microsoft.com/cognitiveservices/voices/list");
        assert_eq!(azure_url("westeurope", "", AzureEndpoint::Translation).unwrap(), "wss://westeurope.stt.speech.microsoft.com/speech/universal/v2");

        // The resource endpoint wins over the region; its path and query are ignored.
        let ep = "https://my-speech.cognitiveservices.azure.com/";
        assert_eq!(
            azure_url("eastus", ep, AzureEndpoint::FastTranscription).unwrap(),
            "https://my-speech.cognitiveservices.azure.com/speechtotext/transcriptions:transcribe?api-version=2025-10-15"
        );
        assert_eq!(
            azure_url("", ep, AzureEndpoint::ShortAudio).unwrap(),
            "https://my-speech.cognitiveservices.azure.com/stt/speech/recognition/conversation/cognitiveservices/v1"
        );
        assert_eq!(azure_url("", "https://x.cognitiveservices.azure.cn/some/path?q=1", AzureEndpoint::Tts).unwrap(), "https://x.cognitiveservices.azure.cn/tts/cognitiveservices/v1");
        assert_eq!(azure_url("", ep, AzureEndpoint::Voices).unwrap(), "https://my-speech.cognitiveservices.azure.com/tts/cognitiveservices/voices/list");
        assert_eq!(azure_url("", "https://pe.example:8443", AzureEndpoint::Translation).unwrap(), "wss://pe.example:8443/stt/speech/universal/v2");

        assert!(azure_url("", "", AzureEndpoint::Tts).unwrap_err().contains("区域"));
        assert!(azure_url("East US", "", AzureEndpoint::Tts).is_err());
        assert!(azure_url("eastus.evil.example/x", "", AzureEndpoint::Tts).is_err(), "a region cannot inject a host");
        assert!(azure_url("", "http://x.example", AzureEndpoint::Tts).unwrap_err().contains("https"));
        assert!(azure_url("", "not a url", AzureEndpoint::Tts).is_err());
    }

    #[test]
    fn locales_targets_and_voices() {
        assert_eq!(azure_locale("ja").as_deref(), Some("ja-JP"));
        assert_eq!(azure_locale("en").as_deref(), Some("en-US"));
        assert_eq!(azure_locale("zh").as_deref(), Some("zh-CN"));
        assert_eq!(azure_locale("zh-TW").as_deref(), Some("zh-TW"));
        assert_eq!(azure_locale("zh-Hant").as_deref(), Some("zh-TW"));
        assert_eq!(azure_locale("en_gb").as_deref(), Some("en-GB"));
        assert_eq!(azure_locale("ko").as_deref(), Some("ko-KR"));
        assert_eq!(azure_locale("auto"), None);
        assert_eq!(azure_locale(""), None);
        assert_eq!(azure_locale("xx"), None);

        assert_eq!(translation_target("zh"), "zh-Hans");
        assert_eq!(translation_target("zh-TW"), "zh-Hant");
        assert_eq!(translation_target("ja"), "ja");
        assert_eq!(translation_target("en-GB"), "en");

        assert_eq!(default_voice("ja"), "ja-JP-NanamiNeural");
        assert_eq!(default_voice("en"), "en-US-AvaNeural");
        assert_eq!(default_voice("zh"), "zh-CN-XiaoxiaoNeural");
        assert_eq!(default_voice("ko"), "ko-KR-SunHiNeural");
        assert_eq!(default_voice("ru"), "en-US-AvaMultilingualNeural");
        assert!(AUTO_DETECT_LOCALES.len() <= 10);
    }

    #[test]
    fn fast_transcription_definitions() {
        assert_eq!(fast_transcription_definition("ja", &[]), serde_json::json!({ "profanityFilterMode": "None", "locales": ["ja-JP"] }));
        let terms = vec!["KikuCaption".to_string(), " ".into(), "Contoso".into(), "KikuCaption".into()];
        assert_eq!(
            fast_transcription_definition("auto", &terms),
            serde_json::json!({ "profanityFilterMode": "None", "phraseList": { "phrases": ["KikuCaption", "Contoso"] } }),
            "auto omits locales (language identification); phrases are deduplicated"
        );
        let many: Vec<String> = (0..600).map(|i| format!("t{i}")).collect();
        assert_eq!(fast_transcription_definition("en", &many)["phraseList"]["phrases"].as_array().unwrap().len(), MAX_PHRASES);
        assert_eq!(short_audio_query("ja-JP")[0], ("language", "ja-JP".to_string()));
    }

    #[test]
    fn ssml_is_escaped() {
        assert_eq!(
            ssml("Tom & Jerry <say> \"hi\" 'x'", "en-US-AvaNeural"),
            "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='en-US'><voice name='en-US-AvaNeural'>Tom &amp; Jerry &lt;say&gt; &quot;hi&quot; &apos;x&apos;</voice></speak>"
        );
        assert!(ssml("こんにちは", "ja-JP-NanamiNeural").contains("xml:lang='ja-JP'><voice name='ja-JP-NanamiNeural'>こんにちは</voice>"));
        assert!(ssml("a\u{1}b", "x'y").contains("<voice name='x&apos;y'>a b</voice>"), "control chars and quotes in the voice");
        assert_eq!(voice_locale("zh-CN-XiaoxiaoNeural"), "zh-CN");
        assert_eq!(voice_locale("custom"), "en-US");
    }

    #[test]
    fn fast_transcription_replies() {
        let reply = br#"{"durationMilliseconds":1880,"combinedPhrases":[{"text":"Hello, world."}],"phrases":[{"offsetMilliseconds":80,"durationMilliseconds":1600,"text":"Hello, world.","words":[],"locale":"en-US","confidence":0.92}]}"#;
        assert_eq!(parse_fast_transcription(reply).unwrap(), "Hello, world.");
        assert_eq!(parse_fast_transcription(br#"{"durationMilliseconds":1000,"combinedPhrases":[],"phrases":[]}"#).unwrap(), "");
        assert_eq!(parse_fast_transcription(br#"{"durationMilliseconds":1000}"#).unwrap(), "");
        assert_eq!(
            parse_fast_transcription(br#"{"combinedPhrases":[{"channel":0,"text":"a"},{"channel":1,"text":"b"}]}"#).unwrap(),
            "a b"
        );
        assert!(parse_fast_transcription(br#"{"error":{"code":"InvalidRequest"}}"#).is_err());
        assert!(parse_fast_transcription(b"<html>").is_err());
    }

    #[test]
    fn short_audio_replies() {
        assert_eq!(
            parse_short_audio(r#"{"RecognitionStatus":"Success","DisplayText":"今日はいい天気です。","Offset":1800000,"Duration":28500000}"#.as_bytes()).unwrap(),
            "今日はいい天気です。"
        );
        assert_eq!(parse_short_audio(br#"{"RecognitionStatus":"NoMatch","Offset":0,"Duration":0}"#).unwrap(), "");
        assert_eq!(parse_short_audio(br#"{"RecognitionStatus":"InitialSilenceTimeout"}"#).unwrap(), "");
        assert_eq!(parse_short_audio(br#"{"RecognitionStatus":"Error"}"#).unwrap_err().code, TranslationErrorCode::ServiceUnavailable);
        assert_eq!(parse_short_audio(br#"{"x":1}"#).unwrap_err().code, TranslationErrorCode::InvalidResponse);
    }
}
