//! Push-to-talk speech translation in the app: commands, global hotkeys, the `voice` event, the
//! tray status, and writing finished utterances into the running meeting's captions.
//!
//! Off by default and inert while off: no hotkeys, no microphone, no network. It runs only when
//! the feature is installed (environment page) and switched on; it starts again at launch in that
//! case and stops on exit. The hotkey callbacks only `try_send` to the session task.
//!
//! Settings are the `UserSettings.voice_*` fields, read through `AppState::settings()` and written
//! through `AppState::store_settings()` like every other setting.

use crate::state::AppState;
use crate::views::{CaptionView, TranslationView};
use kiku_ai::{ApiSegmentTranscriber, ChatClient, TtsClient};
use kiku_config::api::{ApiProvider, Feature, VoiceProtocol};
use kiku_config::UserSettings;
use kiku_core::{id_n, TranscriptSegment, TranscriptStatus};
use kiku_voice::azure::{AzureSpeechRuntime, AzureTranslate, AzureTranslateConfig};
use kiku_voice::livetranslate::{LiveTranslate, LiveTranslateConfig};
use kiku_voice::pipeline::Pipeline;
use kiku_voice::{Command, Session, SessionHandle, VoiceEngine, VoiceEvent, VoiceOptions, VoiceState, VoiceStatus};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tokio::sync::mpsc;

/// Stable speaker id of interpreted lines. Like "S1", it is stored as is and the UI localizes it
/// (「我（同传）」 / "Me (interpreted)" / 「自分（通訳）」, ui/src/speaker.ts).
pub(crate) const VOICE_SPEAKER_ID: &str = "voice-me";

// ----- settings -------------------------------------------------------------------------------------

/// The session options from the settings (devices resolved).
pub(crate) fn options_from_settings(settings: &UserSettings, captions_running: bool) -> Result<VoiceOptions, String> {
    let some = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    let (output_id, output_name) = match some(&settings.voice_output_device_id) {
        Some(id) => {
            let name = kiku_audio::render_devices().ok().and_then(|ds| ds.into_iter().find(|d| d.id == id)).map(|d| d.name);
            match name {
                Some(n) => (id, n),
                None => return Err("所选的同传输出设备不可用（已拔出或被禁用）。".into()),
            }
        }
        None => kiku_audio::find_vb_cable_input()
            .map(|d| (d.id, d.name))
            .ok_or("未找到 VB-CABLE 的「CABLE Input」。请先在环境设置中安装 VB-CABLE。")?,
    };
    Ok(VoiceOptions {
        source_language: settings.voice_source_language.clone(),
        target_language: settings.voice_target_language.clone(),
        microphone_device_id: some(&settings.voice_microphone_device_id)
            .or_else(|| settings.microphone_device_id.clone().filter(|s| !s.trim().is_empty())),
        output_device_id: Some(output_id),
        output_device_name: Some(output_name),
        monitor_device_id: some(&settings.voice_monitor_device_id),
        monitor_volume: settings.voice_monitor_volume,
        monitor_muted: captions_running,
        passthrough: settings.voice_passthrough,
        pre_roll_ms: settings.voice_pre_roll_ms,
        min_hold_ms: settings.voice_min_hold_ms,
        max_hold_seconds: settings.voice_max_hold_seconds,
        max_in_flight: 2,
    }
    .normalized())
}

// ----- engine ---------------------------------------------------------------------------------------

/// Which engine the speech-translation feature uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EngineChoice {
    Live { model: String, voice: String },
    Pipeline,
    /// Azure AI Speech native speech translation (Speech SDK); never falls back to the pipeline.
    Azure { voice: String },
}

/// Resolves `Feature::SpeechTranslation` (its provider, or the primary one when it names none;
/// protocol, model and voice with the preset fallbacks of `resolve_feature`).
fn engine_choice(settings: &UserSettings) -> Result<(EngineChoice, ApiProvider), String> {
    let resolved = crate::state::resolve(settings, Feature::SpeechTranslation).ok_or("未配置 API 服务商（设置 → API 设置）。")?;
    let choice = match resolved.voice_protocol {
        VoiceProtocol::QwenLiveTranslate => {
            if resolved.model.is_empty() {
                return Err("语音同传的 Model 未配置（设置 → API 设置 → 语音同传）。".into());
            }
            EngineChoice::Live { model: resolved.model, voice: resolved.voice }
        }
        VoiceProtocol::Pipeline => EngineChoice::Pipeline,
        VoiceProtocol::AzureSpeechTranslation => EngineChoice::Azure { voice: resolved.voice },
    };
    Ok((choice, resolved.provider))
}

fn build_engine(state: &AppState, settings: &UserSettings, opts: &VoiceOptions) -> Result<Arc<dyn VoiceEngine>, String> {
    let (choice, provider) = engine_choice(settings)?;
    match choice {
        EngineChoice::Live { model, voice } => {
            if !state.feature_status(settings, Feature::SpeechTranslation).key_ok {
                return Err(format!("服务商「{}」未配置 API Key（设置 → API 设置）。", provider.display_name()));
            }
            let base = state.secrets.read_provider_url(&provider.id).ok().flatten().unwrap_or_default();
            let url = kiku_ai::realtime_url(&base, provider.exact_chat_url, &model)?;
            let engine = LiveTranslate::new(LiveTranslateConfig {
                url,
                model,
                voice,
                source_language: opts.source_language.clone(),
                target_language: opts.target_language.clone(),
                keys: state.feature_keys(Feature::SpeechTranslation),
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(engine))
        }
        EngineChoice::Azure { voice } => {
            let status = state.feature_status(settings, Feature::SpeechTranslation);
            if !status.config_ok {
                let live = crate::state::live_feature_settings(settings, &state.secrets, Feature::SpeechTranslation);
                return Err(live.config_error.unwrap_or_else(|| "Azure 服务商的区域或终结点未配置（设置 → API 设置）。".into()));
            }
            if !status.key_ok {
                return Err(format!("服务商「{}」未配置 API Key（设置 → API 设置）。", provider.display_name()));
            }
            let runtime = azure_runtime(state)?;
            let base = state.secrets.read_provider_url(&provider.id).ok().flatten().unwrap_or_default();
            let endpoint = kiku_ai::azure::azure_url(&provider.region, &base, kiku_ai::azure::AzureEndpoint::Translation)?;
            Ok(Arc::new(AzureTranslate::new(
                runtime,
                AzureTranslateConfig {
                    endpoint,
                    keys: state.feature_keys(Feature::SpeechTranslation),
                    source_language: opts.source_language.clone(),
                    target_language: opts.target_language.clone(),
                    voice,
                    proxy: provider.proxy.clone(),
                },
            )))
        }
        EngineChoice::Pipeline => {
            for (feature, name) in [(Feature::Asr, "语音识别"), (Feature::Translation, "翻译"), (Feature::Tts, "语音合成")] {
                if !state.feature_status(settings, feature).ready() {
                    return Err(format!("按键同传需要可用的{name} API（设置 → API 设置）。"));
                }
            }
            Ok(Arc::new(Pipeline {
                recognizer: Arc::new(ApiSegmentTranscriber::new(state.asr_segments.clone(), state.feature_keys(Feature::Asr))),
                translator: Arc::new(ChatClient::new(state.api.clone(), state.feature_keys(Feature::Translation))),
                translation_settings: state.api.clone(),
                // Same prompt builder as the caption translation: the source language's active
                // dictionary (no meeting here, so no temporary terms).
                glossary: {
                    let (dictionaries, settings) = (state.dictionaries.clone(), state.settings.clone());
                    Arc::new(move |language: &str| {
                        let language = crate::minutes::dictionary_language(language, &settings.lock().unwrap_or_else(|p| p.into_inner()));
                        let profile = dictionaries.active_profile(&language);
                        crate::minutes::glossary_of(&profile.hotwords, &profile.misheard, &[])
                    })
                },
                synthesizer: Arc::new(TtsClient::new(state.tts.clone(), state.feature_keys(Feature::Tts))),
                source_language: opts.source_language.clone(),
                target_language: opts.target_language.clone(),
            }))
        }
    }
}

/// The bundled Azure Speech SDK (`<exe dir>/tools/azure-speech`), loaded on first use and kept
/// loaded. Failures are not cached, so installing the Visual C++ runtime and trying again works.
pub(crate) fn azure_runtime(state: &AppState) -> Result<Arc<AzureSpeechRuntime>, String> {
    static LOADED: Mutex<Option<Arc<AzureSpeechRuntime>>> = Mutex::new(None);
    let mut slot = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(rt) = slot.as_ref() {
        return Ok(rt.clone());
    }
    let rt = AzureSpeechRuntime::load(&azure_runtime_dir(state))?;
    tracing::info!(path = %rt.path().display(), "azure speech sdk loaded");
    *slot = Some(rt.clone());
    Ok(rt)
}

pub(crate) fn azure_runtime_dir(state: &AppState) -> std::path::PathBuf {
    kiku_voice::azure::runtime_dir(&state.base)
}

// ----- runtime --------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct HotkeyState {
    ok: bool,
    error: Option<String>,
}

struct Active {
    session: SessionHandle,
    shortcuts: Vec<Shortcut>,
}

/// Managed state: the running session (if any) and what the UI last saw.
#[derive(Default)]
pub struct VoiceRuntime {
    active: tokio::sync::Mutex<Option<Active>>,
    /// For synchronous senders (meeting state changes, cancel).
    sender: Mutex<Option<mpsc::Sender<Command>>>,
    hotkeys: Mutex<HotkeyState>,
    last: Mutex<VoiceStatus>,
    /// Snapshot for the event callback.
    captions: Mutex<CaptionTarget>,
}

#[derive(Debug, Clone, Default)]
struct CaptionTarget {
    enabled: bool,
}

impl VoiceRuntime {
    fn patch(&self, mut s: VoiceStatus) -> VoiceStatus {
        let h = self.hotkeys.lock().unwrap_or_else(|p| p.into_inner()).clone();
        s.hotkey_ok = h.ok;
        s.hotkey_error = h.error;
        s
    }

    fn current(&self) -> VoiceStatus {
        self.patch(self.last.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    fn try_send(&self, c: Command) -> bool {
        self.sender.lock().unwrap_or_else(|p| p.into_inner()).as_ref().is_some_and(|tx| tx.try_send(c).is_ok())
    }
}

fn publish(app: &AppHandle, status: VoiceStatus) {
    let rt = app.state::<VoiceRuntime>();
    let status = rt.patch(status);
    *rt.last.lock().unwrap_or_else(|p| p.into_inner()) = status.clone();
    let _ = app.emit("voice", &status);
    crate::tray::sync_voice(app, &status);
}

fn disabled_status(error: Option<String>) -> VoiceStatus {
    VoiceStatus { state: VoiceState::Disabled, error, ..VoiceStatus::default() }
}

/// `"Ctrl+Alt+Space"` → a shortcut; combinations only (MVP).
pub(crate) fn parse_hotkey(s: &str) -> Result<Shortcut, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("未设置快捷键。".into());
    }
    let shortcut: Shortcut = s.parse().map_err(|_| format!("无法识别的快捷键「{s}」。"))?;
    if shortcut.mods.is_empty() {
        return Err(format!("快捷键「{s}」需要包含 Ctrl / Alt / Shift / Win 之一。"));
    }
    Ok(shortcut)
}

/// Registers the press hotkey; returns those that were registered.
fn register_hotkeys(app: &AppHandle, vs: &UserSettings, tx: &mpsc::Sender<Command>) -> (Vec<Shortcut>, HotkeyState) {
    let mut registered = Vec::new();
    let mut errors = Vec::new();
    let gs = app.global_shortcut();
    match parse_hotkey(&vs.voice_hotkey) {
        Ok(press) => {
            let tx = tx.clone();
            // Runs on the event loop: only try_send.
            let r = gs.on_shortcut(press, move |_app, _s, ev| {
                let _ = tx.try_send(match ev.state() {
                    ShortcutState::Pressed => Command::Press,
                    ShortcutState::Released => Command::Release,
                });
            });
            match r {
                Ok(()) => registered.push(press),
                Err(e) => errors.push(format!("按键同传快捷键「{}」注册失败（可能被其他程序占用）：{e}", vs.voice_hotkey.trim())),
            }
        }
        Err(e) => errors.push(e),
    }
    let ok = errors.is_empty();
    (registered, HotkeyState { ok, error: (!ok).then(|| errors.join(" ")) })
}

/// Starts the session (stopping a running one first). Must not run on the main thread (hotkey
/// registration waits for it).
async fn start(app: &AppHandle) -> Result<VoiceStatus, String> {
    let rt = app.state::<VoiceRuntime>();
    let mut active = rt.active.lock().await;
    stop_locked(app, &mut active).await;
    let state = app.state::<AppState>();
    let settings = state.settings();
    if !(settings.voice_installed && settings.voice_enabled) {
        publish(app, disabled_status(None));
        return Ok(rt.current());
    }
    let captions_running = state.machine.is_busy();
    let result = async {
        let opts = options_from_settings(&settings, captions_running)?;
        let engine = build_engine(&state, &settings, &opts)?;
        *rt.captions.lock().unwrap_or_else(|p| p.into_inner()) =
            CaptionTarget { enabled: settings.voice_write_to_captions };
        let events_app = app.clone();
        let sink: kiku_voice::EventSink = Arc::new(move |ev| on_event(&events_app, ev));
        let app_for_target = app.clone();
        let meeting_language: kiku_voice::MeetingLanguage = Arc::new(move || meeting_language_now(&app_for_target.state::<AppState>()));
        // Opening devices blocks briefly (thread start-up handshakes).
        tokio::task::spawn_blocking(move || Session::start(opts, engine, sink, meeting_language))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }
    .await;
    let session = match result {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("voice session did not start");
            *rt.hotkeys.lock().unwrap_or_else(|p| p.into_inner()) = HotkeyState::default();
            publish(app, disabled_status(Some(e.clone())));
            return Err(e);
        }
    };
    let tx = session.sender();
    let (shortcuts, hk) = register_hotkeys(app, &settings, &tx);
    if hk.error.is_some() {
        tracing::warn!(registered = shortcuts.len(), "voice hotkey registration incomplete");
    }
    *rt.hotkeys.lock().unwrap_or_else(|p| p.into_inner()) = hk;
    *rt.sender.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    let status = session.status();
    *active = Some(Active { session, shortcuts });
    drop(active);
    publish(app, status);
    tracing::info!("voice session started");
    Ok(rt.current())
}

async fn stop_locked(app: &AppHandle, active: &mut Option<Active>) {
    let rt = app.state::<VoiceRuntime>();
    *rt.sender.lock().unwrap_or_else(|p| p.into_inner()) = None;
    if let Some(a) = active.take() {
        let gs = app.global_shortcut();
        for s in a.shortcuts {
            let _ = gs.unregister(s);
        }
        a.session.shutdown().await;
    }
    *rt.hotkeys.lock().unwrap_or_else(|p| p.into_inner()) = HotkeyState::default();
}

async fn stop(app: &AppHandle) -> VoiceStatus {
    let rt = app.state::<VoiceRuntime>();
    let mut active = rt.active.lock().await;
    stop_locked(app, &mut active).await;
    drop(active);
    publish(app, disabled_status(None));
    rt.current()
}

/// Stops the session (contract: called by `voice_set_installed(false)` and on exit).
pub fn shutdown(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        stop(&app).await;
    });
}

/// At launch: start when installed and enabled.
pub async fn auto_start(app: &AppHandle) {
    let settings = app.state::<AppState>().settings();
    if settings.voice_installed && settings.voice_enabled {
        if let Err(e) = start(app).await {
            tracing::warn!(error = %e, "voice auto-start failed");
        }
    } else {
        publish(app, disabled_status(None));
    }
}

/// The meeting started or stopped: mute the monitor while captions run.
pub fn on_meeting_state(app: &AppHandle) {
    let Some(rt) = app.try_state::<VoiceRuntime>() else { return };
    let busy = app.state::<AppState>().machine.is_busy();
    rt.try_send(Command::SetMonitorMuted(busy));
}

fn on_event(app: &AppHandle, ev: VoiceEvent) {
    match ev {
        VoiceEvent::Status(s) => publish(app, s),
        VoiceEvent::Utterance(u) => {
            let target = app.state::<VoiceRuntime>().captions.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if target.enabled {
                write_caption(app, &u);
            }
        }
    }
}

/// Appends an utterance to the running meeting as a final, already translated caption line
/// (stored, shown in the overlay and transcript, exported). Nothing happens without a meeting.
fn write_caption(app: &AppHandle, u: &kiku_voice::Utterance) {
    if u.source_text.trim().is_empty() && u.translated_text.trim().is_empty() {
        return;
    }
    let state = app.state::<AppState>();
    let Some((session_id, started)) = crate::host::live_timing(&state) else { return };
    let start = u.pressed_at.saturating_duration_since(started);
    let end = start + u.held.max(std::time::Duration::from_millis(100));
    let language = if kiku_core::is_auto_language(&u.source_language) { "und".to_string() } else { u.source_language.clone() };
    let (text, translation) = if u.source_text.trim().is_empty() {
        (u.translated_text.clone(), None)
    } else {
        (u.source_text.clone(), Some(u.translated_text.clone()).filter(|t| !t.trim().is_empty()))
    };
    let speaker = Some(VOICE_SPEAKER_ID.to_string());
    let segment = TranscriptSegment {
        id: uuid::Uuid::new_v4(),
        session_id,
        start,
        end,
        language,
        text: text.clone(),
        translation: translation.clone(),
        status: if translation.is_some() { TranscriptStatus::Translated } else { TranscriptStatus::Final },
        confidence: None,
        speaker: speaker.clone(),
        created_at: kiku_core::time::now_local(),
    };
    if let Err(e) = state.storage.record_final(segment.clone()) {
        tracing::warn!(error = %e, "interpreted line was not saved");
        return;
    }
    let segment_id = id_n(&segment.id);
    let _ = app.emit(
        "caption",
        &CaptionView {
            kind: "final",
            text,
            segment_id: Some(segment_id.clone()),
            start_ms: start.as_millis() as u64,
            end_ms: end.as_millis() as u64,
            created_at: Some(kiku_core::time::to_iso(&segment.created_at)),
            translating: false,
            speaker,
        },
    );
    if let Some(t) = translation {
        let _ = app.emit(
            "translation",
            &TranslationView { segment_id, state: "Succeeded".into(), translation: Some(t), error: "None".into() },
        );
    }
}

// ----- commands ---------------------------------------------------------------------------------------

#[tauri::command]
pub async fn voice_enable(app: AppHandle) -> Result<VoiceStatus, String> {
    let state = app.state::<AppState>();
    let mut settings = state.settings();
    if !settings.voice_installed {
        return Err("请先在「环境」页面安装按键同传。".into());
    }
    if !settings.voice_enabled {
        settings.voice_enabled = true;
        state.store_settings(settings)?;
    }
    start(&app).await
}

#[tauri::command]
pub async fn voice_disable(app: AppHandle) -> Result<VoiceStatus, String> {
    let state = app.state::<AppState>();
    let mut settings = state.settings();
    if settings.voice_enabled {
        settings.voice_enabled = false;
        state.store_settings(settings)?;
    }
    Ok(stop(&app).await)
}

/// Re-applies saved settings (the UI saves them first).
#[tauri::command]
pub async fn voice_reload(app: AppHandle) -> Result<VoiceStatus, String> {
    let vs = app.state::<AppState>().settings();
    if vs.voice_installed && vs.voice_enabled { start(&app).await } else { Ok(stop(&app).await) }
}

#[tauri::command]
pub fn voice_status(rt: State<'_, VoiceRuntime>) -> VoiceStatus {
    rt.current()
}

/// Synthesizes one sentence with the TTS feature and plays it on the monitor device (or the
/// default speakers) — never into CABLE Input.
#[tauri::command]
pub async fn voice_test(app: AppHandle, text: Option<String>) -> Result<(), String> {
    let state = app.state::<AppState>();
    let vs = state.settings();
    let target = kiku_core::resolve_voice_target(&vs.voice_target_language, &meeting_language_now(&state));
    let text = text.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| test_phrase(target).to_string());
    let tts = TtsClient::new(state.tts.clone(), state.feature_keys(Feature::Tts));
    let audio = tts.synthesize(&text).await.map_err(|e| e.message)?;
    if audio.mime != "audio/wav" {
        return Err(format!("语音合成返回了 {}，试听需要 WAV 格式。", audio.mime));
    }
    let (samples, rate) = kiku_voice::wav::decode_wav(&audio.bytes).map_err(|e| e.to_string())?;
    let samples = kiku_voice::wav::resample_linear(&samples, rate, kiku_voice::OUTPUT_RATE);
    let target = match vs.voice_monitor_device_id.trim() {
        "" => kiku_voice::RenderTarget::Default,
        id => kiku_voice::RenderTarget::Device(id.to_string()),
    };
    let volume = if vs.voice_monitor_volume.is_finite() { vs.voice_monitor_volume.clamp(0.0, 1.0) } else { 0.6 };
    tokio::task::spawn_blocking(move || kiku_voice::play_once(target, samples, volume))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Recognition language of a running caption session, otherwise the language selected for the
/// active caption mode. Read at utterance start so a meeting-language change applies immediately.
fn meeting_language_now(state: &AppState) -> String {
    let settings = state.settings();
    let session_language = state.live.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|live| live.language.clone());
    kiku_core::voice_meeting_language(
        state.machine.is_busy(),
        session_language.as_deref(),
        settings.caption_mode,
        &settings.recognition_language,
        &settings.local_recognition_language,
    )
}

fn test_phrase(target: &str) -> &'static str {
    match kiku_core::language_tag(target).as_str() {
        "zh" => "这是按键同传的试听。",
        "ja" => "これは押して話す通訳の試聴です。",
        _ => "This is a push-to-talk interpretation test.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_need_a_modifier() {
        assert!(parse_hotkey("Ctrl+Alt+Space").is_ok());
        assert!(parse_hotkey("ctrl+shift+F9").is_ok());
        assert!(parse_hotkey("Space").is_err());
        assert!(parse_hotkey("").is_err());
        assert!(parse_hotkey("Ctrl+Nope").is_err());
    }

    #[test]
    fn interpreted_lines_use_the_stable_speaker_id() {
        // ui/src/speaker.ts localizes exactly this id.
        assert_eq!(VOICE_SPEAKER_ID, "voice-me");
    }

    #[test]
    fn engine_follows_the_speech_translation_feature() {
        use kiku_config::api::{ApiProvider, PRESET_BAILIAN, PRESET_OPENAI};
        let mut s = UserSettings {
            api_providers: vec![ApiProvider { id: "b".into(), preset: PRESET_BAILIAN.into(), ..ApiProvider::default() }],
            primary_provider_id: "b".into(),
            ..Default::default()
        };
        // Empty feature: the primary (Bailian) provider's live-translate preset, but a model is needed.
        assert!(engine_choice(&s).unwrap_err().contains("Model"));
        s.api_features.speech_translation.model = "qwen3.8-livetranslate-flash-realtime".into();
        let (choice, provider) = engine_choice(&s).unwrap();
        assert_eq!(provider.id, "b");
        assert_eq!(choice, EngineChoice::Live { model: "qwen3.8-livetranslate-flash-realtime".into(), voice: "Tina".into() });
        s.api_features.speech_translation.voice = "Cherry".into();
        assert!(matches!(engine_choice(&s).unwrap().0, EngineChoice::Live { voice, .. } if voice == "Cherry"));
        s.api_features.speech_translation.protocol = "pipeline".into();
        assert_eq!(engine_choice(&s).unwrap().0, EngineChoice::Pipeline);

        // A feature-specific provider wins over the primary one.
        s.api_providers.push(ApiProvider { id: "o".into(), preset: PRESET_OPENAI.into(), ..ApiProvider::default() });
        s.api_features.speech_translation = Default::default();
        s.api_features.speech_translation.provider_id = "o".into();
        let (choice, provider) = engine_choice(&s).unwrap();
        assert_eq!((choice, provider.id.as_str()), (EngineChoice::Pipeline, "o"));

        // Azure: the native engine with the feature's voice (empty = per-target default).
        s.api_providers.push(ApiProvider {
            id: "az".into(),
            preset: kiku_config::api::PRESET_AZURE.into(),
            region: "japaneast".into(),
            ..ApiProvider::default()
        });
        s.api_features.speech_translation = Default::default();
        s.api_features.speech_translation.provider_id = "az".into();
        let (choice, provider) = engine_choice(&s).unwrap();
        assert_eq!((choice, provider.id.as_str()), (EngineChoice::Azure { voice: String::new() }, "az"));
        s.api_features.speech_translation.voice = "ja-JP-KeitaNeural".into();
        assert_eq!(engine_choice(&s).unwrap().0, EngineChoice::Azure { voice: "ja-JP-KeitaNeural".into() });

        s.api_providers.clear();
        assert!(engine_choice(&s).is_err());
    }
}
