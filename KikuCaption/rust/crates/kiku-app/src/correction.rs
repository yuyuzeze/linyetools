//! Post-meeting correction: re-transcribes a finished meeting's recording with the local medium
//! model. One run at a time; a new live meeting or app exit cancels it (the live pipeline has
//! priority over CPU and the speech worker).

use crate::state::AppState;
use kiku_speech::whisper;
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn emit(app: &AppHandle, session_id: Uuid, state: &str, error: &str) {
    let _ = app.emit("correction", json!({ "sessionId": session_id.to_string(), "state": state, "error": error }));
}

/// The meeting being corrected, if any.
pub fn running(state: &AppState) -> Option<Uuid> {
    state.correction.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|(id, _)| *id)
}

pub fn cancel(state: &AppState) {
    if let Some((_, token)) = state.correction.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        token.cancel();
    }
}

/// Starts a correction in the background (the result arrives as `correction` events).
pub fn spawn(app: &AppHandle, session_id: Uuid) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let _ = run(&state, &app, session_id).await;
    });
}

/// Runs a correction and returns the corrected JSON path.
pub async fn run(state: &AppState, app: &AppHandle, session_id: Uuid) -> Result<String, String> {
    let token = CancellationToken::new();
    {
        let mut slot = state.correction.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_some() {
            return Err("已有校正任务在进行。".into());
        }
        *slot = Some((session_id, token.clone()));
    }
    emit(app, session_id, "running", "");
    let result = correct(state, session_id, &token).await;
    *state.correction.lock().unwrap_or_else(|p| p.into_inner()) = None;
    match &result {
        Ok(_) => emit(app, session_id, "done", ""),
        Err(_) if token.is_cancelled() => emit(app, session_id, "cancelled", ""),
        Err(e) => {
            tracing::warn!("post-meeting correction failed for {session_id}: {e}");
            emit(app, session_id, "failed", e);
        }
    }
    result
}

async fn correct(state: &AppState, session_id: Uuid, token: &CancellationToken) -> Result<String, String> {
    let stored = state
        .store
        .get_session(session_id)
        .map_err(|e| e.to_string())?
        .ok_or("找不到这次会议。")?;
    if crate::host::live_session_id(state) == Some(session_id) {
        return Err("会议结束后才能校正。".into());
    }
    let media = stored
        .session
        .recording_path
        .clone()
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or("这次会议没有录屏文件。")?;
    let model = whisper::resolve_model(Some(&state.model_directory), "medium").ok_or("本地 medium 模型未安装。")?;
    let ffmpeg = kiku_recording::resolve(state.settings().ffmpeg_path.as_deref(), &state.base)
        .ffmpeg
        .ok_or("未找到 FFmpeg。")?;
    let mut recognizer = whisper::WhisperRecognizer::new(whisper::WhisperWorkerOptions {
        worker_executable: state.worker_executable.clone(),
        model_directory: Some(state.model_directory.clone()),
        shutdown_timeout: std::time::Duration::from_secs(5),
    });
    let service = kiku_speech::PostMeetingCorrection::new(kiku_speech::FfmpegMeetingAudioExtractor { ffmpeg });
    let request = kiku_speech::CorrectionRequest {
        session_id,
        media_path: media,
        output_directory: stored.session.output_directory.clone().into(),
        language: stored.session.recognition_language.clone(),
        model_path: model,
        base: kiku_speech::SpeechOptions::default(),
    };
    let result = service.run(&mut recognizer, &request, token).await;
    Ok(result.map_err(|e| e.to_string())?.json_path.display().to_string())
}
