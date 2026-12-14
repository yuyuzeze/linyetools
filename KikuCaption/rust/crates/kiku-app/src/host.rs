//! One meeting: preflight, then audio, captions, optional recording and storage. Stop is idempotent.

use crate::state::AppState;
use kiku_audio::devices::default_output;
use kiku_audio::mixer::{MixOptions, SessionMixer};
use kiku_components::{SILERO_VAD, SPEAKER_CAMPPLUS};
use kiku_core::time::now_local;
use kiku_core::session::{evaluate_preflight, PreflightInputs, PreflightReport, SessionCapabilities};
use kiku_core::{id_n, MeetingSession, SessionTranslationOptions, TranscriptSegment, TranscriptStatus};
use kiku_recording::{CaptureTargetType, RecordingAudio, RecordingOptions, ScreenRecorder};
use kiku_speech::CaptionEvent;
use kiku_storage::build_session_directory;
use crate::views::{CaptionView, MeetingView};
use kiku_core::StoredSession;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

pub struct Live {
    mixer: Option<SessionMixer>,
    captions: Option<kiku_speech::RunningCaptions>,
    recorder: Option<ScreenRecorder>,
    events: Option<JoinHandle<()>>,
    pub session_id: Uuid,
    /// Read by the caption task for every final line; the home-page toggle flips it live.
    pub translate: Arc<AtomicBool>,
    /// Run the post-meeting correction when this meeting stops (fixed at start).
    auto_correct: bool,
    /// Keeps the meeting's models leased until stop finishes.
    _speech: Option<crate::state::SpeechGuard>,
}

/// Per-meeting choices from the start dialog; persisted so the next meeting starts the same way.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOptions {
    pub recognition_language: Option<String>,
    pub translation_enabled: Option<bool>,
    pub capture_type: Option<String>,
    pub capture_target: Option<String>,
    pub record_system_audio: Option<bool>,
    pub record_microphone: Option<bool>,
    pub microphone_device_id: Option<String>,
}

impl StartOptions {
    fn apply(&self, s: &mut kiku_config::UserSettings) {
        if let Some(v) = self.recognition_language.as_ref().filter(|v| !v.trim().is_empty()) {
            s.recognition_language = v.clone();
        }
        if let Some(v) = self.translation_enabled {
            s.translation_enabled = v;
        }
        if let Some(v) = self.capture_type.as_ref().filter(|v| !v.trim().is_empty()) {
            s.capture_type = v.clone();
        }
        if self.capture_type.is_some() {
            s.capture_target = self.capture_target.clone().filter(|v| !v.trim().is_empty());
        }
        if let Some(v) = self.record_system_audio {
            s.record_system_audio = v;
        }
        if let Some(v) = self.record_microphone {
            s.record_microphone = v;
        }
        if self.record_microphone.is_some() {
            s.microphone_device_id = self.microphone_device_id.clone().filter(|v| !v.trim().is_empty());
        }
    }
}

pub async fn start(state: &AppState, app: &AppHandle, options: Option<StartOptions>) -> Result<PreflightReport, String> {
    if !state.machine.can_start() {
        return Err("已有会议在进行。".into());
    }
    // The live pipeline needs the CPU more than a background correction does.
    crate::correction::cancel(state);
    if let Some(options) = options {
        let mut settings = state.settings();
        options.apply(&mut settings);
        state.store_settings(settings)?;
    }
    state.machine.begin_preflight();
    let settings = state.settings();
    let report = preflight(state, &settings);
    if report.has_blocking() {
        state.machine.try_transition(kiku_core::SessionState::Idle);
        let _ = app.emit("preflight", &report);
        return Ok(report);
    }
    let recording = report.recording_available;
    let speech = settings.enable_speech_recognition;
    let caps = SessionCapabilities::compute(recording, speech, report.translation_available, settings.auto_correct_after_meeting)
        .with_speaker_labels(report.speaker_labels_available);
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
    let brought_up = bring_up(state, app, caps, &language, session_id, recording_path.clone()).await;
    match brought_up {
        Ok(live) => {
            *state.live.lock().unwrap_or_else(|p| p.into_inner()) = Some(live);
            state.machine.try_transition(kiku_core::SessionState::Running);
            let stored = StoredSession { session, state: "Running".into(), segment_count: 0 };
            let _ = app.emit("meeting", MeetingView::from_stored(&stored, true));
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
    recording_path: Option<PathBuf>,
) -> Result<Live, String> {
    let settings = state.settings();
    let mut mixer = None;
    let mut captions = None;
    let mut recorder = None;
    let mut events = None;
    let mut speech_guard = None;
    let translate = Arc::new(AtomicBool::new(caps.translation_enabled));

    if caps.speech_recognition_enabled {
        speech_guard = Some(state.meeting_guard());
        let engine = state.caption_engine().await?;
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
        let session = engine.start(speech_rx, language, tx).await.map_err(|e| e.to_string())?;
        captions = Some(session);
        events = Some(spawn_events(state, app.clone(), rx, session_id, language.to_string(), translate.clone()));
    } else if let Some(path) = recording_path.clone() {
        recorder = Some(start_recorder(&state.base, &settings, path, RecordingAudio::OwnLoopback).await?);
    }

    Ok(Live {
        mixer,
        captions,
        recorder,
        events,
        session_id,
        translate,
        auto_correct: caps.post_meeting_correction_enabled,
        _speech: speech_guard,
    })
}

fn spawn_events(
    state: &AppState,
    app: AppHandle,
    mut rx: mpsc::UnboundedReceiver<CaptionEvent>,
    session_id: Uuid,
    language: String,
    translate: Arc<AtomicBool>,
) -> JoinHandle<()> {
    let store_session = translation_options(state, &language, true);
    let storage = state.storage.clone();
    let queue = state.translation.clone();
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                CaptionEvent::Partial { partial_text, stable_text } => {
                    // API mode sends both empty: "someone is speaking / being transcribed", not text.
                    let text = if stable_text.is_empty() { partial_text } else { format!("{stable_text}{partial_text}") };
                    let _ = app.emit(
                        "caption",
                        &CaptionView {
                            kind: "partial",
                            text,
                            segment_id: None,
                            start_ms: 0,
                            end_ms: 0,
                            created_at: None,
                            translating: false,
                            speaker: None,
                        },
                    );
                }
                CaptionEvent::Final { text, start, end, speaker, .. } => {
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
                        speaker: speaker.clone(),
                        created_at: now_local(),
                    };
                    let saved = storage.record_final(segment.clone());
                    if let Err(e) = &saved {
                        tracing::warn!(error = %e, "caption was not saved");
                    }
                    // The line first, so the queue's `Pending` event finds it in the UI.
                    let _ = app.emit(
                        "caption",
                        &CaptionView {
                            kind: "final",
                            text,
                            segment_id: Some(id_n(&segment.id)),
                            start_ms: millis(start),
                            end_ms: millis(end),
                            created_at: Some(kiku_core::time::to_iso(&segment.created_at)),
                            translating: false,
                            speaker,
                        },
                    );
                    if saved.is_ok()
                        && translate.load(Ordering::Relaxed)
                        && let Some(queue) = &queue
                    {
                        queue.enqueue(&segment, &store_session);
                    }
                }
                CaptionEvent::SegmentFailed { start, end, code, message } => {
                    // Non-fatal: the pipeline keeps going. `session-fault` is the toast channel.
                    tracing::warn!(
                        code = %code,
                        start_ms = start.as_millis() as u64,
                        end_ms = end.as_millis() as u64,
                        %message,
                        "caption segment failed"
                    );
                    let _ = app.emit("session-fault", format!("有一段语音识别失败（{code}），已跳过。"));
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
        prompt_version: kiku_ai::prompt_version_for(language, &api.target_language),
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
        state.storage.stop_session(now_local());
        let mut correcting = false;
        if let Ok(Some(stored)) = state.store.get_session(live.session_id) {
            let _ = app.emit("meeting", MeetingView::from_stored(&stored, false));
            let has_recording = stored.session.recording_path.as_deref().is_some_and(|p| std::path::Path::new(p).is_file());
            correcting = live.auto_correct && has_recording;
            if correcting {
                crate::correction::spawn(app, live.session_id);
            }
        }
        drop(live);
        // Correction is about to load the same model. Warm it again when that task ends.
        if !correcting {
            state.schedule_prewarm();
        }
    } else {
        state.storage.stop_session(now_local());
        state.schedule_prewarm();
    }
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
    let sqlite_ok = state.store.initialize().is_ok();
    let writable = std::fs::create_dir_all(&root).is_ok();
    let api = state.api.read().unwrap_or_else(|p| p.into_inner());
    let key_ok = state.secrets.has_api_key();
    let asr_endpoint = state.asr_endpoint();
    evaluate_preflight(&PreflightInputs {
        speech_recognition_requested: settings.enable_speech_recognition,
        caption_mode: settings.caption_mode,
        sherpa_runtime_ok: state.runtime_present(),
        local_model_ok: state.model_installed(&settings.local_asr_model),
        vad_model_ok: state.model_installed(SILERO_VAD),
        asr_api_config_ok: crate::state::asr_config_ok(&asr_endpoint, &settings.asr_api_model),
        asr_api_key_readable: crate::state::asr_key_ok(&settings.asr_api_auth_mode, state.asr_key_stored_readable()),
        speaker_labels_requested: settings.speaker_labels,
        speaker_model_ok: state.model_installed(SPEAKER_CAMPPLUS),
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

/// Turns translation on or off for the running meeting (the queue skips a disabled session).
pub fn set_live_translation(state: &AppState, enabled: bool) -> Result<(), String> {
    let mut live = state.live.lock().unwrap_or_else(|p| p.into_inner());
    let live = live.as_mut().ok_or("没有进行中的会议。")?;
    let queue = state.translation.as_ref().ok_or("翻译队列不可用。")?;
    queue.set_session_enabled(live.session_id, enabled);
    live.translate.store(enabled, Ordering::Relaxed);
    Ok(())
}

pub fn live_session_id(state: &AppState) -> Option<Uuid> {
    state.live.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|l| l.session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiku_config::UserSettings;

    fn options(json: &str) -> StartOptions {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn start_options_override_only_what_the_dialog_sent() {
        let mut s = UserSettings { recognition_language: "ja".into(), record_system_audio: true, ..UserSettings::default() };
        s.microphone_device_id = Some("mic-1".into());
        options(r#"{"recognitionLanguage":"zh","translationEnabled":true}"#).apply(&mut s);
        assert_eq!(s.recognition_language, "zh");
        assert!(s.translation_enabled);
        assert!(s.record_system_audio);
        assert_eq!(s.microphone_device_id.as_deref(), Some("mic-1"));
    }

    #[test]
    fn blank_values_do_not_clear_the_language_or_keep_stale_targets() {
        let mut s = UserSettings { recognition_language: "ja".into(), ..UserSettings::default() };
        s.capture_target = Some("old window".into());
        s.microphone_device_id = Some("mic-1".into());
        options(r#"{"recognitionLanguage":" ","captureType":"screen","captureTarget":"","recordMicrophone":true,"microphoneDeviceId":""}"#)
            .apply(&mut s);
        assert_eq!(s.recognition_language, "ja");
        assert_eq!(s.capture_type, "screen");
        assert_eq!(s.capture_target, None);
        assert!(s.record_microphone);
        // An empty id means "default device".
        assert_eq!(s.microphone_device_id, None);
    }
}
