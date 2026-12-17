//! Local realtime captions: Silero VAD segments, one CTC decode per closed segment, and a live
//! partial of the segment that is still open.
//!
//! The previous progressive pipeline re-decoded a growing RMS utterance and kept only the
//! stabilizer's agreed prefix. CTC hypotheses of a lengthening buffer often rewrite the
//! beginning, so that prefix collapsed to a short fragment; finalizing then deleted the whole
//! snapshot, and the rest of the speech was never decoded. VAD segments stay inside the range
//! the CTC export handles (the detector's max speech length) and each one is decoded exactly once
//! for the final.
//!
//! Partials: the detector only yields a segment after it closes, so this pipeline keeps a short
//! ring of recent audio and, while [`VoiceActivityDetector::is_speech`] is true, re-decodes from
//! the speech onset (plus a small preroll) every [`LocalVadOptions::partial_interval`]. A partial
//! that is still running is not queued — the next one decodes the latest audio. A partial whose
//! segment has already closed is dropped. The final text always comes from the closed segment.

use crate::engines::{i16_to_f32, OfflineTranscriber, SpeechSegment, VadFactory, VoiceActivityDetector};
use crate::options::SpeechOptionsProvider;
use crate::prewarm::SpeechRecognizerPrewarmer;
use crate::speaker::{SpeakerConfig, SpeakerLabeler};
use crate::{SpeechError, SAMPLE_RATE};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

/// Samples kept so a partial can see the start of the current speech (VAD max is 15 s).
const RING_SECONDS: u64 = 20;
/// Included before the `is_speech` edge. The closed segment, not this window, is the final.
const PREROLL: Duration = Duration::from_millis(500);
/// Shorter open windows are not worth a partial decode.
const MIN_PARTIAL: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionPipelineState {
    Idle,
    Starting,
    Running,
    Stopped,
    Faulted,
}

/// Why a caption was closed. Local mode uses `Silence` for a VAD segment and `FlushRequested`
/// for the segment still open at stop. The other variants remain so older callers keep compiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum FinalizeReason {
    None,
    Silence,
    PunctuationStable,
    MaxSentenceLength,
    MaxWait,
    FlushRequested,
}

/// Events for the UI. Caption text never reaches the logs; only counts and codes do.
#[derive(Debug, Clone, PartialEq)]
pub enum CaptionEvent {
    State(CaptionPipelineState),
    /// Local mode: `partial_text` is the latest hypothesis of the open segment and `stable_text`
    /// is empty. Segmented API mode: both empty, meaning "someone is speaking / a segment is being
    /// transcribed" (an activity indicator, no text). Streaming API mode: `stable_text` is the
    /// confirmed text not yet emitted as a final and `partial_text` the provisional tail (both
    /// empty when speech starts).
    Partial { partial_text: String, stable_text: String },
    /// A finished caption. `speaker` is "S1", "S2", ... when speaker labels are enabled.
    /// `language` is `ja` in local mode, and the detected language (`ja`/`zh`/`en`/`ko`/`und`) in API mode.
    Final { text: String, start: Duration, end: Duration, reason: FinalizeReason, speaker: Option<String>, language: String },
    /// One segment could not be transcribed and was dropped; captioning continues. Emitted in
    /// segment order.
    SegmentFailed { start: Duration, end: Duration, code: String, message: String },
    Faulted { message: String },
}

/// Performance and back-pressure metrics.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CaptionMetrics {
    pub partial_count: u64,
    pub final_count: u64,
    pub rtf: f64,
    pub last_inference_ms: u64,
    pub partial_latency_ms: u64,
    pub final_latency_ms: u64,
    /// Sum of [`Self::final_latency_ms`] over every emitted final (mean = sum / `final_count`).
    pub final_latency_total_ms: u64,
    pub queue_depth_ms: u64,
    /// Partials skipped because the previous partial decode was still running.
    pub skipped_cycles: u64,
    pub audio_received_seconds: f64,
    pub audio_finalized_seconds: f64,
    pub audio_discarded_seconds: f64,
    pub pending_audio_seconds: f64,
    pub empty_candidate_count: u64,
    /// Segments dropped after a failed decode or request.
    pub failed_segment_count: u64,
    /// Streaming API mode: audio sent to the server (billed per second), replays included.
    pub streamed_audio_seconds: f64,
    /// Streaming API mode: connections opened (1 + reconnects and rotations).
    pub connection_count: u64,
    /// Streaming API mode: time to open the last connection (connect + session setup).
    pub last_connect_ms: u64,
}

/// How often to re-decode the open segment, and how long stop waits for a final already running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalVadOptions {
    pub partial_interval: Duration,
    pub stop_timeout: Duration,
}

impl Default for LocalVadOptions {
    fn default() -> Self {
        Self { partial_interval: Duration::from_secs(1), stop_timeout: Duration::from_secs(60) }
    }
}

#[derive(Clone)]
enum ModelSource {
    Ready(Arc<dyn OfflineTranscriber>),
    Prewarmed { prewarmer: Arc<SpeechRecognizerPrewarmer>, provider: SpeechOptionsProvider },
}

/// Builds one local-mode meeting. Cheap to clone; each [`LocalVadPipeline::start`] is one session.
#[derive(Clone)]
pub struct LocalVadPipeline {
    source: ModelSource,
    vad: VadFactory,
    speakers: Option<SpeakerConfig>,
    options: LocalVadOptions,
}

impl LocalVadPipeline {
    /// A pipeline over an already loaded CTC model.
    pub fn new(transcriber: Arc<dyn OfflineTranscriber>, vad: VadFactory) -> Self {
        Self { source: ModelSource::Ready(transcriber), vad, speakers: None, options: LocalVadOptions::default() }
    }

    /// Loads the model from the prewarmer (or its loader) when the session starts.
    pub fn from_prewarmer(prewarmer: Arc<SpeechRecognizerPrewarmer>, vad: VadFactory, provider: SpeechOptionsProvider) -> Self {
        Self {
            source: ModelSource::Prewarmed { prewarmer, provider },
            vad,
            speakers: None,
            options: LocalVadOptions::default(),
        }
    }

    /// Labels every final with a speaker ("S1", ...). Without it `speaker` is always `None`.
    pub fn with_speakers(mut self, speakers: SpeakerConfig) -> Self {
        self.speakers = Some(speakers);
        self
    }

    pub fn with_options(mut self, options: LocalVadOptions) -> Self {
        self.options = options;
        self
    }

    /// Creates the VAD and resolves the model, then captions `audio` (16 kHz mono i16 chunks).
    /// A VAD or model failure is returned here; nothing is spawned.
    pub async fn start<E>(
        &self,
        audio: mpsc::Receiver<Result<Arc<[i16]>, E>>,
        language: &str,
        events: mpsc::UnboundedSender<CaptionEvent>,
    ) -> Result<CaptionSession, SpeechError>
    where
        E: std::fmt::Display + Send + 'static,
    {
        let _ = events.send(CaptionEvent::State(CaptionPipelineState::Starting));
        let vad = match create_vad(self.vad.clone()).await {
            Ok(vad) => vad,
            Err(e) => {
                let _ = events.send(CaptionEvent::State(CaptionPipelineState::Faulted));
                return Err(e);
            }
        };
        let model = match self.resolve_model(language).await {
            Ok(model) => model,
            Err(e) => {
                let _ = events.send(CaptionEvent::State(CaptionPipelineState::Faulted));
                return Err(e);
            }
        };
        let shared = Arc::new(LocalShared::default());
        let cancel = CancellationToken::new();
        let worker = LocalWorker {
            model,
            vad,
            speakers: self.speakers.as_ref().map(SpeakerLabeler::new),
            events,
            cancel: cancel.clone(),
            shared: shared.clone(),
            log: AudioLog::new((RING_SECONDS * u64::from(SAMPLE_RATE)) as usize),
            fed: 0,
            open_start: None,
            partial_gen: 0,
            partial_dirty: false,
            partials: JoinSet::new(),
            queue: VecDeque::new(),
            finals: JoinSet::new(),
            flushing: false,
            last_final_end: Duration::ZERO,
            // A zero period makes `Interval` panic. User settings clamp this further (200 ms–5 s).
            partial_interval: self.options.partial_interval.max(Duration::from_millis(1)),
            stop_timeout: self.options.stop_timeout,
            language: kiku_core::language_tag(language),
        };
        let task = tokio::spawn(worker.run(audio));
        Ok(CaptionSession { cancel, task, shared })
    }

    async fn resolve_model(&self, language: &str) -> Result<Arc<dyn OfflineTranscriber>, SpeechError> {
        match &self.source {
            ModelSource::Ready(model) => Ok(model.clone()),
            ModelSource::Prewarmed { prewarmer, provider } => {
                let options = provider.for_language(language);
                // The terms are snapshotted per session, around the shared warm model.
                prewarmer.acquire(&options).await
            }
        }
    }
}

async fn create_vad(factory: VadFactory) -> Result<Box<dyn VoiceActivityDetector>, SpeechError> {
    match tokio::task::spawn_blocking(move || factory()).await {
        Ok(result) => result,
        Err(e) => Err(SpeechError::new("internal", format!("VAD creation failed: {e}"))),
    }
}

/// A running local session. Dropping it without [`CaptionSession::stop`] leaves the task running
/// until the audio source ends.
pub struct CaptionSession {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
    shared: Arc<LocalShared>,
}

impl CaptionSession {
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

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Requests a stop, then waits for the VAD flush and (bounded) final decodes.
    pub async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

#[derive(Default)]
struct AudioCounters {
    received: u64,
    finalized: u64,
    discarded: u64,
    outstanding: u64,
}

#[derive(Default)]
struct LocalShared {
    metrics: Mutex<CaptionMetrics>,
    audio: Mutex<AudioCounters>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn samples_of(duration: Duration) -> u64 {
    (duration.as_secs_f64() * f64::from(SAMPLE_RATE)).round() as u64
}

/// Recent PCM addressed by absolute sample index (the same clock as the VAD).
struct AudioLog {
    origin: u64,
    samples: Vec<i16>,
    capacity: usize,
}

impl AudioLog {
    fn new(capacity: usize) -> Self {
        Self { origin: 0, samples: Vec::new(), capacity }
    }

    fn push(&mut self, chunk: &[i16]) {
        self.samples.extend_from_slice(chunk);
        let overflow = self.samples.len().saturating_sub(self.capacity);
        if overflow > 0 {
            self.samples.drain(..overflow);
            self.origin += overflow as u64;
        }
    }

    fn slice(&self, start: u64, end: u64) -> Vec<i16> {
        let start = start.max(self.origin);
        let end = end.min(self.origin + self.samples.len() as u64);
        if end <= start {
            return Vec::new();
        }
        let a = (start - self.origin) as usize;
        let b = (end - self.origin) as usize;
        self.samples[a..b].to_vec()
    }
}

struct FinalJob {
    start: Duration,
    end: Duration,
    speaker: Option<String>,
    flushed: bool,
    samples: Arc<[f32]>,
    queued_at: Instant,
}

struct FinalDone {
    start: Duration,
    end: Duration,
    speaker: Option<String>,
    flushed: bool,
    samples: u64,
    queued_at: Instant,
    elapsed: Duration,
    result: Result<String, SpeechError>,
}

type PartialDone = (u64, Duration, Result<String, SpeechError>);

struct LocalWorker {
    model: Arc<dyn OfflineTranscriber>,
    vad: Box<dyn VoiceActivityDetector>,
    speakers: Option<SpeakerLabeler>,
    events: mpsc::UnboundedSender<CaptionEvent>,
    cancel: CancellationToken,
    shared: Arc<LocalShared>,
    log: AudioLog,
    fed: u64,
    /// Absolute index where the open speech is taken to start. `None` while not in speech.
    open_start: Option<u64>,
    /// Bumped when the open segment closes, so an in-flight partial of it is discarded.
    partial_gen: u64,
    /// A tick arrived while a partial was running; decode the latest audio when it finishes.
    partial_dirty: bool,
    partials: JoinSet<PartialDone>,
    queue: VecDeque<FinalJob>,
    finals: JoinSet<FinalDone>,
    flushing: bool,
    last_final_end: Duration,
    partial_interval: Duration,
    stop_timeout: Duration,
    /// The session's recognition language, stored on every final.
    language: String,
}

impl LocalWorker {
    async fn run<E: std::fmt::Display>(mut self, mut audio: mpsc::Receiver<Result<Arc<[i16]>, E>>) {
        self.emit(CaptionEvent::State(CaptionPipelineState::Running));
        let mut faulted = false;
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + self.partial_interval, self.partial_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                Some(joined) = self.finals.join_next(), if !self.finals.is_empty() => self.on_final(joined),
                Some(joined) = self.partials.join_next(), if !self.partials.is_empty() => self.on_partial(joined),
                _ = tick.tick() => self.kick_partial(),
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
                    while let Ok(item) = audio.try_recv() {
                        match item {
                            Ok(samples) => self.feed(&samples).await,
                            Err(e) => {
                                self.fault(e.to_string());
                                faulted = true;
                                break;
                            }
                        }
                    }
                    break;
                }
            }
        }
        drop(audio);
        self.finish(faulted).await;
    }

    fn fault(&self, message: String) {
        tracing::error!(%message, "local caption pipeline faulted");
        self.emit(CaptionEvent::Faulted { message });
        self.cancel.cancel();
    }

    async fn feed(&mut self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        let chunk_start = self.fed;
        lock(&self.shared.audio).received += samples.len() as u64;
        self.log.push(samples);
        self.fed += samples.len() as u64;
        self.vad.accept(&i16_to_f32(samples));
        self.take_segments(chunk_start).await;
    }

    /// Pops every segment the detector has closed and updates the open-speech window.
    async fn take_segments(&mut self, chunk_start: u64) {
        let mut last_end = None;
        while let Some(segment) = self.vad.pop() {
            last_end = Some(samples_of(segment.end()));
            self.enqueue(segment).await;
        }
        if last_end.is_some() {
            self.partial_gen = self.partial_gen.wrapping_add(1);
        }
        if self.vad.is_speech() {
            if let Some(end) = last_end {
                // A max-length cut: the next partial starts where the closed segment ended.
                self.open_start = Some(end);
            } else if self.open_start.is_none() {
                self.open_start = Some(chunk_start.saturating_sub(samples_of(PREROLL)));
            }
        } else {
            // Speech that never became a segment (shorter than the VAD minimum) drops its partial.
            if self.open_start.take().is_some() && last_end.is_none() {
                self.partial_gen = self.partial_gen.wrapping_add(1);
            }
            self.open_start = None;
        }
    }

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
        lock(&self.shared.audio).outstanding += samples.len() as u64;
        self.queue.push_back(FinalJob {
            start,
            end,
            speaker,
            flushed: self.flushing,
            samples,
            queued_at: Instant::now(),
        });
        self.launch_final();
    }

    fn launch_final(&mut self) {
        if !self.finals.is_empty() {
            return;
        }
        let Some(job) = self.queue.pop_front() else { return };
        let model = self.model.clone();
        let n = job.samples.len() as u64;
        self.finals.spawn(async move {
            let started = Instant::now();
            let result = match tokio::task::spawn_blocking(move || model.transcribe(&job.samples)).await {
                Ok(result) => result,
                Err(e) => Err(SpeechError::new("internal", format!("local recognition task failed: {e}"))),
            };
            FinalDone {
                start: job.start,
                end: job.end,
                speaker: job.speaker,
                flushed: job.flushed,
                samples: n,
                queued_at: job.queued_at,
                elapsed: started.elapsed(),
                result,
            }
        });
    }

    fn on_final(&mut self, joined: Result<FinalDone, JoinError>) {
        if let Ok(done) = joined {
            self.emit_final(done);
        }
        self.launch_final();
    }

    fn emit_final(&mut self, done: FinalDone) {
        {
            let mut a = lock(&self.shared.audio);
            a.outstanding = a.outstanding.saturating_sub(done.samples);
            a.finalized += done.samples;
        }
        let audio_seconds = done.samples as f64 / f64::from(SAMPLE_RATE);
        let mut m = lock(&self.shared.metrics);
        match done.result {
            Ok(text) => {
                let elapsed_ms = done.elapsed.as_millis() as u64;
                m.last_inference_ms = elapsed_ms;
                m.rtf = if audio_seconds > 0.0 { done.elapsed.as_secs_f64() / audio_seconds } else { 0.0 };
                let text = text.trim();
                if text.is_empty() {
                    m.empty_candidate_count += 1;
                    return;
                }
                let latency_ms = done.queued_at.elapsed().as_millis() as u64;
                m.final_count += 1;
                m.final_latency_ms = latency_ms;
                m.final_latency_total_ms += latency_ms;
                drop(m);
                let start = done.start.max(self.last_final_end);
                let end = done.end.max(start);
                self.last_final_end = end;
                let reason = if done.flushed { FinalizeReason::FlushRequested } else { FinalizeReason::Silence };
                self.emit(CaptionEvent::Final { text: text.to_string(), start, end, reason, speaker: done.speaker, language: self.language.clone() });
            }
            Err(e) => {
                m.failed_segment_count += 1;
                drop(m);
                tracing::warn!(code = %e.code, "local segment transcription failed; segment dropped");
                self.emit(CaptionEvent::SegmentFailed { start: done.start, end: done.end, code: e.code, message: e.message });
            }
        }
    }

    /// Decodes the open speech unless a partial is already running (then the latest audio wins
    /// on the next completion).
    fn kick_partial(&mut self) {
        let Some(start) = self.open_start else { return };
        if !self.partials.is_empty() {
            self.partial_dirty = true;
            lock(&self.shared.metrics).skipped_cycles += 1;
            return;
        }
        let end = self.fed;
        let start = start.max(end.saturating_sub(samples_of(Duration::from_secs(RING_SECONDS))));
        let pcm = self.log.slice(start, end);
        if pcm.len() < samples_of(MIN_PARTIAL) as usize {
            return;
        }
        let generation = self.partial_gen;
        let model = self.model.clone();
        let started = Instant::now();
        self.partials.spawn(async move {
            let samples = i16_to_f32(&pcm);
            let result = match tokio::task::spawn_blocking(move || model.transcribe(&samples)).await {
                Ok(result) => result,
                Err(e) => Err(SpeechError::new("internal", format!("partial recognition task failed: {e}"))),
            };
            (generation, started.elapsed(), result)
        });
    }

    fn on_partial(&mut self, joined: Result<PartialDone, JoinError>) {
        let Ok((generation, elapsed, result)) = joined else { return };
        if generation == self.partial_gen
            && self.open_start.is_some()
            && let Ok(text) = result
        {
            let text = text.trim();
            if !text.is_empty() {
                let mut m = lock(&self.shared.metrics);
                m.partial_count += 1;
                m.partial_latency_ms = elapsed.as_millis() as u64;
                drop(m);
                self.emit(CaptionEvent::Partial { partial_text: text.to_string(), stable_text: String::new() });
            }
        } else if generation == self.partial_gen
            && let Err(e) = result
        {
            tracing::warn!(code = %e.code, "local partial transcription failed");
        }
        if self.partial_dirty {
            self.partial_dirty = false;
            self.kick_partial();
        }
    }

    async fn finish(&mut self, faulted: bool) {
        self.vad.flush();
        self.flushing = true;
        self.take_segments(self.fed).await;
        self.open_start = None;
        self.partial_gen = self.partial_gen.wrapping_add(1);
        self.partials.abort_all();
        while self.partials.join_next().await.is_some() {}
        self.wait_finals().await;
        self.emit(CaptionEvent::State(if faulted {
            CaptionPipelineState::Faulted
        } else {
            CaptionPipelineState::Stopped
        }));
    }

    async fn wait_finals(&mut self) {
        let cancel = self.cancel.clone();
        let timeout = self.stop_timeout;
        let deadline = async move {
            cancel.cancelled().await;
            tokio::time::sleep(timeout).await;
        };
        tokio::pin!(deadline);
        self.launch_final();
        loop {
            if self.finals.is_empty() && self.queue.is_empty() {
                break;
            }
            tokio::select! {
                biased;
                Some(joined) = self.finals.join_next(), if !self.finals.is_empty() => self.on_final(joined),
                _ = &mut deadline => break,
            }
        }
        let abandoned = self.finals.len() + self.queue.len();
        if abandoned == 0 {
            return;
        }
        tracing::warn!(abandoned, "stop timed out; outstanding local segments were abandoned");
        self.finals.abort_all();
        while self.finals.join_next().await.is_some() {}
        let mut a = lock(&self.shared.audio);
        let lost: u64 = self.queue.drain(..).map(|j| j.samples.len() as u64).sum();
        // The in-flight final's samples were already moved into the task. Count them as discarded
        // by zeroing whatever is still outstanding after the queued jobs.
        let inflight = a.outstanding.saturating_sub(lost);
        a.outstanding = 0;
        a.discarded += lost + inflight;
    }

    fn emit(&self, event: CaptionEvent) {
        let _ = self.events.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tests::ThresholdVad;
    use crate::local::TranscriberLoader;
    use crate::options::SpeechOptions;
    use crate::speaker::tests::SignEmbedder;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct Len;
    impl OfflineTranscriber for Len {
        fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError> {
            Ok(samples.len().to_string())
        }
    }

    /// Text is the first sample converted back to i16 (ThresholdVad keeps the raw value as f32).
    struct First;
    impl OfflineTranscriber for First {
        fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError> {
            let v = samples.first().copied().unwrap_or(0.0);
            Ok(format!("{}", (v * 32768.0).round() as i16))
        }
    }

    struct Fixed(&'static str);
    impl OfflineTranscriber for Fixed {
        fn transcribe(&self, _: &[f32]) -> Result<String, SpeechError> {
            Ok(self.0.into())
        }
    }

    struct Boom;
    impl OfflineTranscriber for Boom {
        fn transcribe(&self, _: &[f32]) -> Result<String, SpeechError> {
            Err(SpeechError::new("decode_failed", "ctc"))
        }
    }

    /// The first call blocks until `hold` is cleared and signals `entered`. Later calls return.
    struct HoldFirst {
        hold: Arc<AtomicBool>,
        entered: tokio::sync::mpsc::Sender<()>,
        calls: Arc<AtomicUsize>,
    }

    impl OfflineTranscriber for HoldFirst {
        fn transcribe(&self, samples: &[f32]) -> Result<String, SpeechError> {
            let n = samples.len();
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = self.entered.blocking_send(());
                while self.hold.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Ok(n.to_string())
        }
    }

    fn pipeline(model: Arc<dyn OfflineTranscriber>, options: LocalVadOptions) -> LocalVadPipeline {
        LocalVadPipeline::new(model, ThresholdVad::factory()).with_options(options)
    }

    fn speech(value: i16, n: usize) -> Arc<[i16]> {
        vec![value; n].into()
    }

    fn silence(n: usize) -> Arc<[i16]> {
        vec![0; n].into()
    }

    async fn collect(mut rx: mpsc::UnboundedReceiver<CaptionEvent>) -> Vec<CaptionEvent> {
        let mut out = Vec::new();
        while let Some(e) = rx.recv().await {
            out.push(e);
        }
        out
    }

    fn finals(events: &[CaptionEvent]) -> Vec<(String, FinalizeReason, Option<String>)> {
        events
            .iter()
            .filter_map(|e| match e {
                CaptionEvent::Final { text, reason, speaker, .. } => Some((text.clone(), *reason, speaker.clone())),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_closed_segment_is_one_final_and_the_open_window_is_not() {
        // 0.5 s of silence, then 1 s of speech, then silence. The partial preroll reaches back
        // into the silence, so a partial is longer than the VAD segment. The final must be the
        // segment (16000 samples), not that window.
        let p = pipeline(Arc::new(Len), LocalVadOptions { partial_interval: Duration::from_millis(40), ..Default::default() });
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(8);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(silence(8_000))).await.unwrap();
        tx.send(Ok(speech(1000, 16_000))).await.unwrap();
        let partial = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match ev_rx.recv().await {
                    Some(CaptionEvent::Partial { partial_text, stable_text }) => return (partial_text, stable_text),
                    Some(_) => {}
                    None => panic!("events ended before a partial"),
                }
            }
        })
        .await
        .expect("partial of the open segment");
        assert_eq!(partial, ("24000".into(), String::new()));
        tx.send(Ok(silence(1_600))).await.unwrap();
        drop(tx);
        while !session.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        session.stop().await;
        let events = collect(ev_rx).await;
        assert_eq!(finals(&events), vec![("16000".into(), FinalizeReason::Silence, None)]);
        assert!(matches!(events.last(), Some(CaptionEvent::State(CaptionPipelineState::Stopped))));
    }

    #[tokio::test]
    async fn finals_carry_the_session_language() {
        let p = pipeline(Arc::new(Fixed("hello")), LocalVadOptions::default());
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(4);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "en-US", ev_tx).await.unwrap();
        tx.send(Ok(speech(1000, 16_000))).await.unwrap();
        tx.send(Ok(silence(1_600))).await.unwrap();
        drop(tx);
        while !session.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        session.stop().await;
        let languages: Vec<String> = collect(ev_rx)
            .await
            .into_iter()
            .filter_map(|e| match e {
                CaptionEvent::Final { language, .. } => Some(language),
                _ => None,
            })
            .collect();
        assert_eq!(languages, vec!["en".to_string()]);
    }

    #[tokio::test]
    async fn partials_are_emitted_once_per_interval_while_speech_stays_open() {
        let interval = Duration::from_millis(80);
        let p = pipeline(Arc::new(Len), LocalVadOptions { partial_interval: interval, ..Default::default() });
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(4);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(speech(1000, 48_000))).await.unwrap();
        let mut times = Vec::new();
        let waited = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(event) = ev_rx.recv().await {
                if matches!(event, CaptionEvent::Partial { .. }) {
                    times.push(Instant::now());
                    if times.len() == 2 {
                        break;
                    }
                }
            }
        })
        .await;
        assert!(waited.is_ok() && times.len() == 2, "expected two partials, got {}", times.len());
        let gap = times[1].saturating_duration_since(times[0]);
        assert!(gap >= interval / 2, "partials arrived as a burst: {gap:?}");
        assert!(gap <= interval * 8, "partials were not paced by the interval: {gap:?}");
        drop(tx);
        session.stop().await;
    }

    #[tokio::test]
    async fn a_busy_partial_is_skipped_and_the_retry_sees_the_latest_audio() {
        let hold = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, mut entered_rx) = tokio::sync::mpsc::channel(1);
        let model = Arc::new(HoldFirst { hold: hold.clone(), entered: entered_tx, calls: calls.clone() });
        let p = pipeline(model, LocalVadOptions { partial_interval: Duration::from_millis(40), ..Default::default() });
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(4);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(speech(1000, 16_000))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), entered_rx.recv()).await.expect("partial entered").expect("entered");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        tx.send(Ok(speech(1000, 16_000))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let metrics = session.metrics();
                let caught_up = metrics.audio_received_seconds >= 2.0 && metrics.skipped_cycles >= 1;
                if caught_up && calls.load(Ordering::SeqCst) == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a later tick must skip while the first partial still holds the decode");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        hold.store(false, Ordering::SeqCst);
        let retry = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match ev_rx.recv().await {
                    Some(CaptionEvent::Partial { partial_text, .. }) if partial_text == "32000" => return partial_text,
                    Some(_) => {}
                    None => panic!("events ended before the retry partial"),
                }
            }
        })
        .await
        .expect("retry partial of the audio fed while the first decode was busy");
        assert_eq!(retry, "32000");
        tx.send(Ok(silence(1_600))).await.unwrap();
        drop(tx);
        while !session.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        session.stop().await;
        let events = collect(ev_rx).await;
        assert_eq!(finals(&events), vec![("32000".into(), FinalizeReason::Silence, None)]);
    }

    #[tokio::test]
    async fn a_partial_of_a_closed_segment_is_not_emitted() {
        let hold = Arc::new(AtomicBool::new(true));
        let (entered_tx, mut entered_rx) = tokio::sync::mpsc::channel(1);
        let model = Arc::new(HoldFirst { hold: hold.clone(), entered: entered_tx, calls: Arc::new(AtomicUsize::new(0)) });
        let p = pipeline(model, LocalVadOptions { partial_interval: Duration::from_millis(40), ..Default::default() });
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(4);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(speech(4, 16_000))).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), entered_rx.recv()).await.expect("partial entered").expect("entered");
        tx.send(Ok(silence(1_600))).await.unwrap();
        // The final is emitted only after the close bumps the partial generation. Release the
        // held decode after that, so a late result cannot be mistaken for a still-open segment.
        let mut events = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let event = ev_rx.recv().await.expect("events ended before the final");
                let closed = matches!(event, CaptionEvent::Final { .. });
                events.push(event);
                if closed {
                    break;
                }
            }
        })
        .await
        .expect("final of the closed segment while its partial decode is still held");
        assert!(events.iter().all(|e| !matches!(e, CaptionEvent::Partial { .. })), "partial before release: {events:?}");
        hold.store(false, Ordering::SeqCst);
        drop(tx);
        while !session.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        session.stop().await;
        events.extend(collect(ev_rx).await);
        assert!(events.iter().all(|e| !matches!(e, CaptionEvent::Partial { .. })), "stale partial was emitted: {events:?}");
        assert_eq!(finals(&events).len(), 1);
    }

    #[tokio::test]
    async fn finals_follow_segment_order_and_can_carry_a_speaker() {
        let p = pipeline(Arc::new(First), LocalVadOptions { partial_interval: Duration::from_secs(5), ..Default::default() })
            .with_speakers(SpeakerConfig::new(Arc::new(SignEmbedder)));
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(4);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        for v in [3, -4] {
            tx.send(Ok(speech(v, 16_000))).await.unwrap();
            tx.send(Ok(silence(1_600))).await.unwrap();
        }
        drop(tx);
        while !session.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        session.stop().await;
        let got = finals(&collect(ev_rx).await);
        assert_eq!(got[0].0, "3");
        assert_eq!(got[1].0, "-4");
        assert_eq!(got[0].2.as_deref(), Some("S1"));
        assert_eq!(got[1].2.as_deref(), Some("S2"));
    }

    #[tokio::test]
    async fn dictionary_terms_reach_a_prewarmed_session_and_nothing_rewrites_the_result() {
        use kiku_config::{DictionaryProfile, DictionaryStore, Misheard};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DictionaryStore::open(dir.path(), Default::default()).unwrap());
        let mut profile = store.active_profile("ja");
        profile.id = uuid::Uuid::nil();
        profile.name = "AI".into();
        profile.hotwords = vec!["Gemini".into(), "Claude".into()];
        profile.misheard = vec![Misheard { heard: "ジェミニ".into(), name: "Gemini".into() }];
        let saved: DictionaryProfile = store.upsert(&profile).unwrap();
        store.set_active("ja", saved.id).unwrap();
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let loader: TranscriberLoader = Arc::new(move |options| {
            *recorded.lock().unwrap() = options.hotwords.clone();
            Ok(Arc::new(Fixed("ジェミニとクロード")) as Arc<dyn OfflineTranscriber>)
        });
        let p = LocalVadPipeline::from_prewarmer(
            Arc::new(SpeechRecognizerPrewarmer::new(loader)),
            ThresholdVad::factory(),
            SpeechOptionsProvider::new(SpeechOptions::default()).with_dictionaries(store),
        );
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(2);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(speech(6, 16_000))).await.unwrap();
        session.stop().await;
        drop(tx);
        let events = collect(ev_rx).await;
        // The terms bias the recognizer…
        assert_eq!(*seen.lock().unwrap(), vec!["Gemini".to_string(), "Claude".to_string()]);
        // …and the text it returns is used as it is: no dictionary rule rewrites a caption.
        assert_eq!(finals(&events).first().map(|f| f.0.as_str()), Some("ジェミニとクロード"));
    }

    #[tokio::test]
    async fn stop_flushes_the_open_segment() {
        let p = pipeline(Arc::new(First), Default::default());
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(2);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(speech(6, 16_000))).await.unwrap();
        session.stop().await;
        drop(tx);
        let events = collect(ev_rx).await;
        assert!(events.iter().any(|e| matches!(
            e,
            CaptionEvent::Final { text, reason: FinalizeReason::FlushRequested, .. } if text == "6"
        )));
    }

    #[tokio::test]
    async fn an_empty_or_failed_segment_does_not_stop_the_next_one() {
        let p = pipeline(Arc::new(Fixed("   ")), Default::default());
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(2);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(speech(1, 16_000))).await.unwrap();
        tx.send(Ok(silence(1_600))).await.unwrap();
        drop(tx);
        while !session.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let metrics = session.metrics();
        session.stop().await;
        let events = collect(ev_rx).await;
        assert!(finals(&events).is_empty());
        assert_eq!(metrics.empty_candidate_count, 1);

        let p = pipeline(Arc::new(Boom), Default::default());
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(2);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Ok(speech(1, 16_000))).await.unwrap();
        tx.send(Ok(silence(800))).await.unwrap();
        tx.send(Ok(speech(1, 16_000))).await.unwrap();
        tx.send(Ok(silence(800))).await.unwrap();
        drop(tx);
        while !session.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let metrics = session.metrics();
        session.stop().await;
        let events = collect(ev_rx).await;
        assert_eq!(events.iter().filter(|e| matches!(e, CaptionEvent::SegmentFailed { code, .. } if code == "decode_failed")).count(), 2);
        assert_eq!(metrics.failed_segment_count, 2);
        assert!(matches!(events.last(), Some(CaptionEvent::State(CaptionPipelineState::Stopped))));
    }

    #[tokio::test]
    async fn vad_or_model_failure_is_returned_from_start() {
        let p = LocalVadPipeline::new(Arc::new(Len), Arc::new(|| Err(SpeechError::new("vad_missing", "no silero"))));
        let (_tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(1);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        assert_eq!(p.start(rx, "ja", ev_tx).await.err().unwrap().code, "vad_missing");
        assert_eq!(ev_rx.recv().await, Some(CaptionEvent::State(CaptionPipelineState::Starting)));
        assert_eq!(ev_rx.recv().await, Some(CaptionEvent::State(CaptionPipelineState::Faulted)));

        let loader: TranscriberLoader = Arc::new(|_| Err(SpeechError::new("model_not_found", "missing")));
        let p = LocalVadPipeline::from_prewarmer(
            Arc::new(SpeechRecognizerPrewarmer::new(loader)),
            ThresholdVad::factory(),
            SpeechOptionsProvider::new(SpeechOptions::default()),
        );
        let (_tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(1);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        assert_eq!(p.start(rx, "ja", ev_tx).await.err().unwrap().code, "model_not_found");
        assert_eq!(ev_rx.recv().await, Some(CaptionEvent::State(CaptionPipelineState::Starting)));
        assert_eq!(ev_rx.recv().await, Some(CaptionEvent::State(CaptionPipelineState::Faulted)));
    }

    #[tokio::test]
    async fn source_error_faults_the_session() {
        let p = pipeline(Arc::new(Len), Default::default());
        let (tx, rx) = mpsc::channel::<Result<Arc<[i16]>, String>>(2);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let session = p.start(rx, "ja", ev_tx).await.unwrap();
        tx.send(Err("device lost".into())).await.unwrap();
        session.stop().await;
        let events = collect(ev_rx).await;
        assert!(events.iter().any(|e| matches!(e, CaptionEvent::Faulted { message } if message == "device lost")));
        assert!(matches!(events.last(), Some(CaptionEvent::State(CaptionPipelineState::Faulted))));
        drop(tx);
    }

    #[test]
    fn ring_drops_audio_older_than_its_capacity() {
        let mut log = AudioLog::new(4);
        log.push(&[1, 2, 3]);
        log.push(&[4, 5]);
        assert_eq!(log.slice(0, 10), vec![2, 3, 4, 5]);
        assert_eq!(log.origin, 1);
        assert!(log.slice(0, 1).is_empty());
    }
}
