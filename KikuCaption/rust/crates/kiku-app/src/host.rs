//! One meeting: preflight, then audio, captions, optional recording and storage. Stop is idempotent.

use crate::state::AppState;
use crate::views::{CaptionView, MeetingView};
use kiku_audio::devices::default_output;
use kiku_audio::mixer::{MixOptions, SessionMixer};
use kiku_components::{SILERO_VAD, SPEAKER_CAMPPLUS};
use kiku_core::StoredSession;
use kiku_core::session::{
    PreflightInputs, PreflightReport, SessionCapabilities, evaluate_preflight,
};
use kiku_core::time::now_local;
use kiku_core::{
    MeetingSession, SessionTranslationOptions, TranscriptSegment, TranscriptStatus, id_n,
};
use kiku_recording::{CaptureTargetType, RecordingAudio, RecordingOptions, ScreenRecorder};
use kiku_speech::CaptionEvent;
use kiku_storage::build_session_directory;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
    /// When audio capture began: caption times are relative to it.
    pub started_at: std::time::Instant,
    /// Read by the caption task for every final line; the home-page toggle flips it live.
    pub translate: Arc<AtomicBool>,
    /// Keeps the meeting's models leased until stop finishes.
    _speech: Option<crate::state::SpeechGuard>,
    /// Recognition language of this meeting (the language the other side is speaking).
    pub language: String,
    /// Present only when this meeting may remember voices. Stop waits for it after captions end.
    voice_task: Option<JoinHandle<()>>,
    /// Shared with [`AppState::voices`] so a rename during or just after the meeting can enroll.
    voices: Option<Arc<crate::voice_memory::MeetingVoices>>,
}

/// Per-meeting choices from the start dialog; persisted so the next meeting starts the same way.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOptions {
    pub recognition_language: Option<String>,
    /// Local caption language (`ja` / `en` / `zh`).
    pub local_recognition_language: Option<String>,
    pub translation_enabled: Option<bool>,
    pub capture_type: Option<String>,
    pub capture_target: Option<String>,
    pub record_system_audio: Option<bool>,
    pub record_microphone: Option<bool>,
    pub microphone_device_id: Option<String>,
    /// `single` (one presenter) or `group` (discussion); the minutes use it.
    pub meeting_type: Option<String>,
    /// 会前资料: the ticked terms of this meeting. Deliberately NOT persisted to the settings: they
    /// are temporary and belong to this meeting's folder only.
    pub materials: Option<Vec<crate::materials::MaterialInput>>,
}

impl StartOptions {
    fn apply(&self, s: &mut kiku_config::UserSettings) {
        if let Some(v) = self
            .recognition_language
            .as_ref()
            .filter(|v| !v.trim().is_empty())
        {
            s.recognition_language = v.clone();
        }
        if let Some(v) = self
            .local_recognition_language
            .as_ref()
            .filter(|v| !v.trim().is_empty())
        {
            s.local_recognition_language = kiku_core::local_language(v).into();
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
        if let Some(v) = self.meeting_type.as_ref().filter(|v| !v.trim().is_empty()) {
            s.meeting_type = kiku_storage::meta::normalize_meeting_type(v);
        }
        if self.record_microphone.is_some() {
            s.microphone_device_id = self
                .microphone_device_id
                .clone()
                .filter(|v| !v.trim().is_empty());
        }
    }
}

pub async fn start(
    state: &AppState,
    app: &AppHandle,
    options: Option<StartOptions>,
) -> Result<PreflightReport, String> {
    if !state.machine.can_start() {
        return Err("已有会议在进行。".into());
    }
    let material_items = options.as_ref().and_then(|o| o.materials.clone()).unwrap_or_default();
    if let Some(options) = options {
        let mut settings = state.settings();
        options.apply(&mut settings);
        state.store_settings(settings)?;
    }
    state.machine.begin_preflight();
    publish_session(state, app);
    let settings = state.settings();
    let report = preflight(state, &settings);
    if report.has_blocking() {
        state.machine.try_transition(kiku_core::SessionState::Idle);
        publish_session(state, app);
        let _ = app.emit("preflight", &report);
        return Ok(report);
    }
    let recording = report.recording_available;
    let speech = settings.enable_speech_recognition;
    let caps = SessionCapabilities::compute(recording, speech, report.translation_available)
        .with_speaker_labels(report.speaker_labels_available);
    if caps.produces_nothing() {
        state.machine.try_transition(kiku_core::SessionState::Idle);
        publish_session(state, app);
        return Err("当前设置既不录制也不识别语音，无法开始会议。".into());
    }
    if !state
        .machine
        .try_transition(kiku_core::SessionState::Starting)
    {
        publish_session(state, app);
        return Err("无法进入启动状态。".into());
    }
    publish_session(state, app);

    let session_id = Uuid::new_v4();
    let language = kiku_core::effective_recognition_language(
        settings.caption_mode,
        &settings.recognition_language,
        &settings.local_recognition_language,
    );
    let target = kiku_core::ui_target_language(&settings.ui_language).to_string();
    let mut session = MeetingSession {
        id: session_id,
        started_at: now_local(),
        ended_at: None,
        recognition_language: language.clone(),
        output_directory: String::new(),
        recording_path: None,
        translation_enabled: Some(caps.translation_enabled),
        translation_source: Some(language.clone()),
        translation_target: Some(target),
        translation_model: Some(
            state
                .api
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .model
                .clone(),
        ),
    };
    let root = state.storage_options.resolve_output_root();
    let directory = build_session_directory(&root, &session).map_err(|e| e.to_string())?;
    session.output_directory = directory.display().to_string();
    let recording_path = recording.then(|| directory.join("meeting.mp4"));
    session.recording_path = recording_path.as_ref().map(|p| p.display().to_string());
    if let Err(e) = state.storage.start_session(&session, |_| {}) {
        state
            .machine
            .try_transition(kiku_core::SessionState::Faulted);
        state.machine.try_transition(kiku_core::SessionState::Idle);
        publish_session(state, app);
        return Err(e.to_string());
    }
    if let Err(e) = kiku_storage::meta::save_meeting_type(&directory, &settings.meeting_type) {
        tracing::warn!(error = %e, "meeting type was not saved");
    }
    // 会前资料: the ticked terms become this meeting's temporary dictionary. Items marked
    // 「同时存入词典」 also go into the user's dictionary (and stay there).
    let meeting_terms = crate::materials::prepare(state, &material_items, &language);
    if !meeting_terms.is_empty()
        && let Err(e) = kiku_storage::materials::save_terms(&directory, &meeting_terms)
    {
        tracing::warn!(error = %e, "meeting terms were not saved");
    }

    let brought_up = bring_up(
        state,
        app,
        caps,
        &language,
        session_id,
        &directory,
        recording_path.clone(),
        &meeting_terms,
    )
    .await;
    match brought_up {
        Ok(live) => {
            if let Some(voices) = live.voices.clone() {
                *state.voices.lock().unwrap_or_else(|p| p.into_inner()) = Some(voices);
            }
            *state.live.lock().unwrap_or_else(|p| p.into_inner()) = Some(live);
            state
                .machine
                .try_transition(kiku_core::SessionState::Running);
            let stored = StoredSession {
                session,
                state: "Running".into(),
                segment_count: 0,
            };
            let _ = app.emit("meeting", MeetingView::from_stored(&stored, true));
            publish_session(state, app);
            if caps.speech_recognition_enabled {
                crate::minutes::start_rolling(app, session_id);
            }
            Ok(report)
        }
        Err(error) => {
            state.storage.stop_session(now_local());
            state
                .machine
                .try_transition(kiku_core::SessionState::Faulted);
            state.machine.try_transition(kiku_core::SessionState::Idle);
            publish_session(state, app);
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
    directory: &std::path::Path,
    recording_path: Option<PathBuf>,
    meeting_terms: &[kiku_core::materials::MeetingTerm],
) -> Result<Live, String> {
    let settings = state.settings();
    let mut mixer = None;
    let mut captions = None;
    let mut recorder = None;
    let mut events = None;
    let mut speech_guard = None;
    let mut voice_task = None;
    let mut kept_voices = None;
    let translate = Arc::new(AtomicBool::new(caps.translation_enabled));
    let started_at = std::time::Instant::now();

    if caps.speech_recognition_enabled {
        speech_guard = Some(state.meeting_guard());
        let meeting_type = kiku_storage::meta::load_meeting_type(directory);
        let voices = Arc::new(crate::voice_memory::MeetingVoices::open(
            session_id,
            directory.to_path_buf(),
            settings.remember_speaker_voices,
            settings.speaker_labels && caps.speaker_labels_enabled,
            &meeting_type,
            kiku_config::VoiceprintStore::new(kiku_config::VoiceprintStore::default_path()),
        ));
        let (notify, voice_rx) = match voices.listener() {
            Some((notify, rx)) => (Some(notify), Some(rx)),
            None => (None, None),
        };
        let engine = state.caption_engine_with(meeting_terms, notify).await?;
        let consumers = if caps.recording_enabled { 2 } else { 1 };
        let options = MixOptions {
            record_system_audio: settings.record_system_audio,
            record_microphone: settings.record_microphone,
            microphone_device_id: settings.microphone_device_id.clone(),
        };
        let (started, mut receivers) =
            SessionMixer::start(&options, consumers, 20).map_err(|e| e.to_string())?;
        mixer = Some(started);
        let speech_rx = receivers.remove(0);
        if caps.recording_enabled
            && let (Some(rx), Some(path)) = (receivers.pop(), recording_path.clone())
        {
            recorder = Some(
                start_recorder(&state.base, &settings, path, RecordingAudio::Mixed(rx)).await?,
            );
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let session = engine
            .start(speech_rx, language, tx)
            .await
            .map_err(|e| e.to_string())?;
        captions = Some(session);
        events = Some(spawn_events(
            state,
            app.clone(),
            rx,
            session_id,
            translate.clone(),
        ));
        if let Some(mut voice_rx) = voice_rx {
            let app = app.clone();
            let voices = Arc::clone(&voices);
            voice_task = Some(tokio::spawn(async move {
                while let Some(label) = voice_rx.recv().await {
                    voices.on_cluster(&app, &label);
                }
            }));
        }
        if voices.active() {
            kept_voices = Some(voices);
        }
    } else if let Some(path) = recording_path.clone() {
        recorder =
            Some(start_recorder(&state.base, &settings, path, RecordingAudio::OwnLoopback).await?);
    }

    Ok(Live {
        mixer,
        captions,
        recorder,
        events,
        session_id,
        started_at,
        translate,
        _speech: speech_guard,
        language: language.to_string(),
        voice_task,
        voices: kept_voices,
    })
}

fn spawn_events(
    state: &AppState,
    app: AppHandle,
    mut rx: mpsc::UnboundedReceiver<CaptionEvent>,
    session_id: Uuid,
    translate: Arc<AtomicBool>,
) -> JoinHandle<()> {
    let storage = state.storage.clone();
    let queue = state.translation.clone();
    let settings = Arc::clone(&state.settings);
    let api = state.api.clone();
    tokio::spawn(async move {
        // The last line saved: (id, end, text), for joining a fragment to it.
        let mut last: Option<(Uuid, Duration, String)> = None;
        while let Some(event) = rx.recv().await {
            match event {
                CaptionEvent::Partial {
                    partial_text,
                    stable_text,
                } => {
                    // API mode sends both empty: "someone is speaking / being transcribed", not text.
                    let text = if stable_text.is_empty() {
                        partial_text
                    } else {
                        format!("{stable_text}{partial_text}")
                    };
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
                CaptionEvent::Final {
                    text,
                    start,
                    end,
                    speaker,
                    language,
                    ..
                } => {
                    let language = if language.trim().is_empty() {
                        "und".into()
                    } else {
                        language
                    };
                    // A few characters right after a cut finish the line before (思いま / す): that
                    // line grows instead of a new one appearing. Its translation stays as it is.
                    if let Some((prev_id, prev_end, prev_text)) = &mut last
                        && let Some(joined) = kiku_core::fragment::join_fragment(prev_text, *prev_end, &text, start)
                    {
                        match storage.extend_final(*prev_id, &joined, end) {
                            Ok(()) => {
                                let _ = app.emit(
                                    "caption",
                                    &CaptionView {
                                        kind: "extend",
                                        text: joined.clone(),
                                        segment_id: Some(id_n(prev_id)),
                                        start_ms: 0,
                                        end_ms: millis(end),
                                        created_at: None,
                                        translating: false,
                                        speaker: None,
                                    },
                                );
                                *prev_end = end;
                                *prev_text = joined;
                                continue;
                            }
                            Err(e) => tracing::warn!(error = %e, "fragment was not joined; saved as its own line"),
                        }
                    }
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
                    last = saved.is_ok().then(|| (segment.id, end, segment.text.clone()));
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
                        let ui = settings
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .ui_language
                            .clone();
                        let target = kiku_core::ui_target_language(&ui);
                        let model = api.read().unwrap_or_else(|p| p.into_inner()).model.clone();
                        let options = SessionTranslationOptions {
                            source_language: language.clone(),
                            target_language: target.to_string(),
                            enabled: true,
                            model,
                            prompt_version: kiku_ai::prompt_version_for(&language, target),
                        };
                        queue.enqueue(&segment, &options);
                    }
                }
                CaptionEvent::SegmentFailed {
                    start,
                    end,
                    code,
                    message,
                } => {
                    // Non-fatal: the pipeline keeps going. `session-fault` is the toast channel.
                    tracing::warn!(
                        code = %code,
                        start_ms = start.as_millis() as u64,
                        end_ms = end.as_millis() as u64,
                        %message,
                        "caption segment failed"
                    );
                    let _ = app.emit(
                        "session-fault",
                        format!("有一段语音识别失败（{code}），已跳过。"),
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

async fn start_recorder(
    base: &std::path::Path,
    settings: &kiku_config::UserSettings,
    path: PathBuf,
    audio: RecordingAudio,
) -> Result<ScreenRecorder, String> {
    // macOS records with ScreenCaptureKit + AVAssetWriter: no FFmpeg, no encoder probe.
    let ffmpeg = if kiku_recording::USES_SYSTEM_RECORDER {
        PathBuf::new()
    } else {
        kiku_recording::resolve(settings.ffmpeg_path.as_deref(), base)
            .ffmpeg
            .ok_or_else(|| "未找到 FFmpeg。".to_string())?
    };
    let capture_type = if settings.capture_type.eq_ignore_ascii_case("window") {
        CaptureTargetType::Window
    } else {
        CaptureTargetType::Screen
    };
    let mut options = RecordingOptions::new(capture_type, path, ffmpeg.clone());
    options.target_title = settings.capture_target.clone();
    if capture_type == CaptureTargetType::Screen {
        options.region = kiku_recording::preview::screen_region(options.target_title.as_deref())
            .map_err(str::to_string)?;
    }
    options.frame_rate = settings.frame_rate.max(1) as u32;
    options.encoder = if kiku_recording::USES_SYSTEM_RECORDER {
        kiku_recording::capture_plan::MAC_ENCODER.into()
    } else {
        kiku_recording::probe::probe_capabilities(&ffmpeg)
            .preferred_encoder()
            .into()
    };
    tokio::task::spawn_blocking(move || ScreenRecorder::start(options, audio))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

pub async fn stop(state: &AppState, app: &AppHandle) -> Result<(), String> {
    if !state.machine.request_stop()
        && state
            .live
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_none()
    {
        publish_session(state, app);
        return Ok(());
    }
    // Tell the UI and the tray immediately. The teardown below can take a moment (final captions,
    // the mixer thread, the recorder) and must not leave the stop button looking idle.
    publish_session(state, app);
    let live = state.live.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(mut live) = live {
        if let Some(captions) = live.captions.take() {
            captions.stop().await;
        }
        if let Some(events) = live.events.take() {
            let _ = events.await;
        }
        if let Some(voice_task) = live.voice_task.take() {
            let _ = voice_task.await;
        }
        if let Some(mixer) = live.mixer.take() {
            // Joining the mix thread is blocking; keep it off the async worker and the UI thread.
            let _ = tokio::task::spawn_blocking(move || mixer.stop()).await;
        }
        if let Some(recorder) = live.recorder.take() {
            let _ = tokio::task::spawn_blocking(move || recorder.stop()).await;
        }
        state.storage.stop_session(now_local());
        if let Ok(Some(stored)) = state.store.get_session(live.session_id) {
            let _ = app.emit("meeting", MeetingView::from_stored(&stored, false));
        }
        crate::minutes::on_stop(app, live.session_id);
        drop(live);
        state.schedule_prewarm();
    } else {
        state.storage.stop_session(now_local());
        state.schedule_prewarm();
    }
    state
        .machine
        .try_transition(kiku_core::SessionState::Completed);
    state.machine.try_transition(kiku_core::SessionState::Idle);
    publish_session(state, app);
    Ok(())
}

fn publish_session(state: &AppState, app: &AppHandle) {
    let _ = app.emit("session", state.machine.state().as_str());
    crate::tray::sync(app);
    crate::voice::on_meeting_state(app);
}

pub fn preflight(state: &AppState, settings: &kiku_config::UserSettings) -> PreflightReport {
    let root = state.storage_options.resolve_output_root();
    let ffmpeg = kiku_recording::resolve(settings.ffmpeg_path.as_deref(), &state.base);
    let window = settings.capture_type.eq_ignore_ascii_case("window");
    let target_ok = if window {
        settings
            .capture_target
            .as_deref()
            .is_some_and(kiku_recording::windows::window_exists)
    } else {
        kiku_recording::preview::screen_region(settings.capture_target.as_deref()).is_ok()
    };
    let sqlite_ok = state.store.initialize().is_ok();
    let writable = std::fs::create_dir_all(&root).is_ok();
    let asr = state.feature_status(settings, kiku_config::api::Feature::Asr);
    let translation = state.feature_status(settings, kiku_config::api::Feature::Translation);
    evaluate_preflight(&PreflightInputs {
        speech_recognition_requested: settings.enable_speech_recognition,
        caption_mode: settings.caption_mode,
        sherpa_runtime_ok: state.runtime_present(),
        local_model_ok: state.model_installed(&crate::state::local_model_id(settings)),
        vad_model_ok: state.model_installed(SILERO_VAD),
        asr_api_config_ok: asr.config_ok,
        asr_api_key_readable: asr.key_ok,
        speaker_labels_requested: settings.speaker_labels,
        speaker_model_ok: state.model_installed(SPEAKER_CAMPPLUS),
        sqlite_ok,
        wasapi_device_ok: default_output().is_some(),
        output_writable: writable,
        disk_ok: kiku_storage::has_at_least_gb(&root, state.minimum_free_gb),
        free_disk_gb: kiku_storage::free_gb(&root),
        required_disk_gb: state.minimum_free_gb,
        // macOS: the Screen Recording permission (asking for it the first time) instead of FFmpeg.
        ffmpeg_ok: if kiku_recording::USES_SYSTEM_RECORDER {
            kiku_recording::request_screen_capture()
        } else {
            ffmpeg.ffmpeg.as_ref().is_some_and(|p| p.is_file())
        },
        encoder_ok: true,
        capture_target_ok: target_ok,
        translation_enabled: settings.translation_enabled,
        translation_config_ok: translation.config_ok,
        dpapi_key_readable: translation.key_ok,
    })
}

fn millis(value: Duration) -> u64 {
    value.as_millis() as u64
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

/// The running meeting's id and the instant its caption clock started.
pub fn live_timing(state: &AppState) -> Option<(Uuid, std::time::Instant)> {
    state
        .live
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map(|l| (l.session_id, l.started_at))
}

pub fn live_session_id(state: &AppState) -> Option<Uuid> {
    state
        .live
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map(|l| l.session_id)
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
        let mut s = UserSettings {
            recognition_language: "ja".into(),
            record_system_audio: true,
            ..UserSettings::default()
        };
        s.microphone_device_id = Some("mic-1".into());
        options(r#"{"recognitionLanguage":"zh","translationEnabled":true}"#).apply(&mut s);
        assert_eq!(s.recognition_language, "zh");
        assert_eq!(s.local_recognition_language, "ja");
        assert!(s.translation_enabled);
        options(r#"{"localRecognitionLanguage":"en"}"#).apply(&mut s);
        assert_eq!(
            (
                s.local_recognition_language.as_str(),
                s.recognition_language.as_str()
            ),
            ("en", "zh")
        );
        options(r#"{"localRecognitionLanguage":"ko"}"#).apply(&mut s);
        assert_eq!(s.local_recognition_language, "ja");
        assert!(s.record_system_audio);
        assert_eq!(s.microphone_device_id.as_deref(), Some("mic-1"));
    }

    #[test]
    fn blank_values_do_not_clear_the_language_or_keep_stale_targets() {
        let mut s = UserSettings {
            recognition_language: "ja".into(),
            ..UserSettings::default()
        };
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
