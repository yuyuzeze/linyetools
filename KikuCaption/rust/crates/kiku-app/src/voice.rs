//! Push-to-talk speech translation in the app: commands, global hotkeys, the `voice` event, the
//! tray status, and writing finished utterances into the running meeting's captions.
//!
//! Off by default and inert while off: no hotkeys, no microphone, no network. It runs only when
//! the feature is installed (environment page) and switched on; it starts again at launch in that
//! case and stops on exit. The hotkey callbacks only `try_send` to the session task.

use crate::state::AppState;
use crate::views::{CaptionView, TranslationView};
use kiku_ai::{ApiSegmentTranscriber, ChatClient, TtsClient};
use kiku_config::api::Feature;
use kiku_core::{id_n, TranscriptSegment, TranscriptStatus};
use kiku_voice::livetranslate::{LiveTranslate, LiveTranslateConfig};
use kiku_voice::pipeline::Pipeline;
use kiku_voice::{Command, Session, SessionHandle, VoiceEngine, VoiceEvent, VoiceOptions, VoiceState, VoiceStatus};
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tokio::sync::mpsc;

/// Default live-translation model / voice (the Bailian preset; see docs/PushToTalk.md).
const DEFAULT_LIVE_MODEL: &str = "qwen3.5-livetranslate-flash-realtime";
const DEFAULT_LIVE_VOICE: &str = "Tina";

// ----- settings shim -------------------------------------------------------------------------------

/// The voice settings of the contract (`UserSettings`, PascalCase JSON, all defaulted).
// TODO(integrate): switch to UserSettings fields (voice_*) once kiku-config has them, and delete
// this shim together with `read_voice_settings` / `write_voice_flag`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct VoiceSettings {
    pub voice_installed: bool,
    pub voice_enabled: bool,
    pub voice_hotkey: String,
    pub voice_cancel_hotkey: String,
    pub voice_source_language: String,
    pub voice_target_language: String,
    pub voice_microphone_device_id: String,
    pub voice_output_device_id: String,
    pub voice_monitor_device_id: String,
    pub voice_monitor_volume: f32,
    pub voice_passthrough: bool,
    pub voice_write_to_captions: bool,
    pub voice_pre_roll_ms: u32,
    pub voice_min_hold_ms: u32,
    pub voice_max_hold_seconds: u32,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            voice_installed: false,
            voice_enabled: false,
            voice_hotkey: "Ctrl+Alt+Space".into(),
            voice_cancel_hotkey: "Ctrl+Alt+Backspace".into(),
            voice_source_language: "auto".into(),
            voice_target_language: "en".into(),
            voice_microphone_device_id: String::new(),
            voice_output_device_id: String::new(),
            voice_monitor_device_id: String::new(),
            voice_monitor_volume: 0.6,
            voice_passthrough: true,
            voice_write_to_captions: true,
            voice_pre_roll_ms: 300,
            voice_min_hold_ms: 300,
            voice_max_hold_seconds: 60,
        }
    }
}

// TODO(integrate): `state.settings()` fields instead of re-reading settings.json.
fn read_voice_settings(state: &AppState) -> VoiceSettings {
    std::fs::read_to_string(state.settings_store.path())
        .ok()
        .and_then(|t| serde_json::from_str::<VoiceSettings>(&t).ok())
        .unwrap_or_default()
}

// TODO(integrate): `settings.voice_enabled = on; state.store_settings(settings)`.
fn write_voice_flag(state: &AppState, key: &str, on: bool) -> Result<(), String> {
    let path = state.settings_store.path();
    let mut v: serde_json::Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| serde_json::to_value(state.settings()).unwrap_or_default());
    if let Some(o) = v.as_object_mut() {
        o.insert(key.into(), serde_json::Value::Bool(on));
    }
    let text = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("保存设置失败：{e}"))
}

/// The session options from the settings (devices resolved).
pub(crate) fn options_from_settings(vs: &VoiceSettings, settings: &kiku_config::UserSettings, captions_running: bool) -> Result<VoiceOptions, String> {
    let some = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    let (output_id, output_name) = match some(&vs.voice_output_device_id) {
        Some(id) => {
            let name = render_endpoints().into_iter().find(|(i, _)| *i == id).map(|(_, n)| n);
            match name {
                Some(n) => (id, n),
                None => return Err("所选的同传输出设备不可用（已拔出或被禁用）。".into()),
            }
        }
        None => find_cable_input().ok_or("未找到 VB-CABLE 的「CABLE Input」。请先在环境设置中安装 VB-CABLE。")?,
    };
    Ok(VoiceOptions {
        source_language: vs.voice_source_language.clone(),
        target_language: vs.voice_target_language.clone(),
        microphone_device_id: some(&vs.voice_microphone_device_id).or_else(|| settings.microphone_device_id.clone().filter(|s| !s.trim().is_empty())),
        output_device_id: Some(output_id),
        output_device_name: Some(output_name),
        monitor_device_id: some(&vs.voice_monitor_device_id),
        monitor_volume: vs.voice_monitor_volume,
        monitor_muted: captions_running,
        passthrough: vs.voice_passthrough,
        pre_roll_ms: vs.voice_pre_roll_ms,
        min_hold_ms: vs.voice_min_hold_ms,
        max_hold_seconds: vs.voice_max_hold_seconds,
        max_in_flight: 2,
    }
    .normalized())
}

// TODO(integrate): use kiku_audio::devices::render_devices() / find_vb_cable_input() (grok).
fn render_endpoints() -> Vec<(String, String)> {
    kiku_audio::render::active_render_endpoints()
}

// TODO(integrate): kiku_audio::devices::find_vb_cable_input().map(|d| (d.id, d.name)).
fn find_cable_input() -> Option<(String, String)> {
    render_endpoints().into_iter().find(|(_, name)| name.to_ascii_lowercase().contains("cable input"))
}

// ----- engine ---------------------------------------------------------------------------------------

/// Which engine the speech-translation feature uses, from its provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EngineChoice {
    Live { model: String, voice: String },
    Pipeline,
}

// TODO(integrate): resolve Feature::SpeechTranslation (provider, model, protocol
// "qwen-livetranslate" | "pipeline", voice) instead of the translation provider + preset guess.
fn engine_choice(settings: &kiku_config::UserSettings) -> Result<(EngineChoice, kiku_config::api::ApiProvider), String> {
    let resolved = crate::state::resolve(settings, Feature::Translation).ok_or("未配置 API 服务商（设置 → API 设置）。")?;
    let provider = resolved.provider;
    let choice = if provider.preset == kiku_config::api::PRESET_BAILIAN {
        EngineChoice::Live { model: DEFAULT_LIVE_MODEL.into(), voice: DEFAULT_LIVE_VOICE.into() }
    } else {
        EngineChoice::Pipeline
    };
    Ok((choice, provider))
}

fn build_engine(state: &AppState, settings: &kiku_config::UserSettings, opts: &VoiceOptions) -> Result<Arc<dyn VoiceEngine>, String> {
    let (choice, provider) = engine_choice(settings)?;
    match choice {
        EngineChoice::Live { model, voice } => {
            let base = state.secrets.read_provider_url(&provider.id).ok().flatten().unwrap_or_default();
            let url = kiku_ai::realtime_url(&base, provider.exact_chat_url, &model)?;
            let engine = LiveTranslate::new(LiveTranslateConfig {
                url,
                model,
                voice,
                source_language: opts.source_language.clone(),
                target_language: opts.target_language.clone(),
                // TODO(integrate): Feature::SpeechTranslation.
                keys: state.feature_keys(Feature::Translation),
            })
            .map_err(|e| e.to_string())?;
            Ok(Arc::new(engine))
        }
        EngineChoice::Pipeline => {
            for (feature, name) in [(Feature::Asr, "语音识别"), (Feature::Translation, "翻译"), (Feature::Tts, "语音合成")] {
                if !state.feature_status(settings, feature).ready() {
                    return Err(format!("按键同传需要可用的{name} API（设置 → API 设置）。"));
                }
            }
            Ok(Arc::new(Pipeline {
                recognizer: Arc::new(ApiSegmentTranscriber::new(state.asr.clone(), state.feature_keys(Feature::Asr))),
                translator: Arc::new(ChatClient::new(state.api.clone(), state.feature_keys(Feature::Translation))),
                translation_settings: state.api.clone(),
                synthesizer: Arc::new(TtsClient::new(state.tts.clone(), state.feature_keys(Feature::Tts))),
                source_language: opts.source_language.clone(),
                target_language: opts.target_language.clone(),
            }))
        }
    }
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
    ui_language: String,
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

/// Registers the press and cancel hotkeys; returns those that were registered.
fn register_hotkeys(app: &AppHandle, vs: &VoiceSettings, tx: &mpsc::Sender<Command>) -> (Vec<Shortcut>, HotkeyState) {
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
    if !vs.voice_cancel_hotkey.trim().is_empty() {
        match parse_hotkey(&vs.voice_cancel_hotkey) {
            Ok(cancel) if registered.contains(&cancel) => errors.push("取消快捷键与按键同传快捷键相同。".into()),
            Ok(cancel) => {
                let tx = tx.clone();
                let r = gs.on_shortcut(cancel, move |_app, _s, ev| {
                    if ev.state() == ShortcutState::Pressed {
                        let _ = tx.try_send(Command::Cancel);
                    }
                });
                match r {
                    Ok(()) => registered.push(cancel),
                    Err(e) => errors.push(format!("取消快捷键「{}」注册失败：{e}", vs.voice_cancel_hotkey.trim())),
                }
            }
            Err(e) => errors.push(e),
        }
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
    let vs = read_voice_settings(&state);
    if !(vs.voice_installed && vs.voice_enabled) {
        publish(app, disabled_status(None));
        return Ok(rt.current());
    }
    let settings = state.settings();
    let captions_running = state.machine.is_busy();
    let result = async {
        let opts = options_from_settings(&vs, &settings, captions_running)?;
        let engine = build_engine(&state, &settings, &opts)?;
        *rt.captions.lock().unwrap_or_else(|p| p.into_inner()) =
            CaptionTarget { enabled: vs.voice_write_to_captions, ui_language: settings.ui_language.clone() };
        let events_app = app.clone();
        let sink: kiku_voice::EventSink = Arc::new(move |ev| on_event(&events_app, ev));
        // Opening devices blocks briefly (thread start-up handshakes).
        tokio::task::spawn_blocking(move || Session::start(opts, engine, sink))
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
    let (shortcuts, hk) = register_hotkeys(app, &vs, &tx);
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
    let vs = read_voice_settings(&app.state::<AppState>());
    if vs.voice_installed && vs.voice_enabled {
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
                write_caption(app, &u, &target.ui_language);
            }
        }
    }
}

/// The speaker label of interpreted lines, in the UI language.
pub(crate) fn speaker_label(ui_language: &str) -> &'static str {
    match ui_language {
        "en-US" => "Me (interpreted)",
        "ja-JP" => "自分（通訳）",
        _ => "我（同传）",
    }
}

/// Appends an utterance to the running meeting as a final, already translated caption line
/// (stored, shown in the overlay and transcript, exported). Nothing happens without a meeting.
fn write_caption(app: &AppHandle, u: &kiku_voice::Utterance, ui_language: &str) {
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
    let speaker = Some(speaker_label(ui_language).to_string());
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
    if !read_voice_settings(&state).voice_installed {
        return Err("请先在「环境」页面安装按键同传。".into());
    }
    write_voice_flag(&state, "VoiceEnabled", true)?;
    start(&app).await
}

#[tauri::command]
pub async fn voice_disable(app: AppHandle) -> Result<VoiceStatus, String> {
    write_voice_flag(&app.state::<AppState>(), "VoiceEnabled", false)?;
    Ok(stop(&app).await)
}

/// Re-applies saved settings (the UI saves them first).
#[tauri::command]
pub async fn voice_reload(app: AppHandle) -> Result<VoiceStatus, String> {
    let vs = read_voice_settings(&app.state::<AppState>());
    if vs.voice_installed && vs.voice_enabled { start(&app).await } else { Ok(stop(&app).await) }
}

#[tauri::command]
pub fn voice_cancel(rt: State<'_, VoiceRuntime>) {
    rt.try_send(Command::Cancel);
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
    let vs = read_voice_settings(&state);
    let text = text.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| test_phrase(&vs.voice_target_language).to_string());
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
    fn settings_shim_reads_contract_names_and_defaults() {
        let vs: VoiceSettings = serde_json::from_str(r#"{"VoiceInstalled":true,"VoiceEnabled":true,"VoiceTargetLanguage":"ja","Other":1}"#).unwrap();
        assert!(vs.voice_installed && vs.voice_enabled);
        assert_eq!(vs.voice_target_language, "ja");
        assert_eq!(vs.voice_hotkey, "Ctrl+Alt+Space");
        assert_eq!(vs.voice_cancel_hotkey, "Ctrl+Alt+Backspace");
        assert_eq!((vs.voice_pre_roll_ms, vs.voice_min_hold_ms, vs.voice_max_hold_seconds), (300, 300, 60));
        assert!(vs.voice_passthrough && vs.voice_write_to_captions);
    }

    #[test]
    fn hotkeys_need_a_modifier() {
        assert!(parse_hotkey("Ctrl+Alt+Space").is_ok());
        assert!(parse_hotkey("ctrl+shift+F9").is_ok());
        assert!(parse_hotkey("Space").is_err());
        assert!(parse_hotkey("").is_err());
        assert!(parse_hotkey("Ctrl+Nope").is_err());
    }

    #[test]
    fn speaker_labels_follow_the_ui_language() {
        assert_eq!(speaker_label("zh-CN"), "我（同传）");
        assert_eq!(speaker_label("en-US"), "Me (interpreted)");
        assert_eq!(speaker_label("ja-JP"), "自分（通訳）");
    }

    #[test]
    fn bailian_uses_live_translation_and_others_the_pipeline() {
        use kiku_config::api::{ApiProvider, PRESET_BAILIAN, PRESET_OPENAI};
        let mut s = kiku_config::UserSettings {
            api_providers: vec![ApiProvider { id: "b".into(), preset: PRESET_BAILIAN.into(), ..ApiProvider::default() }],
            primary_provider_id: "b".into(),
            ..Default::default()
        };
        assert_eq!(engine_choice(&s).unwrap().0, EngineChoice::Live { model: DEFAULT_LIVE_MODEL.into(), voice: "Tina".into() });
        s.api_providers[0].preset = PRESET_OPENAI.into();
        assert_eq!(engine_choice(&s).unwrap().0, EngineChoice::Pipeline);
        s.api_providers.clear();
        assert!(engine_choice(&s).is_err());
    }
}
