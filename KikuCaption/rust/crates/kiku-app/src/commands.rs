//! Tauri commands. They call the crates; they do not reimplement recognition, download or storage.

use crate::host::{self, StartOptions};
use crate::state::AppState;
use crate::views::{timeline_segments, MeetingView, SegmentView};
use kiku_ai::summary::{self, MeetingType, SummaryOptions};
use kiku_ai::{can_generate, ApiSegmentTranscriber, SummaryContext, TranslationRequest, Translator};
use kiku_audio::devices::{capture_devices, default_output};
use kiku_components::{check_environment, EnvironmentFacts, InstallProgress};
use kiku_config::{DictionaryProfile, UserSettings};
use kiku_core::diagnostics::overall_status;
use kiku_core::{parse_id, SessionState};
use kiku_recording::windows::enumerate_windows;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Res<T> = Result<T, String>;

fn id(value: &str) -> Res<Uuid> {
    parse_id(value).ok_or_else(|| format!("无效的会议 ID：{value}"))
}

// ---- startup / settings -------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bootstrap {
    version: &'static str,
    settings: UserSettings,
    session: String,
    live: Option<MeetingView>,
    key_set: bool,
    output_root: String,
    recovery: String,
}

/// Everything the main window needs on load, in one round trip.
#[tauri::command]
pub(crate) fn bootstrap(state: State<AppState>) -> Bootstrap {
    let live = host::live_session_id(&state)
        .and_then(|id| state.store.get_session(id).ok().flatten())
        .map(|s| MeetingView::from_stored(&s, true));
    Bootstrap {
        version: env!("CARGO_PKG_VERSION"),
        settings: state.settings(),
        session: state.machine.state().as_str().into(),
        live,
        key_set: state.secrets.has_api_key(),
        output_root: state.storage_options.resolve_output_root().display().to_string(),
        recovery: state.recovery.lock().unwrap_or_else(|p| p.into_inner()).clone(),
    }
}

#[tauri::command]
pub(crate) fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[tauri::command]
pub(crate) fn session_state(state: State<AppState>) -> String {
    host::session_label(&state)
}

#[tauri::command]
pub(crate) fn get_settings(state: State<AppState>) -> UserSettings {
    state.settings()
}

#[tauri::command]
pub(crate) fn save_settings(state: State<AppState>, settings: UserSettings) -> Res<()> {
    state.store_settings(settings)
}

// ---- dictionaries ------------------------------------------------------------------------------

#[tauri::command]
pub(crate) fn list_dictionaries(state: State<AppState>, language: String) -> Vec<DictionaryProfile> {
    state.dictionaries.profiles(Some(&language))
}

#[tauri::command]
pub(crate) fn active_dictionary(state: State<AppState>, language: String) -> DictionaryProfile {
    state.dictionaries.active_profile(&language)
}

#[tauri::command]
pub(crate) fn save_dictionary(state: State<AppState>, profile: DictionaryProfile) -> Res<DictionaryProfile> {
    state.dictionaries.upsert(&profile)
}

#[tauri::command]
pub(crate) fn activate_dictionary(state: State<AppState>, language: String, id: Uuid) -> Res<()> {
    state.dictionaries.set_active(&language, id)
}

#[tauri::command]
pub(crate) fn delete_dictionary(state: State<AppState>, id: Uuid) -> Res<()> {
    state.dictionaries.delete(id)
}

#[tauri::command]
pub(crate) fn restore_dictionaries(state: State<AppState>) -> Res<()> {
    state.dictionaries.restore_built_in_defaults().map_err(|e| e.to_string())
}

// ---- translation configuration -----------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranslationConfig {
    endpoint: String,
    model: String,
    api_version: String,
    auth_mode: String,
    header_name: String,
    proxy: String,
    timeout_seconds: i32,
    max_retries: i32,
    target_language: String,
    #[serde(default)]
    key_set: bool,
}

#[tauri::command]
pub(crate) fn translation_config(state: State<AppState>) -> TranslationConfig {
    let s = state.settings();
    let api = state.api.read().unwrap_or_else(|p| p.into_inner());
    TranslationConfig {
        endpoint: api.endpoint.clone(),
        model: api.model.clone(),
        api_version: api.api_version.clone(),
        auth_mode: s.translation_auth_mode.clone(),
        header_name: s.translation_header_name.clone(),
        proxy: s.translation_proxy.clone(),
        timeout_seconds: s.translation_timeout_seconds,
        max_retries: s.translation_max_retries,
        target_language: api.target_language.clone(),
        key_set: state.secrets.has_api_key(),
    }
}

/// The endpoint is stored DPAPI-encrypted beside the key; the rest goes to settings.json.
#[tauri::command]
pub(crate) fn save_translation_config(state: State<AppState>, config: TranslationConfig) -> Res<()> {
    let endpoint = config.endpoint.trim().to_string();
    if endpoint.is_empty() {
        state.secrets.delete_endpoint().map_err(|e| e.to_string())?;
    } else {
        if !endpoint.starts_with("https://") {
            return Err("Endpoint 必须是 https:// 地址。".into());
        }
        state.secrets.save_endpoint(&endpoint).map_err(|e| e.to_string())?;
    }
    let mut s = state.settings();
    s.translation_model = config.model.trim().to_string();
    s.translation_api_version = config.api_version.trim().to_string();
    s.translation_auth_mode = config.auth_mode;
    s.translation_header_name = config.header_name.trim().to_string();
    s.translation_proxy = config.proxy.trim().to_string();
    s.translation_timeout_seconds = config.timeout_seconds.clamp(5, 300);
    s.translation_max_retries = config.max_retries.clamp(0, 10);
    s.translation_target_language = config.target_language;
    state.store_settings(s)?;
    state.api.write().unwrap_or_else(|p| p.into_inner()).endpoint = endpoint;
    Ok(())
}

/// Translates one sample sentence. The error is the stable code (`Auth`, `Timeout`, …) so the UI
/// can show a localized message.
#[tauri::command]
pub(crate) async fn test_translation(state: State<'_, AppState>) -> Res<String> {
    let s = state.settings();
    let (model, target) = {
        let api = state.api.read().unwrap_or_else(|p| p.into_inner());
        (api.model.clone(), api.target_language.clone())
    };
    let source = s.recognition_language.clone();
    if source.eq_ignore_ascii_case(&target) {
        return Err("SameLanguage".into());
    }
    let text = if source == "ja" { "本日の会議を始めます。" } else { "今天的会议现在开始。" };
    let keys: std::sync::Arc<dyn kiku_ai::KeySource> = state.secrets.clone();
    let client = kiku_ai::ChatClient::new(state.api.clone(), keys);
    let request = TranslationRequest {
        text: text.into(),
        source_language: source.clone(),
        target_language: target.clone(),
        model,
        prompt_version: kiku_ai::prompt_version_for(&source, &target),
    };
    client.translate(&request).await.map_err(|e| e.code.as_str().to_string())
}

#[tauri::command]
pub(crate) fn key_status(state: State<AppState>) -> bool {
    state.secrets.has_api_key()
}

#[tauri::command]
pub(crate) fn save_api_key(state: State<AppState>, key: String) -> Res<()> {
    if key.trim().is_empty() {
        return Err("未输入 API Key。".into());
    }
    state.secrets.save_api_key(key.trim()).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn clear_api_key(state: State<AppState>) -> Res<()> {
    state.secrets.delete_api_key().map_err(|e| e.to_string())
}

// ---- speech recognition API (separate secret and model from translation) ----------------------

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AsrApiConfig {
    endpoint: String,
    model: String,
    auth_mode: String,
    header_name: String,
    proxy: String,
    timeout_seconds: i32,
    max_retries: i32,
    max_concurrency: i32,
    #[serde(default)]
    has_key: bool,
}

#[tauri::command]
pub(crate) fn asr_api_config(state: State<AppState>) -> AsrApiConfig {
    let s = state.settings();
    AsrApiConfig {
        endpoint: state.asr_endpoint(),
        model: s.asr_api_model.clone(),
        auth_mode: s.asr_api_auth_mode.clone(),
        header_name: s.asr_api_header_name.clone(),
        proxy: s.asr_api_proxy.clone(),
        timeout_seconds: s.asr_api_timeout_seconds,
        max_retries: s.asr_api_max_retries,
        max_concurrency: s.asr_api_max_concurrency,
        has_key: state.secrets.has_asr_api_key(),
    }
}

/// The endpoint is stored DPAPI-encrypted beside the key; the rest goes to settings.json.
#[tauri::command]
pub(crate) fn save_asr_api_config(state: State<AppState>, config: AsrApiConfig) -> Res<()> {
    let endpoint = config.endpoint.trim().to_string();
    if endpoint.is_empty() {
        state.secrets.delete_asr_endpoint().map_err(|e| e.to_string())?;
    } else {
        if !endpoint.starts_with("https://") {
            return Err("Endpoint 必须是 https:// 地址。".into());
        }
        state.secrets.save_asr_endpoint(&endpoint).map_err(|e| e.to_string())?;
    }
    let mut s = state.settings();
    s.asr_api_model = config.model.trim().to_string();
    s.asr_api_auth_mode = config.auth_mode;
    s.asr_api_header_name = config.header_name.trim().to_string();
    s.asr_api_proxy = config.proxy.trim().to_string();
    s.asr_api_timeout_seconds = config.timeout_seconds.clamp(5, 600);
    s.asr_api_max_retries = config.max_retries.clamp(0, 10);
    s.asr_api_max_concurrency = config.max_concurrency.clamp(1, 8);
    let problems = s.validate();
    if !problems.is_empty() {
        return Err(problems.join(" "));
    }
    state.store_settings(s)
}

/// Sends one second of a generated tone. Empty success is an empty string (the UI says the
/// endpoint answered without text). Failures are the stable code (`Auth`, `Timeout`, …).
#[tauri::command]
pub(crate) async fn test_asr_api(state: State<'_, AppState>) -> Res<String> {
    let settings = state.settings();
    state.sync_asr_settings(&settings);
    let transcriber = ApiSegmentTranscriber::new(state.asr.clone(), state.asr_keys());
    match kiku_ai::test_asr_api(&transcriber, &settings.recognition_language).await {
        Ok(report) if report.transcript_chars == 0 => Ok(String::new()),
        Ok(report) => Ok(format!("{} 字，{} ms", report.transcript_chars, report.latency.as_millis())),
        Err(e) => Err(e.code.as_str().to_string()),
    }
}

#[tauri::command]
pub(crate) fn save_asr_api_key(state: State<AppState>, key: String) -> Res<()> {
    if key.trim().is_empty() {
        return Err("未输入 API Key。".into());
    }
    state.secrets.save_asr_api_key(key.trim()).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn clear_asr_api_key(state: State<AppState>) -> Res<()> {
    state.secrets.delete_asr_api_key().map_err(|e| e.to_string())
}

// ---- environment and models ------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnvironmentView {
    checks: Vec<kiku_core::diagnostics::DependencyCheck>,
    overall: String,
}

/// Runs probes (FFmpeg `-version`, sherpa runtime and model files), so it runs off the UI thread.
#[tauri::command]
pub(crate) async fn environment(state: State<'_, AppState>) -> Res<EnvironmentView> {
    let settings = state.settings();
    let endpoint = state.asr_endpoint();
    let facts = EnvironmentFacts {
        base_dir: state.base.clone(),
        ffmpeg_configured: settings.ffmpeg_path.clone(),
        output_directory: state.storage_options.resolve_output_root(),
        database_path: state.storage_options.resolve_database_path(),
        minimum_free_gb: state.minimum_free_gb,
        sherpa_runtime_dir: state.runtime_dir(),
        model_directory: Some(state.model_directory.clone()),
        caption_mode: settings.caption_mode,
        local_asr_model: settings.local_asr_model.clone(),
        speaker_labels: settings.speaker_labels,
        speech_required: settings.enable_speech_recognition,
        has_output_device: default_output().is_some(),
        translation_ready: settings.translation_enabled && state.secrets.has_api_key(),
        asr_api_ready: crate::state::asr_config_ok(&endpoint, &settings.asr_api_model)
            && crate::state::asr_key_ok(&settings.asr_api_auth_mode, state.asr_key_stored_readable()),
    };
    tokio::task::spawn_blocking(move || {
        let checks = check_environment(&facts, true);
        let overall = format!("{:?}", overall_status(&checks));
        EnvironmentView { checks, overall }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn model_status(state: State<AppState>) -> Vec<kiku_components::ModelInstallStatus> {
    state.coordinator.statuses()
}

#[tauri::command]
pub(crate) async fn download_model(app: AppHandle, state: State<'_, AppState>, which: String) -> Res<()> {
    let cancel = CancellationToken::new();
    *state.download_cancel.lock().unwrap_or_else(|p| p.into_inner()) = cancel.clone();
    let app2 = app.clone();
    let which2 = which.clone();
    let progress = move |p: InstallProgress| {
        let _ = app2.emit("model-progress", serde_json::json!({ "which": which2, "progress": p }));
    };
    state.coordinator.install_by_id(&which, &progress, &cancel).await.map_err(|e| format!("{}: {e}", e.code()))
}

#[tauri::command]
pub(crate) fn cancel_download(state: State<AppState>) {
    state.download_cancel.lock().unwrap_or_else(|p| p.into_inner()).cancel();
}

// ---- audio and capture targets -----------------------------------------------------------------

#[tauri::command]
pub(crate) fn audio_devices() -> serde_json::Value {
    serde_json::json!({
        "output": default_output(),
        "inputs": capture_devices(),
        "windows": enumerate_windows(),
    })
}

#[tauri::command]
pub(crate) fn meter_start(state: State<AppState>, device_id: Option<String>) -> bool {
    state.meter.start(device_id)
}

#[tauri::command]
pub(crate) fn meter_level(state: State<AppState>) -> f64 {
    state.meter.level()
}

#[tauri::command]
pub(crate) fn meter_stop(state: State<AppState>) {
    state.meter.stop();
}

// ---- meetings ----------------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn meeting_start(app: AppHandle, state: State<'_, AppState>, options: Option<StartOptions>) -> Res<kiku_core::session::PreflightReport> {
    host::start(&state, &app, options).await
}

#[tauri::command]
pub(crate) async fn meeting_stop(app: AppHandle, state: State<'_, AppState>) -> Res<()> {
    host::stop(&state, &app).await
}

#[tauri::command]
pub(crate) fn preflight(state: State<AppState>) -> kiku_core::session::PreflightReport {
    host::preflight(&state, &state.settings())
}

#[tauri::command]
pub(crate) fn set_live_translation(state: State<AppState>, enabled: bool) -> Res<()> {
    host::set_live_translation(&state, enabled)
}

#[tauri::command]
pub(crate) fn recent_meetings(state: State<AppState>, limit: Option<i64>) -> Res<Vec<MeetingView>> {
    let live = host::live_session_id(&state);
    let sessions = state.store.get_recent_sessions(limit.unwrap_or(20).clamp(1, 200)).map_err(|e| e.to_string())?;
    Ok(sessions.iter().map(|s| MeetingView::from_stored(s, Some(s.session.id) == live)).collect())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MeetingDetail {
    meeting: MeetingView,
    segments: Vec<SegmentView>,
}

#[tauri::command]
pub(crate) fn meeting_detail(state: State<AppState>, session_id: String) -> Res<MeetingDetail> {
    let session_id = id(&session_id)?;
    let stored = state.store.get_session(session_id).map_err(|e| e.to_string())?.ok_or("会议不存在。")?;
    let segments = state.store.get_segments(session_id).map_err(|e| e.to_string())?;
    let live = host::live_session_id(&state) == Some(session_id);
    Ok(MeetingDetail { meeting: MeetingView::from_stored(&stored, live), segments: timeline_segments(&segments) })
}

/// Deletes the database rows and moves the meeting folder out of the way (quarantine first, so a
/// crash mid-delete never leaves a half-deleted folder that looks valid).
#[tauri::command]
pub(crate) fn delete_meeting(app: AppHandle, state: State<AppState>, session_id: String) -> Res<()> {
    let session_id = id(&session_id)?;
    if host::live_session_id(&state) == Some(session_id) {
        return Err("会议进行中，不能删除。".into());
    }
    kiku_storage::delete_session(&state.store, &state.storage_options, session_id).map_err(|e| e.to_string())?;
    let _ = app.emit("meeting-deleted", kiku_core::id_n(&session_id));
    Ok(())
}

/// Opens a meeting file or folder in Explorer. Only paths inside the output root are allowed.
#[tauri::command]
pub(crate) fn open_path(state: State<AppState>, path: String, select: Option<bool>) -> Res<()> {
    let target = PathBuf::from(&path);
    let root = state.storage_options.resolve_output_root();
    kiku_storage::ensure_within_root(&root, &target).map_err(|e| e.to_string())?;
    if !target.exists() {
        return Err("文件或文件夹不存在。".into());
    }
    let mut command = std::process::Command::new("explorer.exe");
    if select.unwrap_or(false) {
        command.arg(format!("/select,{}", target.display()));
    } else {
        command.arg(&target);
    }
    command.spawn().map(|_| ()).map_err(|e| e.to_string())
}

// ---- overlay and playback windows (created on demand, closed when hidden) ---------------------

const OVERLAY: &str = "overlay";
const PLAYBACK: &str = "playback";

#[tauri::command]
pub(crate) fn show_overlay(app: AppHandle, state: State<AppState>) -> Res<()> {
    let settings = state.settings();
    let window = match app.get_webview_window(OVERLAY) {
        Some(window) => window,
        None => WebviewWindowBuilder::new(&app, OVERLAY, WebviewUrl::App("index.html?view=overlay".into()))
            .title("KikuCaption")
            .inner_size(920.0, 180.0)
            .min_inner_size(320.0, 80.0)
            .transparent(true)
            .decorations(false)
            .shadow(false)
            .skip_taskbar(true)
            .always_on_top(settings.subtitle_topmost)
            .resizable(true)
            .build()
            .map_err(|e| e.to_string())?,
    };
    let _ = window.set_ignore_cursor_events(settings.click_through);
    let _ = window.set_always_on_top(settings.subtitle_topmost);
    window.show().map_err(|e| e.to_string())?;
    let _ = app.emit("overlay-visible", true);
    Ok(())
}

/// Closing (not hiding) frees the overlay's WebView2 process.
#[tauri::command]
pub(crate) fn hide_overlay(app: AppHandle) -> Res<()> {
    if let Some(window) = app.get_webview_window(OVERLAY) {
        window.close().map_err(|e| e.to_string())?;
    }
    let _ = app.emit("overlay-visible", false);
    Ok(())
}

#[tauri::command]
pub(crate) fn overlay_visible(app: AppHandle) -> bool {
    app.get_webview_window(OVERLAY).is_some_and(|w| w.is_visible().unwrap_or(false))
}

#[tauri::command]
pub(crate) fn set_click_through(app: AppHandle, state: State<AppState>, enabled: bool) -> Res<()> {
    let mut settings = state.settings();
    settings.click_through = enabled;
    state.store_settings(settings)?;
    if let Some(window) = app.get_webview_window(OVERLAY) {
        window.set_ignore_cursor_events(enabled).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Starts dragging the overlay (it has no title bar).
#[tauri::command]
pub(crate) fn overlay_drag(app: AppHandle) -> Res<()> {
    app.get_webview_window(OVERLAY).ok_or("字幕浮窗未打开。")?.start_dragging().map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn open_playback(app: AppHandle, state: State<AppState>, session_id: String) -> Res<()> {
    let sid = id(&session_id)?;
    let stored = state.store.get_session(sid).map_err(|e| e.to_string())?.ok_or("会议不存在。")?;
    if !stored.session.recording_path.as_deref().is_some_and(|p| Path::new(p).is_file()) {
        return Err("这次会议没有录屏文件。".into());
    }
    let key = kiku_core::id_n(&sid);
    if let Some(window) = app.get_webview_window(PLAYBACK) {
        app.emit_to(PLAYBACK, "playback-open", &key).map_err(|e| e.to_string())?;
        let _ = window.unminimize();
        window.show().map_err(|e| e.to_string())?;
        return window.set_focus().map_err(|e| e.to_string());
    }
    WebviewWindowBuilder::new(&app, PLAYBACK, WebviewUrl::App(format!("index.html?view=playback&session={key}").into()))
        .title("KikuCaption")
        .inner_size(1100.0, 700.0)
        .min_inner_size(640.0, 420.0)
        .build()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

// ---- summary and correction (any finished meeting, not just the live one) --------------------

struct Target {
    session_id: Uuid,
    directory: PathBuf,
    language: String,
    date: kiku_core::time::Instant,
    state: SessionState,
}

fn target(state: &AppState, session_id: &str) -> Res<Target> {
    let sid = id(session_id)?;
    let stored = state.store.get_session(sid).map_err(|e| e.to_string())?.ok_or("会议不存在。")?;
    let live = host::live_session_id(state) == Some(sid);
    let m = stored.session;
    Ok(Target {
        session_id: sid,
        directory: PathBuf::from(&m.output_directory),
        language: m.recognition_language,
        date: m.started_at,
        state: if live { state.machine.state() } else { SessionState::Idle },
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SummaryView {
    count: usize,
    start_ms: u64,
    end_ms: u64,
    can_generate: bool,
    exists: bool,
    summary_path: String,
}

#[tauri::command]
pub(crate) fn summary_stats(state: State<AppState>, session_id: String) -> Res<SummaryView> {
    let t = target(&state, &session_id)?;
    let stored = state.store.get_segments(t.session_id).map_err(|e| e.to_string())?;
    let (count, start, end) = kiku_ai::coordinator::load_stats(&stored);
    Ok(SummaryView {
        count,
        start_ms: start.as_millis() as u64,
        end_ms: end.as_millis() as u64,
        can_generate: can_generate(t.state, count),
        exists: kiku_ai::summary_exists(&t.directory),
        summary_path: t.directory.join(summary::DEFAULT_FILE_NAME).display().to_string(),
    })
}

#[tauri::command]
pub(crate) async fn summary_generate(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    meeting_type: String,
    language: String,
    versioned: bool,
) -> Res<String> {
    let t = target(&state, &session_id)?;
    let stored = state.store.get_segments(t.session_id).map_err(|e| e.to_string())?;
    let count = stored.iter().filter(|s| kiku_ai::coordinator::is_confirmed_original(s.segment.status)).count();
    if !can_generate(t.state, count) {
        return Err("会议结束且至少有一条字幕后才能生成总结。".into());
    }
    let context = SummaryContext {
        session_id: t.session_id,
        session_directory: t.directory.clone(),
        source_language: t.language.clone(),
        session_date: t.date,
        state: t.state,
        final_count: count,
    };
    let kind = if meeting_type == "group" { MeetingType::GroupDiscussion } else { MeetingType::SinglePresenter };
    let model = state.api.read().unwrap_or_else(|p| p.into_inner()).model.clone();
    let request = kiku_ai::build_request(&context, kind, &language, &model, &stored).map_err(|e| e.to_string())?;
    let file = if versioned { summary::unique_versioned_file_name(&t.directory, &kiku_core::time::now_local()) } else { summary::DEFAULT_FILE_NAME.into() };
    let keys: std::sync::Arc<dyn kiku_ai::KeySource> = state.secrets.clone();
    let client = kiku_ai::ChatClient::new(state.api.clone(), keys);
    let progress = |phase| {
        let _ = app.emit("summary-progress", format!("{phase:?}"));
    };
    let (_doc, path) = summary::generate(&client, &SummaryOptions::default(), &request, &file, progress)
        .await
        .map_err(|e| format!("{}: {}", e.code.as_str(), e.message))?;
    Ok(path.display().to_string())
}

#[tauri::command]
pub(crate) async fn correct_meeting(app: AppHandle, state: State<'_, AppState>, session_id: String) -> Res<String> {
    crate::correction::run(&state, &app, id(&session_id)?).await
}

#[tauri::command]
pub(crate) fn correction_running(state: State<'_, AppState>) -> Option<String> {
    crate::correction::running(&state).map(|id| id.to_string())
}

#[tauri::command]
pub(crate) fn cancel_correction(state: State<'_, AppState>) {
    crate::correction::cancel(&state);
}

#[tauri::command]
pub(crate) fn wav_capture_start(state: State<'_, AppState>) -> Res<crate::audio_tools::WavStatus> {
    crate::audio_tools::start(&state)
}

#[tauri::command]
pub(crate) fn wav_capture_status(state: State<'_, AppState>) -> crate::audio_tools::WavStatus {
    crate::audio_tools::status(&state)
}

#[tauri::command]
pub(crate) fn wav_capture_stop(state: State<'_, AppState>) -> crate::audio_tools::WavStatus {
    crate::audio_tools::stop(&state)
}

#[tauri::command]
pub(crate) async fn recognize_wav(
    state: State<'_, AppState>,
    path: String,
    language: String,
) -> Res<Vec<crate::audio_tools::RecognizedLine>> {
    crate::audio_tools::recognize(&state, &path, &language).await
}
