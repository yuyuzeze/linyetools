//! Tauri commands. They call the crates; they do not reimplement recognition, download or storage.

use crate::host::{self, StartOptions};
use crate::state::AppState;
use crate::views::{MeetingView, SegmentView, timeline_segments};
use kiku_audio::devices::{capture_devices, default_output};
use kiku_components::{EnvironmentFacts, InstallProgress, check_environment};
use kiku_config::{DictionaryProfile, UserSettings};
use kiku_core::diagnostics::overall_status;
use kiku_core::parse_id;
use kiku_recording::windows::enumerate_windows;
use serde::Serialize;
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
        key_set: state
            .feature_status(&state.settings(), kiku_config::api::Feature::Translation)
            .ready(),
        output_root: state
            .storage_options
            .resolve_output_root()
            .display()
            .to_string(),
        recovery: state
            .recovery
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone(),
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

/// Saves the general settings pages. The API settings (providers, feature choices) are owned by
/// the API page's own commands, so a page holding an older copy cannot overwrite them.
#[tauri::command]
pub(crate) fn save_settings(state: State<AppState>, settings: UserSettings) -> Res<()> {
    state.store_settings(keep_api_settings(settings, &state.settings()))
}

/// A general save never changes the API profiles or the push-to-talk installed/enabled flags:
/// those have their own commands (API settings; `voice_set_installed` / `voice_enable` /
/// `voice_disable`), so a page holding an older copy cannot undo them.
fn keep_api_settings(mut incoming: UserSettings, current: &UserSettings) -> UserSettings {
    incoming.voice_installed = current.voice_installed;
    incoming.voice_enabled = current.voice_enabled;
    incoming.api_providers = current.api_providers.clone();
    incoming.primary_provider_id = current.primary_provider_id.clone();
    incoming.api_features = current.api_features.clone();
    incoming.api_settings_version = current.api_settings_version;
    incoming
}

// ---- dictionaries ------------------------------------------------------------------------------

#[tauri::command]
pub(crate) fn list_dictionaries(
    state: State<AppState>,
    language: String,
) -> Vec<DictionaryProfile> {
    state.dictionaries.profiles(Some(&language))
}

#[tauri::command]
pub(crate) fn active_dictionary(state: State<AppState>, language: String) -> DictionaryProfile {
    state.dictionaries.active_profile(&language)
}

#[tauri::command]
pub(crate) fn save_dictionary(
    state: State<AppState>,
    profile: DictionaryProfile,
) -> Res<DictionaryProfile> {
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
    state
        .dictionaries
        .restore_built_in_defaults()
        .map_err(|e| e.to_string())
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
    let asr = state.feature_status(&settings, kiku_config::api::Feature::Asr);
    let translation = state.feature_status(&settings, kiku_config::api::Feature::Translation);
    let facts = EnvironmentFacts {
        base_dir: state.base.clone(),
        ffmpeg_configured: settings.ffmpeg_path.clone(),
        output_directory: state.storage_options.resolve_output_root(),
        database_path: state.storage_options.resolve_database_path(),
        minimum_free_gb: state.minimum_free_gb,
        sherpa_runtime_dir: state.runtime_dir(),
        model_directory: Some(state.model_directory.clone()),
        caption_mode: settings.caption_mode,
        local_asr_model: crate::state::local_model_id(&settings),
        speaker_labels: settings.speaker_labels,
        speech_required: settings.enable_speech_recognition,
        has_output_device: default_output().is_some(),
        translation_enabled: settings.translation_enabled,
        translation_configured: translation.ready(),
        asr_api_ready: asr.ready(),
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
pub(crate) async fn download_model(
    app: AppHandle,
    state: State<'_, AppState>,
    which: String,
) -> Res<()> {
    let cancel = CancellationToken::new();
    *state
        .download_cancel
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = cancel.clone();
    let app2 = app.clone();
    let which2 = which.clone();
    let progress = move |p: InstallProgress| {
        let _ = app2.emit(
            "model-progress",
            serde_json::json!({ "which": which2, "progress": p }),
        );
    };
    state
        .coordinator
        .install_by_id(&which, &progress, &cancel)
        .await
        .map_err(|e| format!("{}: {e}", e.code()))
}

#[tauri::command]
pub(crate) fn cancel_download(state: State<AppState>) {
    state
        .download_cancel
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .cancel();
}

// ---- audio and capture targets -----------------------------------------------------------------

/// Thumbnails of each monitor and capturable window. Blocking (GDI), so it stays off the UI thread.
#[tauri::command]
pub(crate) async fn capture_previews() -> Res<Vec<kiku_recording::preview::CapturePreview>> {
    tokio::task::spawn_blocking(kiku_recording::preview::capture_previews)
        .await
        .map_err(|e| e.to_string())
}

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
pub(crate) async fn meeting_start(
    app: AppHandle,
    state: State<'_, AppState>,
    options: Option<StartOptions>,
) -> Res<kiku_core::session::PreflightReport> {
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
    let sessions = state
        .store
        .get_recent_sessions(limit.unwrap_or(20).clamp(1, 200))
        .map_err(|e| e.to_string())?;
    Ok(sessions
        .iter()
        .map(|s| MeetingView::from_stored(s, Some(s.session.id) == live))
        .collect())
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
    let stored = state
        .store
        .get_session(session_id)
        .map_err(|e| e.to_string())?
        .ok_or("会议不存在。")?;
    let segments = state
        .store
        .get_segments(session_id)
        .map_err(|e| e.to_string())?;
    let live = host::live_session_id(&state) == Some(session_id);
    Ok(MeetingDetail {
        meeting: MeetingView::from_stored(&stored, live),
        segments: timeline_segments(&segments),
    })
}

/// Deletes the database rows and moves the meeting folder out of the way (quarantine first, so a
/// crash mid-delete never leaves a half-deleted folder that looks valid).
#[tauri::command]
pub(crate) fn delete_meeting(
    app: AppHandle,
    state: State<AppState>,
    session_id: String,
) -> Res<()> {
    let session_id = id(&session_id)?;
    if host::live_session_id(&state) == Some(session_id) {
        return Err("会议进行中，不能删除。".into());
    }
    kiku_storage::delete_session(&state.store, &state.storage_options, session_id)
        .map_err(|e| e.to_string())?;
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

/// Display names for this meeting (`speakers.json`). Missing or invalid files are an empty map.
#[tauri::command]
pub(crate) fn get_speaker_names(
    state: State<AppState>,
    session_id: String,
) -> Res<std::collections::HashMap<String, String>> {
    let (_, dir) = meeting_dir(&state, &session_id)?;
    Ok(kiku_storage::load_speaker_names(&dir))
}

/// Replaces this meeting's display names and tells every window to reload them.
/// The payload of `speaker-names-changed` is the meeting id.
/// When this meeting is remembering voices, a new name enrolls that label's centroid.
#[tauri::command]
pub(crate) fn set_speaker_names(
    app: AppHandle,
    state: State<AppState>,
    session_id: String,
    names: std::collections::HashMap<String, String>,
) -> Res<std::collections::HashMap<String, String>> {
    let (sid, dir) = meeting_dir(&state, &session_id)?;
    let voices = state.voices.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let saved = if let Some(voices) = voices.as_ref().filter(|v| v.session_id == sid && v.active()) {
        voices.save_names_and_enroll(&names)?
    } else {
        kiku_storage::save_speaker_names(&dir, &names).map_err(|e| e.to_string())?;
        kiku_storage::load_speaker_names(&dir)
    };
    let _ = app.emit("speaker-names-changed", kiku_core::id_n(&sid));
    Ok(saved)
}

/// The line `segment_id` of meeting `session_id`, or an error when it belongs elsewhere.
fn meeting_line(state: &AppState, session_id: &str, segment_id: &str) -> Res<(uuid::Uuid, PathBuf, uuid::Uuid)> {
    let (sid, dir) = meeting_dir(state, session_id)?;
    let seg = id(segment_id)?;
    let line = state.store.get_segment(seg).map_err(|e| e.to_string())?.ok_or("这条字幕已不存在。")?;
    if line.session_id != sid {
        return Err("这条字幕不属于当前会议。".into());
    }
    Ok((sid, dir, seg))
}

/// Rewrites transcript.txt/srt/json after a hand edit. A live meeting's recorder does it itself.
fn reexport(state: &AppState, sid: uuid::Uuid, dir: &std::path::Path) {
    if host::live_session_id(state) == Some(sid) {
        return;
    }
    if let Err(e) = state.exporter.export(&state.store, sid, dir) {
        tracing::warn!(error = %e, "re-export after a caption edit failed");
    }
}

/// Moves one caption line to another speaker (`S1`, `S2`, …). Minutes already written keep the
/// old speaker until they are regenerated.
#[tauri::command]
pub(crate) fn set_segment_speaker(
    app: AppHandle,
    state: State<AppState>,
    session_id: String,
    segment_id: String,
    speaker: String,
) -> Res<()> {
    let label = speaker.trim();
    let valid = label.len() > 1 && label.starts_with('S') && label[1..].chars().all(|c| c.is_ascii_digit());
    if !valid {
        return Err("说话人标签无效。".into());
    }
    let (sid, dir, seg) = meeting_line(&state, &session_id, &segment_id)?;
    state.store.set_segment_speaker(seg, Some(label)).map_err(|e| e.to_string())?;
    tracing::info!(session = %kiku_core::id_n(&sid), speaker = label, "caption line reassigned");
    reexport(&state, sid, &dir);
    let _ = app.emit("segment-changed", SegmentChange { session_id: kiku_core::id_n(&sid), segment_id: kiku_core::id_n(&seg), speaker: Some(label.into()), deleted: false });
    Ok(())
}

/// Deletes one caption line (small talk, a misfire). The recording is not touched.
#[tauri::command]
pub(crate) fn delete_segment(
    app: AppHandle,
    state: State<AppState>,
    session_id: String,
    segment_id: String,
) -> Res<()> {
    let (sid, dir, seg) = meeting_line(&state, &session_id, &segment_id)?;
    state.store.delete_segment(seg).map_err(|e| e.to_string())?;
    tracing::info!(session = %kiku_core::id_n(&sid), "caption line deleted");
    reexport(&state, sid, &dir);
    let _ = app.emit("segment-changed", SegmentChange { session_id: kiku_core::id_n(&sid), segment_id: kiku_core::id_n(&seg), speaker: None, deleted: true });
    Ok(())
}

/// Sent to every window after a caption line is reassigned or deleted by hand.
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SegmentChange {
    session_id: String,
    segment_id: String,
    speaker: Option<String>,
    deleted: bool,
}

fn remembered_voices(state: &AppState) -> Option<std::sync::Arc<crate::voice_memory::MeetingVoices>> {
    state.voices.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// People whose voice was remembered on this PC. Empty when the switch has never enrolled anyone.
#[tauri::command]
pub(crate) fn list_voiceprints(state: State<AppState>) -> Res<Vec<kiku_config::VoiceprintInfo>> {
    let voices = remembered_voices(&state);
    crate::voice_memory::list(voices.as_deref()).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn rename_voiceprint(
    app: AppHandle,
    state: State<AppState>,
    from: String,
    to: String,
) -> Res<Vec<kiku_config::VoiceprintInfo>> {
    let voices = remembered_voices(&state);
    crate::voice_memory::rename(voices.as_deref(), &app, &from, &to).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn delete_voiceprint(
    app: AppHandle,
    state: State<AppState>,
    name: String,
) -> Res<Vec<kiku_config::VoiceprintInfo>> {
    let voices = remembered_voices(&state);
    crate::voice_memory::delete(voices.as_deref(), &app, &name).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn delete_all_voiceprints(app: AppHandle, state: State<AppState>) -> Res<()> {
    let voices = remembered_voices(&state);
    crate::voice_memory::delete_all(voices.as_deref(), &app).map_err(|e| e.to_string())
}

/// The id and folder of a stored meeting.
fn meeting_dir(state: &AppState, session_id: &str) -> Res<(uuid::Uuid, PathBuf)> {
    let sid = id(session_id)?;
    let stored = state
        .store
        .get_session(sid)
        .map_err(|e| e.to_string())?
        .ok_or("会议不存在。")?;
    Ok((sid, PathBuf::from(&stored.session.output_directory)))
}

// ---- overlay and playback windows (created on demand, closed when hidden) ---------------------
//
// These commands are async on purpose. `WebviewWindowBuilder::build` and `Window::close` hop to
// the UI thread and wait for it. A synchronous command already *is* that thread, so on Windows the
// wait deadlocks the whole app — the overlay button, the stop button and the tray all stop
// responding (Tauri window docs; wry#583). The tray spawns these instead of calling them inline.

pub(crate) const OVERLAY: &str = "overlay";
const PLAYBACK: &str = "playback";

#[tauri::command]
pub(crate) async fn show_overlay(app: AppHandle, state: State<'_, AppState>) -> Res<()> {
    open_overlay(&app, &state.settings()).await
}

pub(crate) async fn open_overlay(app: &AppHandle, settings: &kiku_config::UserSettings) -> Res<()> {
    let window = match app.get_webview_window(OVERLAY) {
        Some(window) => window,
        None => WebviewWindowBuilder::new(
            app,
            OVERLAY,
            WebviewUrl::App("index.html?view=overlay".into()),
        )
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
    crate::tray::sync(app);
    Ok(())
}

/// Closing (not hiding) frees the overlay's WebView2 process.
#[tauri::command]
pub(crate) async fn hide_overlay(app: AppHandle) -> Res<()> {
    if let Some(window) = app.get_webview_window(OVERLAY) {
        window.close().map_err(|e| e.to_string())?;
    }
    let _ = app.emit("overlay-visible", false);
    crate::tray::sync(&app);
    Ok(())
}

#[tauri::command]
pub(crate) fn overlay_visible(app: AppHandle) -> bool {
    app.get_webview_window(OVERLAY)
        .is_some_and(|w| w.is_visible().unwrap_or(false))
}

#[tauri::command]
pub(crate) fn set_click_through(app: AppHandle, state: State<AppState>, enabled: bool) -> Res<()> {
    let mut settings = state.settings();
    settings.click_through = enabled;
    state.store_settings(settings)?;
    if let Some(window) = app.get_webview_window(OVERLAY) {
        window
            .set_ignore_cursor_events(enabled)
            .map_err(|e| e.to_string())?;
    }
    crate::tray::sync(&app);
    Ok(())
}

#[tauri::command]
pub(crate) async fn open_playback(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
    start_ms: Option<u64>,
) -> Res<()> {
    let sid = id(&session_id)?;
    let stored = state
        .store
        .get_session(sid)
        .map_err(|e| e.to_string())?
        .ok_or("会议不存在。")?;
    if !stored
        .session
        .recording_path
        .as_deref()
        .is_some_and(|p| Path::new(p).is_file())
    {
        return Err("这次会议没有录屏文件。".into());
    }
    let key = kiku_core::id_n(&sid);
    if let Some(window) = app.get_webview_window(PLAYBACK) {
        app.emit_to(
            PLAYBACK,
            "playback-open",
            serde_json::json!({ "sessionId": key, "startMs": start_ms }),
        )
            .map_err(|e| e.to_string())?;
        let _ = window.unminimize();
        window.show().map_err(|e| e.to_string())?;
        return window.set_focus().map_err(|e| e.to_string());
    }
    WebviewWindowBuilder::new(
        &app,
        PLAYBACK,
        WebviewUrl::App(
            match start_ms {
                Some(ms) => format!("index.html?view=playback&session={key}&t={ms}"),
                None => format!("index.html?view=playback&session={key}"),
            }
            .into(),
        ),
    )
    .title("KikuCaption")
    .inner_size(1100.0, 700.0)
    .min_inner_size(640.0, 420.0)
    .build()
    .map(|_| ())
    .map_err(|e| e.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn general_saves_keep_the_api_settings() {
        let mut current = UserSettings {
            primary_provider_id: "p1".into(),
            api_settings_version: 1,
            ..UserSettings::default()
        };
        current.api_features.translation.model = "m".into();
        current.voice_installed = true;
        current.voice_enabled = true;
        let stale = UserSettings {
            ui_language: "ja-JP".into(),
            voice_target_language: "ja".into(),
            ..UserSettings::default()
        };
        let merged = keep_api_settings(stale, &current);
        assert_eq!(merged.ui_language, "ja-JP");
        assert_eq!(
            (
                merged.primary_provider_id.as_str(),
                merged.api_settings_version
            ),
            ("p1", 1)
        );
        assert_eq!(merged.api_features.translation.model, "m");
        assert!(merged.voice_installed && merged.voice_enabled, "voice flags are owned by the voice commands");
        assert_eq!(merged.voice_target_language, "ja", "other voice settings come from the page");
    }
}
