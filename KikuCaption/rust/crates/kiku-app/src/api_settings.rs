//! The "API 设置" page: provider profiles (address and key entered once, DPAPI-encrypted), the
//! provider and model per feature, presets, and one connection test per provider and feature.
//!
//! Keys are write-only from the UI: `api_config` reports only whether one is stored.

use crate::state::AppState;
use base64::Engine as _;
use kiku_ai::{ApiSegmentTranscriber, ChatClient, TranslationRequest, Translator, TtsClient};
use kiku_config::api::{
    feature_from_preset, find_preset, new_provider_id, resolve_feature, valid_provider_id, ApiFeatures, ApiProvider, Feature,
    FeaturePreset, PRESETS,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tauri::State;

type Res<T> = Result<T, String>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderView {
    provider: ApiProvider,
    /// The decrypted address, so it can be edited (keys are never returned).
    base_url: String,
    has_key: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FeaturePresetView {
    protocol: &'static str,
    model: &'static str,
    models: &'static [&'static str],
    voice: &'static str,
    voices: &'static [&'static str],
}

impl From<&FeaturePreset> for FeaturePresetView {
    fn from(f: &FeaturePreset) -> Self {
        Self { protocol: f.protocol, model: f.model, models: f.models, voice: f.voice, voices: f.voices }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PresetView {
    id: &'static str,
    name: &'static str,
    regions: Vec<RegionView>,
    /// The region is typed in and the base URL is optional (Azure Speech).
    free_region: bool,
    asr: Option<FeaturePresetView>,
    /// Streaming speech recognition (captions), when the provider offers it.
    asr_streaming: Option<FeaturePresetView>,
    translation: Option<FeaturePresetView>,
    summary: Option<FeaturePresetView>,
    tts: Option<FeaturePresetView>,
    speech_translation: Option<FeaturePresetView>,
    docs: &'static [&'static str],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RegionView {
    id: &'static str,
    base_url: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FeatureStatusView {
    feature: &'static str,
    /// The provider it resolves to (its own or the primary), empty when none.
    provider_id: String,
    ready: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiConfigView {
    providers: Vec<ProviderView>,
    primary_provider_id: String,
    features: ApiFeatures,
    status: Vec<FeatureStatusView>,
    presets: Vec<PresetView>,
}

fn presets() -> Vec<PresetView> {
    PRESETS
        .iter()
        .map(|p| PresetView {
            id: p.id,
            name: p.name,
            regions: p.regions.iter().map(|(id, url)| RegionView { id, base_url: url }).collect(),
            free_region: p.free_region,
            asr: p.asr.as_ref().map(Into::into),
            asr_streaming: p.asr_streaming.as_ref().map(Into::into),
            translation: p.translation.as_ref().map(Into::into),
            summary: p.summary.as_ref().map(Into::into),
            tts: p.tts.as_ref().map(Into::into),
            speech_translation: p.speech_translation.as_ref().map(Into::into),
            docs: p.docs,
        })
        .collect()
}

#[tauri::command]
pub(crate) fn api_config(state: State<AppState>) -> ApiConfigView {
    let s = state.settings();
    let providers = s
        .api_providers
        .iter()
        .map(|p| ProviderView {
            provider: p.clone(),
            base_url: state.secrets.read_provider_url(&p.id).ok().flatten().unwrap_or_default(),
            has_key: state.secrets.has_provider_key(&p.id),
        })
        .collect();
    let status = Feature::ALL
        .iter()
        .map(|&f| FeatureStatusView {
            feature: f.as_str(),
            provider_id: crate::state::resolve(&s, f).map(|r| r.provider.id).unwrap_or_default(),
            ready: state.feature_status(&s, f).ready(),
        })
        .collect();
    ApiConfigView { providers, primary_provider_id: s.primary_provider_id.clone(), features: s.api_features.clone(), status, presets: presets() }
}

fn validate_base_url(url: &str) -> Res<()> {
    let parsed = reqwest_free_parse(url).ok_or_else(|| "地址无效。".to_string())?;
    if !parsed {
        return Err("地址必须是 https:// 开头。".into());
    }
    Ok(())
}

/// The address rules of `provider`'s preset. Azure Speech: a region (`eastus`) or a resource
/// endpoint (or both; the endpoint wins); the region is normalized in place. Others: an https base URL.
fn check_address(provider: &mut ApiProvider, base_url: &str) -> Res<()> {
    if provider.preset != kiku_config::api::PRESET_AZURE {
        return validate_base_url(base_url);
    }
    provider.region = provider.region.trim().to_ascii_lowercase();
    if !provider.region.is_empty() && !kiku_config::api::valid_azure_region(&provider.region) {
        return Err("Azure 区域名无效：请填写门户里显示的区域名，例如 eastus、japaneast。".into());
    }
    if base_url.is_empty() {
        if provider.region.is_empty() {
            return Err("请填写 Azure 区域，或填写资源终结点。".into());
        }
        return Ok(());
    }
    validate_base_url(base_url)
}

/// `Some(true)` for an https URL with a host, `Some(false)` for another scheme, `None` if invalid.
fn reqwest_free_parse(url: &str) -> Option<bool> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    Some(scheme.eq_ignore_ascii_case("https"))
}

/// Adds or updates a provider. `key`: `None` keeps the stored key; a value replaces it.
/// A new provider gets an id; features without a model then take the preset's recommendation.
#[tauri::command]
pub(crate) fn save_api_provider(state: State<AppState>, provider: ApiProvider, base_url: String, key: Option<String>) -> Res<ApiProvider> {
    let base_url = base_url.trim().to_string();
    let mut provider = provider;
    check_address(&mut provider, &base_url)?;
    if provider.id.is_empty() {
        provider.id = new_provider_id();
    }
    if !valid_provider_id(&provider.id) {
        return Err("无效的服务商 ID。".into());
    }
    if find_preset(&provider.preset).is_none() {
        return Err("未知的预设。".into());
    }
    provider.name = provider.name.trim().to_string();
    provider.proxy = provider.proxy.trim().to_string();
    provider.header_name = provider.header_name.trim().to_string();
    provider.api_version = provider.api_version.trim().to_string();
    if !kiku_config::AUTH_MODES.contains(&provider.auth_mode.as_str()) {
        return Err("认证方式必须是 Bearer、ApiKeyHeader 或 None。".into());
    }
    if provider.auth_mode != "None" && provider.header_name.is_empty() {
        return Err("请填写认证头名称。".into());
    }
    provider.normalize();
    if base_url.is_empty() {
        // Azure without a resource endpoint: the region gives the addresses.
        state.secrets.delete_provider_url(&provider.id).map_err(|e| e.to_string())?;
    } else {
        state.secrets.save_provider_url(&provider.id, &base_url).map_err(|e| e.to_string())?;
    }
    if let Some(key) = key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
        state.secrets.save_provider_key(&provider.id, &key).map_err(|e| e.to_string())?;
    }
    let mut s = state.settings();
    match s.api_providers.iter_mut().find(|p| p.id == provider.id) {
        Some(existing) => *existing = provider.clone(),
        None => s.api_providers.push(provider.clone()),
    }
    if !s.api_providers.iter().any(|p| p.id == s.primary_provider_id) {
        s.primary_provider_id = provider.id.clone();
    }
    fill_empty_features(&mut s.api_providers, &s.primary_provider_id.clone(), &mut s.api_features, &provider.id);
    state.store_settings(s)?;
    Ok(provider)
}

/// Features that use `provider_id` but have no model and no protocol take the preset defaults.
fn fill_empty_features(providers: &mut [ApiProvider], primary: &str, features: &mut ApiFeatures, provider_id: &str) {
    for f in Feature::ALL {
        let Some(resolved) = resolve_feature(providers, primary, features, f) else { continue };
        let current = features.get(f).clone();
        if resolved.provider.id == provider_id && current.model.trim().is_empty() && current.protocol.trim().is_empty() {
            let mut filled = feature_from_preset(&resolved.provider.preset, f, &current.provider_id, &current);
            filled.provider_id = current.provider_id;
            *features.get_mut(f) = filled;
        }
    }
}

/// Removes a provider and its secrets. Features that used it fall back to the primary provider.
#[tauri::command]
pub(crate) fn delete_api_provider(state: State<AppState>, id: String) -> Res<()> {
    let mut s = state.settings();
    if !s.api_providers.iter().any(|p| p.id == id) {
        return Err("服务商不存在。".into());
    }
    s.api_providers.retain(|p| p.id != id);
    for f in Feature::ALL {
        let fs = s.api_features.get_mut(f);
        if fs.provider_id == id {
            fs.provider_id.clear();
        }
    }
    if s.primary_provider_id == id {
        s.primary_provider_id = s.api_providers.first().map(|p| p.id.clone()).unwrap_or_default();
    }
    state.store_settings(s)?;
    state.secrets.delete_provider(&id).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn clear_api_provider_key(state: State<AppState>, id: String) -> Res<()> {
    state.secrets.delete_provider_key(&id).map_err(|e| e.to_string())?;
    let s = state.settings();
    state.sync_api_settings(&s);
    Ok(())
}

/// Saves the primary provider and the per-feature choices.
#[tauri::command]
pub(crate) fn save_api_features(state: State<AppState>, primary_provider_id: String, features: ApiFeatures) -> Res<()> {
    let mut s = state.settings();
    let exists = |id: &str| id.is_empty() || s.api_providers.iter().any(|p| p.id == id);
    if !exists(&primary_provider_id) || Feature::ALL.iter().any(|&f| !exists(&features.get(f).provider_id)) {
        return Err("所选服务商不存在。".into());
    }
    let mut features = features;
    for f in Feature::ALL {
        let fs = features.get_mut(f);
        fs.model = fs.model.trim().to_string();
        fs.voice = fs.voice.trim().to_string();
        fs.protocol = fs.protocol.trim().to_string();
        fs.max_concurrency = fs.max_concurrency.clamp(1, 8);
    }
    if !primary_provider_id.is_empty() {
        s.primary_provider_id = primary_provider_id;
    }
    s.api_features = features;
    state.store_settings(s)
}

/// `GET {base}/models` with the provider's key. Ok is the HTTP status (404/405: reachable, the
/// service has no model list). Errors are the stable code (`Auth`, `Network`, ...).
#[tauri::command]
pub(crate) async fn test_api_provider(state: State<'_, AppState>, id: String) -> Res<String> {
    probe_provider(&state, &id).await
}

async fn probe_provider(state: &AppState, id: &str) -> Res<String> {
    let s = state.settings();
    let provider = s.api_providers.iter().find(|p| p.id == id).cloned().ok_or_else(|| "服务商不存在。".to_string())?;
    let base = state.secrets.read_provider_url(id).ok().flatten().unwrap_or_default();
    let live = kiku_ai::probe_settings(&provider, &base);
    if let Some(e) = &live.config_error {
        return Err(format!("InvalidConfig: {e}"));
    }
    let url = kiku_ai::chat::validate_https(&live.endpoint).map_err(|e| e.code.as_str().to_string())?;
    let secrets = state.secrets.clone();
    let key_id = id.to_string();
    let keys = std::sync::Arc::new(kiku_ai::FnKeySource::new(move || {
        secrets.read_provider_key(&key_id).map_err(|_| "未配置 API Key。".to_string())
    }));
    let client = ChatClient::new(std::sync::Arc::new(std::sync::RwLock::new(live)), keys);
    match client.probe(url, Duration::from_secs(20)).await {
        Ok(status) => Ok(format!("HTTP {status}")),
        Err(e) => Err(e.code.as_str().to_string()),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FeatureTestResult {
    /// Short result text (translation, transcript length and latency, ...).
    message: String,
    /// TTS only: the synthesized audio, base64.
    audio: Option<String>,
    mime: Option<String>,
}

/// The test-result code the settings page knows for a streaming-recognition error code.
fn stream_test_code(code: &str) -> &str {
    match code {
        c if c.starts_with("auth_") => "Auth",
        "rate_limited" => "RateLimited",
        c if c == "unavailable" || c.starts_with("server_") => "ServiceUnavailable",
        "timeout" => "Timeout",
        c if c == "network" || c.starts_with("close_") => "Network",
        c if c == "config" || c.starts_with("http_") => "InvalidConfig",
        c => c,
    }
}

fn text_result(message: String) -> FeatureTestResult {
    FeatureTestResult { message, audio: None, mime: None }
}

/// Runs the saved settings of one feature once: ASR sends 1 s of test tone, translation
/// translates a fixed sentence, summary runs a one-line prompt, TTS synthesizes a short phrase.
/// Errors are the stable code (`Auth`, `Timeout`, `InvalidConfig`, ...).
#[tauri::command]
pub(crate) async fn test_api_feature(state: State<'_, AppState>, feature: String) -> Res<FeatureTestResult> {
    run_feature_test(&state, &feature).await
}

async fn run_feature_test(state: &AppState, feature: &str) -> Res<FeatureTestResult> {
    let feature = Feature::parse(feature).ok_or_else(|| "未知的功能。".to_string())?;
    if feature == Feature::SpeechTranslation {
        return test_speech_translation(state).await;
    }
    run_basic_feature(state, feature).await
}

/// ASR, translation, summary and TTS. Kept separate so the speech-translation pipeline can reuse
/// them without an async recursive call.
async fn run_basic_feature(state: &AppState, feature: Feature) -> Res<FeatureTestResult> {
    let s = state.settings();
    state.sync_api_settings(&s);
    let shared = state.feature_shared(feature).clone();
    let keys = state.feature_keys(feature);
    let code = |e: kiku_ai::ApiError| {
        tracing::warn!(feature = feature.as_str(), code = %e.code, detail = e.safe_detail.as_deref().unwrap_or("n/a"), "API test failed");
        e.code.as_str().to_string()
    };
    match feature {
        Feature::Asr if crate::state::asr_streaming(&s) => {
            let asr = kiku_ai::RealtimeAsr::new(shared, keys);
            let report = kiku_ai::test_realtime_asr(&asr, &s.recognition_language).await.map_err(|e| {
                tracing::warn!(feature = feature.as_str(), code = %e.code, "streaming ASR test failed");
                stream_test_code(&e.code).to_string()
            })?;
            Ok(text_result(if report.transcript_chars == 0 {
                String::new()
            } else {
                format!(
                    "{} 字，连接 {} ms，识别 {} ms",
                    report.transcript_chars,
                    report.connect.as_millis(),
                    report.completed.as_millis()
                )
            }))
        }
        Feature::Asr => {
            let transcriber = ApiSegmentTranscriber::new(shared, keys);
            let report = kiku_ai::test_asr_api(&transcriber, &s.recognition_language).await.map_err(code)?;
            Ok(text_result(if report.transcript_chars == 0 {
                String::new()
            } else {
                format!("{} 字，{} ms", report.transcript_chars, report.latency.as_millis())
            }))
        }
        Feature::Translation => {
            let model = shared.read().unwrap_or_else(|p| p.into_inner()).model.clone();
            let target = kiku_core::ui_target_language(&s.ui_language).to_string();
            // A connection test, not a meeting: a source that is not the UI language.
            let (source, text) = if target == "ja" { ("zh", "今天的会议现在开始。") } else { ("ja", "本日の会議を始めます。") };
            let client = ChatClient::new(shared, keys);
            let request = TranslationRequest {
                text: text.into(),
                source_language: source.into(),
                target_language: target.clone(),
                model,
                prompt_version: kiku_ai::prompt_version_for(source, &target),
                // A connection test, not a meeting: no dictionary.
                glossary: Default::default(),
            };
            client.translate(&request).await.map(text_result).map_err(code)
        }
        Feature::Summary => {
            let model = shared.read().unwrap_or_else(|p| p.into_inner()).model.clone();
            let client = ChatClient::new(shared, keys);
            kiku_ai::test_chat(&client, &model).await.map(text_result).map_err(code)
        }
        Feature::Tts => {
            let client = TtsClient::new(shared, keys);
            let audio = kiku_ai::test_tts(&client, &s.ui_language).await.map_err(code)?;
            Ok(FeatureTestResult {
                message: format!("{} KB，{} ms", audio.bytes.len().div_ceil(1024), audio.latency.as_millis()),
                audio: Some(base64::engine::general_purpose::STANDARD.encode(&audio.bytes)),
                mime: Some(audio.mime),
            })
        }
        Feature::SpeechTranslation => Err("未知的功能。".into()),
    }
}

/// Live translate: config, key, then the same reachability probe as the provider test.
/// Pipeline: the existing ASR, translation and TTS tests, in that order.
/// Azure: a sentence synthesized with the provider's Azure TTS goes through the Speech SDK engine
/// (the real push-to-talk path); the result carries the translated speech.
async fn test_speech_translation(state: &AppState) -> Res<FeatureTestResult> {
    use kiku_config::api::VoiceProtocol;
    let s = state.settings();
    let resolved = crate::state::resolve(&s, Feature::SpeechTranslation).ok_or_else(|| "未配置 API 服务商（设置 → API 设置）。".to_string())?;
    match resolved.voice_protocol {
        VoiceProtocol::QwenLiveTranslate => {
            if resolved.model.trim().is_empty() {
                return Err("InvalidConfig: 未设置同传模型。".into());
            }
            if resolved.provider.auth_mode != "None" && !state.secrets.has_provider_key(&resolved.provider.id) {
                return Err("Auth".into());
            }
            let status = probe_provider(state, &resolved.provider.id).await?;
            Ok(text_result(format!("{} · {status}", resolved.model)))
        }
        VoiceProtocol::AzureSpeechTranslation => test_azure_speech_translation(state, &s, &resolved).await,
        VoiceProtocol::Pipeline => {
            let asr = run_basic_feature(state, Feature::Asr).await.map_err(|e| format!("{e}:asr"))?;
            let translation = run_basic_feature(state, Feature::Translation).await.map_err(|e| format!("{e}:translation"))?;
            let tts = run_basic_feature(state, Feature::Tts).await.map_err(|e| format!("{e}:tts"))?;
            Ok(FeatureTestResult {
                message: format!("asr {} · translation {} · tts {}", asr.message, translation.message, tts.message),
                audio: tts.audio,
                mime: tts.mime,
            })
        }
    }
}

/// The language and sentence the Azure test speaks: the push-to-talk source language when it is
/// one of the app's languages, otherwise Japanese (English when the target is Japanese).
fn azure_test_phrase(source: &str, target: &str) -> (&'static str, &'static str) {
    let target = kiku_core::language_tag(target);
    let source = match kiku_core::language_tag(source).as_str() {
        "ja" => "ja",
        "en" => "en",
        "zh" => "zh",
        _ if target == "ja" => "en",
        _ => "ja",
    };
    let source = if source == target { if source == "en" { "ja" } else { "en" } } else { source };
    let phrase = match source {
        "ja" => "こんにちは。今日の会議を始めましょう。",
        "en" => "Hello. Let's start today's meeting.",
        _ => "你好。我们开始今天的会议吧。",
    };
    (source, phrase)
}

/// A voice error as the test result code the UI translates.
fn voice_error_code(e: kiku_voice::VoiceError) -> String {
    use kiku_voice::VoiceError as E;
    match e {
        E::Auth(_) => "Auth".into(),
        E::RateLimited => "RateLimited".into(),
        E::Network(_) => "Network".into(),
        E::Timeout => "Timeout".into(),
        E::Unavailable(_) => "ServiceUnavailable".into(),
        E::Config(m) | E::Unsupported(m) => format!("InvalidConfig: {m}"),
        E::NoSpeech => "InvalidResponse".into(),
        other => format!("Failed: {}", other.code()),
    }
}

async fn test_azure_speech_translation(
    state: &AppState,
    s: &kiku_config::UserSettings,
    resolved: &kiku_config::api::ResolvedFeature,
) -> Res<FeatureTestResult> {
    use kiku_voice::azure::{AzureTranslate, AzureTranslateConfig, RUNTIME_LOAD_FAILED, RUNTIME_MISSING};
    use kiku_voice::{AudioIn, EngineEvent, VoiceEngine};
    let provider = &resolved.provider;
    let base = state.secrets.read_provider_url(&provider.id).ok().flatten().unwrap_or_default();
    let live = kiku_ai::settings_for(resolved, &base);
    if let Some(e) = &live.config_error {
        return Err(format!("InvalidConfig: {e}"));
    }
    if provider.auth_mode != "None" && !state.secrets.has_provider_key(&provider.id) {
        return Err("Auth".into());
    }
    let runtime = crate::voice::azure_runtime(state).map_err(|e| match e.as_str() {
        RUNTIME_MISSING => "AzureComponent".to_string(),
        RUNTIME_LOAD_FAILED => "AzureRuntime".to_string(),
        _ => format!("AzureRuntime: {e}"),
    })?;
    let keys = state.feature_keys(Feature::SpeechTranslation);
    let session_language = state.live.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|live| live.language.clone());
    let meeting = kiku_core::voice_meeting_language(
        state.machine.is_busy(),
        session_language.as_deref(),
        s.caption_mode,
        &s.recognition_language,
        &s.local_recognition_language,
    );
    let target = kiku_core::resolve_voice_target(&s.voice_target_language, &meeting).to_string();
    let (source, phrase) = azure_test_phrase(&s.voice_source_language, &target);

    // 1. The sentence, spoken by Azure TTS on the same resource.
    let tts_settings = kiku_ai::ApiSettings {
        endpoint: kiku_ai::azure::azure_url(&provider.region, &base, kiku_ai::azure::AzureEndpoint::Tts).map_err(|e| format!("InvalidConfig: {e}"))?,
        model: String::new(),
        tts_protocol: kiku_config::api::TtsProtocol::AzureTts,
        voice: kiku_ai::azure::default_voice(source).to_string(),
        config_error: None,
        ..live.clone()
    };
    let tts = TtsClient::new(std::sync::Arc::new(std::sync::RwLock::new(tts_settings)), keys.clone());
    let spoken = tts.synthesize(phrase).await.map_err(|e| format!("{}:tts", e.code.as_str()))?;
    let (pcm, rate) = kiku_voice::wav::decode_wav(&spoken.bytes).map_err(voice_error_code)?;
    let pcm = kiku_voice::wav::resample_linear(&pcm, rate, kiku_voice::MIC_RATE);

    // 2. Through the push-to-talk engine.
    let endpoint = kiku_ai::azure::azure_url(&provider.region, &base, kiku_ai::azure::AzureEndpoint::Translation).map_err(|e| format!("InvalidConfig: {e}"))?;
    let engine = AzureTranslate::new(
        runtime,
        AzureTranslateConfig {
            endpoint,
            keys,
            source_language: source.to_string(),
            target_language: target.clone(),
            voice: resolved.voice.clone(),
            proxy: provider.proxy.clone(),
        },
    );
    let (audio_tx, audio_rx) = tokio::sync::mpsc::unbounded_channel();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel();
    for chunk in pcm.chunks(kiku_voice::MIC_RATE as usize / 10) {
        let _ = audio_tx.send(AudioIn::Pcm(chunk.to_vec()));
    }
    let _ = audio_tx.send(AudioIn::End);
    let started = std::time::Instant::now();
    let outcome = engine.run(audio_rx, out_tx, target).await.map_err(voice_error_code)?;
    let elapsed = started.elapsed();
    let mut speech = Vec::new();
    while let Ok(ev) = out_rx.try_recv() {
        if let EngineEvent::Audio(a) = ev {
            speech.extend_from_slice(&a);
        }
    }
    let message = format!("{} → {} · {} ms", outcome.source_text.trim(), outcome.translated_text.trim(), elapsed.as_millis());
    if speech.is_empty() {
        return Ok(text_result(message));
    }
    Ok(FeatureTestResult {
        message,
        audio: Some(base64::engine::general_purpose::STANDARD.encode(kiku_voice::wav::encode_wav(&speech, kiku_voice::OUTPUT_RATE))),
        mime: Some("audio/wav".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiku_config::api::{FeatureSettings, PRESET_BAILIAN, PRESET_OPENAI};

    #[test]
    fn the_azure_test_speaks_a_language_other_than_the_target() {
        assert_eq!(azure_test_phrase("ja", "en").0, "ja");
        assert_eq!(azure_test_phrase("zh", "ja").0, "zh");
        assert_eq!(azure_test_phrase("auto", "en").0, "ja");
        assert_eq!(azure_test_phrase("auto", "ja").0, "en");
        assert_eq!(azure_test_phrase("en", "en").0, "ja");
        assert_eq!(azure_test_phrase("ja", "ja").0, "en");
        assert!(azure_test_phrase("en", "zh").1.starts_with("Hello"));
    }

    #[test]
    fn voice_errors_become_test_codes() {
        use kiku_voice::VoiceError as E;
        assert_eq!(voice_error_code(E::Auth(401)), "Auth");
        assert_eq!(voice_error_code(E::Unavailable("x".into())), "ServiceUnavailable");
        assert_eq!(voice_error_code(E::Config("bad".into())), "InvalidConfig: bad");
        assert_eq!(voice_error_code(E::NoSpeech), "InvalidResponse");
    }

    #[test]
    fn base_urls_must_be_https() {
        assert!(validate_base_url("https://api.example/v1").is_ok());
        assert!(validate_base_url("http://api.example/v1").unwrap_err().contains("https"));
        assert!(validate_base_url("api.example").is_err());
        assert!(validate_base_url("https:///x").is_err());
    }

    #[test]
    fn azure_needs_a_region_or_an_endpoint() {
        let azure = |region: &str| ApiProvider { preset: kiku_config::api::PRESET_AZURE.into(), region: region.into(), ..ApiProvider::default() };
        let mut p = azure(" JapanEast ");
        assert!(check_address(&mut p, "").is_ok());
        assert_eq!(p.region, "japaneast");
        assert!(check_address(&mut azure(""), "").unwrap_err().contains("区域"));
        assert!(check_address(&mut azure(""), "https://res.cognitiveservices.azure.com").is_ok());
        assert!(check_address(&mut azure("eastus"), "http://res.example").is_err());
        assert!(check_address(&mut azure("east us"), "").is_err());
        let mut custom = ApiProvider::default();
        assert!(check_address(&mut custom, "").is_err(), "other presets still need a base URL");
    }

    #[test]
    fn a_new_provider_fills_only_empty_features() {
        let mut providers = vec![
            ApiProvider { id: "a".into(), preset: PRESET_BAILIAN.into(), ..ApiProvider::default() },
            ApiProvider { id: "b".into(), preset: PRESET_OPENAI.into(), ..ApiProvider::default() },
        ];
        let mut features = ApiFeatures::default();
        features.translation.model = "kept".into();
        features.asr = FeatureSettings { provider_id: "b".into(), max_concurrency: 5, ..FeatureSettings::default() };
        fill_empty_features(&mut providers, "a", &mut features, "a");
        assert_eq!(features.translation.model, "kept");
        assert_eq!(features.summary.model, "qwen-plus");
        assert!(features.summary.provider_id.is_empty(), "still follows the primary");
        assert_eq!((features.tts.model.as_str(), features.tts.voice.as_str()), ("qwen3-tts-flash", "Cherry"));
        assert_eq!(
            (features.speech_translation.protocol.as_str(), features.speech_translation.model.as_str(), features.speech_translation.voice.as_str()),
            ("qwen-livetranslate", "qwen3.5-livetranslate-flash-realtime", "Tina")
        );
        assert!(features.asr.protocol.is_empty(), "uses provider b, untouched");
        fill_empty_features(&mut providers, "a", &mut features, "b");
        assert_eq!((features.asr.protocol.as_str(), features.asr.provider_id.as_str(), features.asr.max_concurrency), ("openai-transcriptions", "b", 5));
        assert_eq!(features.asr.model, "gpt-transcribe");
    }

    #[test]
    fn presets_are_exposed() {
        let p = presets();
        assert_eq!(p.len(), 4);
        assert_eq!(p[0].id, "bailian");
        assert_eq!(p[0].regions.len(), 3);
        assert!(p.iter().all(|p| p.id != "deepseek"));
        assert_eq!(p[2].id, "azure");
        assert!(p[2].free_region && p[2].translation.is_none() && p[2].summary.is_none());
        assert_eq!(p[2].asr.as_ref().unwrap().protocol, "azure-fast-transcription");
        assert_eq!(p[3].asr.as_ref().unwrap().protocol, "chat-audio");
        assert_eq!(p[0].speech_translation.as_ref().unwrap().voice, "Tina");
        assert_eq!(p[0].speech_translation.as_ref().unwrap().model, "qwen3.5-livetranslate-flash-realtime");
        assert_eq!(p[1].speech_translation.as_ref().unwrap().protocol, "pipeline");
        assert_eq!(p[3].speech_translation.as_ref().unwrap().protocol, "pipeline");
        assert_eq!(p[2].speech_translation.as_ref().unwrap().protocol, "azure-speech-translation");
    }
}
