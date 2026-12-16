//! From a provider profile and a feature choice to the live [`ApiSettings`] of that feature:
//! which URL each protocol calls, with which model, auth, proxy, timeout and retries.

use crate::chat::ApiSettings;
use kiku_config::api::{AsrProtocol, ApiProvider, Feature, ResolvedFeature, TtsProtocol};

/// A request target relative to a provider's base URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// `{base}/chat/completions`.
    Chat,
    /// `{base}/audio/transcriptions` (OpenAI).
    AudioTranscriptions,
    /// `{base}/audio/speech` (OpenAI).
    AudioSpeech,
    /// `{base}/models` (connection test).
    Models,
    /// `{origin}/v1/tools/asr` (DeepSeek).
    DeepSeekAsr,
    /// `{origin}/v1/tools/tts` (DeepSeek).
    DeepSeekTts,
    /// `{host}/api/v1/services/aigc/multimodal-generation/generation` (DashScope native; the
    /// host is the base URL before `/compatible-mode`).
    DashScopeTts,
    /// `wss://{host}/api-ws/v1/realtime` (DashScope realtime WebSocket: live translation). The
    /// model goes in the query; see [`realtime_url`]. Workspace hosts
    /// (`{ws}.cn-beijing.maas.aliyuncs.com`) keep their host.
    DashScopeRealtime,
}

impl Endpoint {
    pub fn for_asr(p: AsrProtocol) -> Self {
        match p {
            AsrProtocol::ChatAudio | AsrProtocol::QwenAsr => Self::Chat,
            AsrProtocol::OpenAiTranscriptions => Self::AudioTranscriptions,
            AsrProtocol::DeepSeekAsr => Self::DeepSeekAsr,
        }
    }

    pub fn for_tts(p: TtsProtocol) -> Self {
        match p {
            TtsProtocol::OpenAiSpeech => Self::AudioSpeech,
            TtsProtocol::DeepSeekTts => Self::DeepSeekTts,
            TtsProtocol::DashScopeTts => Self::DashScopeTts,
        }
    }
}

const CHAT_SUFFIX: &str = "/chat/completions";

/// The URL of `endpoint` for a provider base URL. A base that already ends in
/// `/chat/completions` (migrated full URLs) is accepted: that suffix is the chat URL itself and is
/// removed for other endpoints. With `exact_chat_url` the stored address is used verbatim for chat
/// and nothing else is available.
pub fn endpoint_url(base: &str, exact_chat_url: bool, endpoint: Endpoint) -> Result<String, String> {
    let base = base.trim();
    if base.is_empty() {
        return Err("服务商地址未配置。".into());
    }
    if exact_chat_url {
        return match endpoint {
            Endpoint::Chat => Ok(base.to_string()),
            _ => Err("该服务商填写的是完整的聊天请求地址，只能用于翻译和会议要点。".into()),
        };
    }
    let mut url = reqwest::Url::parse(base).map_err(|_| "服务商地址无效。".to_string())?;
    if url.cannot_be_a_base() {
        return Err("服务商地址无效。".into());
    }
    let path = url.path().trim_end_matches('/').to_string();
    let root = match path.len().checked_sub(CHAT_SUFFIX.len()) {
        Some(at) if path[at..].eq_ignore_ascii_case(CHAT_SUFFIX) => path[..at].to_string(),
        _ => path,
    };
    let origin_path = |p: &str, url: &mut reqwest::Url| {
        url.set_path(p);
        url.set_query(None);
        url.set_fragment(None);
    };
    match endpoint {
        Endpoint::Chat => url.set_path(&format!("{root}{CHAT_SUFFIX}")),
        Endpoint::AudioTranscriptions => url.set_path(&format!("{root}/audio/transcriptions")),
        Endpoint::AudioSpeech => url.set_path(&format!("{root}/audio/speech")),
        Endpoint::Models => url.set_path(&format!("{root}/models")),
        Endpoint::DeepSeekAsr => origin_path("/v1/tools/asr", &mut url),
        Endpoint::DeepSeekTts => origin_path("/v1/tools/tts", &mut url),
        Endpoint::DashScopeTts => {
            let lower = root.to_ascii_lowercase();
            let prefix = lower.find("/compatible-mode").map_or("", |at| &root[..at]);
            origin_path(&format!("{prefix}/api/v1/services/aigc/multimodal-generation/generation"), &mut url);
        }
        Endpoint::DashScopeRealtime => {
            let lower = root.to_ascii_lowercase();
            let prefix = lower.find("/compatible-mode").map_or("", |at| &root[..at]);
            origin_path(&format!("{prefix}/api-ws/v1/realtime"), &mut url);
            let scheme = match url.scheme() {
                "https" | "wss" => "wss",
                _ => return Err("实时翻译只支持 HTTPS 服务商地址。".into()),
            };
            url.set_scheme(scheme).map_err(|_| "服务商地址无效。".to_string())?;
        }
    }
    url.set_fragment(None);
    Ok(url.to_string())
}

/// The DashScope realtime WebSocket URL for `model`: `wss://{host}/api-ws/v1/realtime?model=…`.
/// `base` is the provider base URL (`https://dashscope.aliyuncs.com/compatible-mode/v1`, a
/// workspace host such as `https://{ws}.cn-beijing.maas.aliyuncs.com/compatible-mode/v1`, or the
/// international `dashscope-intl` host).
pub fn realtime_url(base: &str, exact_chat_url: bool, model: &str) -> Result<String, String> {
    let model = model.trim();
    if model.is_empty() {
        return Err("实时翻译 Model 未配置。".into());
    }
    let url = endpoint_url(base, exact_chat_url, Endpoint::DashScopeRealtime)?;
    let mut url = reqwest::Url::parse(&url).map_err(|_| "服务商地址无效。".to_string())?;
    url.query_pairs_mut().append_pair("model", model);
    Ok(url.to_string())
}

/// The live settings of one feature. `base_url` is the provider's decrypted address. A provider
/// that cannot serve the feature yields `config_error` (requests fail before sending).
pub fn settings_for(resolved: &ResolvedFeature, base_url: &str) -> ApiSettings {
    let endpoint = match resolved.feature {
        Feature::Asr => Endpoint::for_asr(resolved.asr_protocol),
        Feature::Tts => Endpoint::for_tts(resolved.tts_protocol),
        Feature::Translation | Feature::Summary => Endpoint::Chat,
        // The live-translate WebSocket URL is opened by the voice engine. Chat keeps a
        // reachable https address for provider checks until that endpoint exists.
        Feature::SpeechTranslation => Endpoint::Chat,
    };
    let (url, config_error) = match endpoint_url(base_url, resolved.provider.exact_chat_url, endpoint) {
        Ok(u) => (u, None),
        Err(e) => (String::new(), Some(e)),
    };
    let p = &resolved.provider;
    ApiSettings {
        enabled: true,
        endpoint: url,
        model: resolved.model.clone(),
        // Only chat requests take `api-version` (Azure OpenAI).
        api_version: if endpoint == Endpoint::Chat { p.api_version.trim().to_string() } else { String::new() },
        auth_mode: crate::chat::AuthMode::parse(&p.auth_mode),
        header_name: p.header_name.clone(),
        proxy: p.proxy.clone(),
        timeout_seconds: p.timeout_seconds,
        max_retries: p.max_retries,
        max_concurrency: resolved.max_concurrency.max(1) as usize,
        dialect: p.dialect(),
        asr_protocol: resolved.asr_protocol,
        tts_protocol: resolved.tts_protocol,
        voice: resolved.voice.clone(),
        config_error,
        ..ApiSettings::default()
    }
}

/// Settings for the provider connection test (`GET {base}/models`).
pub fn probe_settings(provider: &ApiProvider, base_url: &str) -> ApiSettings {
    let (endpoint, config_error) = match endpoint_url(base_url, provider.exact_chat_url, Endpoint::Models) {
        Ok(u) => (u, None),
        Err(e) => (String::new(), Some(e)),
    };
    ApiSettings {
        enabled: true,
        endpoint,
        auth_mode: crate::chat::AuthMode::parse(&provider.auth_mode),
        header_name: provider.header_name.clone(),
        proxy: provider.proxy.clone(),
        timeout_seconds: provider.timeout_seconds,
        max_retries: 0,
        config_error,
        ..ApiSettings::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiku_config::api::{resolve_feature, ApiFeatures, FeatureSettings, PRESET_BAILIAN, PRESET_DEEPSEEK, PRESET_OPENAI};

    #[test]
    fn urls_per_protocol() {
        let oa = "https://api.openai.com/v1";
        assert_eq!(endpoint_url(oa, false, Endpoint::Chat).unwrap(), "https://api.openai.com/v1/chat/completions");
        assert_eq!(endpoint_url("https://api.openai.com/v1/", false, Endpoint::AudioTranscriptions).unwrap(), "https://api.openai.com/v1/audio/transcriptions");
        assert_eq!(endpoint_url(oa, false, Endpoint::AudioSpeech).unwrap(), "https://api.openai.com/v1/audio/speech");
        assert_eq!(endpoint_url(oa, false, Endpoint::Models).unwrap(), "https://api.openai.com/v1/models");

        let ds = "https://api.deepseek.com";
        assert_eq!(endpoint_url(ds, false, Endpoint::Chat).unwrap(), "https://api.deepseek.com/chat/completions");
        assert_eq!(endpoint_url(ds, false, Endpoint::DeepSeekAsr).unwrap(), "https://api.deepseek.com/v1/tools/asr");
        assert_eq!(endpoint_url("https://api.deepseek.com/v1", false, Endpoint::DeepSeekTts).unwrap(), "https://api.deepseek.com/v1/tools/tts");

        let bl = "https://dashscope.aliyuncs.com/compatible-mode/v1";
        assert_eq!(endpoint_url(bl, false, Endpoint::Chat).unwrap(), "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions");
        assert_eq!(
            endpoint_url(bl, false, Endpoint::DashScopeTts).unwrap(),
            "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
        );
        assert_eq!(
            endpoint_url("https://ws1.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1", false, Endpoint::DashScopeTts).unwrap(),
            "https://ws1.ap-southeast-1.maas.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
        );

        // A migrated full chat URL (query kept for OpenAI-style paths).
        let full = "https://res.example/openai/deployments/d/chat/completions?code=x";
        assert_eq!(endpoint_url(full, false, Endpoint::Chat).unwrap(), full);
        assert_eq!(endpoint_url(full, false, Endpoint::AudioSpeech).unwrap(), "https://res.example/openai/deployments/d/audio/speech?code=x");
        assert_eq!(endpoint_url("https://api.deepseek.com/chat/completions", false, Endpoint::DeepSeekAsr).unwrap(), "https://api.deepseek.com/v1/tools/asr");

        // Exact gateway URL: chat only.
        let gw = "https://gw.example/invoke?code=1";
        assert_eq!(endpoint_url(gw, true, Endpoint::Chat).unwrap(), gw);
        assert!(endpoint_url(gw, true, Endpoint::AudioSpeech).is_err());
        assert!(endpoint_url("", false, Endpoint::Chat).is_err());
        assert!(endpoint_url("not a url", false, Endpoint::Chat).is_err());
    }

    #[test]
    fn realtime_urls() {
        let m = "qwen3.5-livetranslate-flash-realtime";
        assert_eq!(
            realtime_url("https://dashscope.aliyuncs.com/compatible-mode/v1", false, m).unwrap(),
            "wss://dashscope.aliyuncs.com/api-ws/v1/realtime?model=qwen3.5-livetranslate-flash-realtime"
        );
        assert_eq!(
            realtime_url("https://ws1.cn-beijing.maas.aliyuncs.com/compatible-mode/v1/", false, "qwen3.8-livetranslate-flash-realtime").unwrap(),
            "wss://ws1.cn-beijing.maas.aliyuncs.com/api-ws/v1/realtime?model=qwen3.8-livetranslate-flash-realtime"
        );
        assert_eq!(
            realtime_url("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions", false, m).unwrap(),
            "wss://dashscope-intl.aliyuncs.com/api-ws/v1/realtime?model=qwen3.5-livetranslate-flash-realtime"
        );
        // Already a wss address (a custom provider pointing at the realtime host).
        assert_eq!(realtime_url("wss://x.example", false, "m").unwrap(), "wss://x.example/api-ws/v1/realtime?model=m");
        assert!(realtime_url("http://x.example/compatible-mode/v1", false, m).is_err());
        assert!(realtime_url("https://x.example", false, " ").is_err());
        assert!(realtime_url("https://gw.example/x", true, m).is_err());
    }

    #[test]
    fn feature_settings_carry_provider_and_protocol() {
        let providers = vec![
            ApiProvider { id: "a".into(), preset: PRESET_OPENAI.into(), timeout_seconds: 77, max_retries: 4, api_version: "v".into(), ..ApiProvider::default() },
            ApiProvider { id: "b".into(), preset: PRESET_DEEPSEEK.into(), ..ApiProvider::default() },
            ApiProvider { id: "c".into(), preset: PRESET_BAILIAN.into(), exact_chat_url: true, ..ApiProvider::default() },
        ];
        let mut features = ApiFeatures::default();
        features.translation.model = "gpt-5.4-mini".into();
        features.asr = FeatureSettings { provider_id: "b".into(), max_concurrency: 3, ..FeatureSettings::default() };
        features.tts = FeatureSettings { provider_id: "c".into(), ..FeatureSettings::default() };

        let tr = settings_for(&resolve_feature(&providers, "a", &features, Feature::Translation).unwrap(), "https://api.openai.com/v1");
        assert_eq!(tr.endpoint, "https://api.openai.com/v1/chat/completions");
        assert_eq!((tr.model.as_str(), tr.timeout_seconds, tr.max_retries, tr.api_version.as_str()), ("gpt-5.4-mini", 77, 4, "v"));
        assert_eq!(tr.dialect, kiku_config::api::ChatDialect::OpenAi);
        assert!(tr.config_error.is_none());

        let asr = settings_for(&resolve_feature(&providers, "a", &features, Feature::Asr).unwrap(), "https://api.deepseek.com");
        assert_eq!(asr.endpoint, "https://api.deepseek.com/v1/tools/asr");
        assert_eq!(asr.asr_protocol, AsrProtocol::DeepSeekAsr);
        assert_eq!(asr.max_concurrency, 3);
        assert!(asr.api_version.is_empty());

        let tts = settings_for(&resolve_feature(&providers, "a", &features, Feature::Tts).unwrap(), "https://gw.example/x");
        assert!(tts.config_error.is_some(), "exact chat URL cannot synthesize");
        assert!(tts.endpoint.is_empty());

        let probe = probe_settings(&providers[0], "https://api.openai.com/v1");
        assert_eq!(probe.endpoint, "https://api.openai.com/v1/models");
        assert!(probe_settings(&providers[2], "https://gw.example/x").config_error.is_some());
    }
}
