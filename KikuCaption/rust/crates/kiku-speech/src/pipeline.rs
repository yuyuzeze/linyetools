//! The realtime caption pipeline (port of `RealtimeCaptionPipeline`):
//! audio -> complete-utterance buffer -> periodic full re-transcription -> stabilizer and
//! finalizer -> partial/final events.
//!
//! Every cycle sends the WHOLE current utterance to the recognizer. Buffer samples are removed only
//! in exactly the length of a snapshot that was just decided on, so audio that arrived while an
//! inference was running is never dropped and carries over into the next utterance.
//!
//! One recognition runs at a time and is never cancelled midway (a blocking model call cannot be
//! interrupted). Stop therefore waits for the in-flight cycle, then runs one bounded final pass
//! over whatever is still buffered.
//!
//! This is the local mode ([`crate::LocalCtcRecognizer`]). With a [`SpeakerConfig`], every
//! finalized utterance is embedded and labelled ("S1", ...); all finals cut from one utterance
//! share its label.

use crate::options::SpeechOptionsProvider;
use crate::prewarm::{RecognizerFactory, SpeechRecognizerPrewarmer};
use crate::speaker::{SpeakerConfig, SpeakerLabeler};
use crate::stabilization::{
    caption_text, evaluate, FinalizeReason, FinalizerSignals, ProgressiveCaptionOptions, ShortFragmentGate,
    TranscriptStabilizer,
};
use crate::{final_text, SpeechError, SpeechRecognizer, SAMPLE_RATE};
use kiku_core::{TranscriptSegment, TranscriptUpdate, TranscriptUpdateKind};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const SAMPLES_PER_SECOND: usize = SAMPLE_RATE as usize;
/// Sub-100 ms leftovers (below one phoneme) are not worth a recognition pass.
const MIN_SNAPSHOT_SAMPLES: usize = SAMPLES_PER_SECOND / 10;
/// ~10 ms windows (the capture chunk granularity) for the loud-audio scan.
const LOUD_WINDOW_SAMPLES: usize = 160;
/// Bound for the one final recognition pass at stop.
const STOP_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionPipelineState {
    Idle,
    Starting,
    Running,
    Stopped,
    Faulted,
}

/// Events for the UI. Caption text never reaches the logs; only counts and codes do.
#[derive(Debug, Clone, PartialEq)]
pub enum CaptionEvent {
    State(CaptionPipelineState),
    /// Local mode: the live hypothesis. API mode: always both empty, meaning "speech detected /
    /// a segment is being transcribed" (an activity indicator, no text).
    Partial { partial_text: String, stable_text: String },
    /// A finished caption. `speaker` is "S1", "S2", ... when speaker labels are enabled.
    Final { text: String, start: Duration, end: Duration, reason: FinalizeReason, speaker: Option<String> },
    /// API mode, non-fatal: one segment could not be transcribed (after the transcriber's own
    /// retries) and was dropped; captioning continues. Emitted in segment order.
    SegmentFailed { start: Duration, end: Duration, code: String, message: String },
    Faulted { message: String },
}

/// Performance and back-pressure metrics. The audio-accounting fields are filled in from the
/// buffer by [`CaptionSession::metrics`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CaptionMetrics {
    pub partial_count: u64,
    pub final_count: u64,
    pub rtf: f64,
    pub last_inference_ms: u64,
    pub partial_latency_ms: u64,
    pub final_latency_ms: u64,
    pub queue_depth_ms: u64,
    pub skipped_cycles: u64,
    pub audio_received_seconds: f64,
    pub audio_finalized_seconds: f64,
    pub audio_discarded_seconds: f64,
    pub pending_audio_seconds: f64,
    pub empty_candidate_count: u64,
    /// API mode: segments dropped after a failed request.
    pub failed_segment_count: u64,
}

/// Complete-utterance buffer, guarded by one lock. Everything accumulated since the previous
/// final boundary; only ever shrunk by [`CaptionWorker::remove_finalized_prefix`].
struct Buffer {
    utterance: Vec<i16>,
    /// Start of the utterance on the audio timeline.
    utterance_start: Duration,
    /// Wall-clock start of the utterance, for the max-wait rule.
    wall_start: Instant,
    silence_ms: u64,
    /// True once any ingested chunk of the CURRENT utterance was above the silence threshold.
    loud: bool,
    /// Samples ever ingested; also the audio timeline position of the next sample.
    received_samples: u64,
    finalized_samples: u64,
    discarded_samples: u64,
    ended: bool,
    faulted: Option<String>,
}

struct Shared {
    buffer: Mutex<Buffer>,
    metrics: Mutex<CaptionMetrics>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn samples_to_duration(samples: u64) -> Duration {
    Duration::from_micros(samples * 1_000_000 / SAMPLE_RATE as u64)
}

fn rms(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s) / 32768.0;
            v * v
        })
        .sum();
    (sum / samples.len() as f64).sqrt()
}

/// True if any ~10 ms window reaches the threshold. Short windows keep a brief loud moment from
/// being diluted by the quiet audio around it.
fn has_loud_audio(samples: &[i16], threshold: f64) -> bool {
    samples.chunks(LOUD_WINDOW_SAMPLES).any(|w| rms(w) >= threshold)
}

/// Builds the captioning tasks for one meeting. Cheap to clone; each `start` call is one session.
#[derive(Clone)]
pub struct RealtimeCaptionPipeline {
    provider: SpeechOptionsProvider,
    options: ProgressiveCaptionOptions,
    factory: RecognizerFactory,
    prewarmer: Option<Arc<SpeechRecognizerPrewarmer>>,
    speakers: Option<SpeakerConfig>,
}

impl RealtimeCaptionPipeline {
    pub fn new(factory: RecognizerFactory, options: ProgressiveCaptionOptions, provider: SpeechOptionsProvider) -> Self {
        Self { provider, options, factory, prewarmer: None, speakers: None }
    }

    /// Labels every final with a speaker ("S1", ...). Without it `speaker` is always `None`.
    pub fn with_speakers(mut self, speakers: SpeakerConfig) -> Self {
        self.speakers = Some(speakers);
        self
    }

    /// Takes the recognizer from the prewarmer (already loaded) instead of creating one.
    pub fn with_prewarmer(mut self, prewarmer: Arc<SpeechRecognizerPrewarmer>) -> Self {
        self.prewarmer = Some(prewarmer);
        self
    }

    /// Acquires and initializes the recognizer for `language`, then starts captioning `audio`
    /// (16 kHz mono i16 chunks). A failed model load is returned here; nothing is spawned.
    pub async fn start<E>(
        &self,
        audio: mpsc::Receiver<Result<Arc<[i16]>, E>>,
        language: &str,
        events: mpsc::UnboundedSender<CaptionEvent>,
    ) -> Result<CaptionSession, SpeechError>
    where
        E: std::fmt::Display + Send + 'static,
    {
        self.options.validate().map_err(|e| SpeechError::new("invalid_options", e))?;
        let _ = events.send(CaptionEvent::State(CaptionPipelineState::Starting));

        // Full config plus ONLY this language's prompt and hotwords.
        let speech_options = self.provider.for_language(language);
        let recognizer: Box<dyn SpeechRecognizer> = match &self.prewarmer {
            Some(prewarmer) => match prewarmer.acquire(&speech_options).await {
                Ok(r) => r,
                Err(e) => {
                    let _ = events.send(CaptionEvent::State(CaptionPipelineState::Faulted));
                    return Err(e);
                }
            },
            None => {
                let mut r = (self.factory)(&speech_options);
                if let Err(e) = r.initialize(&speech_options).await {
                    r.shutdown().await;
                    let _ = events.send(CaptionEvent::State(CaptionPipelineState::Faulted));
                    return Err(e);
                }
                r
            }
        };

        let session_id = Uuid::new_v4();
        let shared = Arc::new(Shared {
            buffer: Mutex::new(Buffer {
                utterance: Vec::new(),
                utterance_start: Duration::ZERO,
                wall_start: Instant::now(),
                silence_ms: 0,
                loud: false,
                received_samples: 0,
                finalized_samples: 0,
                discarded_samples: 0,
                ended: false,
                faulted: None,
            }),
            metrics: Mutex::new(CaptionMetrics::default()),
        });
        let cancel = CancellationToken::new();
        let ingest = tokio::spawn(ingest_loop(
            audio,
            shared.clone(),
            events.clone(),
            cancel.clone(),
            self.options.silence_rms_threshold,
        ));
        let worker = CaptionWorker {
            options: self.options.clone(),
            shared: shared.clone(),
            events,
            cancel: cancel.clone(),
            stabilizer: TranscriptStabilizer::new(&self.options, session_id, language),
            gate: ShortFragmentGate::default(),
            speakers: self.speakers.as_ref().map(SpeakerLabeler::new),
            session_id,
            seq: 0,
            stable_unchanged: 0,
            last_end: Duration::ZERO,
            last_final_end: Duration::ZERO,
            epoch: Instant::now(),
        };
        let task = tokio::spawn(worker.run(recognizer, ingest));
        Ok(CaptionSession { cancel, task, shared })
    }
}

/// A running captioning session. Dropping it without `stop` leaves the tasks running until the
/// audio source ends, so call `stop` on every path.
pub struct CaptionSession {
    cancel: CancellationToken,
    task: JoinHandle<()>,
    shared: Arc<Shared>,
}

impl CaptionSession {
    pub fn metrics(&self) -> CaptionMetrics {
        let mut m = lock(&self.shared.metrics).clone();
        let b = lock(&self.shared.buffer);
        let secs = |n: u64| n as f64 / SAMPLES_PER_SECOND as f64;
        let pending = b.utterance.len() as f64 / SAMPLES_PER_SECOND as f64;
        m.audio_received_seconds = secs(b.received_samples);
        m.audio_finalized_seconds = secs(b.finalized_samples);
        m.audio_discarded_seconds = secs(b.discarded_samples);
        m.pending_audio_seconds = pending;
        m.queue_depth_ms = (pending * 1000.0) as u64;
        m
    }

    /// True once the session has ended on its own (source ended or fault).
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Requests a stop, then waits for the in-flight cycle, the final flush and the worker shutdown.
    pub async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

/// Reads audio into the shared buffer until the source ends or the session is cancelled.
async fn ingest_loop<E: std::fmt::Display>(
    mut audio: mpsc::Receiver<Result<Arc<[i16]>, E>>,
    shared: Arc<Shared>,
    events: mpsc::UnboundedSender<CaptionEvent>,
    cancel: CancellationToken,
    silence_threshold: f64,
) {
    loop {
        // On stop, audio already queued in the channel is still ingested (recv is polled first),
        // so the final flush sees everything captured before the stop request.
        let item = tokio::select! {
            biased;
            item = audio.recv() => item,
            _ = cancel.cancelled() => audio.try_recv().ok(),
        };
        match item {
            None => break,
            Some(Ok(samples)) => ingest(&shared, &samples, silence_threshold),
            Some(Err(e)) => {
                record_fault(&shared, &events, &cancel, e.to_string());
                break;
            }
        }
    }
    // Set last, after every append (the cycle loop reads it before taking its snapshot).
    lock(&shared.buffer).ended = true;
}

fn ingest(shared: &Shared, samples: &[i16], silence_threshold: f64) {
    if samples.is_empty() {
        return;
    }
    let chunk_ms = samples.len() as u64 * 1000 / SAMPLE_RATE as u64;
    let level = rms(samples);
    let mut b = lock(&shared.buffer);
    if b.utterance.is_empty() {
        b.utterance_start = samples_to_duration(b.received_samples);
        b.wall_start = Instant::now();
        b.loud = false;
    }
    b.utterance.extend_from_slice(samples);
    b.received_samples += samples.len() as u64;
    if level < silence_threshold {
        b.silence_ms += chunk_ms;
    } else {
        b.silence_ms = 0;
        b.loud = true;
    }
}

fn record_fault(
    shared: &Shared,
    events: &mpsc::UnboundedSender<CaptionEvent>,
    cancel: &CancellationToken,
    message: String,
) {
    tracing::error!(%message, "realtime caption pipeline faulted");
    lock(&shared.buffer).faulted.get_or_insert_with(|| message.clone());
    let _ = events.send(CaptionEvent::Faulted { message });
    cancel.cancel();
}

/// The cycle loop: one recognition per partial interval over the whole utterance, then stabilize
/// and finalize. Owns the recognizer and shuts it down on every exit path.
struct CaptionWorker {
    options: ProgressiveCaptionOptions,
    shared: Arc<Shared>,
    events: mpsc::UnboundedSender<CaptionEvent>,
    cancel: CancellationToken,
    stabilizer: TranscriptStabilizer,
    gate: ShortFragmentGate,
    speakers: Option<SpeakerLabeler>,
    session_id: Uuid,
    seq: i64,
    stable_unchanged: u32,
    last_end: Duration,
    last_final_end: Duration,
    epoch: Instant,
}

impl CaptionWorker {
    async fn run(mut self, mut recognizer: Box<dyn SpeechRecognizer>, ingest: JoinHandle<()>) {
        self.emit(CaptionEvent::State(CaptionPipelineState::Running));
        let interval = Duration::from_millis(self.options.partial_interval_ms);

        loop {
            tokio::select! {
                _ = tokio::time::sleep(interval) => {}
                _ = self.cancel.cancelled() => break,
            }

            // `ended` is read in the same lock as the snapshot: once it is set, the snapshot holds
            // every ingested sample, so the final cycle cannot leave a tail behind.
            let (ended, snapshot, utterance_start) = {
                let b = lock(&self.shared.buffer);
                (b.ended, b.utterance.clone(), b.utterance_start)
            };
            let len = snapshot.len();

            if len < MIN_SNAPSHOT_SAMPLES {
                if ended {
                    if len > 0 {
                        lock(&self.shared.buffer).discarded_samples += len as u64;
                    }
                    break;
                }
                continue;
            }

            if let Err(e) = self.run_cycle(recognizer.as_mut(), &snapshot, utterance_start, ended).await {
                record_fault(&self.shared, &self.events, &self.cancel, e.message);
                break;
            }
            if ended {
                break;
            }
        }

        self.cancel.cancel();
        let _ = ingest.await;
        self.finalize_flush(recognizer.as_mut()).await;
        recognizer.shutdown().await;

        let faulted = lock(&self.shared.buffer).faulted.is_some();
        self.emit(CaptionEvent::State(if faulted {
            CaptionPipelineState::Faulted
        } else {
            CaptionPipelineState::Stopped
        }));
    }

    async fn run_cycle(
        &mut self,
        recognizer: &mut dyn SpeechRecognizer,
        snapshot: &[i16],
        utterance_start: Duration,
        ended: bool,
    ) -> Result<(), SpeechError> {
        let started = Instant::now();
        let updates = recognizer.recognize(snapshot).await?;
        let candidate = final_text(&updates);
        let elapsed = started.elapsed();

        let audio_seconds = snapshot.len() as f64 / SAMPLES_PER_SECOND as f64;
        {
            let mut m = lock(&self.shared.metrics);
            if candidate.trim().is_empty() {
                m.empty_candidate_count += 1;
            }
            let elapsed_ms = elapsed.as_millis() as u64;
            m.last_inference_ms = elapsed_ms;
            m.partial_latency_ms = elapsed_ms;
            m.rtf = if audio_seconds > 0.0 { elapsed.as_secs_f64() / audio_seconds } else { 0.0 };
            if elapsed > Duration::from_millis(self.options.partial_interval_ms) {
                m.skipped_cycles += 1; // behind real time: the back-pressure signal
            }
        }

        // The snapshot is the complete utterance so far, so this is the true end of everything
        // transcribed in this cycle.
        let end_time = utterance_start + Duration::from_secs_f64(audio_seconds);
        self.last_end = end_time;
        let update = self.candidate_update(utterance_start, end_time, candidate);
        let result = self.stabilizer.process(&update);
        self.stable_unchanged = if result.stable_advanced { 0 } else { self.stable_unchanged + 1 };
        lock(&self.shared.metrics).partial_count += 1;
        self.emit(CaptionEvent::Partial {
            partial_text: result.partial_text.clone(),
            stable_text: result.stable_text.clone(),
        });

        let pending = if result.stable_text.is_empty() { &result.partial_text } else { &result.stable_text };
        let pending_runes = caption_text::significant_count(pending);
        let ends_with_punct = caption_text::ends_with_sentence_punctuation(pending);
        let (silence_ms, loud, wait_seconds) = {
            let b = lock(&self.shared.buffer);
            (b.silence_ms, b.loud, b.wall_start.elapsed().as_secs_f64())
        };
        let signals = FinalizerSignals {
            has_pending_text: !result.stable_text.trim().is_empty() || !result.partial_text.trim().is_empty(),
            ends_with_sentence_punctuation: ends_with_punct,
            stable_unchanged_count: self.stable_unchanged,
            silence_ms,
            utterance_seconds: audio_seconds,
            wait_seconds,
            flush_requested: ended,
        };

        let reason = evaluate(&self.options, &signals);
        if reason == FinalizeReason::None {
            // Hallucination bound: the model saw the full utterance and found nothing, and the
            // utterance was silent throughout. Consume it so an endless silence cannot grow the
            // buffer past the max-sentence / max-wait limits.
            if !loud
                && (audio_seconds >= self.options.max_sentence_seconds
                    || wait_seconds >= self.options.max_wait_seconds)
            {
                let _ = self.stabilizer.flush(end_time);
                self.remove_finalized_prefix(snapshot.len(), end_time);
                self.after_decision();
            }
            return Ok(());
        }

        let now_ms = self.epoch.elapsed().as_millis() as u64;
        if self.gate.should_finalize(&self.options, reason, pending_runes, ends_with_punct, now_ms) {
            self.finalize_current(reason, end_time, snapshot).await;
        }
        Ok(())
    }

    fn candidate_update(&mut self, start: Duration, end: Duration, text: String) -> TranscriptUpdate {
        self.seq += 1;
        TranscriptUpdate {
            session_id: self.session_id,
            kind: TranscriptUpdateKind::FinalCandidate,
            start,
            end,
            text,
            confidence: None,
            sequence: self.seq,
        }
    }

    /// Emits the finals for this snapshot, then removes exactly `snapshot.len()` samples.
    async fn finalize_current(&mut self, reason: FinalizeReason, end_time: Duration, snapshot: &[i16]) {
        // Captured before the removal recomputes the flag for whatever audio remains.
        let had_loud = lock(&self.shared.buffer).loud;
        let segments = self.stabilizer.flush(end_time);
        if had_loud {
            self.emit_finals(segments, reason, Some(snapshot)).await;
        } else if !segments.is_empty() {
            tracing::debug!("suppressed a final from a silent utterance (hallucination guard)");
        }
        self.remove_finalized_prefix(snapshot.len(), end_time);
        self.after_decision();
    }

    /// Emits finals that all come from the utterance `audio` (one speaker label for all of them).
    /// Without audio (stop without a final pass) the previous label is reused.
    async fn emit_finals(&mut self, segments: Vec<TranscriptSegment>, reason: FinalizeReason, audio: Option<&[i16]>) {
        if segments.iter().all(|s| s.text.is_empty()) {
            return;
        }
        let speaker = match (self.speakers.as_mut(), audio) {
            (Some(labeler), Some(pcm)) => labeler.label_pcm(pcm).await,
            (Some(labeler), None) => labeler.label_pcm(&[]).await,
            (None, _) => None,
        };
        for segment in segments {
            self.emit_final(segment, reason, speaker.clone());
        }
    }

    /// Resets per-utterance state after a decision.
    fn after_decision(&mut self) {
        self.gate.reset();
        self.stable_unchanged = 0;
        let mut b = lock(&self.shared.buffer);
        b.silence_ms = 0;
        b.wall_start = Instant::now();
    }

    /// Removes exactly `snapshot_len` samples from the front. Samples that arrived during the
    /// inference remain and start the next utterance at `end_time`.
    fn remove_finalized_prefix(&mut self, snapshot_len: usize, end_time: Duration) {
        let mut b = lock(&self.shared.buffer);
        let remove = snapshot_len.min(b.utterance.len());
        b.utterance.drain(..remove);
        b.finalized_samples += remove as u64;
        b.utterance_start = if b.utterance.is_empty() { Duration::ZERO } else { end_time };
        b.loud = !b.utterance.is_empty() && has_loud_audio(&b.utterance, self.options.silence_rms_threshold);
    }

    /// Emits one final, keeping timestamps monotonic (never before the previous final's end).
    fn emit_final(&mut self, segment: TranscriptSegment, reason: FinalizeReason, speaker: Option<String>) {
        if segment.text.is_empty() {
            return;
        }
        let start = segment.start.max(self.last_final_end);
        let end = segment.end.max(start);
        self.last_final_end = end;
        {
            let silence_ms = lock(&self.shared.buffer).silence_ms;
            let mut m = lock(&self.shared.metrics);
            m.final_count += 1;
            m.final_latency_ms = silence_ms;
        }
        self.emit(CaptionEvent::Final { text: segment.text, start, end, reason, speaker });
    }

    async fn flush_stabilizer_only(&mut self, end_time: Duration) {
        let had_loud = lock(&self.shared.buffer).loud;
        let segments = self.stabilizer.flush(end_time);
        if had_loud {
            self.emit_finals(segments, FinalizeReason::FlushRequested, None).await;
        }
    }

    /// One bounded recognition over the trailing buffer at stop, so audio captured just before
    /// stop is not lost. If the pass fails, the audio stays buffered (reported as pending).
    async fn finalize_flush(&mut self, recognizer: &mut dyn SpeechRecognizer) {
        let (len, snapshot, utterance_start) = {
            let b = lock(&self.shared.buffer);
            (b.utterance.len(), b.utterance.clone(), b.utterance_start)
        };
        if len < MIN_SNAPSHOT_SAMPLES {
            if len > 0 {
                lock(&self.shared.buffer).discarded_samples += len as u64;
            }
            self.flush_stabilizer_only(self.last_end).await;
            return;
        }

        let candidate = match tokio::time::timeout(STOP_FLUSH_TIMEOUT, recognizer.recognize(&snapshot)).await {
            Ok(Ok(updates)) => final_text(&updates),
            Ok(Err(e)) => {
                tracing::warn!(code = %e.code, "final recognition failed at stop; trailing audio stays buffered");
                self.flush_stabilizer_only(self.last_end).await;
                return;
            }
            Err(_) => {
                tracing::warn!("final recognition timed out at stop; trailing audio stays buffered");
                self.flush_stabilizer_only(self.last_end).await;
                return;
            }
        };

        let end_time = utterance_start + Duration::from_secs_f64(len as f64 / SAMPLES_PER_SECOND as f64);
        self.last_end = end_time;
        let update = self.candidate_update(utterance_start, end_time, candidate);
        self.stabilizer.process(&update);

        let had_loud = lock(&self.shared.buffer).loud;
        let segments = self.stabilizer.flush(end_time);
        self.remove_finalized_prefix(len, end_time);
        if had_loud {
            self.emit_finals(segments, FinalizeReason::FlushRequested, Some(snapshot.as_slice())).await;
        } else if !segments.is_empty() {
            tracing::debug!("suppressed a final from a silent trailing utterance (hallucination guard)");
        }
    }

    fn emit(&self, event: CaptionEvent) {
        let _ = self.events.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::SpeechOptions;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Answers every buffer with one final candidate `"<samples>"` (the buffer length), or with an
    /// empty candidate, so the test can see exactly which snapshots were transcribed.
    struct Counting {
        calls: Arc<AtomicUsize>,
        shutdowns: Arc<AtomicUsize>,
        sizes: Arc<Mutex<Vec<usize>>>,
        text: Option<&'static str>,
    }

    #[async_trait]
    impl SpeechRecognizer for Counting {
        async fn initialize(&mut self, _: &SpeechOptions) -> Result<(), SpeechError> {
            Ok(())
        }
        async fn recognize(&mut self, pcm: &[i16]) -> Result<Vec<TranscriptUpdate>, SpeechError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            lock(&self.sizes).push(pcm.len());
            let text = self.text.map(str::to_string).unwrap_or_else(|| pcm.len().to_string());
            Ok(vec![TranscriptUpdate {
                session_id: Uuid::nil(),
                kind: TranscriptUpdateKind::FinalCandidate,
                start: Duration::ZERO,
                end: Duration::ZERO,
                text,
                confidence: None,
                sequence: 0,
            }])
        }
        async fn shutdown(&mut self) {
            self.shutdowns.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Harness {
        calls: Arc<AtomicUsize>,
        shutdowns: Arc<AtomicUsize>,
        sizes: Arc<Mutex<Vec<usize>>>,
    }

    fn pipeline(text: Option<&'static str>, options: ProgressiveCaptionOptions) -> (RealtimeCaptionPipeline, Harness) {
        let h = Harness {
            calls: Arc::new(AtomicUsize::new(0)),
            shutdowns: Arc::new(AtomicUsize::new(0)),
            sizes: Arc::new(Mutex::new(Vec::new())),
        };
        let (c, s, z) = (h.calls.clone(), h.shutdowns.clone(), h.sizes.clone());
        let factory: RecognizerFactory = Arc::new(move |_| {
            Box::new(Counting { calls: c.clone(), shutdowns: s.clone(), sizes: z.clone(), text })
        });
        let provider = SpeechOptionsProvider::new(SpeechOptions::default());
        (RealtimeCaptionPipeline::new(factory, options, provider), h)
    }

    fn fast_options() -> ProgressiveCaptionOptions {
        ProgressiveCaptionOptions { partial_interval_ms: 500, ..Default::default() }
    }

    fn loud_chunk(samples: usize) -> Arc<[i16]> {
        vec![8000i16; samples].into()
    }

    async fn collect(mut rx: mpsc::UnboundedReceiver<CaptionEvent>) -> Vec<CaptionEvent> {
        let mut out = Vec::new();
        while let Some(e) = rx.recv().await {
            out.push(e);
        }
        out
    }

    #[tokio::test(start_paused = true)]
    async fn source_end_flushes_the_whole_utterance_as_one_final() {
        let (p, h) = pipeline(None, fast_options());
        let (audio_tx, audio_rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(8);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(audio_rx, "ja", ev_tx).await.unwrap();

        // 1.5 s of loud audio, then the source ends.
        audio_tx.send(Ok(loud_chunk(16_000))).await.unwrap();
        audio_tx.send(Ok(loud_chunk(8_000))).await.unwrap();
        drop(audio_tx);

        session.stop().await;
        let events = collect(ev_rx).await;
        assert_eq!(h.shutdowns.load(Ordering::SeqCst), 1);
        assert!(matches!(events.last(), Some(CaptionEvent::State(CaptionPipelineState::Stopped))));
        // No sample is lost: the transcribed sizes end with the full 24000 samples.
        assert_eq!(*lock(&h.sizes).last().unwrap(), 24_000);
        let finals: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                CaptionEvent::Final { text, reason, speaker, .. } => Some((text.clone(), *reason, speaker.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(finals, vec![("24000".to_string(), FinalizeReason::FlushRequested, None)]);
    }

    #[tokio::test(start_paused = true)]
    async fn finals_carry_the_speaker_label_when_configured() {
        let (p, _h) = pipeline(None, fast_options());
        let p = p.with_speakers(SpeakerConfig::new(Arc::new(crate::speaker::tests::SignEmbedder)));
        let (audio_tx, audio_rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(8);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(audio_rx, "ja", ev_tx).await.unwrap();
        audio_tx.send(Ok(loud_chunk(24_000))).await.unwrap();
        drop(audio_tx);
        session.stop().await;
        let speakers: Vec<_> = collect(ev_rx)
            .await
            .into_iter()
            .filter_map(|e| match e {
                CaptionEvent::Final { speaker, .. } => Some(speaker),
                _ => None,
            })
            .collect();
        assert_eq!(speakers, vec![Some("S1".to_string())]);
    }

    #[tokio::test]
    async fn local_model_load_failure_is_returned_from_start() {
        use crate::local::{LocalCtcRecognizer, TranscriberLoader};
        let loader: TranscriberLoader = Arc::new(|_| Err(SpeechError::new("model_not_found", "missing")));
        let factory: RecognizerFactory = Arc::new(move |_| Box::new(LocalCtcRecognizer::new(loader.clone())));
        let p = RealtimeCaptionPipeline::new(factory, fast_options(), SpeechOptionsProvider::new(SpeechOptions::default()));
        let (_audio_tx, audio_rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(8);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let err = p.start(audio_rx, "ja", ev_tx).await.err().unwrap();
        assert_eq!(err.code, "model_not_found");
        assert_eq!(ev_rx.recv().await, Some(CaptionEvent::State(CaptionPipelineState::Starting)));
        assert_eq!(ev_rx.recv().await, Some(CaptionEvent::State(CaptionPipelineState::Faulted)));
    }

    #[tokio::test(start_paused = true)]
    async fn silent_utterance_is_never_emitted_as_text() {
        let (p, _h) = pipeline(Some("幻覚"), ProgressiveCaptionOptions { max_wait_seconds: 2.0, max_sentence_seconds: 1.0, ..fast_options() });
        let (audio_tx, audio_rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(8);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(audio_rx, "ja", ev_tx).await.unwrap();
        for _ in 0..4 {
            audio_tx.send(Ok(vec![0i16; 16_000].into())).await.unwrap();
        }
        drop(audio_tx);
        session.stop().await;
        let events = collect(ev_rx).await;
        assert!(!events.iter().any(|e| matches!(e, CaptionEvent::Final { .. })));
    }

    #[tokio::test(start_paused = true)]
    async fn source_error_faults_and_still_releases_the_recognizer() {
        let (p, h) = pipeline(None, fast_options());
        let (audio_tx, audio_rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(8);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(audio_rx, "zh", ev_tx).await.unwrap();
        audio_tx.send(Err("device lost".into())).await.unwrap();
        session.stop().await;
        let events = collect(ev_rx).await;
        assert!(events.iter().any(|e| matches!(e, CaptionEvent::Faulted { message } if message == "device lost")));
        assert!(matches!(events.last(), Some(CaptionEvent::State(CaptionPipelineState::Faulted))));
        assert_eq!(h.shutdowns.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn audio_timeline_and_loudness_helpers() {
        assert_eq!(samples_to_duration(16_000), Duration::from_secs(1));
        assert!(!has_loud_audio(&[0; 1000], 0.012));
        let mut quiet = vec![0i16; 1600];
        quiet[900] = 20_000; // one loud sample inside a later 10 ms window
        assert!(has_loud_audio(&quiet, 0.012));
        assert_eq!(rms(&[]), 0.0);
    }
}
