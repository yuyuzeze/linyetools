use async_trait::async_trait;
use kiku_ai::chat::{ApiError, ApiSettings};
use kiku_ai::glossary::Glossary;
use kiku_ai::translation::{GlossaryProvider, QueueTiming, TranslationOutcome, TranslationQueue, TranslationRequest, Translator};
use kiku_core::time::now_local;
use kiku_core::*;
use kiku_storage::TranscriptStore;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use uuid::Uuid;

struct Scripted {
    replies: Mutex<VecDeque<Result<String, ApiError>>>,
    calls: Mutex<Vec<TranslationRequest>>,
    delay: Duration,
}

impl Scripted {
    fn new(replies: Vec<Result<String, ApiError>>, delay: Duration) -> Arc<Self> {
        Arc::new(Self { replies: Mutex::new(replies.into()), calls: Mutex::new(vec![]), delay })
    }
}

#[async_trait]
impl Translator for Scripted {
    async fn translate(&self, req: &TranslationRequest) -> Result<String, ApiError> {
        self.calls.lock().unwrap().push(req.clone());
        tokio::time::sleep(self.delay).await;
        self.replies.lock().unwrap().pop_front().unwrap_or_else(|| Ok("默认".into()))
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Arc<TranscriptStore>,
    session: MeetingSession,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(TranscriptStore::new(dir.path().join("db.sqlite")));
    let session = MeetingSession {
        id: Uuid::new_v4(),
        started_at: now_local(),
        ended_at: None,
        recognition_language: "ja".into(),
        output_directory: dir.path().join("s").to_string_lossy().into_owned(),
        recording_path: None,
        translation_enabled: Some(true),
        translation_source: Some("ja".into()),
        translation_target: Some("zh".into()),
        translation_model: Some("m".into()),
    };
    store.create_session(&session).unwrap();
    Fixture { _dir: dir, store, session }
}

fn segment(f: &Fixture, text: &str) -> TranscriptSegment {
    let s = TranscriptSegment {
        id: Uuid::new_v4(),
        session_id: f.session.id,
        start: Duration::ZERO,
        end: Duration::from_secs(1),
        language: "ja".into(),
        text: text.into(),
        translation: None,
        status: TranscriptStatus::Final,
        confidence: None,
        speaker: None,
        created_at: now_local(),
    };
    f.store.upsert_segment(&s).unwrap();
    s
}

fn options() -> SessionTranslationOptions {
    SessionTranslationOptions {
        source_language: "ja".into(),
        target_language: "zh".into(),
        enabled: true,
        model: "snap-model".into(),
        prompt_version: 2,
    }
}

fn settings(retries: i32, concurrency: usize) -> Arc<RwLock<ApiSettings>> {
    Arc::new(RwLock::new(ApiSettings { max_retries: retries, max_concurrency: concurrency, model: "live".into(), ..ApiSettings::default() }))
}

fn timing() -> QueueTiming {
    QueueTiming { poll_interval: Duration::from_millis(20), retry_base: Duration::from_millis(10), retry_max: Duration::from_millis(50) }
}

fn sink() -> (Arc<Mutex<Vec<TranslationOutcome>>>, kiku_ai::translation::OutcomeSink) {
    let v = Arc::new(Mutex::new(Vec::new()));
    let c = v.clone();
    (v, Arc::new(move |o| c.lock().unwrap().push(o)))
}

fn no_glossary() -> GlossaryProvider {
    Arc::new(|_| Glossary::default())
}

async fn wait_for(mut cond: impl FnMut() -> bool) {
    for _ in 0..300 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not reached");
}

fn rate_limited() -> Result<String, ApiError> {
    Err(ApiError::new(TranslationErrorCode::RateLimited, "429"))
}

#[tokio::test(flavor = "multi_thread")]
async fn translates_with_the_session_snapshot_and_stores_the_result() {
    let f = fixture();
    let t = Scripted::new(vec![Ok("  你好  ".into())], Duration::ZERO);
    let (events, sink) = sink();
    let q = TranslationQueue::start(f.store.clone(), t.clone(), settings(3, 1), timing(), sink, no_glossary());
    let seg = segment(&f, "こんにちは");
    q.enqueue(&seg, &options());
    q.enqueue(&seg, &options()); // duplicate: one active job per segment
    let store = f.store.clone();
    wait_for(|| store.get_segment(seg.id).unwrap().unwrap().status == TranscriptStatus::Translated).await;
    let stored = f.store.get_segment(seg.id).unwrap().unwrap();
    assert_eq!(stored.translation.as_deref(), Some("  你好  ")); // the translator trims; the fake does not
    let calls = t.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!((calls[0].model.as_str(), calls[0].prompt_version), ("snap-model", 2));
    let states: Vec<_> = events.lock().unwrap().iter().map(|e| e.state).collect();
    assert_eq!(states, vec![TranslationJobState::Pending, TranslationJobState::InProgress, TranslationJobState::Succeeded]);
    q.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_meetings_glossary_reaches_the_translator() {
    let f = fixture();
    let t = Scripted::new(vec![Ok("你好".into())], Duration::ZERO);
    let (_, sink) = sink();
    let sid = f.session.id;
    let q = TranslationQueue::start(
        f.store.clone(),
        t.clone(),
        settings(3, 1),
        timing(),
        sink,
        Arc::new(move |id| {
            if id == sid { Glossary::new(vec!["Gemini".into()], vec![("ジェミニ".into(), "Gemini".into())]) } else { Glossary::default() }
        }),
    );
    let seg = segment(&f, "ジェミニを使う");
    q.enqueue(&seg, &options());
    let store = f.store.clone();
    wait_for(|| store.get_segment(seg.id).unwrap().unwrap().status == TranscriptStatus::Translated).await;
    let calls = t.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].glossary.terms, vec!["Gemini"]);
    assert_eq!(calls[0].glossary.corrections, vec![("ジェミニ".to_string(), "Gemini".to_string())]);
    // The caption itself is never touched: only the translation carries the listed spelling.
    assert_eq!(f.store.get_segment(seg.id).unwrap().unwrap().text, "ジェミニを使う");
    q.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retries_transient_errors_then_fails_permanently_keeping_the_original() {
    let f = fixture();
    let t = Scripted::new(vec![rate_limited(), rate_limited(), rate_limited()], Duration::ZERO);
    let (_, sink) = sink();
    let q = TranslationQueue::start(f.store.clone(), t.clone(), settings(2, 1), timing(), sink, no_glossary());
    let seg = segment(&f, "原文");
    q.enqueue(&seg, &options());
    let store = f.store.clone();
    wait_for(|| store.get_segment(seg.id).unwrap().unwrap().status == TranscriptStatus::TranslationFailed).await;
    assert_eq!(t.calls.lock().unwrap().len(), 3);
    let jobs = f.store.get_jobs_for_session(f.session.id).unwrap();
    assert_eq!(jobs[0].state, TranslationJobState::FailedPermanent);
    assert_eq!(jobs[0].attempt_count, 3);
    assert_eq!(jobs[0].last_error_code.as_deref(), Some("RateLimited"));
    assert_eq!(f.store.get_segment(seg.id).unwrap().unwrap().text, "原文");
    q.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn non_retryable_error_fails_immediately() {
    let f = fixture();
    let t = Scripted::new(vec![Err(ApiError::new(TranslationErrorCode::Auth, "401"))], Duration::ZERO);
    let (_, sink) = sink();
    let q = TranslationQueue::start(f.store.clone(), t.clone(), settings(3, 1), timing(), sink, no_glossary());
    let seg = segment(&f, "x");
    q.enqueue(&seg, &options());
    let store = f.store.clone();
    wait_for(|| store.get_segment(seg.id).unwrap().unwrap().status == TranscriptStatus::TranslationFailed).await;
    assert_eq!(t.calls.lock().unwrap().len(), 1);
    q.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn same_language_partial_and_disabled_sessions_are_not_enqueued() {
    let f = fixture();
    let t = Scripted::new(vec![], Duration::ZERO);
    let (_, sink) = sink();
    let q = TranslationQueue::start(f.store.clone(), t.clone(), settings(3, 1), timing(), sink, no_glossary());
    let seg = segment(&f, "x");
    q.enqueue(&seg, &SessionTranslationOptions { target_language: "ja".into(), ..options() });
    q.enqueue(&TranscriptSegment { status: TranscriptStatus::Partial, ..seg.clone() }, &options());
    q.enqueue(&seg, &SessionTranslationOptions { model: " ".into(), ..options() });
    q.set_session_enabled(f.session.id, false);
    q.enqueue(&seg, &options());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(f.store.get_jobs_for_session(f.session.id).unwrap().is_empty());
    assert!(t.calls.lock().unwrap().is_empty());
    q.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_a_session_cancels_in_flight_work() {
    let f = fixture();
    let t = Scripted::new(vec![], Duration::from_secs(30));
    let (_, sink) = sink();
    let q = TranslationQueue::start(f.store.clone(), t.clone(), settings(3, 1), timing(), sink, no_glossary());
    let seg = segment(&f, "x");
    q.enqueue(&seg, &options());
    let calls = t.clone();
    wait_for(|| !calls.calls.lock().unwrap().is_empty()).await;
    q.set_session_enabled(f.session.id, false);
    let store = f.store.clone();
    let sid = f.session.id;
    wait_for(|| store.get_jobs_for_session(sid).unwrap()[0].state == TranslationJobState::Cancelled).await;
    assert_eq!(f.store.get_segment(seg.id).unwrap().unwrap().status, TranscriptStatus::Final);
    q.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_keeps_jobs_durable_and_restart_resumes_them() {
    let f = fixture();
    let slow = Scripted::new(vec![], Duration::from_secs(30));
    let (_, sink1) = sink();
    let q = TranslationQueue::start(f.store.clone(), slow.clone(), settings(3, 1), timing(), sink1, no_glossary());
    let seg = segment(&f, "x");
    q.enqueue(&seg, &options());
    let calls = slow.clone();
    wait_for(|| !calls.calls.lock().unwrap().is_empty()).await;
    q.shutdown().await;
    assert_eq!(f.store.get_jobs_for_session(f.session.id).unwrap()[0].state, TranslationJobState::Pending);

    let fast = Scripted::new(vec![Ok("恢复".into())], Duration::ZERO);
    let (_, sink2) = sink();
    let q2 = TranslationQueue::start(f.store.clone(), fast, settings(3, 1), timing(), sink2, no_glossary());
    let store = f.store.clone();
    wait_for(|| store.get_segment(seg.id).unwrap().unwrap().translation.as_deref() == Some("恢复")).await;
    q2.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrency_translates_in_parallel() {
    let f = fixture();
    let t = Scripted::new(vec![], Duration::from_millis(300));
    let (_, sink) = sink();
    let q = TranslationQueue::start(f.store.clone(), t.clone(), settings(3, 4), timing(), sink, no_glossary());
    let segs: Vec<_> = (0..4).map(|i| segment(&f, &format!("s{i}"))).collect();
    let started = std::time::Instant::now();
    for s in &segs {
        q.enqueue(s, &options());
    }
    let store = f.store.clone();
    wait_for(|| segs.iter().all(|s| store.get_segment(s.id).unwrap().unwrap().status == TranscriptStatus::Translated)).await;
    assert!(started.elapsed() < Duration::from_millis(900), "{:?}", started.elapsed());
    q.shutdown().await;
}
