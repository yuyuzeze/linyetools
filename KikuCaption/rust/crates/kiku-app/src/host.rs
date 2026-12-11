//! One meeting: preflight, then audio, captions, optional recording and storage. Stop is idempotent.

use crate::state::AppState;
use kiku_audio::devices::default_output;
use kiku_audio::mixer::{MixOptions, SessionMixer};
use kiku_core::time::now_local;
use kiku_core::session::{evaluate_preflight, PreflightInputs, PreflightReport, SessionCapabilities};
use kiku_core::{id_n, MeetingSession, SessionTranslationOptions, TranscriptSegment, TranscriptStatus};
use kiku_recording::{CaptureTargetType, RecordingAudio, RecordingOptions, ScreenRecorder};
use kiku_speech::CaptionEvent;
use kiku_storage::build_session_directory;
use serde::Serialize;
use std::path::PathBuf;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

pub struct Live {
    mixer: Option<SessionMixer>,
    captions: Option<kiku_speech::pipeline::CaptionSession>,
    recorder: Option<ScreenRecorder>,
    events: Option<JoinHandle<()>>,
    pub session_id: Uuid,
    pub output_directory: PathBuf,
    pub recording_path: Option<PathBuf>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CaptionPayload {
    kind: &'static str,
    text: String,
    start_ms: u64,
    end_ms: u64,
}

pub async fn start(state: &AppState, app: &AppHandle) -> Result<PreflightReport, String> {
    if !state.machine.can_start() {
        return Err("已有会议在进行。".into());
    }
    state.machine.begin_preflight();
    let settings = state.settings.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let report = preflight(state, &settings);
    if report.has_blocking() {
        state.machine.try_transition(kiku_core::SessionState::Idle);
        let _ = app.emit("preflight", &report);
        return Ok(report);
    }
    let recording = report.recording_available;
    let speech = settings.enable_speech_recognition;
    let caps = SessionCapabilities::compute(recording, speech, report.translation_available, settings.auto_correct_after_meeting);
    if caps.produces_nothing() {
        state.machine.try_transition(kiku_core::SessionState::Idle);
        return Err("当前设置既不录制也不识别语音，无法开始会议。".into());
    }
    if !state.machine.try_transition(kiku_core::SessionState::Starting) {
        return Err("无法进入启动状态。".into());
    }

    let session_id = Uuid::new_v4();
    let mut session = MeetingSession {
        id: session_id,
        started_at: now_local(),
        ended_at: None,
        recognition_language: settings.recognition_language.clone(),
        output_directory: String::new(),
        recording_path: None,
        translation_enabled: Some(caps.translation_enabled),
        translation_source: Some(settings.recognition_language.clone()),
        translation_target: Some(settings.translation_target_language.clone()),
        translation_model: Some(state.api.read().unwrap_or_else(|p| p.into_inner()).model.clone()),
    };
    let root = state.storage_options.resolve_output_root();
    let directory = build_session_directory(&root, &session).map_err(|e| e.to_string())?;
    session.output_directory = directory.display().to_string();
    let recording_path = recording.then(|| directory.join("meeting.mp4"));
    session.recording_path = recording_path.as_ref().map(|p| p.display().to_string());
    if let Err(e) = state.storage.start_session(&session, |_| {}) {
        state.machine.try_transition(kiku_core::SessionState::Faulted);
        state.machine.try_transition(kiku_core::SessionState::Idle);
        return Err(e.to_string());
    }

    let language = settings.recognition_language.clone();
    let brought_up = bring_up(state, app, caps, &language, session_id, directory.clone(), recording_path.clone()).await;
    match brought_up {
        Ok(live) => {
            *state.live.lock().unwrap_or_else(|p| p.into_inner()) = Some(live);
            state.machine.try_transition(kiku_core::SessionState::Running);
            let _ = app.emit("session", state.machine.state().as_str());
            Ok(report)
        }
        Err(error) => {
            state.storage.stop_session(now_local());
            state.machine.try_transition(kiku_core::SessionState::Faulted);
            state.machine.try_transition(kiku_core::SessionState::Idle);
            Err(error)
        }
    }
}

async fn bring_up(
    state: &AppState,
    app: &AppHandle,
    caps: SessionCapabilities,
    language: &str,
    session_id: Uuid,
    directory: PathBuf,
    recording_path: Option<PathBuf>,
) -> Result<Live, String> {
    let settings = state.settings.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let mut mixer = None;
    let mut captions = None;
    let mut recorder = None;
    let mut events = None;

    if caps.speech_recognition_enabled {
        let consumers = if caps.recording_enabled { 2 } else { 1 };
        let options = MixOptions {
            record_system_audio: settings.record_system_audio,
            record_microphone: settings.record_microphone,
            microphone_device_id: settings.microphone_device_id.clone(),
        };
        let (started, mut receivers) = SessionMixer::start(&options, consumers, 20).map_err(|e| e.to_string())?;
        mixer = Some(started);
        let speech_rx = receivers.remove(0);
        if caps.recording_enabled
            && let (Some(rx), Some(path)) = (receivers.pop(), recording_path.clone())
        {
            recorder = Some(start_recorder(&state.base, &settings, path, RecordingAudio::Mixed(rx)).await?);
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let session = state.pipeline.start(speech_rx, language, tx).await.map_err(|e| e.to_string())?;
        captions = Some(session);
        events = Some(spawn_events(state, app.clone(), rx, session_id, language.to_string(), caps.translation_enabled));
    } else if let Some(path) = recording_path.clone() {
        recorder = Some(start_recorder(&state.base, &settings, path, RecordingAudio::OwnLoopback).await?);
    }

    Ok(Live { mixer, captions, recorder, events, session_id, output_directory: directory, recording_path })
}

fn spawn_events(
    state: &AppState,
    app: AppHandle,
    mut rx: mpsc::UnboundedReceiver<CaptionEvent>,
    session_id: Uuid,
    language: String,
    translate: bool,
) -> JoinHandle<()> {
    let store_session = translation_options(state, &language, translate);
    let storage = state.storage.clone();
    let queue = state.translation.clone();
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                CaptionEvent::Partial { partial_text, stable_text } => {
                    let text = if stable_text.is_empty() { partial_text } else { format!("{stable_text}{partial_text}") };
                    let _ = app.emit("caption", &CaptionPayload { kind: "partial", text, start_ms: 0, end_ms: 0 });
                }
                CaptionEvent::Final { text, start, end, .. } => {
                    let segment = TranscriptSegment {
                        id: Uuid::new_v4(),
                        session_id,
                        start,
                        end,
                        language: language.clone(),
                        text: text.clone(),
                        translation: None,
                        status: TranscriptStatus::Final,
                        confidence: None,
                        created_at: now_local(),
                    };
                    if let Err(e) = storage.record_final(segment.clone()) {
                        tracing::warn!(error = %e, "caption was not saved");
                    } else if translate
                        && let Some(queue) = &queue
                    {
                        queue.enqueue(&segment, &store_session);
                    }
                    let _ = app.emit(
                        "caption",
                        &CaptionPayload { kind: "final", text, start_ms: millis(start), end_ms: millis(end) },
                    );
                }
                CaptionEvent::Faulted { message } => {
                    let _ = app.emit("session-fault", message);
                }
                CaptionEvent::State(_) => {}
            }
        }
    })
}

fn translation_options(state: &AppState, language: &str, enabled: bool) -> SessionTranslationOptions {
    let api = state.api.read().unwrap_or_else(|p| p.into_inner());
    SessionTranslationOptions {
        source_language: language.into(),
        target_language: api.target_language.clone(),
        enabled,
        model: api.model.clone(),
        prompt_version: 1,
    }
}

async fn start_recorder(base: &std::path::Path, settings: &kiku_config::UserSettings, path: PathBuf, audio: RecordingAudio) -> Result<ScreenRecorder, String> {
    let ffmpeg = kiku_recording::resolve(settings.ffmpeg_path.as_deref(), base).ffmpeg.ok_or_else(|| "未找到 FFmpeg。".to_string())?;
    let capture_type = if settings.capture_type.eq_ignore_ascii_case("window") { CaptureTargetType::Window } else { CaptureTargetType::Screen };
    let mut options = RecordingOptions::new(capture_type, path, ffmpeg.clone());
    options.target_title = settings.capture_target.clone();
    options.frame_rate = settings.frame_rate.max(1) as u32;
    options.encoder = kiku_recording::probe::probe_capabilities(&ffmpeg).preferred_encoder().into();
    tokio::task::spawn_blocking(move || ScreenRecorder::start(options, audio)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
}

pub async fn stop(state: &AppState, app: &AppHandle) -> Result<(), String> {
    if !state.machine.request_stop() && state.live.lock().unwrap_or_else(|p| p.into_inner()).is_none() {
        return Ok(());
    }
    let live = state.live.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(mut live) = live {
        if let Some(captions) = live.captions.take() {
            captions.stop().await;
        }
        if let Some(events) = live.events.take() {
            let _ = events.await;
        }
        if let Some(mixer) = live.mixer.take() {
            mixer.stop();
        }
        if let Some(recorder) = live.recorder.take() {
            let _ = tokio::task::spawn_blocking(move || recorder.stop()).await;
        }
        let _ = (live.session_id, live.output_directory, live.recording_path);
    }
    state.storage.stop_session(now_local());
    state.machine.try_transition(kiku_core::SessionState::Completed);
    state.machine.try_transition(kiku_core::SessionState::Idle);
    let _ = app.emit("session", state.machine.state().as_str());
    Ok(())
}

pub fn preflight(state: &AppState, settings: &kiku_config::UserSettings) -> PreflightReport {
    let root = state.storage_options.resolve_output_root();
    let ffmpeg = kiku_recording::resolve(settings.ffmpeg_path.as_deref(), &state.base);
    let window = settings.capture_type.eq_ignore_ascii_case("window");
    let target_ok = !window || settings.capture_target.as_deref().is_some_and(kiku_recording::windows::window_exists);
    let worker_ok = state.worker_executable.as_ref().is_some_and(|p| p.is_file());
    let model_ok = kiku_speech::whisper::resolve_model(Some(&state.model_directory), "small").is_some();
    let sqlite_ok = state.store.initialize().is_ok();
    let writable = std::fs::create_dir_all(&root).is_ok();
    let api = state.api.read().unwrap_or_else(|p| p.into_inner());
    let key_ok = state.secrets.has_api_key();
    evaluate_preflight(&PreflightInputs {
        speech_recognition_requested: settings.enable_speech_recognition,
        dotnet_ok: true,
        speech_worker_ok: worker_ok,
        model_ok,
        sqlite_ok,
        wasapi_device_ok: default_output().is_some(),
        output_writable: writable,
        disk_ok: kiku_storage::has_at_least_gb(&root, state.minimum_free_gb),
        free_disk_gb: kiku_storage::free_gb(&root),
        required_disk_gb: state.minimum_free_gb,
        ffmpeg_ok: ffmpeg.ffmpeg.as_ref().is_some_and(|p| p.is_file()),
        ffprobe_ok: ffmpeg.ffprobe.as_ref().is_some_and(|p| p.is_file()),
        encoder_ok: true,
        capture_target_ok: target_ok,
        translation_enabled: settings.translation_enabled,
        translation_config_ok: api.endpoint.starts_with("https://") && !api.model.trim().is_empty(),
        dpapi_key_readable: key_ok,
    })
}

fn millis(value: Duration) -> u64 {
    value.as_millis() as u64
}

pub fn session_label(state: &AppState) -> String {
    let live = state.live.lock().unwrap_or_else(|p| p.into_inner());
    match live.as_ref() {
        Some(live) => format!("{} {}", state.machine.state().as_str(), id_n(&live.session_id)),
        None => state.machine.state().as_str().into(),
    }
}
