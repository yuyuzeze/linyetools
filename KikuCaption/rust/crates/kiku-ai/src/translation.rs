//! Meeting-caption translation: the versioned prompt, the enqueue rule, the single-line translator
//! and the durable background queue.

use crate::chat::{backoff_delay, ApiError, ChatClient, ChatRequest};
use crate::glossary::Glossary;
use async_trait::async_trait;
use kiku_core::hotwords::utf16_len;
use kiku_core::time::{now_utc, Instant};
use kiku_core::{
    SessionTranslationOptions, TranscriptSegment, TranscriptStatus, TranslationErrorCode, TranslationJob,
    TranslationJobState,
};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

// ----- prompt -----

/// Version stamped on new jobs.
pub const PROMPT_VERSION: i32 = 2;

pub fn prompt_supported(version: i32) -> bool {
    matches!(version, 1 | 2)
}

/// The prompt version to stamp for a language pair. Version 1 is a fixed Japanese→Chinese prompt,
/// so it is used only for ja→zh; every other pair needs the language-aware [`PROMPT_VERSION`].
/// (Callers must not hard-code `1`: a zh→ja or ja→en test would otherwise ask for Chinese output.)
pub fn prompt_version_for(source: &str, target: &str) -> i32 {
    if source.eq_ignore_ascii_case("ja") && target.eq_ignore_ascii_case("zh") {
        1
    } else {
        PROMPT_VERSION
    }
}

/// The system message for a job's recorded prompt version, with the meeting's glossary block
/// (spellings and known misrecognitions) in front of it and, when there is a glossary, a closing
/// line that restates the output language. The block is English reference text, and English text
/// at the end of a prompt made the models answer in English: with a glossary the target language
/// is therefore the last thing they read. Without terms there is no block and no closing line —
/// the versioned prompt alone, byte for byte. `None` for an unknown version (never a silent
/// upgrade). The caption is always a separate user message.
pub fn build_system_prompt(version: i32, source: &str, target: &str, glossary: &Glossary) -> Option<String> {
    let task = match version {
        1 => "你是日中会议实时翻译助手。\n\n将用户提供的日语会议字幕翻译成自然、简洁、准确的中文。\n\n规则：\n\
             1. 不总结。\n2. 不解释。\n3. 不扩写。\n4. 不回答原文中的问题。\n5. 保留人名、产品名和技术术语。\n\
             6. Azure、API、Sprint、Release、Teams等英文技术词可以保留。\n7. 只输出中文翻译结果。\n\
             8. 不添加“翻译：”、引号、Markdown或其他前缀。"
            .to_string(),
        2 => format!(
            "You are a professional real-time meeting translator.\n\n\
             Translate the provided meeting transcript from {} ({source}) into {} ({target}).\n\n\
             Rules:\n1. Preserve the original meaning.\n2. Do not summarize.\n3. Do not explain.\n\
             4. Do not add information.\n\
             5. Preserve product names, API names, code, identifiers and technical terms when appropriate.\n\
             6. Return only the translated text.{}",
            language_name(source),
            language_name(target),
            cantonese_rule(source, target)
        ),
        _ => return None,
    };
    let block = glossary.translation_prompt();
    if block.is_empty() {
        return Some(task);
    }
    Some(format!("{block}\n{task}\n\n{}", output_requirement(target)))
}

/// Cantonese into Chinese is a translation, not a change of script: the particles and words go
/// too. Empty for every other pair, so their prompt stays byte for byte.
fn cantonese_rule(source: &str, target: &str) -> &'static str {
    if kiku_core::language_tag(source) == "yue" && kiku_core::language_tag(target) == "zh" {
        "\n7. Write standard written Mandarin: Cantonese words and particles (嘅, 咗, 唔, 喺, 佢哋 …) do not stay."
    } else {
        ""
    }
}

/// The closing line of a prompt that carries a glossary: the answer is in the target language,
/// whatever the glossary says.
pub fn output_requirement(target: &str) -> String {
    format!(
        "Output only the translation, in {} ({target}). The glossary never changes the output language.",
        language_name(target)
    )
}

/// English name used inside the prompt; `zh` is explicitly Simplified Chinese.
pub fn language_name(code: &str) -> String {
    match kiku_core::language_tag(code).as_str() {
        "ja" => "Japanese".into(),
        "zh" => "Simplified Chinese".into(),
        "en" => "English".into(),
        "ko" => "Korean".into(),
        "yue" => "Cantonese".into(),
        "auto" | "und" => "the spoken language".into(),
        other => other.to_string(),
    }
}

// ----- enqueue rule -----

/// Translate a final line when it is not already in the target language. The target is the UI
/// language; the source is the segment's own language (Japanese locally, detected in API mode).
/// A Cantonese line (`yue`) is translated even in a Chinese-to-Chinese session: it becomes
/// Mandarin.
pub fn should_enqueue(segment: &TranscriptSegment, session: &SessionTranslationOptions) -> bool {
    (session.effective_enabled() || (session.enabled && kiku_core::language_tag(&segment.language) == "yue"))
        && matches!(segment.status, TranscriptStatus::Final | TranscriptStatus::TranslationFailed)
        && !segment.text.trim().is_empty()
        && segment.translation.as_deref().is_none_or(|t| t.trim().is_empty())
        && !kiku_core::same_language(&segment.language, &session.target_language)
}

// ----- translator -----

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranslationRequest {
    pub text: String,
    pub source_language: String,
    pub target_language: String,
    pub model: String,
    pub prompt_version: i32,
    /// The spellings of this meeting (dictionary + its own terms) and its known misrecognitions.
    /// Hints for the model only; the caption text is never changed.
    pub glossary: Glossary,
}

#[async_trait]
pub trait Translator: Send + Sync {
    async fn translate(&self, req: &TranslationRequest) -> Result<String, ApiError>;
}

pub const MAX_TRANSLATION_RESPONSE_BYTES: usize = 512 * 1024;

#[async_trait]
impl Translator for ChatClient {
    async fn translate(&self, req: &TranslationRequest) -> Result<String, ApiError> {
        let cfg = |m: &str| ApiError::new(TranslationErrorCode::InvalidConfig, m);
        let system = build_system_prompt(req.prompt_version, &req.source_language, &req.target_language, &req.glossary)
            .ok_or_else(|| cfg(&format!("不支持的翻译 Prompt 版本 {}。", req.prompt_version)))?;
        if req.model.trim().is_empty() {
            return Err(cfg("翻译 Model 未配置。"));
        }
        self.validated_endpoint()?;
        if req.text.trim().is_empty() {
            return Err(ApiError::new(TranslationErrorCode::InvalidResponse, "空文本不翻译。"));
        }
        let (limit, timeout) = {
            let s = self.settings().read().unwrap();
            (s.max_input_characters, s.timeout())
        };
        let len = utf16_len(&req.text);
        if len > limit {
            return Err(ApiError::new(
                TranslationErrorCode::InputTooLong,
                format!("字幕长度 {len} 超过上限 {limit}，拒绝发送。"),
            ));
        }
        tracing::info!(model = %req.model, src = %req.source_language, tgt = %req.target_language, v = req.prompt_version, "translating");
        let content = self
            .complete(
                &ChatRequest::text(
                    &req.model,
                    &system,
                    &req.text,
                    (len as u32 * 2 + 64).min(2048),
                    timeout,
                    MAX_TRANSLATION_RESPONSE_BYTES,
                ),
                false,
            )
            .await?;
        let out = content.trim();
        if out.is_empty() {
            return Err(ApiError::new(TranslationErrorCode::InvalidResponse, "翻译结果为空。"));
        }
        Ok(out.to_string())
    }
}

// ----- durable queue -----

/// The persistence the queue needs (implemented by the SQLite store).
pub trait JobStore: Send + Sync {
    fn get_segment(&self, id: Uuid) -> Result<Option<TranscriptSegment>, String>;
    fn create_job(&self, job: &TranslationJob) -> Result<(), String>;
    fn update_job(&self, job: &TranslationJob) -> Result<(), String>;
    fn active_job_for_segment(&self, segment_id: Uuid) -> Result<Option<TranslationJob>, String>;
    fn resumable_jobs(&self) -> Result<Vec<TranslationJob>, String>;
    fn recover_in_progress(&self) -> Result<usize, String>;
    fn jobs_for_session(&self, session_id: Uuid) -> Result<Vec<TranslationJob>, String>;
    fn set_segment_translation(&self, id: Uuid, text: Option<&str>, status: TranscriptStatus) -> Result<(), String>;
}

impl JobStore for kiku_storage::TranscriptStore {
    fn get_segment(&self, id: Uuid) -> Result<Option<TranscriptSegment>, String> {
        self.get_segment(id).map_err(|e| e.to_string())
    }
    fn create_job(&self, job: &TranslationJob) -> Result<(), String> {
        self.create_translation_job(job).map_err(|e| e.to_string())
    }
    fn update_job(&self, job: &TranslationJob) -> Result<(), String> {
        self.update_translation_job(job).map_err(|e| e.to_string())
    }
    fn active_job_for_segment(&self, segment_id: Uuid) -> Result<Option<TranslationJob>, String> {
        self.get_active_job_for_segment(segment_id).map_err(|e| e.to_string())
    }
    fn resumable_jobs(&self) -> Result<Vec<TranslationJob>, String> {
        self.get_resumable_jobs().map_err(|e| e.to_string())
    }
    fn recover_in_progress(&self) -> Result<usize, String> {
        self.recover_in_progress_jobs().map_err(|e| e.to_string())
    }
    fn jobs_for_session(&self, session_id: Uuid) -> Result<Vec<TranslationJob>, String> {
        self.get_jobs_for_session(session_id).map_err(|e| e.to_string())
    }
    fn set_segment_translation(&self, id: Uuid, text: Option<&str>, status: TranscriptStatus) -> Result<(), String> {
        self.set_segment_translation(id, text, status).map_err(|e| e.to_string())
    }
}

/// A job state transition, so the UI can update the matching caption in place.
#[derive(Debug, Clone, PartialEq)]
pub struct TranslationOutcome {
    pub segment_id: Uuid,
    pub state: TranslationJobState,
    pub translation: Option<String>,
    pub error: TranslationErrorCode,
}

pub type OutcomeSink = Arc<dyn Fn(TranslationOutcome) + Send + Sync>;

/// The glossary of a meeting, resolved when its job runs (the dictionary may have changed since
/// the job was queued). Called on a worker task; must not block for long.
pub type GlossaryProvider = Arc<dyn Fn(Uuid) -> Glossary + Send + Sync>;

#[derive(Debug, Clone)]
pub struct QueueTiming {
    pub poll_interval: Duration,
    pub retry_base: Duration,
    pub retry_max: Duration,
}

impl Default for QueueTiming {
    fn default() -> Self {
        Self { poll_interval: Duration::from_secs(1), retry_base: Duration::from_secs(1), retry_max: Duration::from_secs(60) }
    }
}

struct Inner {
    store: Arc<dyn JobStore>,
    translator: Arc<dyn Translator>,
    settings: crate::chat::SharedSettings,
    sink: OutcomeSink,
    glossary: GlossaryProvider,
    timing: QueueTiming,
    signals: mpsc::Sender<Uuid>,
    in_flight: Mutex<HashSet<Uuid>>,
    disabled_sessions: Mutex<HashSet<Uuid>>,
    session_tokens: Mutex<std::collections::HashMap<Uuid, CancellationToken>>,
    stop: CancellationToken,
}

/// SQLite is the source of truth (a Pending/RetryScheduled row is never lost); the bounded channel
/// and a periodic pump only schedule work. Enqueue never blocks the caller on the network.
pub struct TranslationQueue {
    inner: Arc<Inner>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl TranslationQueue {
    /// Recovers InProgress → Pending and starts the workers and the pump on the current runtime.
    pub fn start(
        store: Arc<dyn JobStore>,
        translator: Arc<dyn Translator>,
        settings: crate::chat::SharedSettings,
        timing: QueueTiming,
        sink: OutcomeSink,
        glossary: GlossaryProvider,
    ) -> Self {
        let (concurrency, capacity) = {
            let s = settings.read().unwrap();
            (s.effective_concurrency(), s.effective_queue_length())
        };
        match store.recover_in_progress() {
            Ok(n) if n > 0 => tracing::info!(count = n, "recovered in-progress translation jobs to pending"),
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "could not recover in-progress translation jobs"),
        }
        let (tx, rx) = mpsc::channel(capacity);
        let inner = Arc::new(Inner {
            store,
            translator,
            settings,
            sink,
            glossary,
            timing,
            signals: tx,
            in_flight: Mutex::new(HashSet::new()),
            disabled_sessions: Mutex::new(HashSet::new()),
            session_tokens: Mutex::new(Default::default()),
            stop: CancellationToken::new(),
        });
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        let mut tasks = Vec::new();
        for _ in 0..concurrency {
            let (i, r) = (inner.clone(), rx.clone());
            tasks.push(tokio::spawn(async move { worker(i, r).await }));
        }
        let i = inner.clone();
        tasks.push(tokio::spawn(async move { pump(i).await }));
        Self { inner, tasks: Mutex::new(tasks) }
    }

    pub fn enqueue(&self, segment: &TranscriptSegment, session: &SessionTranslationOptions) {
        let inner = &self.inner;
        if inner.disabled_sessions.lock().unwrap().contains(&segment.session_id) || !should_enqueue(segment, session) {
            return;
        }
        if session.model.trim().is_empty() {
            tracing::warn!("skipping translation enqueue: the session snapshot has no model");
            return;
        }
        if let Ok(Some(_)) = inner.store.active_job_for_segment(segment.id) {
            return;
        }
        let now = now_utc();
        let job = TranslationJob {
            id: Uuid::new_v4(),
            session_id: segment.session_id,
            segment_id: segment.id,
            state: TranslationJobState::Pending,
            attempt_count: 0,
            // A Cantonese line names its own source, so the prompt asks for Mandarin.
            source_language: if kiku_core::language_tag(&segment.language) == "yue" { "yue".into() } else { session.source_language.clone() },
            target_language: session.target_language.clone(),
            prompt_version: session.prompt_version,
            model: session.model.clone(),
            next_attempt_at: None,
            last_error_code: None,
            created_at: now,
            updated_at: now,
        };
        if let Err(e) = inner.store.create_job(&job) {
            tracing::debug!(error = %e, "translation job already exists; skipping");
            return;
        }
        emit(inner, job.segment_id, TranslationJobState::Pending, None, TranslationErrorCode::None);
        // Best-effort wake; when the channel is full the pump picks the durable row up.
        let _ = inner.signals.try_send(job.segment_id);
    }

    /// Disabling cancels in-flight HTTP for the session and marks its active jobs Cancelled;
    /// re-enabling affects only future captions.
    pub fn set_session_enabled(&self, session_id: Uuid, enabled: bool) {
        let inner = &self.inner;
        if enabled {
            inner.disabled_sessions.lock().unwrap().remove(&session_id);
            inner.session_tokens.lock().unwrap().insert(session_id, CancellationToken::new());
            return;
        }
        inner.disabled_sessions.lock().unwrap().insert(session_id);
        session_token(inner, session_id).cancel();
        let jobs = inner.store.jobs_for_session(session_id).unwrap_or_default();
        for job in jobs.into_iter().filter(|j| j.state.is_active()) {
            mark_cancelled(inner, &job);
        }
    }

    /// Cancels in-flight work (jobs stay durable for the next run) and waits for the tasks.
    pub async fn shutdown(&self) {
        self.inner.stop.cancel();
        let tasks: Vec<_> = std::mem::take(&mut *self.tasks.lock().unwrap());
        for t in tasks {
            let _ = t.await;
        }
    }
}

fn session_token(inner: &Inner, session_id: Uuid) -> CancellationToken {
    inner.session_tokens.lock().unwrap().entry(session_id).or_default().clone()
}

fn emit(inner: &Inner, segment_id: Uuid, state: TranslationJobState, translation: Option<String>, error: TranslationErrorCode) {
    (inner.sink)(TranslationOutcome { segment_id, state, translation, error });
}

fn update(inner: &Inner, job: &TranslationJob, error: TranslationErrorCode, translation: Option<String>) {
    if let Err(e) = inner.store.update_job(job) {
        tracing::warn!(error = %e, "failed to update translation job");
    }
    emit(inner, job.segment_id, job.state, translation, error);
}

fn mark_cancelled(inner: &Inner, job: &TranslationJob) {
    let cancelled = TranslationJob {
        state: TranslationJobState::Cancelled,
        next_attempt_at: None,
        last_error_code: Some(TranslationErrorCode::Cancelled.to_string()),
        updated_at: now_utc(),
        ..job.clone()
    };
    update(inner, &cancelled, TranslationErrorCode::Cancelled, None);
}

async fn pump(inner: Arc<Inner>) {
    loop {
        match inner.store.resumable_jobs() {
            Ok(jobs) => {
                let now = now_utc();
                for job in jobs {
                    let due = job.next_attempt_at.is_none_or(|t: Instant| t <= now);
                    let disabled = inner.disabled_sessions.lock().unwrap().contains(&job.session_id);
                    let busy = inner.in_flight.lock().unwrap().contains(&job.segment_id);
                    if due && !disabled && !busy {
                        let _ = inner.signals.try_send(job.segment_id);
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "translation pump iteration failed"),
        }
        tokio::select! {
            _ = inner.stop.cancelled() => return,
            _ = tokio::time::sleep(inner.timing.poll_interval) => {}
        }
    }
}

async fn worker(inner: Arc<Inner>, rx: Arc<tokio::sync::Mutex<mpsc::Receiver<Uuid>>>) {
    loop {
        let next = tokio::select! {
            _ = inner.stop.cancelled() => return,
            id = async { rx.lock().await.recv().await } => id,
        };
        let Some(segment_id) = next else { return };
        if !inner.in_flight.lock().unwrap().insert(segment_id) {
            continue;
        }
        process(&inner, segment_id).await;
        inner.in_flight.lock().unwrap().remove(&segment_id);
    }
}

async fn process(inner: &Inner, segment_id: Uuid) {
    let Ok(Some(job)) = inner.store.active_job_for_segment(segment_id) else { return };
    if inner.disabled_sessions.lock().unwrap().contains(&job.session_id) {
        mark_cancelled(inner, &job);
        return;
    }
    if job.next_attempt_at.is_some_and(|t| t > now_utc()) {
        return;
    }
    let segment = match inner.store.get_segment(segment_id) {
        Ok(Some(s)) => s,
        _ => {
            let failed = TranslationJob {
                state: TranslationJobState::FailedPermanent,
                last_error_code: Some(TranslationErrorCode::InvalidConfig.to_string()),
                ..job
            };
            update(inner, &failed, TranslationErrorCode::InvalidConfig, None);
            return;
        }
    };
    if segment.status == TranscriptStatus::Translated || segment.translation.as_deref().is_some_and(|t| !t.trim().is_empty()) {
        update(inner, &TranslationJob { state: TranslationJobState::Succeeded, ..job }, TranslationErrorCode::None, segment.translation);
        return;
    }

    let job = TranslationJob { state: TranslationJobState::InProgress, updated_at: now_utc(), ..job };
    let _ = inner.store.update_job(&job);
    emit(inner, segment_id, TranslationJobState::InProgress, None, TranslationErrorCode::None);

    let mut model = job.model.clone();
    if model.trim().is_empty() {
        // Legacy (pre-v4) job: fall back to the live model.
        model = inner.settings.read().unwrap().model.clone();
        tracing::warn!(model = %model, "translation job has no snapshotted model; using the current model");
    }
    let req = TranslationRequest {
        text: segment.text.clone(),
        source_language: job.source_language.clone(),
        target_language: job.target_language.clone(),
        model,
        prompt_version: job.prompt_version,
        glossary: (inner.glossary)(job.session_id),
    };
    let session_cancel = session_token(inner, job.session_id);
    let result = tokio::select! {
        r = inner.translator.translate(&req) => Some(r),
        _ = session_cancel.cancelled() => None,
        _ = inner.stop.cancelled() => None,
    };
    match result {
        None if inner.disabled_sessions.lock().unwrap().contains(&job.session_id) => mark_cancelled(inner, &job),
        None => {
            // Stopping: keep the job durable for the next run.
            let pending = TranslationJob { state: TranslationJobState::Pending, updated_at: now_utc(), ..job };
            update(inner, &pending, TranslationErrorCode::None, None);
        }
        Some(Ok(_)) if inner.disabled_sessions.lock().unwrap().contains(&job.session_id) => mark_cancelled(inner, &job),
        Some(Ok(text)) => {
            if let Err(e) = inner.store.set_segment_translation(segment_id, Some(&text), TranscriptStatus::Translated) {
                tracing::warn!(error = %e, "failed to store translation");
            }
            let done = TranslationJob { state: TranslationJobState::Succeeded, last_error_code: None, updated_at: now_utc(), ..job };
            update(inner, &done, TranslationErrorCode::None, Some(text));
        }
        Some(Err(e)) => handle_failure(inner, job, segment_id, e),
    }
}

fn handle_failure(inner: &Inner, job: TranslationJob, segment_id: Uuid, e: ApiError) {
    if e.code == TranslationErrorCode::Cancelled {
        let _ = inner.store.update_job(&TranslationJob { state: TranslationJobState::Pending, updated_at: now_utc(), ..job });
        return;
    }
    let attempts = job.attempt_count + 1;
    let max = inner.settings.read().unwrap().effective_max_retries() as i32;
    if e.code.is_retryable() && attempts <= max {
        let delay = backoff_delay(attempts as u32, e.retry_after, rand::random::<f64>(), inner.timing.retry_base, inner.timing.retry_max);
        let next = now_utc() + chrono::Duration::from_std(delay).unwrap_or_default();
        let retry = TranslationJob {
            state: TranslationJobState::RetryScheduled,
            attempt_count: attempts,
            next_attempt_at: Some(next),
            last_error_code: Some(e.code.to_string()),
            updated_at: now_utc(),
            ..job
        };
        update(inner, &retry, e.code, None);
        tracing::warn!(attempt = attempts, max, delay_s = delay.as_secs_f64(), code = %e.code, "translation retry scheduled");
    } else {
        // Permanent: keep the original text; mark the caption TranslationFailed.
        let _ = inner.store.set_segment_translation(segment_id, None, TranscriptStatus::TranslationFailed);
        let failed = TranslationJob {
            state: TranslationJobState::FailedPermanent,
            attempt_count: attempts,
            next_attempt_at: None,
            last_error_code: Some(e.code.to_string()),
            updated_at: now_utc(),
            ..job
        };
        update(inner, &failed, e.code, None);
        tracing::warn!(code = %e.code, attempts, "translation permanently failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_version_matches_the_language_pair() {
        assert_eq!(prompt_version_for("ja", "zh"), 1);
        assert_eq!(prompt_version_for("JA", "ZH"), 1);
        for (s, t) in [("zh", "ja"), ("ja", "en"), ("en", "zh"), ("zh", "en"), ("ko", "zh")] {
            let v = prompt_version_for(s, t);
            assert_eq!(v, PROMPT_VERSION, "{s}->{t}");
            assert!(build_system_prompt(v, s, t, &Glossary::default()).unwrap().contains(&language_name(t)));
        }
        let ko = build_system_prompt(PROMPT_VERSION, "ko", "en", &Glossary::default()).unwrap();
        assert!(ko.contains("Korean") && ko.contains("English"), "{ko}");
        assert!(build_system_prompt(99, "ja", "zh", &Glossary::default()).is_none());
    }

    #[test]
    fn the_glossary_comes_first_and_the_target_language_closes_the_prompt() {
        let g = Glossary::new(vec!["Gemini".into()], vec![("ジェミニ".into(), "Gemini".into())]);
        let block = g.translation_prompt();
        // Every target: the prompt ends with the output-language line, and the glossary sits in
        // front of the task (an English block at the end used to pull the answer into English).
        for (version, source, target, name) in [
            (1, "ja", "zh", "Simplified Chinese"),
            (2, "ja", "zh", "Simplified Chinese"),
            (2, "zh", "ja", "Japanese"),
            (2, "ja", "en", "English"),
            (2, "en", "zh", "Simplified Chinese"),
        ] {
            let system = build_system_prompt(version, source, target, &g).unwrap();
            let last = output_requirement(target);
            assert!(system.ends_with(&last), "v{version} {source}->{target}: {system}");
            assert!(last.contains(name) && last.contains("The glossary never changes the output language."), "{last}");
            assert!(system.starts_with(&block), "v{version} {source}->{target}: {system}");
            let plain = build_system_prompt(version, source, target, &Glossary::default()).unwrap();
            assert!(system.contains(&plain) && system.ends_with(&last), "the task itself is unchanged");
            // The last sentence the model reads is about the output language, not about spellings.
            assert!(!system.trim_end().ends_with(&block.trim_end()), "{system}");
        }
        assert!(block.contains("GLOSSARY (spellings for this meeting): Gemini"));
        assert!(block.contains("Known misrecognitions: ジェミニ → Gemini"));
        // No glossary: the versioned prompt alone, byte for byte.
        let plain = build_system_prompt(2, "ja", "zh", &Glossary::default()).unwrap();
        assert!(!plain.contains("GLOSSARY") && !plain.contains("output language") && plain.ends_with("Return only the translated text."));
    }

    fn segment(language: &str) -> TranscriptSegment {
        TranscriptSegment {
            id: Uuid::nil(),
            session_id: Uuid::nil(),
            start: Duration::ZERO,
            end: Duration::from_secs(1),
            language: language.into(),
            text: "hello".into(),
            translation: None,
            status: TranscriptStatus::Final,
            confidence: None,
            speaker: None,
            created_at: now_utc(),
        }
    }

    fn session(target: &str) -> SessionTranslationOptions {
        SessionTranslationOptions {
            source_language: "ja".into(),
            target_language: target.into(),
            enabled: true,
            model: "m".into(),
            prompt_version: 2,
        }
    }

    #[test]
    fn same_language_as_the_ui_is_not_translated() {
        assert!(should_enqueue(&segment("ja"), &session("zh")));
        assert!(should_enqueue(&segment("en"), &session("zh")));
        assert!(!should_enqueue(&segment("zh"), &session("zh")));
        assert!(!should_enqueue(&segment("zh-CN"), &session("zh")));
        assert!(!should_enqueue(&segment("ja-JP"), &session("ja")));
        assert!(should_enqueue(&segment("und"), &session("zh")));
        let mut off = session("zh");
        off.enabled = false;
        assert!(!should_enqueue(&segment("ja"), &off));
    }

    #[test]
    fn cantonese_is_translated_into_mandarin_even_in_a_chinese_session() {
        assert!(should_enqueue(&segment("yue"), &session("zh")));
        let mut zh_zh = session("zh");
        zh_zh.source_language = "zh".into();
        assert!(should_enqueue(&segment("yue"), &zh_zh));
        assert!(!should_enqueue(&segment("zh"), &zh_zh));
        zh_zh.enabled = false;
        assert!(!should_enqueue(&segment("yue"), &zh_zh));
        let p = build_system_prompt(2, "yue", "zh", &Glossary::default()).unwrap();
        assert!(p.contains("from Cantonese (yue) into Simplified Chinese (zh)") && p.contains("standard written Mandarin"));
        assert!(!build_system_prompt(2, "ja", "zh", &Glossary::default()).unwrap().contains("Mandarin"));
    }
}
