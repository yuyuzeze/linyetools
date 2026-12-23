//! Rolling meeting minutes in the app: the per-meeting runner (one run at a time), the rolling
//! task of the live meeting, the closing pass on stop, and the commands of the 纪要 view.
//! The model logic lives in `kiku_ai::minutes`.

use crate::host;
use crate::state::AppState;
use kiku_ai::minutes::{self, Glossary, Minutes, MinutesJob, ROLLING_MAX_WAIT, ROLLING_MIN_LINES, ROLLING_POLL};
use kiku_ai::summary::{SummaryOptions, SummarySegment};
use kiku_config::api::Feature;
use kiku_core::materials::MeetingTerm;
use kiku_core::parse_id;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;
use tauri::{AppHandle, Emitter, Listener, Manager, State};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Res<T> = Result<T, String>;

/// Event: a meeting's minutes or their status changed. Payload: [`MinutesEvent`].
pub const MINUTES_EVENT: &str = "minutes";
/// Event: rolling minutes are waiting for the one-time privacy notice to be acknowledged.
pub const PRIVACY_EVENT: &str = "minutes-privacy";
/// Event from the speaker-rename UI (payload: meeting id): re-render the Markdown.
pub const SPEAKER_NAMES_EVENT: &str = "speaker-names-changed";

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MinutesStatus {
    /// `idle`, `generating`, `error`, `consent` (waiting for the privacy notice) or `unavailable`
    /// (no summary API configured).
    pub state: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MinutesEvent {
    session_id: String,
    status: MinutesStatus,
}

struct Rolling {
    session_id: Uuid,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

/// Managed state (see `main.rs`).
#[derive(Default)]
pub struct MinutesRuntime {
    busy: Mutex<HashSet<Uuid>>,
    status: Mutex<HashMap<Uuid, MinutesStatus>>,
    rolling: Mutex<Option<Rolling>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl MinutesRuntime {
    fn status(&self, id: Uuid) -> MinutesStatus {
        lock(&self.status).get(&id).cloned().unwrap_or_else(|| MinutesStatus { state: "idle".into(), error: String::new() })
    }
}

fn set_status(app: &AppHandle, id: Uuid, state: &str, error: &str) {
    let status = MinutesStatus { state: state.into(), error: error.into() };
    lock(&app.state::<MinutesRuntime>().status).insert(id, status.clone());
    let _ = app.emit(MINUTES_EVENT, MinutesEvent { session_id: kiku_core::id_n(&id), status });
}

// ---- inputs of a run --------------------------------------------------------------------------

struct Meeting {
    directory: PathBuf,
    language: String,
    date: String,
    has_recording: bool,
}

fn meeting(state: &AppState, id: Uuid) -> Res<Meeting> {
    let stored = state.store.get_session(id).map_err(|e| e.to_string())?.ok_or("会议不存在。")?;
    let m = stored.session;
    Ok(Meeting {
        directory: PathBuf::from(&m.output_directory),
        language: m.recognition_language,
        date: m.started_at.format("%Y-%m-%d %H:%M").to_string(),
        has_recording: m.recording_path.as_deref().is_some_and(|p| Path::new(p).is_file()),
    })
}

fn segments(state: &AppState, id: Uuid) -> Res<Vec<SummarySegment>> {
    let stored = state.store.get_segments(id).map_err(|e| e.to_string())?;
    Ok(kiku_ai::confirmed_segments(&stored))
}

/// Output language of the minutes: the saved choice, else the UI language.
pub(crate) fn output_language(settings: &kiku_config::UserSettings) -> String {
    match settings.summary_output_language.as_deref().map(str::trim) {
        Some(l @ ("zh" | "ja" | "en")) => l.to_string(),
        _ => kiku_core::ui_target_language(&settings.ui_language).to_string(),
    }
}

/// The dictionary language of a meeting: its recognition language when a dictionary language,
/// else the local caption language (API mode with `auto`).
pub(crate) fn dictionary_language(recognition: &str, settings: &kiku_config::UserSettings) -> String {
    let head = recognition.trim().to_ascii_lowercase();
    let head = head.split(['-', '_']).next().unwrap_or("");
    if kiku_config::dictionary::is_supported_language(head) {
        head.to_string()
    } else {
        kiku_core::local_language(&settings.local_recognition_language).to_string()
    }
}

/// What the model is told about this meeting's spellings: the active dictionary of the meeting's
/// language with the meeting's own temporary terms (会前资料) layered after it, under the same
/// limits and with the active dictionary winning.
fn glossary(state: &AppState, language: &str, directory: &Path) -> Glossary {
    let profile = state.dictionaries.active_profile(&dictionary_language(language, &state.settings()));
    let terms = kiku_storage::materials::load_terms(directory);
    glossary_of(&profile.hotwords, &profile.misheard, &terms)
}

/// The same glossary for a stored meeting, for the translation queue (which has no `AppState`).
/// A meeting that cannot be read gets an empty glossary: the versioned prompt alone.
pub(crate) fn session_glossary(
    store: &kiku_storage::TranscriptStore,
    dictionaries: &kiku_config::DictionaryStore,
    settings: &Mutex<kiku_config::UserSettings>,
    id: Uuid,
) -> Glossary {
    let Ok(Some(stored)) = store.get_session(id) else { return Glossary::default() };
    let language = dictionary_language(&stored.session.recognition_language, &settings.lock().unwrap_or_else(|p| p.into_inner()));
    let profile = dictionaries.active_profile(&language);
    let terms = kiku_storage::materials::load_terms(Path::new(&stored.session.output_directory));
    glossary_of(&profile.hotwords, &profile.misheard, &terms)
}

/// The glossary of a dictionary plus a meeting's temporary terms (see `kiku_core::materials`):
/// the spellings after the merge, and the misrecognitions — the dictionary's own hints plus the
/// heard forms of the meeting's terms. All of it is prompt material; no caption is ever rewritten.
pub(crate) fn glossary_of(hotwords: &[String], misheard: &[kiku_config::Misheard], terms: &[MeetingTerm]) -> Glossary {
    let plan = kiku_core::materials::merge(hotwords, terms);
    let mut corrections: Vec<(String, String)> = misheard.iter().map(|m| (m.heard.clone(), m.name.clone())).collect();
    for term in &plan.temp {
        corrections.extend(term.heard.iter().map(|heard| (heard.clone(), term.name.clone())));
    }
    Glossary::new(plan.hotwords, corrections)
}

fn api_ready(state: &AppState) -> bool {
    state.feature_status(&state.settings(), Feature::Summary).ready()
}

/// Runs the minutes of one meeting over every caption after `covered` (from scratch with
/// `reset`). `finalize` runs the closing pass with the summary model; otherwise the rolling model.
pub(crate) async fn run(app: &AppHandle, id: Uuid, finalize: bool, reset: bool) -> Res<()> {
    let runtime = app.state::<MinutesRuntime>();
    if !lock(&runtime.busy).insert(id) {
        return Err("纪要正在生成中。".into());
    }
    set_status(app, id, "generating", "");
    let result = run_locked(app, id, finalize, reset).await;
    lock(&runtime.busy).remove(&id);
    match &result {
        Ok(()) => set_status(app, id, "idle", ""),
        Err(e) => {
            tracing::warn!(error = %e, session = %id, "minutes run failed");
            set_status(app, id, "error", e);
        }
    }
    result
}

async fn run_locked(app: &AppHandle, id: Uuid, finalize: bool, reset: bool) -> Res<()> {
    let state = app.state::<AppState>();
    let m = meeting(&state, id)?;
    let lines = segments(&state, id)?;
    if lines.is_empty() {
        return Err("还没有可用于纪要的字幕。".into());
    }
    let settings = state.settings();
    state.sync_api_settings(&settings);
    let model = state.summary.read().unwrap_or_else(|p| p.into_inner()).model.clone();
    let preset = crate::state::resolve(&settings, Feature::Summary).map(|r| r.provider.preset).unwrap_or_default();
    let client = kiku_ai::ChatClient::new(state.summary.clone(), state.feature_keys(Feature::Summary));
    let job = MinutesJob {
        client: &client,
        options: SummaryOptions::default(),
        dir: m.directory.clone(),
        meeting_type: kiku_storage::meta::load_meeting_type(&m.directory),
        language: output_language(&settings),
        fast_model: kiku_config::api::minutes_fast_model(&preset, &model),
        model,
        glossary: glossary(&state, &m.language, &m.directory),
        date: m.date,
        trace: None,
    };
    let mut current = if reset { Minutes::default() } else { minutes::load(&m.directory).unwrap_or_default() };
    if current.is_final && !reset {
        if !finalize {
            return Ok(());
        }
        current.is_final = false;
    }
    let sid = kiku_core::id_n(&id);
    let emit = |_: &Minutes| {
        let _ = app.emit(MINUTES_EVENT, MinutesEvent { session_id: sid.clone(), status: MinutesStatus { state: "generating".into(), error: String::new() } });
    };
    minutes::advance(&job, &mut current, &lines, finalize, emit)
        .await
        .map(|_| ())
        .map_err(|e| match e.code {
            kiku_core::TranslationErrorCode::InvalidConfig | kiku_core::TranslationErrorCode::Auth => format!("NoApi: {}", e.message),
            _ => format!("{}: {}", e.code.as_str(), e.message),
        })
}

// ---- the live meeting -------------------------------------------------------------------------

/// Starts the rolling task of the meeting that just started.
pub(crate) fn start_rolling(app: &AppHandle, id: Uuid) {
    let cancel = CancellationToken::new();
    // Called from the start command, inside Tauri's tokio runtime.
    let task = tokio::spawn(rolling_loop(app.clone(), id, cancel.clone()));
    if let Some(old) = lock(&app.state::<MinutesRuntime>().rolling).replace(Rolling { session_id: id, cancel, task }) {
        old.cancel.cancel();
    }
}

async fn rolling_loop(app: AppHandle, id: Uuid, cancel: CancellationToken) {
    let mut last = Instant::now();
    let mut asked = false;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(ROLLING_POLL) => {}
        }
        let state = app.state::<AppState>();
        let settings = state.settings();
        if !settings.minutes_rolling {
            continue;
        }
        if !api_ready(&state) {
            if app.state::<MinutesRuntime>().status(id).state != "unavailable" {
                set_status(&app, id, "unavailable", "");
            }
            continue;
        }
        if !settings.minutes_privacy_ack {
            if !asked {
                asked = true;
                set_status(&app, id, "consent", "");
                let _ = app.emit(PRIVACY_EVENT, kiku_core::id_n(&id));
            }
            continue;
        }
        let Ok(m) = meeting(&state, id) else { continue };
        let covered = minutes::load(&m.directory).map(|x| x.covered).unwrap_or(0);
        let pending = segments(&state, id).map(|l| l.iter().filter(|s| s.sequence > covered).count()).unwrap_or(0);
        if pending == 0 || (pending < ROLLING_MIN_LINES && last.elapsed() < ROLLING_MAX_WAIT) {
            continue;
        }
        last = Instant::now();
        // Errors are shown as the status; captions never notice.
        let _ = run(&app, id, false, false).await;
    }
}

/// Called after the meeting stopped: ends the rolling task, then runs the closing pass in the
/// background (stop does not wait for it).
pub(crate) fn on_stop(app: &AppHandle, id: Uuid) {
    let rolling = lock(&app.state::<MinutesRuntime>().rolling).take();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(r) = rolling {
            r.cancel.cancel();
            if r.session_id == id {
                let _ = r.task.await;
            }
        }
        let state = app.state::<AppState>();
        let settings = state.settings();
        if !(settings.minutes_rolling && settings.minutes_privacy_ack && api_ready(&state)) {
            return;
        }
        if segments(&state, id).map(|l| l.is_empty()).unwrap_or(true) {
            return;
        }
        let _ = run(&app, id, true, false).await;
    });
}

/// Re-renders the Markdown of a meeting when its speaker names change.
pub(crate) fn install(app: &AppHandle) {
    let handle = app.clone();
    app.listen(SPEAKER_NAMES_EVENT, move |event| {
        let raw = event.payload().trim().trim_matches('"').to_string();
        let Some(id) = parse_id(&raw) else { return };
        let state = handle.state::<AppState>();
        if let Err(e) = rerender(&state, id) {
            tracing::warn!(error = %e, "minutes markdown was not re-rendered");
        }
        let _ = handle.emit(MINUTES_EVENT, MinutesEvent { session_id: kiku_core::id_n(&id), status: handle.state::<MinutesRuntime>().status(id) });
    });
}

fn rerender(state: &AppState, id: Uuid) -> Res<()> {
    let m = meeting(state, id)?;
    let Some(current) = minutes::load(&m.directory) else { return Ok(()) };
    let lines = segments(state, id)?;
    minutes::write_markdown(&m.directory, &current, &lines, &m.date).map_err(|e| e.to_string())
}

// ---- commands -----------------------------------------------------------------------------------

fn id(value: &str) -> Res<Uuid> {
    parse_id(value).ok_or_else(|| format!("无效的会议 ID：{value}"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MinutesView {
    minutes: Option<Minutes>,
    /// speakers.json: `S1` → name.
    names: HashMap<String, String>,
    status: MinutesStatus,
    md_path: String,
    md_exists: bool,
    live: bool,
    /// The rolling task runs for this meeting (live and the switch is on).
    rolling: bool,
    api_ready: bool,
    has_recording: bool,
    caption_count: usize,
    /// `single` or `group`, from `meeting-meta.json`.
    meeting_type: String,
}

#[tauri::command]
pub(crate) fn minutes_get(state: State<AppState>, runtime: State<MinutesRuntime>, session_id: String) -> Res<MinutesView> {
    let sid = id(&session_id)?;
    let m = meeting(&state, sid)?;
    let live = host::live_session_id(&state) == Some(sid);
    let md = minutes::markdown_path(&m.directory);
    Ok(MinutesView {
        minutes: minutes::load(&m.directory),
        names: kiku_storage::speakers::load_speaker_names(&m.directory),
        status: runtime.status(sid),
        md_exists: md.is_file(),
        md_path: md.display().to_string(),
        live,
        rolling: live && state.settings().minutes_rolling,
        api_ready: api_ready(&state),
        has_recording: m.has_recording,
        caption_count: segments(&state, sid).map(|l| l.len()).unwrap_or(0),
        meeting_type: kiku_storage::meta::load_meeting_type(&m.directory),
    })
}

/// Saves the meeting form and regenerates the minutes from scratch with that form.
/// Not available while the meeting is live. `meeting_type` is `single` or `group`.
#[tauri::command]
pub(crate) async fn minutes_set_type(app: AppHandle, state: State<'_, AppState>, session_id: String, meeting_type: String) -> Res<()> {
    let sid = id(&session_id)?;
    if host::live_session_id(&state) == Some(sid) {
        return Err("会议进行中不能更改形式。".into());
    }
    let m = meeting(&state, sid)?;
    kiku_storage::meta::save_meeting_type(&m.directory, &meeting_type).map_err(|e| e.to_string())?;
    if !api_ready(&state) {
        return Err("NoApi: 未配置会议要点（纪要）API。".into());
    }
    run(&app, sid, true, true).await
}

/// Manual 生成 / 继续 / 重新生成. A finished meeting gets the closing pass; a live one (switch off)
/// an incremental update. `reset` starts from scratch.
#[tauri::command]
pub(crate) async fn minutes_generate(app: AppHandle, state: State<'_, AppState>, session_id: String, reset: bool) -> Res<()> {
    let sid = id(&session_id)?;
    let live = host::live_session_id(&state) == Some(sid);
    if !api_ready(&state) {
        return Err("NoApi: 未配置会议要点（纪要）API。".into());
    }
    run(&app, sid, !live, reset).await
}

/// 加入词典: adds `name` (the correct spelling) to the active dictionary of the meeting's
/// language. Only ever called from an explicit click. A built-in active dictionary is first
/// copied into a user dictionary, which becomes active. Returns the dictionary name.
#[tauri::command]
pub(crate) fn minutes_add_term(state: State<AppState>, session_id: String, name: String) -> Res<String> {
    let sid = id(&session_id)?;
    let m = meeting(&state, sid)?;
    let language = dictionary_language(&m.language, &state.settings());
    let active = state.dictionaries.active_profile(&language);
    let saved = add_to_active_dictionary(&state, &language, &[name])?.unwrap_or(active.name);
    // The term is in the dictionary now: drop it from the minutes' glossary.
    if let Some(mut current) = minutes::load(&m.directory) {
        let g = glossary(&state, &m.language, &m.directory);
        minutes::drop_known_terms(&mut current.terms, &g);
        let _ = minutes::save(&m.directory, &current);
        let _ = rerender(&state, sid);
    }
    Ok(saved)
}

/// Adds every name in `names` to the active dictionary of `language`. A built-in active
/// dictionary is first copied into a user dictionary, which becomes active. Returns the
/// dictionary the terms are in, or `None` when nothing had to be saved. Limits are checked by
/// the store's validation on save.
pub(crate) fn add_to_active_dictionary(state: &AppState, language: &str, names: &[String]) -> Res<Option<String>> {
    if names.is_empty() {
        return Ok(None);
    }
    let active = state.dictionaries.active_profile(language);
    let mut profile = active.clone();
    let mut changed = false;
    for name in names {
        let before = profile.hotwords.len();
        profile = add_term(&profile, name)?;
        changed |= profile.hotwords.len() != before;
    }
    if !changed {
        return Ok(None);
    }
    if active.is_built_in {
        profile.id = Uuid::nil();
        profile.is_built_in = false;
        let taken: Vec<String> = state.dictionaries.profiles(Some(language)).into_iter().map(|p| p.name.to_lowercase()).collect();
        let base = "我的词典";
        profile.name = std::iter::once(base.to_string())
            .chain((2..100).map(|n| format!("{base} {n}")))
            .find(|n| !taken.contains(&n.to_lowercase()))
            .unwrap_or_else(|| base.into());
    }
    let saved = state.dictionaries.upsert(&profile)?;
    if active.is_built_in {
        state.dictionaries.set_active(language, saved.id)?;
    }
    Ok(Some(saved.name))
}

/// The profile with `name` as a hotword (the term alone: nothing here rewrites captions, so a
/// misheard form is not worth a dictionary entry). Limits are checked by the store's validation
/// on save.
fn add_term(profile: &kiku_config::DictionaryProfile, name: &str) -> Res<kiku_config::DictionaryProfile> {
    let name = name.trim();
    if name.is_empty() || name.contains(['\n', '\r']) {
        return Err("术语为空或无效。".into());
    }
    let mut p = profile.clone();
    let has = |p: &kiku_config::DictionaryProfile, w: &str| {
        p.hotwords.iter().any(|h| minutes::fold_key(kiku_core::hotwords::bare(h)) == minutes::fold_key(w))
    };
    if !has(&p, name) {
        p.hotwords.push(name.to_string());
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_term_adds_only_the_hotword() {
        let profile: kiku_config::DictionaryProfile = serde_json::from_value(serde_json::json!({
            "id": Uuid::nil(), "name": "d", "languageCode": "ja", "hotwords": ["Kubernetes :2.0"]
        }))
        .unwrap();
        let p = add_term(&profile, " Gemini ").unwrap();
        assert_eq!(p.hotwords, vec!["Kubernetes :2.0", "Gemini"]);
        assert!(p.misheard.is_empty(), "a misheard form is a hint, never a dictionary entry");
        assert!(p.normalized().is_ok());
        // Already there (width- and case-insensitive): nothing new.
        let again = add_term(&p, "ＧＥＭＩＮＩ").unwrap();
        assert_eq!(again.hotwords.len(), 2);
        assert!(add_term(&profile, "  ").is_err());
    }

    #[test]
    fn the_translation_glossary_of_a_stored_meeting_has_its_dictionary_and_its_own_terms() {
        let dir = tempfile::tempdir().unwrap();
        let store = kiku_storage::TranscriptStore::new(dir.path().join("db.sqlite"));
        let seeds = std::collections::BTreeMap::from([(
            "ja".to_string(),
            kiku_config::SpeechContext { initial_prompt: None, hotwords: vec!["Kubernetes".into(), "ジェミニ :2.0".into()] },
        )]);
        let dictionaries = kiku_config::DictionaryStore::open(&dir.path().join("dict"), seeds).unwrap();
        let meeting_dir = dir.path().join("meeting");
        std::fs::create_dir_all(&meeting_dir).unwrap();
        kiku_storage::materials::save_terms(&meeting_dir, &[MeetingTerm { name: "Claude".into(), heard: vec!["クロード".into()] }]).unwrap();
        let id = Uuid::new_v4();
        store
            .create_session(&kiku_core::MeetingSession {
                id,
                started_at: kiku_core::time::now_local(),
                ended_at: None,
                recognition_language: "ja".into(),
                output_directory: meeting_dir.to_string_lossy().into_owned(),
                recording_path: None,
                translation_enabled: Some(true),
                translation_source: Some("ja".into()),
                translation_target: Some("zh".into()),
                translation_model: Some("m".into()),
            })
            .unwrap();
        let settings = Mutex::new(kiku_config::UserSettings::default());

        // What the translation queue sends: display forms (no score suffix), plus the meeting's
        // own temporary term and its heard hint.
        let g = session_glossary(&store, &dictionaries, &settings, id);
        assert_eq!(g.terms, vec!["Kubernetes", "ジェミニ", "Claude"]);
        assert_eq!(
            g.translation_prompt(),
            "GLOSSARY (spellings for this meeting): Kubernetes, ジェミニ, Claude\n\
             Captions come from speech recognition, which often mishears names and terms, so if the source contains a misrecognized, phonetic (e.g. katakana), or similar-sounding form of one of these, treat it as that entry and write the listed spelling in the translation.\n\
             Known misrecognitions: クロード → Claude\n"
        );
        // A meeting that cannot be read gets no block at all: the versioned prompt alone.
        assert_eq!(session_glossary(&store, &dictionaries, &settings, Uuid::new_v4()).translation_prompt(), "");
    }

    #[test]
    fn languages() {
        let s = kiku_config::UserSettings { local_recognition_language: "en".into(), ui_language: "ja-JP".into(), ..Default::default() };
        assert_eq!(dictionary_language("zh-CN", &s), "zh");
        assert_eq!(dictionary_language("auto", &s), "en");
        assert_eq!(output_language(&s), "ja");
        let s = kiku_config::UserSettings { summary_output_language: Some("en".into()), ..Default::default() };
        assert_eq!(output_language(&s), "en");
    }

    #[test]
    fn a_meetings_own_terms_reach_the_minutes_glossary() {
        // What a migrated dictionary looks like: the correct spelling is the hotword, the katakana
        // form is a known misrecognition.
        let hot = vec!["Kubernetes".to_string(), "Gemini".to_string()];
        let hints = vec![kiku_config::Misheard { heard: "ジェミニ".into(), name: "Gemini".into() }];
        let terms = vec![
            MeetingTerm { name: "Gemini".into(), heard: vec!["ジェミニ".into()] },
            MeetingTerm { name: "Claude".into(), heard: vec!["クロード".into()] },
        ];
        let g = glossary_of(&hot, &hints, &terms);
        // Authoritative spellings, plus the heard forms as hints (the duplicate pair is dropped).
        assert_eq!(g.terms, vec!["Kubernetes", "Gemini", "Claude"]);
        assert_eq!(g.corrections, vec![("ジェミニ".to_string(), "Gemini".to_string()), ("クロード".to_string(), "Claude".to_string())]);
        // The active dictionary wins: its own term is not added twice.
        assert!(g.knows("Gemini"));
        // Terms the model proposes for a spelling the glossary has are dropped from `terms`; a
        // heard form is not a spelling, so it stays.
        let mut proposed = vec![
            kiku_ai::minutes::Term { name: "クロード".into(), note: String::new(), heard: vec![] },
            kiku_ai::minutes::Term { name: "Gemini".into(), note: String::new(), heard: vec![] },
            kiku_ai::minutes::Term { name: "Other".into(), note: String::new(), heard: vec![] },
        ];
        minutes::drop_known_terms(&mut proposed, &g);
        assert_eq!(proposed.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), vec!["クロード", "Other"]);
        // Without meeting terms the glossary is the dictionary's alone.
        assert_eq!(glossary_of(&hot, &hints, &[]).terms, vec!["Kubernetes", "Gemini"]);
    }

    #[test]
    fn meeting_terms_over_the_limit_stay_out_of_the_glossary() {
        let full: Vec<String> = (0..kiku_core::hotwords::MAX_COUNT).map(|i| format!("t{i}")).collect();
        let g = glossary_of(&full, &[], &[MeetingTerm { name: "late".into(), heard: vec![] }]);
        assert!(!g.knows("late"));
        assert_eq!(g.terms.len(), full.len());
    }
}
