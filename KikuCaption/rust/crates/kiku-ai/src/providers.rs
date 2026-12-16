//! From a provider profile and a feature choice to the live [`ApiSettings`] of that feature:
//! which URL each protocol calls, with which model, auth, proxy, timeout and retries.

use crate::azure::{azure_url, AzureEndpoint};
use crate::chat::{ApiSettings, AuthMode};
use kiku_config::api::{AsrProtocol, ApiProvider, Feature, ResolvedFeature, TtsProtocol, AZURE_KEY_HEADER};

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
    /// `{host}/api/v1/services/aigc/multimodal-generation/generation` (DashScope native; the
    /// host is the base URL before `/compatible-mode`).
    DashScopeTts,
    /// `wss://{host}/api-ws/v1/realtime` (DashScope realtime WebSocket: live translation). The
    /// model goes in the query; see [`realtime_url`]. Workspace hosts
    /// (`{ws}.cn-beijing.maas.aliyuncs.com`) keep their host.
    DashScopeRealtime,
    /// An Azure AI Speech address, from the region or the resource endpoint ([`azure_url`]).
    Azure(AzureEndpoint),
}

impl Endpoint {
    pub fn for_asr(p: AsrProtocol) -> Self {
        match p {
            AsrProtocol::ChatAudio | AsrProtocol::QwenAsr => Self::Chat,
            AsrProtocol::QwenAsrRealtime => Self::DashScopeRealtime,
            AsrProtocol::OpenAiTranscriptions => Self::AudioTranscriptions,
            AsrProtocol::AzureFastTranscription => Self::Azure(AzureEndpoint::FastTranscription),
            AsrProtocol::AzureShortAudio => Self::Azure(AzureEndpoint::ShortAudio),
        }
    }

    pub fn for_tts(p: TtsProtocol) -> Self {
        match p {
            TtsProtocol::OpenAiSpeech => Self::AudioSpeech,
            TtsProtocol::DashScopeTts => Self::DashScopeTts,
            TtsProtocol::AzureTts => Self::Azure(AzureEndpoint::Tts),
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
        Endpoint::Azure(_) => return Err("该地址只用于 Azure 语音服务商。".into()),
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

/// The URL of `endpoint` for a provider: Azure Speech addresses come from its region or resource
/// endpoint, everything else from its base URL ([`endpoint_url`]).
pub fn provider_endpoint_url(provider: &ApiProvider, base_url: &str, endpoint: Endpoint) -> Result<String, String> {
    match endpoint {
        Endpoint::Azure(e) => azure_url(&provider.region, base_url, e),
        _ if provider.is_azure() => Err("Azure 语音服务商只提供语音识别、语音合成和语音同传。".into()),
        _ => endpoint_url(base_url, provider.exact_chat_url, endpoint),
    }
}

/// Auth mode and header name for requests to `provider`. Azure Speech always takes the resource
/// key in `Ocp-Apim-Subscription-Key` (unless auth is switched off for a private gateway).
pub fn provider_auth(provider: &ApiProvider) -> (AuthMode, String) {
    let mode = AuthMode::parse(&provider.auth_mode);
    if provider.is_azure() && mode != AuthMode::None {
        return (AuthMode::ApiKeyHeader, AZURE_KEY_HEADER.to_string());
    }
    (mode, provider.header_name.clone())
}

/// The live settings of one feature. `base_url` is the provider's decrypted address. A provider
/// that cannot serve the feature yields `config_error` (requests fail before sending).
pub fn settings_for(resolved: &ResolvedFeature, base_url: &str) -> ApiSettings {
    let azure = resolved.provider.is_azure();
    let endpoint = match resolved.feature {
        Feature::Asr => Endpoint::for_asr(resolved.asr_protocol),
        Feature::Tts => Endpoint::for_tts(resolved.tts_protocol),
        Feature::Translation | Feature::Summary => Endpoint::Chat,
        // Azure speech translation opens its own WebSocket in the Speech SDK; the voice list is a
        // reachable https address for status checks.
        Feature::SpeechTranslation if azure => Endpoint::Azure(AzureEndpoint::Voices),
        // The live-translate WebSocket URL is opened by the voice engine. Chat keeps a
        // reachable https address for provider checks until that endpoint exists.
        Feature::SpeechTranslation => Endpoint::Chat,
    };
    let unsupported = (!resolved.supported()).then(|| {
        format!("服务商「{}」不提供这个功能，请在 API 设置里为它选择其他服务商。", resolved.provider.display_name())
    });
    let streaming_asr = resolved.feature == Feature::Asr && resolved.asr_protocol.is_streaming();
    let (url, config_error) = match unsupported {
        Some(e) => (String::new(), Some(e)),
        // The realtime ASR WebSocket URL names the model in its query.
        None if streaming_asr => match realtime_url(base_url, resolved.provider.exact_chat_url, &resolved.model) {
            Ok(u) => (u, None),
            Err(e) => (String::new(), Some(e.replace("实时翻译", "流式识别"))),
        },
        None => match provider_endpoint_url(&resolved.provider, base_url, endpoint) {
            Ok(u) => (u, None),
            Err(e) => (String::new(), Some(e)),
        },
    };
    let p = &resolved.provider;
    let (auth_mode, header_name) = provider_auth(p);
    ApiSettings {
        enabled: true,
        endpoint: url,
        model: resolved.model.clone(),
        // Only chat requests take `api-version` (Azure OpenAI).
        api_version: if endpoint == Endpoint::Chat { p.api_version.trim().to_string() } else { String::new() },
        auth_mode,
        header_name,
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

/// Settings for the provider connection test: `GET {base}/models`, or for Azure Speech the voice
/// list (which needs a valid key).
pub fn probe_settings(provider: &ApiProvider, base_url: &str) -> ApiSettings {
    let target = if provider.is_azure() { Endpoint::Azure(AzureEndpoint::Voices) } else { Endpoint::Models };
    let (endpoint, config_error) = match provider_endpoint_url(provider, base_url, target) {
        Ok(u) => (u, None),
        Err(e) => (String::new(), Some(e)),
    };
    let (auth_mode, header_name) = provider_auth(provider);
    ApiSettings {
        enabled: true,
        endpoint,
        auth_mode,
        header_name,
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
    use kiku_config::api::{resolve_feature, ApiFeatures, FeatureSettings, PRESET_AZURE, PRESET_BAILIAN, PRESET_CUSTOM, PRESET_OPENAI};

    #[test]
    fn azure_features_use_region_hosts_and_the_subscription_key_header() {
        let az = ApiProvider { id: "az".into(), preset: PRESET_AZURE.into(), region: "japaneast".into(), auth_mode: "Bearer".into(), ..ApiProvider::default() };
        let oa = ApiProvider { id: "oa".into(), preset: PRESET_OPENAI.into(), ..ApiProvider::default() };
        let providers = vec![az.clone(), oa];
        let mut features = ApiFeatures::default();
        features.translation.model = "gpt-5.4-mini".into();

        let asr = settings_for(&resolve_feature(&providers, "az", &features, Feature::Asr).unwrap(), "");
        assert_eq!(asr.endpoint, "https://japaneast.api.cognitive.microsoft.com/speechtotext/transcriptions:transcribe?api-version=2025-10-15");
        assert_eq!(asr.asr_protocol, AsrProtocol::AzureFastTranscription);
        assert_eq!((asr.auth_mode, asr.header_name.as_str()), (AuthMode::ApiKeyHeader, "Ocp-Apim-Subscription-Key"), "even if the profile says Bearer");
        assert!(asr.config_error.is_none() && asr.api_version.is_empty());

        features.asr.protocol = "azure-short-audio".into();
        let asr = settings_for(&resolve_feature(&providers, "az", &features, Feature::Asr).unwrap(), "https://res.cognitiveservices.azure.com");
        assert_eq!(asr.endpoint, "https://res.cognitiveservices.azure.com/stt/speech/recognition/conversation/cognitiveservices/v1");

        let tts = settings_for(&resolve_feature(&providers, "az", &features, Feature::Tts).unwrap(), "");
        assert_eq!((tts.endpoint.as_str(), tts.tts_protocol, tts.voice.as_str()), ("https://japaneast.tts.speech.microsoft.com/cognitiveservices/v1", TtsProtocol::AzureTts, "en-US-AvaMultilingualNeural"));

        let st = settings_for(&resolve_feature(&providers, "az", &features, Feature::SpeechTranslation).unwrap(), "");
        assert_eq!(st.endpoint, "https://japaneast.tts.speech.microsoft.com/cognitiveservices/voices/list");

        // Translation skips the Azure primary and uses the provider that has chat models.
        let tr = settings_for(&resolve_feature(&providers, "az", &features, Feature::Translation).unwrap(), "https://api.openai.com/v1");
        assert_eq!(tr.endpoint, "https://api.openai.com/v1/chat/completions");
        // Pinned to Azure anyway: a clear configuration error, nothing is sent.
        features.summary.provider_id = "az".into();
        let summary = settings_for(&resolve_feature(&providers, "az", &features, Feature::Summary).unwrap(), "");
        assert!(summary.config_error.unwrap().contains("不提供"));
        assert!(summary.endpoint.is_empty());

        // No region and no endpoint.
        let bare = ApiProvider { region: String::new(), ..az.clone() };
        let tts = settings_for(&resolve_feature(std::slice::from_ref(&bare), "az", &features, Feature::Tts).unwrap(), "");
        assert!(tts.config_error.unwrap().contains("区域"));

        let probe = probe_settings(&az, "");
        assert_eq!(probe.endpoint, "https://japaneast.tts.speech.microsoft.com/cognitiveservices/voices/list");
        assert_eq!(probe.header_name, "Ocp-Apim-Subscription-Key");
        assert!(probe_settings(&bare, "").config_error.is_some());
        let none = ApiProvider { auth_mode: "None".into(), ..az };
        assert_eq!(provider_auth(&none).0, AuthMode::None, "a private gateway without a key");
        assert!(provider_endpoint_url(&none, "", Endpoint::Chat).is_err());
        assert!(endpoint_url("https://x.example", false, Endpoint::Azure(AzureEndpoint::Tts)).is_err());
    }

    #[test]
    fn urls_per_protocol() {
        let oa = "https://api.openai.com/v1";
        assert_eq!(endpoint_url(oa, false, Endpoint::Chat).unwrap(), "https://api.openai.com/v1/chat/completions");
        assert_eq!(endpoint_url("https://api.openai.com/v1/", false, Endpoint::AudioTranscriptions).unwrap(), "https://api.openai.com/v1/audio/transcriptions");
        assert_eq!(endpoint_url(oa, false, Endpoint::AudioSpeech).unwrap(), "https://api.openai.com/v1/audio/speech");
        assert_eq!(endpoint_url(oa, false, Endpoint::Models).unwrap(), "https://api.openai.com/v1/models");

        // An OpenAI-compatible host without /v1 (e.g. a former DeepSeek profile, now custom).
        let ds = "https://api.deepseek.com";
        assert_eq!(endpoint_url(ds, false, Endpoint::Chat).unwrap(), "https://api.deepseek.com/chat/completions");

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
        assert_eq!(endpoint_url("https://api.deepseek.com/chat/completions", false, Endpoint::AudioTranscriptions).unwrap(), "https://api.deepseek.com/audio/transcriptions");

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
            ApiProvider { id: "b".into(), preset: PRESET_CUSTOM.into(), ..ApiProvider::default() },
            ApiProvider { id: "c".into(), preset: PRESET_BAILIAN.into(), exact_chat_url: true, ..ApiProvider::default() },
        ];
        let mut features = ApiFeatures::default();
        features.translation.model = "gpt-5.4-mini".into();
        features.asr = FeatureSettings { provider_id: "b".into(), max_concurrency: 3, protocol: "openai-transcriptions".into(), ..FeatureSettings::default() };
        features.tts = FeatureSettings { provider_id: "c".into(), ..FeatureSettings::default() };

        let tr = settings_for(&resolve_feature(&providers, "a", &features, Feature::Translation).unwrap(), "https://api.openai.com/v1");
        assert_eq!(tr.endpoint, "https://api.openai.com/v1/chat/completions");
        assert_eq!((tr.model.as_str(), tr.timeout_seconds, tr.max_retries, tr.api_version.as_str()), ("gpt-5.4-mini", 77, 4, "v"));
        assert_eq!(tr.dialect, kiku_config::api::ChatDialect::OpenAi);
        assert!(tr.config_error.is_none());

        let asr = settings_for(&resolve_feature(&providers, "a", &features, Feature::Asr).unwrap(), "https://gw.example/v1");
        assert_eq!(asr.endpoint, "https://gw.example/v1/audio/transcriptions");
        assert_eq!(asr.asr_protocol, AsrProtocol::OpenAiTranscriptions);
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
