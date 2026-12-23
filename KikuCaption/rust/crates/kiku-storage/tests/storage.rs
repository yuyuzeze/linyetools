use kiku_core::time::{now_local, parse_iso};
use kiku_core::*;
use kiku_storage::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dotnet-v4")
}

fn copy_fixture_db(dir: &Path) -> PathBuf {
    let db = dir.join("kikucaption.db");
    std::fs::copy(fixture_dir().join("kikucaption.db"), &db).unwrap();
    db
}

fn session(root: &Path, lang: &str) -> MeetingSession {
    let mut s = MeetingSession {
        id: Uuid::new_v4(),
        started_at: now_local(),
        ended_at: None,
        recognition_language: lang.into(),
        output_directory: String::new(),
        recording_path: None,
        translation_enabled: None,
        translation_source: None,
        translation_target: None,
        translation_model: None,
    };
    s.output_directory = build_session_directory(root, &s).unwrap().to_string_lossy().into_owned();
    s
}

fn final_seg(session_id: Uuid, text: &str, start: f64, end: f64) -> TranscriptSegment {
    TranscriptSegment {
        id: Uuid::new_v4(),
        session_id,
        start: Duration::from_secs_f64(start),
        end: Duration::from_secs_f64(end),
        language: "zh".into(),
        text: text.into(),
        translation: None,
        status: TranscriptStatus::Final,
        confidence: Some(0.9),
        speaker: None,
        created_at: now_local(),
    }
}

fn options(root: &Path) -> StorageOptions {
    StorageOptions {
        output_directory: root.to_string_lossy().into_owned(),
        base_directory: root.to_path_buf(),
        minimum_free_space_gb: 0.0,
        export_debounce_ms: 50,
        queue_capacity: 4,
    }
}

// ----- .NET compatibility -----

#[test]
fn reads_dotnet_database_and_reproduces_its_exports_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(copy_fixture_db(tmp.path()));
    store.initialize().unwrap();

    let sid = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
    let stored = store.get_session(sid).unwrap().expect("session");
    assert_eq!(stored.state, "Completed");
    assert_eq!(stored.segment_count, 6);
    assert_eq!(kiku_core::time::to_iso(&stored.session.started_at), "2026-12-01T10:00:00.1234567+09:00");
    assert_eq!(stored.session.translation_model.as_deref(), Some("gpt-4o-mini"));

    let segs = store.get_segments(sid).unwrap();
    assert_eq!(segs.len(), 6);
    assert!(segs.iter().all(|s| s.segment.speaker.is_none()));
    assert_eq!(segs[2].segment.start, Duration::from_nanos(3_725_678_000_000));
    assert_eq!(segs[0].segment.status, TranscriptStatus::Translated);

    let jobs = store.get_jobs_for_session(sid).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, TranslationJobState::RetryScheduled);
    assert_eq!(jobs[0].next_attempt_at, parse_iso("2026-12-01T01:02:03+00:00"));
    assert_eq!(jobs[0].last_error_code.as_deref(), Some("RateLimited"));
    assert_eq!(store.get_resumable_jobs().unwrap().len(), 1);

    let out = tmp.path().join("export");
    Exporter::new("dotnet-fixture").export(&store, sid, &out).unwrap();
    let expected = fixture_dir().join("export");
    for name in ["transcript.txt", "transcript.srt", "translation.srt", "transcript.json"] {
        let a = std::fs::read_to_string(out.join(name)).unwrap();
        let b = std::fs::read_to_string(expected.join(name)).unwrap();
        for (i, (x, y)) in a.split('\n').zip(b.split('\n')).enumerate() {
            assert_eq!(x, y, "{name} line {} differs (rust vs dotnet)", i + 1);
        }
        assert_eq!(a.len(), b.len(), "{name} length differs");
    }
    // session.json embeds the absolute output directory; compare everything else.
    let read = |p: PathBuf| -> serde_json::Value { serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap() };
    let mut a = read(out.join("session.json"));
    let mut b = read(expected.join("session.json"));
    a["outputDirectory"] = serde_json::Value::Null;
    b["outputDirectory"] = serde_json::Value::Null;
    assert_eq!(a, b);
}

#[test]
fn rust_written_rows_are_readable_back_with_dotnet_text_formats() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    let s = session(tmp.path(), "ja");
    store.create_session(&s).unwrap();
    let seg = final_seg(s.id, "テスト", 1.0, 2.5);
    store.upsert_segment(&seg).unwrap();
    store.upsert_segment(&seg).unwrap(); // idempotent
    let segs = store.get_segments(s.id).unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].sequence_number, 1);
    assert_eq!(segs[0].segment.end, Duration::from_millis(2500));

    let conn = rusqlite::Connection::open(store.path()).unwrap();
    let (id, started, ticks): (String, String, i64) = conn
        .query_row("SELECT s.Id, s.StartedAt, t.EndTicks FROM MeetingSession s JOIN TranscriptSegment t ON t.SessionId = s.Id", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!(id.len(), 32);
    assert!(regex_like_dotnet_o(&started), "{started}");
    assert_eq!(ticks, 25_000_000);
}

fn regex_like_dotnet_o(s: &str) -> bool {
    // yyyy-MM-ddTHH:mm:ss.fffffff+hh:mm
    s.len() == 33 && s.as_bytes()[19] == b'.' && (s.as_bytes()[27] == b'+' || s.as_bytes()[27] == b'-')
}

#[test]
fn migrates_v1_database_preserving_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v1.db");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE MeetingSession (Id TEXT PRIMARY KEY, StartedAt TEXT NOT NULL, EndedAt TEXT,
                RecognitionLanguage TEXT NOT NULL, OutputDirectory TEXT NOT NULL, RecordingPath TEXT,
                State TEXT NOT NULL, CreatedAt TEXT NOT NULL, UpdatedAt TEXT NOT NULL);
             CREATE TABLE TranscriptSegment (Id TEXT PRIMARY KEY, SessionId TEXT NOT NULL, SequenceNumber INTEGER NOT NULL,
                StartTicks INTEGER NOT NULL, EndTicks INTEGER NOT NULL, Language TEXT NOT NULL, Text TEXT NOT NULL,
                Translation TEXT, Status TEXT NOT NULL, Confidence REAL, CreatedAt TEXT NOT NULL, UpdatedAt TEXT NOT NULL);
             CREATE TABLE TranslationJob (Id TEXT PRIMARY KEY, SessionId TEXT NOT NULL, SegmentId TEXT NOT NULL,
                State TEXT NOT NULL, AttemptCount INTEGER NOT NULL DEFAULT 0, LastError TEXT,
                CreatedAt TEXT NOT NULL, UpdatedAt TEXT NOT NULL);
             INSERT INTO MeetingSession VALUES ('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','2025-01-01T00:00:00.0000000+00:00',NULL,'ja','C:\\x',NULL,'Completed','2025-01-01T00:00:00.0000000+00:00','2025-01-01T00:00:00.0000000+00:00');
             INSERT INTO TranscriptSegment VALUES ('bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',1,0,10000000,'ja','こんにちは',NULL,'Final',NULL,'2025-01-01T00:00:00.0000000+00:00','2025-01-01T00:00:00.0000000+00:00');
             INSERT INTO TranslationJob VALUES ('cccccccccccccccccccccccccccccccc','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','Pending',0,NULL,'2025-01-01T00:00:00.0000000+00:00','2025-01-01T00:00:00.0000000+00:00');
             PRAGMA user_version=1;",
        )
        .unwrap();
    }
    let store = TranscriptStore::new(&path);
    store.initialize().unwrap();
    let v: i64 = rusqlite::Connection::open(&path).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    let jobs = store.get_resumable_jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!((jobs[0].source_language.as_str(), jobs[0].target_language.as_str()), ("ja", "zh"));
    assert_eq!(jobs[0].prompt_version, 1);
    assert_eq!(jobs[0].model, "");
    let s = store.get_session(Uuid::parse_str("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap()).unwrap().unwrap();
    assert_eq!(s.segment_count, 1);
    assert_eq!(s.session.translation_enabled, None);
    let page = store.search("こんにちは", 0).unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].kind, "caption");
    assert_eq!(page.hits[0].matched, "こんにちは");
    assert_eq!(store.search("こん", 0).unwrap().hits.len(), 1);
}

#[test]
fn newer_schema_and_garbage_files_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let newer = tmp.path().join("newer.db");
    rusqlite::Connection::open(&newer).unwrap().execute_batch("PRAGMA user_version=99;").unwrap();
    assert_eq!(TranscriptStore::new(&newer).initialize().unwrap_err().code(), "schema_newer");

    let garbage = tmp.path().join("garbage.db");
    std::fs::write(&garbage, b"this is not a sqlite database at all, just text padding padding").unwrap();
    assert_eq!(TranscriptStore::new(&garbage).initialize().unwrap_err().code(), "db_init_failed");
}

#[test]
fn segment_for_missing_session_is_a_constraint_error() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    let err = store.upsert_segment(&final_seg(Uuid::new_v4(), "x", 0.0, 1.0)).unwrap_err();
    assert_eq!(err.code(), "constraint");
}

#[test]
fn second_active_job_for_a_segment_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    let s = session(tmp.path(), "ja");
    store.create_session(&s).unwrap();
    let seg = final_seg(s.id, "x", 0.0, 1.0);
    store.upsert_segment(&seg).unwrap();
    let job = |id| TranslationJob {
        id,
        session_id: s.id,
        segment_id: seg.id,
        state: TranslationJobState::Pending,
        attempt_count: 0,
        source_language: "ja".into(),
        target_language: "zh".into(),
        prompt_version: 2,
        model: "m".into(),
        next_attempt_at: None,
        last_error_code: None,
        created_at: now_local(),
        updated_at: now_local(),
    };
    let mut first = job(Uuid::new_v4());
    store.create_translation_job(&first).unwrap();
    assert_eq!(store.create_translation_job(&job(Uuid::new_v4())).unwrap_err().code(), "constraint");
    first.state = TranslationJobState::InProgress;
    store.update_translation_job(&first).unwrap();
    assert_eq!(store.recover_in_progress_jobs().unwrap(), 1);
    assert_eq!(store.get_active_job_for_segment(seg.id).unwrap().unwrap().state, TranslationJobState::Pending);
    first.state = TranslationJobState::Succeeded;
    store.update_translation_job(&first).unwrap();
    store.create_translation_job(&job(Uuid::new_v4())).unwrap();
}

#[test]
fn recent_sessions_are_newest_first_and_limited() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    for i in 0..3 {
        let mut s = session(tmp.path(), "ja");
        s.started_at += chrono::Duration::minutes(i);
        store.create_session(&s).unwrap();
    }
    let recent = store.get_recent_sessions(2).unwrap();
    assert_eq!(recent.len(), 2);
    assert!(recent[0].session.started_at > recent[1].session.started_at);
}

fn user_version(path: &Path) -> i64 {
    rusqlite::Connection::open(path).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap()
}

#[test]
fn migrates_the_dotnet_v4_database_to_v5_and_stores_speakers() {
    let tmp = tempfile::tempdir().unwrap();
    let path = copy_fixture_db(tmp.path());
    assert_eq!(user_version(&path), 4);
    let store = TranscriptStore::new(&path);
    store.initialize().unwrap();
    assert_eq!(user_version(&path), 6);
    assert_eq!(SCHEMA_VERSION, 6);

    let sid = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
    let mut first = store.get_segments(sid).unwrap().remove(0);
    assert_eq!(first.sequence_number, 1);
    first.segment.speaker = Some("S2".into());
    store.upsert_segment(&first.segment).unwrap();
    drop(store);

    // Reopening a current database runs no migration and keeps the label and the sequence number.
    let reopened = TranscriptStore::new(&path);
    let again = reopened.get_segments(sid).unwrap();
    assert_eq!(again[0].segment.speaker.as_deref(), Some("S2"));
    assert_eq!(again[0].sequence_number, 1);
    assert_eq!(reopened.get_segment(first.segment.id).unwrap().unwrap().speaker.as_deref(), Some("S2"));
    assert!(again[1..].iter().all(|s| s.segment.speaker.is_none()));
    let sample = again.iter().find(|s| s.segment.text.chars().count() >= 2).expect("fixture text");
    let q: String = sample.segment.text.chars().take(2).collect();
    let page = reopened.search(&q, 0).unwrap();
    assert!(
        page.hits.iter().any(|h| h.source_id == id_n(&sample.segment.id)),
        "migrated segment not searchable for {q:?}"
    );
}

// ----- exporter edge cases -----

#[test]
fn speakers_are_exported_to_txt_srt_and_json_only_when_known() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    let s = session(tmp.path(), "ja");
    store.create_session(&s).unwrap();
    let mut a = final_seg(s.id, "こんにちは", 1.0, 2.0);
    a.speaker = Some("S1".into());
    let mut b = final_seg(s.id, "はい", 3.0, 4.0);
    b.translation = Some("是的".into());
    b.status = TranscriptStatus::Translated;
    b.speaker = Some("S2".into());
    let c = final_seg(s.id, "不明", 5.0, 6.0);
    for seg in [&a, &b, &c] {
        store.upsert_segment(seg).unwrap();
    }
    let dir = PathBuf::from(&s.output_directory);
    Exporter::new("t").export(&store, s.id, &dir).unwrap();

    let txt = std::fs::read_to_string(dir.join("transcript.txt")).unwrap();
    assert_eq!(txt, "[00:00:01] [S1] こんにちは\n[00:00:03] [S2] はい\n[00:00:05] 不明\n");
    let srt = std::fs::read_to_string(dir.join("transcript.srt")).unwrap();
    assert!(srt.contains("\r\nS1: こんにちは\r\n") && srt.contains("\r\nS2: はい\r\n"), "{srt}");
    assert!(srt.contains("\r\n不明\r\n"), "{srt}");
    // The translation file carries the translated text only.
    let tr = std::fs::read_to_string(dir.join("translation.srt")).unwrap();
    assert!(tr.contains("\r\n是的\r\n") && !tr.contains("S2"), "{tr}");

    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("transcript.json")).unwrap()).unwrap();
    assert_eq!(json[0]["speaker"], "S1");
    assert_eq!(json[1]["speaker"], "S2");
    assert!(json[2].as_object().unwrap().get("speaker").is_none());
}

#[test]
fn export_uses_speaker_display_names_in_txt_and_srt_but_keeps_labels_in_json() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    let s = session(tmp.path(), "ja");
    store.create_session(&s).unwrap();
    let mut a = final_seg(s.id, "こんにちは", 1.0, 2.0);
    a.speaker = Some("S1".into());
    let mut b = final_seg(s.id, "はい", 3.0, 4.0);
    b.speaker = Some("S2".into());
    for seg in [&a, &b] {
        store.upsert_segment(seg).unwrap();
    }
    let dir = PathBuf::from(&s.output_directory);
    std::fs::create_dir_all(&dir).unwrap();
    let mut names = std::collections::HashMap::new();
    names.insert("S1".into(), "张三".into());
    names.insert("S9".into(), "   ".into());
    save_speaker_names(&dir, &names).unwrap();
    Exporter::new("t").export(&store, s.id, &dir).unwrap();

    let txt = std::fs::read_to_string(dir.join("transcript.txt")).unwrap();
    assert_eq!(txt, "[00:00:01] [张三] こんにちは\n[00:00:03] [S2] はい\n");
    let srt = std::fs::read_to_string(dir.join("transcript.srt")).unwrap();
    assert!(srt.contains("\r\n张三: こんにちは\r\n") && srt.contains("\r\nS2: はい\r\n"), "{srt}");
    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("transcript.json")).unwrap()).unwrap();
    assert_eq!(json[0]["speaker"], "S1");
    assert_eq!(json[1]["speaker"], "S2");
}

#[test]
fn empty_session_exports_valid_empty_files_and_no_translation_srt() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    let s = session(tmp.path(), "zh");
    store.create_session(&s).unwrap();
    let dir = PathBuf::from(&s.output_directory);
    Exporter::new("t").export(&store, s.id, &dir).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("transcript.json")).unwrap(), "[]");
    assert_eq!(std::fs::read_to_string(dir.join("transcript.txt")).unwrap(), "");
    assert!(!dir.join("translation.srt").exists());
    let sj: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("session.json")).unwrap()).unwrap();
    assert_eq!(sj["translationEnabled"], false);
    assert_eq!(sj["translationSource"], "zh");
    assert_eq!(sj["translationTarget"], serde_json::Value::Null);
    assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
}

// ----- recorder -----

#[test]
fn recorder_persists_finals_dedups_ignores_partials_and_exports_on_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = options(tmp.path());
    let store = Arc::new(TranscriptStore::new(opts.resolve_database_path()));
    let rec = SessionRecorder::new(store.clone(), Arc::new(Exporter::new("t")), opts);
    let s = session(tmp.path(), "zh");
    let events = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();
    rec.start_session(&s, move |e| ev.lock().unwrap().push(e)).unwrap();
    assert!(PathBuf::from(&s.output_directory).join("session.json").exists());

    let a = final_seg(s.id, "一", 0.0, 1.0);
    rec.record_final(a.clone()).unwrap();
    rec.record_final(a.clone()).unwrap(); // duplicate
    let mut p = final_seg(s.id, "partial", 1.0, 2.0);
    p.status = TranscriptStatus::Partial;
    rec.record_final(p).unwrap();
    for i in 0..20 {
        rec.record_final(final_seg(s.id, &format!("行{i}"), i as f64, i as f64 + 1.0)).unwrap();
    }
    rec.set_recording_path("C:\\rec.mp4").unwrap();
    rec.stop_session(now_local());

    let stored = store.get_session(s.id).unwrap().unwrap();
    assert_eq!(stored.state, "Completed");
    assert_eq!(stored.segment_count, 21);
    assert!(stored.session.ended_at.is_some());
    assert_eq!(stored.session.recording_path.as_deref(), Some("C:\\rec.mp4"));
    let txt = std::fs::read_to_string(PathBuf::from(&s.output_directory).join("transcript.txt")).unwrap();
    assert_eq!(txt.lines().count(), 21);
    let saved = events.lock().unwrap().iter().filter(|e| matches!(e, RecorderEvent::SavedFinal { .. })).count();
    assert_eq!(saved, 21);
    assert!(!rec.is_running());
}

#[test]
fn recorder_keeps_lines_that_arrive_already_translated() {
    // Push-to-talk interpretation lines are stored with their translation in one write.
    let tmp = tempfile::tempdir().unwrap();
    let opts = options(tmp.path());
    let store = Arc::new(TranscriptStore::new(opts.resolve_database_path()));
    let rec = SessionRecorder::new(store.clone(), Arc::new(Exporter::new("t")), opts);
    let s = session(tmp.path(), "zh");
    rec.start_session(&s, |_| {}).unwrap();
    let mut seg = final_seg(s.id, "今天改到三点", 0.0, 1.0);
    seg.status = TranscriptStatus::Translated;
    seg.translation = Some("Moved to 3 PM".into());
    seg.speaker = Some("我（同传）".into());
    rec.record_final(seg.clone()).unwrap();
    rec.stop_session(now_local());
    let got = store.get_segment(seg.id).unwrap().unwrap();
    assert_eq!(got.status, TranscriptStatus::Translated);
    assert_eq!(got.translation.as_deref(), Some("Moved to 3 PM"));
    assert_eq!(got.speaker.as_deref(), Some("我（同传）"));
    let dir = PathBuf::from(&s.output_directory);
    assert!(std::fs::read_to_string(dir.join("transcript.txt")).unwrap().contains("今天改到三点"));
}

#[test]
fn recorder_refuses_output_outside_root_and_insufficient_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = options(tmp.path());
    let store = Arc::new(TranscriptStore::new(opts.resolve_database_path()));
    let rec = SessionRecorder::new(store.clone(), Arc::new(Exporter::new("t")), opts.clone());
    let mut s = session(tmp.path(), "zh");
    s.output_directory = tmp.path().join("..").join("escape").to_string_lossy().into_owned();
    assert_eq!(rec.start_session(&s, |_| {}).unwrap_err().code(), "path_traversal");

    let mut big = opts;
    big.minimum_free_space_gb = 1.0e9;
    let rec = SessionRecorder::new(store, Arc::new(Exporter::new("t")), big);
    assert_eq!(rec.start_session(&session(tmp.path(), "zh"), |_| {}).unwrap_err().code(), "insufficient_disk");
}

// ----- recovery -----

#[test]
fn recovery_rebuilds_running_sessions_backs_up_corrupt_json_and_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    let s = session(tmp.path(), "ja");
    store.create_session(&s).unwrap();
    store.upsert_segment(&final_seg(s.id, "残った", 0.0, 1.0)).unwrap();
    let dir = PathBuf::from(&s.output_directory);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("session.json"), "{ broken").unwrap();
    std::fs::write(dir.join("transcript.txt.tmp"), "stale").unwrap();

    let exporter = Exporter::new("t");
    let r = recover(&store, &exporter).unwrap();
    assert_eq!((r.recovered, r.failed), (1, 0));
    assert_eq!(store.get_session(s.id).unwrap().unwrap().state, "Recovered");
    assert!(!dir.join("transcript.txt.tmp").exists());
    let names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(names.iter().any(|n| n.starts_with("session.json.corrupt-") && n.ends_with(".bak")), "{names:?}");
    assert!(std::fs::read_to_string(dir.join("transcript.txt")).unwrap().contains("残った"));
    assert_eq!(recover(&store, &exporter).unwrap(), RecoveryResult::default());
}

// ----- deletion -----

#[test]
fn delete_removes_rows_and_the_session_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let opts = options(tmp.path());
    let store = TranscriptStore::new(opts.resolve_database_path());
    let s = session(tmp.path(), "ja");
    store.create_session(&s).unwrap();
    store.upsert_segment(&final_seg(s.id, "x", 0.0, 1.0)).unwrap();
    let dir = PathBuf::from(&s.output_directory);
    Exporter::new("t").export(&store, s.id, &dir).unwrap();
    std::fs::write(dir.join("recording.mp4"), b"x").unwrap();

    delete_session(&store, &opts, s.id).unwrap();
    assert!(store.get_session(s.id).unwrap().is_none());
    assert!(!dir.exists());
    assert!(std::fs::read_dir(tmp.path()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".deleting-")));
    assert_eq!(delete_session(&store, &opts, s.id).unwrap_err().code(), "session_not_found");
}

#[test]
fn one_line_can_change_speaker_or_be_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    let s = session(tmp.path(), "zh");
    store.create_session(&s).unwrap();
    let mut a = final_seg(s.id, "预算下周定稿", 1.0, 2.0);
    a.speaker = Some("S1".into());
    let b = final_seg(s.id, "嗯嗯好的闲聊", 3.0, 4.0);
    let c = final_seg(s.id, "第三句", 5.0, 6.0);
    for seg in [&a, &b, &c] {
        store.upsert_segment(seg).unwrap();
    }

    assert!(store.set_segment_speaker(a.id, Some("S2")).unwrap());
    let hit = &store.search("预算", 0).unwrap().hits[0];
    assert_eq!(hit.speaker.as_deref(), Some("S2"));

    assert!(store.delete_segment(b.id).unwrap());
    assert!(!store.delete_segment(b.id).unwrap());
    assert!(store.search("闲聊", 0).unwrap().hits.is_empty());
    let left = store.get_segments(s.id).unwrap();
    assert_eq!(left.iter().map(|x| x.sequence_number).collect::<Vec<_>>(), [1, 3]);
    assert_eq!(left[0].segment.speaker.as_deref(), Some("S2"));
    // A line added later still gets a fresh number.
    store.upsert_segment(&final_seg(s.id, "第四句", 7.0, 8.0)).unwrap();
    assert_eq!(store.get_segments(s.id).unwrap().last().unwrap().sequence_number, 4);
}

#[test]
fn a_fragment_extends_a_saved_line_and_keeps_its_translation() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TranscriptStore::new(tmp.path().join("db.sqlite"));
    let s = session(tmp.path(), "ja");
    store.create_session(&s).unwrap();
    let mut a = final_seg(s.id, "と思いま", 1.0, 9.0);
    a.translation = Some("我想".into());
    store.upsert_segment(&a).unwrap();

    assert!(store.extend_segment(a.id, "と思います。", std::time::Duration::from_secs_f64(9.4)).unwrap());
    let got = &store.get_segments(s.id).unwrap()[0].segment;
    assert_eq!(got.text, "と思います。");
    assert_eq!(got.end, std::time::Duration::from_secs_f64(9.4));
    assert_eq!(got.translation.as_deref(), Some("我想"));
    assert_eq!(store.search("思います", 0).unwrap().hits.len(), 1);
    assert!(!store.extend_segment(uuid::Uuid::new_v4(), "x", std::time::Duration::ZERO).unwrap());
}
