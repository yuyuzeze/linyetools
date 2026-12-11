//! Tauri commands. They call the crates; they do not reimplement recognition, download or storage.

use crate::host;
use crate::state::AppState;
use kiku_ai::summary::{self, MeetingType, SummaryOptions};
use kiku_ai::{can_generate, SummaryContext};
use kiku_audio::devices::{capture_devices, default_output};
use kiku_components::{check_environment, EnvironmentFacts, InstallProgress, ModelCatalogEntry};
use kiku_config::{DictionaryProfile, UserSettings};
use kiku_core::diagnostics::overall_status;
use kiku_core::time::now_local;
use kiku_recording::windows::enumerate_windows;
use kiku_speech::whisper;
use serde::Serialize;
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio_util::sync::CancellationToken;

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
    state.settings.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

#[tauri::command]
pub(crate) fn save_settings(state: State<AppState>, settings: UserSettings) -> Result<(), String> {
    state.settings_store.save(&settings).map_err(|e| e.to_string())?;
    *state.settings.lock().unwrap_or_else(|p| p.into_inner()) = settings;
    Ok(())
}

#[tauri::command]
pub(crate) fn list_dictionaries(state: State<AppState>, language: String) -> Vec<DictionaryProfile> {
    state.dictionaries.profiles(Some(&language))
}

#[tauri::command]
pub(crate) fn save_dictionary(state: State<AppState>, profile: DictionaryProfile) -> Result<DictionaryProfile, String> {
    state.dictionaries.upsert(&profile)
}

#[tauri::command]
pub(crate) fn activate_dictionary(state: State<AppState>, language: String, id: uuid::Uuid) -> Result<(), String> {
    state.dictionaries.set_active(&language, id)
}

#[tauri::command]
pub(crate) fn delete_dictionary(state: State<AppState>, id: uuid::Uuid) -> Result<(), String> {
    state.dictionaries.delete(id)
}

#[tauri::command]
pub(crate) fn key_status(state: State<AppState>) -> bool {
    state.secrets.has_api_key()
}

#[tauri::command]
pub(crate) fn save_api_key(state: State<AppState>, key: String) -> Result<(), String> {
    state.secrets.save_api_key(&key).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn clear_api_key(state: State<AppState>) -> Result<(), String> {
    state.secrets.delete_api_key().map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnvironmentView {
    checks: Vec<kiku_core::diagnostics::DependencyCheck>,
    overall: String,
}

#[tauri::command]
pub(crate) fn environment(state: State<AppState>) -> EnvironmentView {
    let settings = state.settings.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let facts = EnvironmentFacts {
        base_dir: state.base.clone(),
        ffmpeg_configured: settings.ffmpeg_path.clone(),
        output_directory: state.storage_options.resolve_output_root(),
        database_path: state.storage_options.resolve_database_path(),
        minimum_free_gb: state.minimum_free_gb,
        worker: state.worker_executable.clone(),
        model_directory: Some(state.model_directory.clone()),
        speech_required: settings.enable_speech_recognition,
        has_output_device: default_output().is_some(),
        translation_ready: settings.translation_enabled && state.secrets.has_api_key(),
    };
    let checks = check_environment(&facts, true);
    let overall = format!("{:?}", overall_status(&checks));
    EnvironmentView { checks, overall }
}

#[tauri::command]
pub(crate) fn model_status(state: State<AppState>) -> Vec<kiku_components::ModelInstallStatus> {
    vec![state.coordinator.status(&ModelCatalogEntry::small()), state.coordinator.status(&ModelCatalogEntry::medium())]
}

#[tauri::command]
pub(crate) async fn download_model(app: AppHandle, state: State<'_, AppState>, which: String) -> Result<(), String> {
    let entry = match which.as_str() {
        "medium" => ModelCatalogEntry::medium(),
        _ => ModelCatalogEntry::small(),
    };
    let cancel = CancellationToken::new();
    *state.download_cancel.lock().unwrap_or_else(|p| p.into_inner()) = cancel.clone();
    let app2 = app.clone();
    let progress = move |p: InstallProgress| {
        let _ = app2.emit("model-progress", &p);
    };
    state.coordinator.install(&entry, &progress, &cancel).await.map_err(|e| format!("{}: {e}", e.code()))
}

#[tauri::command]
pub(crate) fn cancel_download(state: State<AppState>) {
    state.download_cancel.lock().unwrap_or_else(|p| p.into_inner()).cancel();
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

#[tauri::command]
pub(crate) async fn meeting_start(app: AppHandle, state: State<'_, AppState>) -> Result<kiku_core::session::PreflightReport, String> {
    host::start(&state, &app).await
}

#[tauri::command]
pub(crate) async fn meeting_stop(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    host::stop(&state, &app).await
}

#[tauri::command]
pub(crate) fn preflight(state: State<AppState>) -> kiku_core::session::PreflightReport {
    let settings = state.settings.lock().unwrap_or_else(|p| p.into_inner()).clone();
    host::preflight(&state, &settings)
}

#[tauri::command]
pub(crate) fn show_overlay(app: AppHandle, click_through: bool) -> Result<(), String> {
    let window = app.get_webview_window("overlay").ok_or("字幕浮窗未创建。")?;
    let _ = window.set_ignore_cursor_events(click_through);
    window.show().map_err(|e| e.to_string())?;
    window.set_always_on_top(true).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn hide_overlay(app: AppHandle) -> Result<(), String> {
    app.get_webview_window("overlay").ok_or("字幕浮窗未创建。")?.hide().map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn set_click_through(app: AppHandle, enabled: bool) -> Result<(), String> {
    app.get_webview_window("overlay").ok_or("字幕浮窗未创建。")?.set_ignore_cursor_events(enabled).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn open_playback(app: AppHandle, path: String) -> Result<(), String> {
    let window = app.get_webview_window("playback").ok_or("回放窗口未创建。")?;
    window.show().map_err(|e| e.to_string())?;
    app.emit("playback", path).map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SummaryView {
    count: usize,
    start_ms: u64,
    end_ms: u64,
    can_generate: bool,
    exists: bool,
}

#[tauri::command]
pub(crate) fn summary_stats(state: State<AppState>) -> Result<SummaryView, String> {
    let live = current(&state)?;
    let stored = state.store.get_segments(live.session_id).map_err(|e| e.to_string())?;
    let (count, start, end) = kiku_ai::coordinator::load_stats(&stored);
    let session_state = state.machine.state();
    Ok(SummaryView {
        count,
        start_ms: start.as_millis() as u64,
        end_ms: end.as_millis() as u64,
        can_generate: can_generate(session_state, count),
        exists: kiku_ai::summary_exists(&live.output_directory),
    })
}

#[tauri::command]
pub(crate) async fn summary_generate(state: State<'_, AppState>, meeting_type: String, language: String, versioned: bool) -> Result<String, String> {
    let (directory, context, stored) = {
        let live = current(&state)?;
        let stored = state.store.get_segments(live.session_id).map_err(|e| e.to_string())?;
        let count = stored.iter().filter(|s| kiku_ai::coordinator::is_confirmed_original(s.segment.status)).count();
        let context = SummaryContext {
            session_id: live.session_id,
            session_directory: live.output_directory.clone(),
            source_language: "ja".into(),
            session_date: now_local(),
            state: state.machine.state(),
            final_count: count,
        };
        (live.output_directory.clone(), context, stored)
    };
    let kind = if meeting_type == "group" { MeetingType::GroupDiscussion } else { MeetingType::SinglePresenter };
    let model = state.api.read().unwrap_or_else(|p| p.into_inner()).model.clone();
    let request = kiku_ai::build_request(&context, kind, &language, &model, &stored).map_err(|e| e.to_string())?;
    let file = if versioned { summary::unique_versioned_file_name(&directory, &now_local()) } else { summary::DEFAULT_FILE_NAME.into() };
    let keys: std::sync::Arc<dyn kiku_ai::KeySource> = state.secrets.clone();
    let client = kiku_ai::ChatClient::new(state.api.clone(), keys);
    let (_doc, path) = summary::generate(&client, &SummaryOptions::default(), &request, &file, |_| {}).await.map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

#[tauri::command]
pub(crate) async fn correct_meeting(state: State<'_, AppState>) -> Result<String, String> {
    let (session_id, directory, media, language) = {
        let live = current(&state)?;
        let media = live.recording_path.clone().ok_or("这次会议没有录屏文件。")?;
        (live.session_id, live.output_directory.clone(), media, state.settings.lock().unwrap_or_else(|p| p.into_inner()).recognition_language.clone())
    };
    let model = whisper::resolve_model(Some(&state.model_directory), "medium").ok_or("本地 medium 模型未安装。")?;
    let ffmpeg = kiku_recording::resolve(None, &state.base).ffmpeg.ok_or("未找到 FFmpeg。")?;
    let mut recognizer = kiku_speech::whisper::WhisperRecognizer::new(kiku_speech::whisper::WhisperWorkerOptions {
        worker_executable: state.worker_executable.clone(),
        model_directory: Some(state.model_directory.clone()),
        shutdown_timeout: std::time::Duration::from_secs(5),
    });
    let service = kiku_speech::PostMeetingCorrection::new(kiku_speech::FfmpegMeetingAudioExtractor { ffmpeg });
    let request = kiku_speech::CorrectionRequest {
        session_id,
        media_path: media,
        output_directory: directory,
        language,
        model_path: model,
        base: kiku_speech::SpeechOptions::default(),
    };
    let result = service.run(&mut recognizer, &request, &CancellationToken::new()).await.map_err(|e| e.to_string())?;
    Ok(result.json_path.display().to_string())
}

fn current(state: &AppState) -> Result<LiveInfo, String> {
    let live = state.live.lock().unwrap_or_else(|p| p.into_inner());
    let live = live.as_ref().ok_or("没有可操作的会议。")?;
    Ok(LiveInfo { session_id: live.session_id, output_directory: live.output_directory.clone(), recording_path: live.recording_path.clone() })
}

struct LiveInfo {
    session_id: uuid::Uuid,
    output_directory: PathBuf,
    recording_path: Option<PathBuf>,
}

