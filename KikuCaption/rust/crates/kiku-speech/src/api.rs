//! API mode: segmented, non-streaming captions.
//!
//! audio -> local VAD -> one speech segment at a time -> (optional speaker label) -> one
//! [`SegmentTranscriber`] request per segment, at most `max_concurrency` in flight -> finals in
//! strict segment order.
//!
//! Conventions:
//! * When the VAD enters speech and again when a segment is dispatched, an EMPTY
//!   [`CaptionEvent::Partial`] is emitted: "someone is speaking / being transcribed". API mode
//!   never has partial text.
//! * Empty or whitespace-only results are skipped (counted as `empty_candidate_count`).
//! * A failed request (the transcriber already retried per its own policy) is non-fatal: the
//!   segment is dropped, reported as [`CaptionEvent::SegmentFailed`] in its order position and
//!   counted as `failed_segment_count`; captioning continues.
//! * Long speech is split by the VAD itself (its max speech length).
//! * Stop: remaining queued audio is fed, the VAD is flushed and its last segments dispatched,
//!   then in-flight and queued requests get at most `stop_timeout` to finish; whatever is still
//!   outstanding is abandoned (logged with a count).

use crate::engines::{f32_to_i16, i16_to_f32, SegmentTranscriber, SpeechSegment, VadFactory, VoiceActivityDetector};
use crate::options::SpeechOptionsProvider;
use crate::pipeline::{CaptionEvent, CaptionMetrics, CaptionPipelineState, FinalizeReason};
use crate::speaker::{SpeakerConfig, SpeakerLabeler};
use crate::{SpeechError, SAMPLE_RATE};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq)]
pub struct ApiPipelineOptions {
    /// Requests in flight at once (settings `AsrApiMaxConcurrency`, default 2; at least 1).
    pub max_concurrency: usize,
    /// How long stop waits for outstanding requests.
    pub stop_timeout: Duration,
}

impl Default for ApiPipelineOptions {
    fn default() -> Self {
        Self { max_concurrency: 2, stop_timeout: Duration::from_secs(15) }
    }
}

/// Builds the API-mode tasks for one meeting. Cheap to clone; each `start` call is one session.
#[derive(Clone)]
pub struct SegmentedApiPipeline {
    transcriber: Arc<dyn SegmentTranscriber>,
    vad: VadFactory,
    provider: SpeechOptionsProvider,
    speakers: Option<SpeakerConfig>,
    options: ApiPipelineOptions,
}

impl SegmentedApiPipeline {
    pub fn new(transcriber: Arc<dyn SegmentTranscriber>, vad: VadFactory, provider: SpeechOptionsProvider) -> Self {
        Self { transcriber, vad, provider, speakers: None, options: ApiPipelineOptions::default() }
    }

    pub fn with_speakers(mut self, speakers: SpeakerConfig) -> Self {
        self.speakers = Some(speakers);
        self
    }

    pub fn with_options(mut self, options: ApiPipelineOptions) -> Self {
        self.options = options;
        self
    }

    /// Creates the VAD, then starts captioning `audio` (16 kHz mono i16 chunks). A VAD creation
    /// failure is returned here; nothing is spawned.
    pub async fn start<E>(
        &self,
        audio: mpsc::Receiver<Result<Arc<[i16]>, E>>,
        language: &str,
        events: mpsc::UnboundedSender<CaptionEvent>,
    ) -> Result<ApiCaptionSession, SpeechError>
    where
        E: std::fmt::Display + Send + 'static,
    {
        let _ = events.send(CaptionEvent::State(CaptionPipelineState::Starting));
        let factory = self.vad.clone();
        let vad = match tokio::task::spawn_blocking(move || factory()).await {
            Ok(Ok(vad)) => vad,
            Ok(Err(e)) => {
                let _ = events.send(CaptionEvent::State(CaptionPipelineState::Faulted));
                return Err(e);
            }
            Err(e) => {
                let _ = events.send(CaptionEvent::State(CaptionPipelineState::Faulted));
                return Err(SpeechError::new("internal", format!("VAD creation failed: {e}")));
            }
        };
        let shared = Arc::new(ApiShared::default());
        let cancel = CancellationToken::new();
        let worker = ApiWorker {
            transcriber: self.transcriber.clone(),
            provider: self.provider.clone(),
            language: language.to_string(),
            events,
            cancel: cancel.clone(),
            shared: shared.clone(),
            vad,
            speakers: self.speakers.as_ref().map(SpeakerLabeler::new),
            max_concurrency: self.options.max_concurrency.max(1),
            stop_timeout: self.options.stop_timeout,
            queue: VecDeque::new(),
            inflight: JoinSet::new(),
            task_seq: HashMap::new(),
            done: BTreeMap::new(),
            next_seq: 0,
            next_emit: 0,
            in_speech: false,
            flushing: false,
            last_final_end: Duration::ZERO,
        };
        let task = tokio::spawn(worker.run(audio));
        Ok(ApiCaptionSession { cancel, task, shared })
    }
}

/// A running API-mode session; same contract as [`crate::pipeline::CaptionSession`].
pub struct ApiCaptionSession {
    cancel: CancellationToken,
    task: JoinHandle<()>,
    shared: Arc<ApiShared>,
}

impl ApiCaptionSession {
    pub fn metrics(&self) -> CaptionMetrics {
        let a = lock(&self.shared.audio);
        let mut m = lock(&self.shared.metrics).clone();
        let secs = |n: u64| n as f64 / f64::from(SAMPLE_RATE);
        m.audio_received_seconds = secs(a.received);
        m.audio_finalized_seconds = secs(a.finalized);
        m.audio_discarded_seconds = secs(a.discarded);
        m.pending_audio_seconds = secs(a.outstanding);
        m.queue_depth_ms = a.outstanding * 1000 / u64::from(SAMPLE_RATE);
        m
    }

    /// True once the session has ended on its own (source ended or fault) or after `stop`.
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Requests a stop, then waits for the VAD flush and (bounded) outstanding requests.
    pub async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

/// Sample counters (16 kHz samples).
#[derive(Default)]
struct AudioCounters {
    received: u64,
    /// Segments that were transcribed (emitted, empty or failed).
    finalized: u64,
    /// Segments abandoned at stop.
    discarded: u64,
    /// Segments queued or in flight.
    outstanding: u64,
}

#[derive(Default)]
struct ApiShared {
    metrics: Mutex<CaptionMetrics>,
    audio: Mutex<AudioCounters>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Job {
    seq: u64,
    start: Duration,
    end: Duration,
    speaker: Option<String>,
    flushed: bool,
    pcm: Vec<i16>,
    queued_at: Instant,
}

struct Done {
    seq: u64,
    start: Duration,
    end: Duration,
    speaker: Option<String>,
    flushed: bool,
    samples: u64,
    queued_at: Instant,
    elapsed: Duration,
    result: Result<String, SpeechError>,
}

struct ApiWorker {
    transcriber: Arc<dyn SegmentTranscriber>,
    provider: SpeechOptionsProvider,
    language: String,
    events: mpsc::UnboundedSender<CaptionEvent>,
    cancel: CancellationToken,
    shared: Arc<ApiShared>,
    vad: Box<dyn VoiceActivityDetector>,
    speakers: Option<SpeakerLabeler>,
    max_concurrency: usize,
    stop_timeout: Duration,
    queue: VecDeque<Job>,
    inflight: JoinSet<Done>,
    /// Request task -> (seq, segment) so a lost task still releases its order slot.
    task_seq: HashMap<tokio::task::Id, Done>,
    done: BTreeMap<u64, Done>,
    next_seq: u64,
    next_emit: u64,
    in_speech: bool,
    /// True while dispatching the segments produced by the stop flush.
    flushing: bool,
    last_final_end: Duration,
}

impl ApiWorker {
    async fn run<E: std::fmt::Display>(mut self, mut audio: mpsc::Receiver<Result<Arc<[i16]>, E>>) {
        self.emit(CaptionEvent::State(CaptionPipelineState::Running));
        let mut faulted = false;
        loop {
            tokio::select! {
                biased;
                Some(joined) = self.inflight.join_next_with_id(), if !self.inflight.is_empty() => self.on_joined(joined),
                item = audio.recv() => match item {
                    None => break,
                    Some(Ok(samples)) => self.feed(&samples).await,
                    Some(Err(e)) => {
                        self.fault(e.to_string());
                        faulted = true;
                        break;
                    }
                },
                _ = self.cancel.cancelled() => {
                    // Audio captured before the stop request is still transcribed.
                    while let Ok(Ok(samples)) = audio.try_recv() {
                        self.feed(&samples).await;
                    }
                    break;
                }
            }
        }
        drop(audio);

        self.vad.flush();
        self.flushing = true;
        self.drain_vad().await;
        self.wait_outstanding().await;

        self.emit(CaptionEvent::State(if faulted { CaptionPipelineState::Faulted } else { CaptionPipelineState::Stopped }));
    }

    fn fault(&self, message: String) {
        tracing::error!(%message, "API caption pipeline faulted");
        self.emit(CaptionEvent::Faulted { message });
        self.cancel.cancel();
    }

    async fn feed(&mut self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        lock(&self.shared.audio).received += samples.len() as u64;
        self.vad.accept(&i16_to_f32(samples));
        let speech = self.vad.is_speech();
        if speech && !self.in_speech {
            self.activity();
        }
        self.in_speech = speech;
        self.drain_vad().await;
    }

    async fn drain_vad(&mut self) {
        while let Some(segment) = self.vad.pop() {
            self.enqueue(segment).await;
        }
    }

    fn activity(&self) {
        lock(&self.shared.metrics).partial_count += 1;
        self.emit(CaptionEvent::Partial { partial_text: String::new(), stable_text: String::new() });
    }

    /// Labels the segment (in order, so the clusterer sees speakers chronologically) and queues it.
    async fn enqueue(&mut self, segment: SpeechSegment) {
        if segment.samples.is_empty() {
            return;
        }
        let (start, end) = (segment.start, segment.end());
        let samples: Arc<[f32]> = segment.samples.into();
        let speaker = match self.speakers.as_mut() {
            Some(labeler) => labeler.label_samples(samples.clone()).await,
            None => None,
        };
        let pcm = f32_to_i16(&samples);
        lock(&self.shared.audio).outstanding += pcm.len() as u64;
        let seq = self.next_seq;
        self.next_seq += 1;
        self.queue.push_back(Job { seq, start, end, speaker, flushed: self.flushing, pcm, queued_at: Instant::now() });
        self.activity();
        self.launch();
    }

    fn launch(&mut self) {
        while self.inflight.len() < self.max_concurrency
            && let Some(job) = self.queue.pop_front()
        {
            let context = self.provider.transcribe_context(&self.language);
            let transcriber = self.transcriber.clone();
            let lost = Done {
                seq: job.seq,
                start: job.start,
                end: job.end,
                speaker: job.speaker.clone(),
                flushed: job.flushed,
                samples: job.pcm.len() as u64,
                queued_at: job.queued_at,
                elapsed: Duration::ZERO,
                result: Err(SpeechError::new("internal", "The transcription task was lost.")),
            };
            let handle = self.inflight.spawn(async move {
                let started = Instant::now();
                let result = transcriber.transcribe(&job.pcm, &context).await.map(|t| context.finish(t));
                Done {
                    seq: job.seq,
                    start: job.start,
                    end: job.end,
                    speaker: job.speaker,
                    flushed: job.flushed,
                    samples: job.pcm.len() as u64,
                    queued_at: job.queued_at,
                    elapsed: started.elapsed(),
                    result,
                }
            });
            self.task_seq.insert(handle.id(), lost);
        }
    }

    fn on_joined(&mut self, joined: Result<(tokio::task::Id, Done), tokio::task::JoinError>) {
        let done = match joined {
            Ok((id, done)) => {
                self.task_seq.remove(&id);
                done
            }
            Err(e) => match self.task_seq.remove(&e.id()) {
                Some(lost) => lost,
                None => return,
            },
        };
        self.done.insert(done.seq, done);
        self.emit_ready();
        self.launch();
    }

    /// Emits every completed segment whose predecessors have all been emitted.
    fn emit_ready(&mut self) {
        while let Some(done) = self.done.remove(&self.next_emit) {
            self.next_emit += 1;
            self.emit_done(done);
        }
    }

    fn emit_done(&mut self, done: Done) {
        {
            let mut a = lock(&self.shared.audio);
            a.outstanding = a.outstanding.saturating_sub(done.samples);
            a.finalized += done.samples;
        }
        let audio_seconds = done.samples as f64 / f64::from(SAMPLE_RATE);
        let mut m = lock(&self.shared.metrics);
        match done.result {
            Ok(text) => {
                m.last_inference_ms = done.elapsed.as_millis() as u64;
                m.rtf = if audio_seconds > 0.0 { done.elapsed.as_secs_f64() / audio_seconds } else { 0.0 };
                let text = text.trim();
                if text.is_empty() {
                    m.empty_candidate_count += 1;
                    return;
                }
                m.final_count += 1;
                m.final_latency_ms = done.queued_at.elapsed().as_millis() as u64;
                m.final_latency_total_ms += m.final_latency_ms;
                drop(m);
                let start = done.start.max(self.last_final_end);
                let end = done.end.max(start);
                self.last_final_end = end;
                let reason = if done.flushed { FinalizeReason::FlushRequested } else { FinalizeReason::Silence };
                let language = kiku_core::segment_language(&self.language, text);
                self.emit(CaptionEvent::Final { text: text.to_string(), start, end, reason, speaker: done.speaker, language });
            }
            Err(e) => {
                m.failed_segment_count += 1;
                drop(m);
                tracing::warn!(code = %e.code, "segment transcription failed; segment dropped");
                self.emit(CaptionEvent::SegmentFailed { start: done.start, end: done.end, code: e.code, message: e.message });
            }
        }
    }

    /// Waits for queued and in-flight requests; bounded by `stop_timeout` once a stop was
    /// requested (unbounded while the source simply ended and nobody asked to stop).
    async fn wait_outstanding(&mut self) {
        let cancel = self.cancel.clone();
        let timeout = self.stop_timeout;
        let deadline = async move {
            cancel.cancelled().await;
            tokio::time::sleep(timeout).await;
        };
        tokio::pin!(deadline);
        while !self.inflight.is_empty() {
            tokio::select! {
                biased;
                Some(joined) = self.inflight.join_next_with_id() => self.on_joined(joined),
                _ = &mut deadline => break,
            }
        }
        let abandoned = self.inflight.len() + self.queue.len();
        if abandoned == 0 {
            return;
        }
        tracing::warn!(abandoned, "stop timed out; outstanding segment requests were abandoned");
        self.inflight.abort_all();
        while self.inflight.join_next().await.is_some() {}
        let mut a = lock(&self.shared.audio);
        let lost: u64 = self.task_seq.drain().map(|(_, d)| d.samples).sum::<u64>()
            + self.queue.drain(..).map(|j| j.pcm.len() as u64).sum::<u64>();
        a.outstanding = a.outstanding.saturating_sub(lost);
        a.discarded += lost;
        drop(a);
        // Completed segments stuck behind an abandoned one are still delivered, in order.
        let rest: Vec<Done> = std::mem::take(&mut self.done).into_values().collect();
        for done in rest {
            self.emit_done(done);
        }
    }

    fn emit(&self, event: CaptionEvent) {
        let _ = self.events.send(event);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::options::SpeechOptions;
    use crate::TranscribeContext;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A VAD that treats every non-zero sample as speech and zeros as silence; a segment closes
    /// at the first zero after speech (or at flush).
    pub(crate) struct ThresholdVad {
        pos: u64,
        current: Option<SpeechSegment>,
        ready: VecDeque<SpeechSegment>,
    }

    impl ThresholdVad {
        pub(crate) fn factory() -> VadFactory {
            Arc::new(|| Ok(Box::new(ThresholdVad { pos: 0, current: None, ready: VecDeque::new() }) as Box<dyn VoiceActivityDetector>))
        }
    }

    impl VoiceActivityDetector for ThresholdVad {
        fn accept(&mut self, samples: &[f32]) {
            for &s in samples {
                if s != 0.0 {
                    let start = Duration::from_micros(self.pos * 1_000_000 / u64::from(SAMPLE_RATE));
                    self.current.get_or_insert_with(|| SpeechSegment { start, samples: Vec::new() }).samples.push(s);
                } else if let Some(seg) = self.current.take() {
                    self.ready.push_back(seg);
                }
                self.pos += 1;
            }
        }
        fn flush(&mut self) {
            if let Some(seg) = self.current.take() {
                self.ready.push_back(seg);
            }
        }
        fn pop(&mut self) -> Option<SpeechSegment> {
            self.ready.pop_front()
        }
        fn is_speech(&self) -> bool {
            self.current.is_some()
        }
    }

    /// Answers with the segment's first sample value as text, after a delay that makes the
    /// FIRST segment slowest (out-of-order completion). Sample value 7 -> empty text, 9 -> error.
    struct Scripted {
        calls: Arc<AtomicUsize>,
        max_seen: Arc<AtomicUsize>,
        running: Arc<AtomicUsize>,
        delay: Box<dyn Fn(i16) -> Duration + Send + Sync>,
    }

    #[async_trait]
    impl SegmentTranscriber for Scripted {
        async fn transcribe(&self, pcm: &[i16], context: &TranscribeContext) -> Result<String, SpeechError> {
            assert_eq!(context.language, "ja");
            self.calls.fetch_add(1, Ordering::SeqCst);
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_seen.fetch_max(now, Ordering::SeqCst);
            let v = pcm[0];
            tokio::time::sleep((self.delay)(v)).await;
            self.running.fetch_sub(1, Ordering::SeqCst);
            match v {
                7 => Ok("   ".into()),
                9 => Err(SpeechError::new("http_401", "unauthorized")),
                _ => Ok(format!(" {v} ")),
            }
        }
    }

    struct Rig {
        pipeline: SegmentedApiPipeline,
        calls: Arc<AtomicUsize>,
        max_seen: Arc<AtomicUsize>,
    }

    fn rig(delay: impl Fn(i16) -> Duration + Send + Sync + 'static, options: ApiPipelineOptions) -> Rig {
        let (calls, max_seen) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let t = Scripted {
            calls: calls.clone(),
            max_seen: max_seen.clone(),
            running: Arc::new(AtomicUsize::new(0)),
            delay: Box::new(delay),
        };
        let pipeline = SegmentedApiPipeline::new(Arc::new(t), ThresholdVad::factory(), SpeechOptionsProvider::new(SpeechOptions::default()))
            .with_options(options);
        Rig { pipeline, calls, max_seen }
    }

    /// One 1.5 s segment of `value` followed by 0.1 s of silence.
    fn segment(value: i16) -> Arc<[i16]> {
        let mut v = vec![value; 24_000];
        v.extend(std::iter::repeat_n(0, 1_600));
        v.into()
    }

    async fn collect(mut rx: mpsc::UnboundedReceiver<CaptionEvent>) -> Vec<CaptionEvent> {
        let mut out = Vec::new();
        while let Some(e) = rx.recv().await {
            out.push(e);
        }
        out
    }

    fn finals(events: &[CaptionEvent]) -> Vec<(String, Option<String>)> {
        events
            .iter()
            .filter_map(|e| match e {
                CaptionEvent::Final { text, speaker, .. } => Some((text.clone(), speaker.clone())),
                _ => None,
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn finals_keep_segment_order_despite_out_of_order_completion() {
        // Segment 1 takes 5 s, 2 takes 3 s, the rest 1 s.
        let r = rig(|v| Duration::from_secs(match v { 1 => 5, 2 => 3, _ => 1 }), ApiPipelineOptions::default());
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(16);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = r.pipeline.start(rx, "ja", ev_tx).await.unwrap();
        for v in [1, 2, 3, 7, 4, 9, 5] {
            tx.send(Ok(segment(v))).await.unwrap();
        }
        drop(tx);
        while !session.is_finished() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let metrics = session.metrics();
        session.stop().await;
        let events = collect(ev_rx).await;
        let texts: Vec<_> = finals(&events).into_iter().map(|(t, _)| t).collect();
        assert_eq!(texts, ["1", "2", "3", "4", "5"]);
        assert_eq!(r.calls.load(Ordering::SeqCst), 7);
        assert_eq!(r.max_seen.load(Ordering::SeqCst), 2);
        // The failure arrives in its order slot, between "4" and "5".
        let pos = |pred: &dyn Fn(&CaptionEvent) -> bool| events.iter().position(pred).unwrap();
        let failed = pos(&|e| matches!(e, CaptionEvent::SegmentFailed { code, .. } if code == "http_401"));
        assert!(pos(&|e| matches!(e, CaptionEvent::Final { text, .. } if text == "4")) < failed);
        assert!(failed < pos(&|e| matches!(e, CaptionEvent::Final { text, .. } if text == "5")));
        assert_eq!((metrics.final_count, metrics.empty_candidate_count, metrics.failed_segment_count), (5, 1, 1));
        assert!(events.iter().any(|e| matches!(e, CaptionEvent::Partial { partial_text, .. } if partial_text.is_empty())));
        assert!(matches!(events.last(), Some(CaptionEvent::State(CaptionPipelineState::Stopped))));
        // Timestamps follow the audio timeline: the second segment starts after 1.6 s.
        let starts: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                CaptionEvent::Final { start, .. } => Some(*start),
                _ => None,
            })
            .collect();
        assert_eq!(starts[1], Duration::from_millis(1_600));
    }

    #[tokio::test(start_paused = true)]
    async fn stop_flushes_the_open_segment_and_waits_for_it() {
        let r = rig(|_| Duration::from_secs(2), ApiPipelineOptions::default());
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(16);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = r.pipeline.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(vec![3i16; 16_000].into())).await.unwrap(); // speech still open
        session.stop().await;
        let events = collect(ev_rx).await;
        assert!(events.iter().any(|e| matches!(e, CaptionEvent::Final { text, reason: FinalizeReason::FlushRequested, .. } if text == "3")));
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn stop_abandons_requests_after_the_timeout() {
        let r = rig(|v| Duration::from_secs(if v == 1 { 1 } else { 600 }), ApiPipelineOptions { max_concurrency: 1, stop_timeout: Duration::from_secs(15) });
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(16);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = r.pipeline.start(rx, "ja", ev_tx).await.unwrap();
        for v in [1, 2, 3] {
            tx.send(Ok(segment(v))).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        let started = tokio::time::Instant::now();
        let metrics_probe = session.shared.clone();
        session.stop().await;
        assert!(started.elapsed() <= Duration::from_secs(16));
        let events = collect(ev_rx).await;
        assert_eq!(finals(&events), [("1".to_string(), None)]);
        let a = lock(&metrics_probe.audio);
        assert_eq!((a.outstanding, a.discarded), (0, 48_000));
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn segments_are_labelled_by_speaker() {
        let r = rig(|_| Duration::from_millis(10), ApiPipelineOptions::default());
        let p = r.pipeline.with_speakers(SpeakerConfig::new(Arc::new(crate::speaker::tests::SignEmbedder)));
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(16);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        for v in [3, -4, 5] {
            tx.send(Ok(segment(v))).await.unwrap();
        }
        drop(tx);
        while !session.is_finished() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        session.stop().await;
        let labels: Vec<_> = finals(&collect(ev_rx).await).into_iter().map(|(_, s)| s.unwrap()).collect();
        assert_eq!(labels, ["S1", "S2", "S1"]);
    }

    #[tokio::test]
    async fn vad_failure_is_returned_from_start() {
        let r = rig(|_| Duration::ZERO, ApiPipelineOptions::default());
        let p = SegmentedApiPipeline { vad: Arc::new(|| Err(SpeechError::new("vad_missing", "no silero"))), ..r.pipeline };
        let (_tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(1);
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        assert_eq!(p.start(rx, "ja", ev_tx).await.err().unwrap().code, "vad_missing");
    }

    #[tokio::test(start_paused = true)]
    async fn source_error_faults_after_finishing_started_segments() {
        let r = rig(|_| Duration::from_secs(1), ApiPipelineOptions::default());
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(16);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = r.pipeline.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(segment(2))).await.unwrap();
        tx.send(Err("device lost".into())).await.unwrap();
        session.stop().await;
        let events = collect(ev_rx).await;
        assert_eq!(finals(&events), [("2".to_string(), None)]);
        assert!(matches!(events.last(), Some(CaptionEvent::State(CaptionPipelineState::Faulted))));
    }
}
