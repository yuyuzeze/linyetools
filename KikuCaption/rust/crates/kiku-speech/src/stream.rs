//! API mode, streaming: one long-lived recognition connection instead of one request per VAD
//! segment (Alibaba Cloud Bailian `qwen3-asr-flash-realtime`; the client is in `kiku-ai`).
//!
//! audio -> local Silero VAD (gate + pause detection) -> [`StreamingRecognizer`] connection in
//! manual-commit mode -> confirmed text cut into captions on this side -> finals in order.
//!
//! * **Partials.** The server sends `text` (confirmed, append-only) and `stash` (provisional tail)
//!   for the current item. [`CaptionEvent::Partial`] carries the confirmed text not yet emitted
//!   as `stable_text` and the stash as `partial_text`.
//! * **Finals.** Emitted from confirmed text as soon as it reaches a sentence end (`。！？.!?`,
//!   full-width too) or [`StreamOptions::cut`] `max_units` (cut after `、`/`,`, else a space), and
//!   from the completed transcript of an item. An item is committed at a local-VAD pause once it
//!   holds [`StreamOptions::commit_min_item`] of audio, when the speaker stops (gate closes) and at
//!   [`StreamOptions::max_item`]. The server's own VAD is not used: it hardly ever ends a
//!   Japanese turn (one 270 s item in measurements) and accepts no commits.
//! * **Times and speakers.** The server gives no timestamps. A caption's end is estimated from
//!   its share of the item's characters over the item's audio, snapped to a nearby local-VAD
//!   speech end; its audio comes from a local ring for [`SpeakerLabeler`].
//! * **Cost.** Billing is per streamed second, silence included. Audio is only sent while the
//!   VAD hears speech, plus [`StreamOptions::preroll`] before and
//!   [`StreamOptions::trailing_silence`] after it.
//! * **Robustness.** A dropped connection (network, rate limit, server close) is reopened with
//!   backoff and the audio after the last emitted caption (at most [`StreamOptions::replay_limit`])
//!   is sent again. Connections are rotated at a pause after [`StreamOptions::rotate_after`]
//!   (forced at [`StreamOptions::rotate_force`]). Finals already emitted are never withdrawn.
//!   Audio that cannot be recognized is reported as [`CaptionEvent::SegmentFailed`] (non-fatal).
//! * **Stop.** Queued audio is fed, the open item is committed and the session finished; the
//!   server gets [`StreamOptions::stop_timeout`] to answer, then whatever text is known
//!   (confirmed + stash) is emitted.
//!
//! The 「长句自动断句」 switch (`SentenceSplitEnabled`) does not apply here: sentences are cut from
//! the text, not from the audio.

use crate::engines::{i16_to_f32, SpeechSegment, TranscribeContext, VadFactory, VoiceActivityDetector};
use crate::options::SpeechOptionsProvider;
use crate::pipeline::{CaptionEvent, CaptionMetrics, CaptionPipelineState, FinalizeReason};
use crate::sentence::{next_cut, remainder, split_all, CutKind, CutLimits};
use crate::speaker::{SpeakerConfig, SpeakerLabeler};
use crate::{SpeechError, SAMPLE_RATE};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

// ----- recognizer contract ---------------------------------------------------------------------

/// What the pipeline sends on a connection.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamCommand {
    /// 16 kHz mono PCM16, appended to the open item.
    Audio(Vec<i16>),
    /// Closes the open item; its `Completed` follows. Later audio starts a new item.
    Commit,
    /// Ends the session after every committed item is completed (`Finished` follows).
    Finish,
}

/// What a connection reports. Items are strictly sequential: `Partial` and `Completed` always
/// concern the oldest item not yet completed.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// `text` is confirmed (append-only within the item), `stash` the provisional tail.
    Partial { text: String, stash: String },
    /// The oldest open item is complete.
    Completed { transcript: String },
    /// The item could not be transcribed (its text so far is kept).
    ItemFailed { code: String },
    /// Answer to [`StreamCommand::Finish`]; the connection then closes.
    Finished,
}

/// One open recognition session. Dropping `commands` closes it. `events` ends (`None`) when the
/// connection is gone; an `Err` just before that says why.
pub struct StreamConnection {
    pub commands: mpsc::UnboundedSender<StreamCommand>,
    pub events: mpsc::UnboundedReceiver<Result<StreamEvent, SpeechError>>,
}

/// Opens streaming recognition sessions (implemented in `kiku-ai`).
#[async_trait]
pub trait StreamingRecognizer: Send + Sync {
    /// Connects and configures a session for `context.language` ("auto": no language hint).
    /// Returns once the session accepts audio.
    async fn connect(&self, context: &TranscribeContext) -> Result<StreamConnection, SpeechError>;
}

/// Error codes after which reconnecting cannot help (bad key, bad address, unknown model).
pub fn is_permanent_stream_error(code: &str) -> bool {
    code.starts_with("auth") || code == "config" || code == "http_401" || code == "http_403" || code == "http_404"
}

// ----- options ---------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct StreamOptions {
    /// Audio sent from before the VAD's speech onset (the detector reacts after ~250 ms).
    pub preroll: Duration,
    /// Audio still sent after the VAD's last speech frame (the VAD itself lags ~0.5 s).
    pub trailing_silence: Duration,
    /// An item is committed at a VAD pause once it holds this much audio.
    pub commit_min_item: Duration,
    /// An item is committed at this length even without a pause.
    pub max_item: Duration,
    /// Sentence cutting of confirmed text.
    pub cut: CutLimits,
    /// At most this much audio is replayed after a reconnect.
    pub replay_limit: Duration,
    /// After this a connection is replaced at the next pause...
    pub rotate_after: Duration,
    /// ...and at this age even mid-speech.
    pub rotate_force: Duration,
    /// How long a finishing connection may take to deliver its last results.
    pub drain_timeout: Duration,
    /// How long stop waits for the server.
    pub stop_timeout: Duration,
    /// A connection that leaves a commit unanswered this long (or audio unanswered for
    /// `max_item` plus this) is treated as lost: the server went silent without closing.
    pub stall_timeout: Duration,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            preroll: Duration::from_millis(800),
            trailing_silence: Duration::from_millis(800),
            commit_min_item: Duration::from_secs(6),
            max_item: Duration::from_secs(45),
            cut: CutLimits::default(),
            replay_limit: Duration::from_secs(30),
            rotate_after: Duration::from_secs(25 * 60),
            rotate_force: Duration::from_secs(28 * 60),
            drain_timeout: Duration::from_secs(8),
            stop_timeout: Duration::from_secs(10),
            stall_timeout: Duration::from_secs(15),
        }
    }
}

// ----- pipeline --------------------------------------------------------------------------------

/// Builds streaming API-mode sessions. Cheap to clone; each `start` is one meeting.
#[derive(Clone)]
pub struct StreamingApiPipeline {
    recognizer: Arc<dyn StreamingRecognizer>,
    vad: VadFactory,
    provider: SpeechOptionsProvider,
    speakers: Option<SpeakerConfig>,
    options: StreamOptions,
}

impl StreamingApiPipeline {
    pub fn new(recognizer: Arc<dyn StreamingRecognizer>, vad: VadFactory, provider: SpeechOptionsProvider) -> Self {
        Self { recognizer, vad, provider, speakers: None, options: StreamOptions::default() }
    }

    pub fn with_speakers(mut self, speakers: SpeakerConfig) -> Self {
        self.speakers = Some(speakers);
        self
    }

    pub fn with_options(mut self, options: StreamOptions) -> Self {
        self.options = options;
        self
    }

    pub fn options(&self) -> &StreamOptions {
        &self.options
    }

    /// Creates the VAD and starts the first connection in the background. A VAD failure is
    /// returned here; connection failures are reported as events and retried.
    pub async fn start<E>(
        &self,
        audio: mpsc::Receiver<Result<Arc<[i16]>, E>>,
        language: &str,
        events: mpsc::UnboundedSender<CaptionEvent>,
    ) -> Result<StreamCaptionSession, SpeechError>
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
        let shared = Arc::new(StreamShared::default());
        let cancel = CancellationToken::new();
        let context = self.provider.transcribe_context(language);
        let o = &self.options;
        let worker = StreamWorker {
            recognizer: self.recognizer.clone(),
            context,
            language: language.to_string(),
            events,
            shared: shared.clone(),
            vad,
            speakers: self.speakers.as_ref().map(SpeakerLabeler::new),
            opts: self.options.clone(),
            ring: Ring::new(samples(o.replay_limit.max(Duration::from_secs(60)) + Duration::from_secs(60))),
            fed: 0,
            speech_segments: VecDeque::new(),
            in_speech: false,
            last_speech: 0,
            gate_open: false,
            active: Slot::Idle,
            drains: VecDeque::new(),
            outbox: VecDeque::new(),
            failures: 0,
            retry_at: None,
            permanent_error: false,
            last_final_end: 0,
            carry: None,
        };
        let task = tokio::spawn(worker.run(audio, cancel.clone()));
        Ok(StreamCaptionSession { cancel, task, shared })
    }
}

/// A running streaming session; same contract as [`crate::pipeline::CaptionSession`].
pub struct StreamCaptionSession {
    cancel: CancellationToken,
    task: JoinHandle<()>,
    shared: Arc<StreamShared>,
}

impl StreamCaptionSession {
    pub fn metrics(&self) -> CaptionMetrics {
        let a = lock(&self.shared.audio);
        let mut m = lock(&self.shared.metrics).clone();
        let secs = |n: u64| n as f64 / f64::from(SAMPLE_RATE);
        m.audio_received_seconds = secs(a.received);
        m.audio_finalized_seconds = secs(a.finalized);
        m.audio_discarded_seconds = secs(a.discarded);
        m.pending_audio_seconds = secs(a.received.saturating_sub(a.finalized + a.discarded));
        m.queue_depth_ms = a.received.saturating_sub(a.finalized + a.discarded) * 1000 / u64::from(SAMPLE_RATE);
        m.streamed_audio_seconds = secs(a.streamed);
        m
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Requests a stop, then waits for the final results (bounded by `stop_timeout`).
    pub async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

#[derive(Default)]
struct AudioCounters {
    received: u64,
    /// Up to the end of the last emitted caption.
    finalized: u64,
    discarded: u64,
    /// Samples sent to the server (billed), replays included.
    streamed: u64,
}

#[derive(Default)]
struct StreamShared {
    metrics: Mutex<CaptionMetrics>,
    audio: Mutex<AudioCounters>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn samples(d: Duration) -> u64 {
    (d.as_secs_f64() * f64::from(SAMPLE_RATE)).round() as u64
}

fn at(sample: u64) -> Duration {
    Duration::from_micros(sample * 1_000_000 / u64::from(SAMPLE_RATE))
}

/// The most recent input audio, addressed by absolute sample index.
struct Ring {
    cap: usize,
    start: u64,
    data: VecDeque<i16>,
}

impl Ring {
    fn new(cap: u64) -> Self {
        Self { cap: cap as usize, start: 0, data: VecDeque::new() }
    }
    fn push(&mut self, pcm: &[i16]) {
        self.data.extend(pcm.iter().copied());
        let over = self.data.len().saturating_sub(self.cap);
        if over > 0 {
            self.data.drain(..over);
            self.start += over as u64;
        }
    }
    fn end(&self) -> u64 {
        self.start + self.data.len() as u64
    }
    /// `[from, to)` clipped to what is still held.
    fn range(&self, from: u64, to: u64) -> (u64, Vec<i16>) {
        let from = from.max(self.start);
        let to = to.min(self.end());
        if from >= to {
            return (from, Vec::new());
        }
        let (a, b) = ((from - self.start) as usize, (to - self.start) as usize);
        (from, self.data.range(a..b).copied().collect())
    }
}

/// A stretch of input audio sent on a connection: connection samples `[sent, sent+len)` are
/// input samples `[orig, orig+len)`.
#[derive(Debug, Clone, Copy)]
struct Run {
    sent: u64,
    orig: u64,
    len: u64,
}

/// One server item (the audio between two commits) as seen by the client.
#[derive(Debug, Default)]
struct Item {
    sent_start: u64,
    sent_end: u64,
    orig_start: u64,
    /// One past the last input sample sent into this item.
    orig_end: u64,
    committed: bool,
    text: String,
    stash: String,
    /// Text of this item already emitted as captions.
    emitted: String,
    /// Input sample where the last emitted caption of this item ended.
    emitted_end: u64,
    /// Connection sample position at the moment the item's text + stash first reached `i + 1`
    /// characters: where character `i` was heard (plus the server's lag).
    appear: Vec<u64>,
}

enum Outgoing {
    Audio { orig: u64, pcm: Vec<i16> },
    Commit,
}

struct Conn {
    commands: mpsc::UnboundedSender<StreamCommand>,
    events: mpsc::UnboundedReceiver<Result<StreamEvent, SpeechError>>,
    opened_at: Instant,
    sent: u64,
    runs: Vec<Run>,
    /// Oldest first; the back one is open for audio unless committed.
    items: VecDeque<Item>,
    /// Set when the connection is finishing (stop, rotation).
    deadline: Option<Instant>,
    /// Since when a commit has been waiting for its result (reset by every server event).
    commit_wait: Option<Instant>,
    /// Since when audio has been sent without any server event.
    unanswered: Option<Instant>,
}

impl Conn {
    fn new(c: StreamConnection) -> Self {
        Self {
            commands: c.commands,
            events: c.events,
            opened_at: Instant::now(),
            sent: 0,
            runs: Vec::new(),
            items: VecDeque::new(),
            deadline: None,
            commit_wait: None,
            unanswered: None,
        }
    }

    /// The server answered: restart the stall clocks.
    fn heard(&mut self) {
        let now = Instant::now();
        self.unanswered = None;
        self.commit_wait = self.items.iter().any(|i| i.committed).then_some(now);
    }

    /// The server has gone quiet on a commit or on a long stretch of audio.
    fn stalled(&self, opts: &StreamOptions) -> bool {
        self.commit_wait.is_some_and(|t| t.elapsed() >= opts.stall_timeout)
            || self.unanswered.is_some_and(|t| t.elapsed() >= opts.max_item + opts.stall_timeout)
    }

    fn open_item(&self) -> Option<&Item> {
        self.items.back().filter(|i| !i.committed)
    }

    fn send_audio(&mut self, orig: u64, pcm: Vec<i16>) -> bool {
        let n = pcm.len() as u64;
        if n == 0 {
            return true;
        }
        if self.commands.send(StreamCommand::Audio(pcm)).is_err() {
            return false;
        }
        match self.runs.last_mut() {
            Some(r) if r.orig + r.len == orig && r.sent + r.len == self.sent => r.len += n,
            _ => self.runs.push(Run { sent: self.sent, orig, len: n }),
        }
        if self.open_item().is_none() {
            self.items.push_back(Item {
                sent_start: self.sent,
                sent_end: self.sent,
                orig_start: orig,
                orig_end: orig,
                emitted_end: orig,
                ..Item::default()
            });
        }
        self.sent += n;
        self.unanswered.get_or_insert_with(Instant::now);
        let item = self.items.back_mut().expect("open item");
        item.sent_end = self.sent;
        item.orig_end = orig + n;
        true
    }

    /// Commits the open item if it holds at least 100 ms of audio.
    fn commit(&mut self) -> bool {
        let Some(item) = self.items.back_mut().filter(|i| !i.committed) else { return true };
        if item.sent_end - item.sent_start < u64::from(SAMPLE_RATE) / 10 {
            return true;
        }
        item.committed = true;
        self.commit_wait.get_or_insert_with(Instant::now);
        self.commands.send(StreamCommand::Commit).is_ok()
    }

    fn open_item_samples(&self) -> u64 {
        self.open_item().map_or(0, |i| i.sent_end - i.sent_start)
    }

    /// Input sample for a connection sample.
    fn to_orig(&self, sent: u64) -> u64 {
        let i = self.runs.partition_point(|r| r.sent <= sent);
        match i.checked_sub(1).map(|i| self.runs[i]) {
            Some(r) => r.orig + (sent - r.sent).min(r.len),
            None => self.runs.first().map_or(0, |r| r.orig),
        }
    }

    /// The input audio sent within input samples `[from, to)`, as runs `(orig, len)`.
    fn sent_between(&self, from: u64, to: u64) -> Vec<(u64, u64)> {
        self.runs
            .iter()
            .filter(|r| r.orig + r.len > from && r.orig < to)
            .map(|r| {
                let s = r.orig.max(from);
                (s, (r.orig + r.len).min(to) - s)
            })
            .collect()
    }
}

/// The server's typical delay between hearing audio and showing it as text (on top of the
/// client's 100 ms batching); subtracted from character anchors.
const SERVER_LAG: Duration = Duration::from_millis(400);

enum Slot {
    Idle,
    Connecting { task: JoinHandle<Result<StreamConnection, SpeechError>>, since: Instant },
    Ready(Box<Conn>),
}

enum Signal {
    Active(Option<Result<StreamEvent, SpeechError>>),
    Drain(Option<Result<StreamEvent, SpeechError>>),
    DrainTimeout,
    Connected(Result<StreamConnection, SpeechError>),
}

struct StreamWorker {
    recognizer: Arc<dyn StreamingRecognizer>,
    context: TranscribeContext,
    language: String,
    events: mpsc::UnboundedSender<CaptionEvent>,
    shared: Arc<StreamShared>,
    vad: Box<dyn VoiceActivityDetector>,
    speakers: Option<SpeakerLabeler>,
    opts: StreamOptions,
    ring: Ring,
    fed: u64,
    /// Recent closed VAD speech segments `(start, end)` in input samples (time snapping).
    speech_segments: VecDeque<(u64, u64)>,
    in_speech: bool,
    /// Input sample of the last frame the VAD called speech.
    last_speech: u64,
    gate_open: bool,
    active: Slot,
    /// Connections finishing their last items, oldest first. Their captions come before the
    /// active connection's.
    drains: VecDeque<Box<Conn>>,
    /// Audio and commits waiting for a connection.
    outbox: VecDeque<Outgoing>,
    failures: u32,
    retry_at: Option<Instant>,
    permanent_error: bool,
    last_final_end: u64,
    /// Emitted text and its end of an item replayed after a lost connection: the first item of
    /// the next connection continues after it.
    carry: Option<(String, u64)>,
}

impl StreamWorker {
    async fn run<E: std::fmt::Display>(mut self, mut audio: mpsc::Receiver<Result<Arc<[i16]>, E>>, cancel: CancellationToken) {
        self.emit(CaptionEvent::State(CaptionPipelineState::Running));
        self.connect();
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut faulted = false;
        loop {
            tokio::select! {
                biased;
                signal = self.next_signal() => self.on_signal(signal).await,
                item = audio.recv() => match item {
                    None => break,
                    Some(Ok(pcm)) => self.feed(&pcm),
                    Some(Err(e)) => {
                        let message = e.to_string();
                        tracing::error!(%message, "streaming caption source faulted");
                        self.emit(CaptionEvent::Faulted { message });
                        faulted = true;
                        break;
                    }
                },
                _ = cancel.cancelled() => {
                    while let Ok(Ok(pcm)) = audio.try_recv() {
                        self.feed(&pcm);
                    }
                    break;
                }
                _ = tick.tick() => self.housekeeping().await,
            }
        }
        drop(audio);
        self.finish(cancel).await;
        self.emit(CaptionEvent::State(if faulted { CaptionPipelineState::Faulted } else { CaptionPipelineState::Stopped }));
    }

    /// The next connection event: the oldest finishing connection first, then the active one.
    /// A connect result is taken at any time so audio can flow while older connections drain.
    async fn next_signal(&mut self) -> Signal {
        let Self { drains, active, .. } = self;
        let draining = !drains.is_empty();
        let drain = async {
            match drains.front_mut() {
                Some(c) => {
                    let deadline = c.deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
                    tokio::select! {
                        ev = c.events.recv() => Signal::Drain(ev),
                        _ = tokio::time::sleep_until(deadline) => Signal::DrainTimeout,
                    }
                }
                None => std::future::pending().await,
            }
        };
        let act = async {
            match active {
                Slot::Ready(c) if !draining => Signal::Active(c.events.recv().await),
                Slot::Connecting { task, .. } => Signal::Connected(match task.await {
                    Ok(r) => r,
                    Err(e) => Err(SpeechError::new("internal", format!("connect task failed: {e}"))),
                }),
                _ => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            s = drain => s,
            s = act => s,
        }
    }

    async fn on_signal(&mut self, signal: Signal) {
        match signal {
            Signal::Connected(Ok(conn)) => {
                if let Slot::Connecting { since, .. } = &self.active {
                    let mut m = lock(&self.shared.metrics);
                    m.connection_count += 1;
                    m.last_connect_ms = since.elapsed().as_millis() as u64;
                }
                self.failures = 0;
                self.retry_at = None;
                let mut conn = Box::new(Conn::new(conn));
                let mut ok = true;
                while let Some(out) = self.outbox.pop_front() {
                    ok &= match out {
                        Outgoing::Audio { orig, pcm } => {
                            self.streamed(pcm.len());
                            conn.send_audio(orig, pcm)
                        }
                        Outgoing::Commit => conn.commit(),
                    };
                }
                if let Some((emitted, end)) = self.carry.take()
                    && let Some(item) = conn.items.front_mut()
                {
                    item.emitted = emitted;
                    item.emitted_end = end.max(item.orig_start);
                }
                self.active = Slot::Ready(conn);
                if !ok {
                    self.connection_lost(SpeechError::new("network", "The connection closed."), true).await;
                }
            }
            Signal::Connected(Err(e)) => {
                self.active = Slot::Idle;
                self.connect_failed(e);
            }
            Signal::Active(Some(Ok(ev))) => {
                let Slot::Ready(mut conn) = std::mem::replace(&mut self.active, Slot::Idle) else { return };
                self.apply(&mut conn, ev).await;
                conn.heard();
                self.active = Slot::Ready(conn);
            }
            Signal::Active(Some(Err(e))) => self.connection_lost(e, true).await,
            Signal::Active(None) => self.connection_lost(SpeechError::new("network", "The connection closed."), true).await,
            Signal::Drain(Some(Ok(ev))) => {
                let Some(mut conn) = self.drains.pop_front() else { return };
                let finished = ev == StreamEvent::Finished;
                self.apply(&mut conn, ev).await;
                if finished {
                    self.flush_conn(conn).await;
                } else {
                    self.drains.push_front(conn);
                }
            }
            Signal::Drain(Some(Err(e))) => {
                tracing::warn!(code = %e.code, "finishing recognition connection failed");
                if let Some(conn) = self.drains.pop_front() {
                    self.flush_conn(conn).await;
                }
            }
            Signal::Drain(None) | Signal::DrainTimeout => {
                if let Some(conn) = self.drains.pop_front() {
                    self.flush_conn(conn).await;
                }
            }
        }
    }

    // ----- audio --------------------------------------------------------------------------

    fn feed(&mut self, pcm: &[i16]) {
        if pcm.is_empty() {
            return;
        }
        let from = self.fed;
        self.fed += pcm.len() as u64;
        lock(&self.shared.audio).received += pcm.len() as u64;
        self.ring.push(pcm);
        self.vad.accept(&i16_to_f32(pcm));
        while let Some(seg) = self.vad.pop() {
            self.on_segment(seg);
        }
        let speech = self.vad.is_speech();
        if speech {
            self.last_speech = self.fed;
        }
        let paused = self.in_speech && !speech;
        self.in_speech = speech;

        if !self.gate_open {
            if speech {
                self.gate_open = true;
                self.activity();
                let pre = from.saturating_sub(samples(self.opts.preroll)).max(self.last_sent_end());
                let (orig, audio) = self.ring.range(pre, self.fed);
                self.send(orig, audio);
            }
            return;
        }
        self.send(from, pcm.to_vec());
        if !speech && self.fed - self.last_speech >= samples(self.opts.trailing_silence) {
            // The speaker stopped: close the item and stop paying for silence.
            self.gate_open = false;
            self.commit();
            self.maybe_rotate(true);
            return;
        }
        let open = self.open_item_samples();
        if (paused && open >= samples(self.opts.commit_min_item)) || open >= samples(self.opts.max_item) {
            self.commit();
            self.maybe_rotate(true);
        }
    }

    fn on_segment(&mut self, seg: SpeechSegment) {
        let start = samples(seg.start);
        let end = start + seg.samples.len() as u64;
        self.speech_segments.push_back((start, end));
        while self.speech_segments.len() > 64 {
            self.speech_segments.pop_front();
        }
    }

    fn last_sent_end(&self) -> u64 {
        let from_conn = match &self.active {
            Slot::Ready(c) => c.runs.last().map(|r| r.orig + r.len),
            _ => None,
        };
        let from_outbox = self.outbox.iter().rev().find_map(|o| match o {
            Outgoing::Audio { orig, pcm } => Some(orig + pcm.len() as u64),
            Outgoing::Commit => None,
        });
        from_conn.into_iter().chain(from_outbox).max().unwrap_or(0)
    }

    fn open_item_samples(&self) -> u64 {
        match &self.active {
            Slot::Ready(c) => c.open_item_samples(),
            _ => {
                // Audio waiting in the outbox since its last commit.
                let mut n = 0u64;
                for o in self.outbox.iter().rev() {
                    match o {
                        Outgoing::Audio { pcm, .. } => n += pcm.len() as u64,
                        Outgoing::Commit => break,
                    }
                }
                n
            }
        }
    }

    fn streamed(&self, n: usize) {
        lock(&self.shared.audio).streamed += n as u64;
    }

    fn send(&mut self, orig: u64, pcm: Vec<i16>) {
        if pcm.is_empty() {
            return;
        }
        if let Slot::Ready(conn) = &mut self.active {
            let n = pcm.len();
            if conn.send_audio(orig, pcm) {
                self.streamed(n);
                return;
            }
            // The command channel is closed: the reader will report the loss; keep the audio.
            let (o, p) = self.ring.range(orig, orig + n as u64);
            self.queue_audio(o, p);
            return;
        }
        self.queue_audio(orig, pcm);
        if matches!(self.active, Slot::Idle) && self.retry_at.is_none() {
            self.connect();
        }
    }

    fn queue_audio(&mut self, orig: u64, pcm: Vec<i16>) {
        self.outbox.push_back(Outgoing::Audio { orig, pcm });
        // Bounded: the oldest audio waiting for a connection is given up.
        let limit = samples(self.opts.replay_limit + Duration::from_secs(10));
        let mut total: u64 = self.outbox.iter().map(|o| if let Outgoing::Audio { pcm, .. } = o { pcm.len() as u64 } else { 0 }).sum();
        while total > limit {
            match self.outbox.pop_front() {
                Some(Outgoing::Audio { orig, pcm }) => {
                    total -= pcm.len() as u64;
                    self.lost(orig, orig + pcm.len() as u64, "unavailable", "语音识别连接不可用，这段语音没有识别。");
                }
                Some(Outgoing::Commit) => {}
                None => break,
            }
        }
    }

    fn commit(&mut self) {
        match &mut self.active {
            Slot::Ready(conn) => {
                // A failed send is reported by the reader as a lost connection.
                let _ = conn.commit();
            }
            _ => {
                if self.open_item_samples() > 0 {
                    self.outbox.push_back(Outgoing::Commit);
                }
            }
        }
    }

    // ----- connections --------------------------------------------------------------------

    fn connect(&mut self) {
        if !matches!(self.active, Slot::Idle) {
            return;
        }
        let recognizer = self.recognizer.clone();
        let context = self.context.clone();
        self.retry_at = None;
        self.active = Slot::Connecting { task: tokio::spawn(async move { recognizer.connect(&context).await }), since: Instant::now() };
    }

    fn connect_failed(&mut self, e: SpeechError) {
        self.failures += 1;
        let permanent = is_permanent_stream_error(&e.code);
        tracing::warn!(code = %e.code, attempt = self.failures, "streaming recognition connect failed");
        let wait = if permanent { Duration::from_secs(30) } else { backoff(self.failures) };
        if permanent && !self.permanent_error {
            self.permanent_error = true;
        }
        // Report once per failure streak (or for every permanent failure), with the audio waiting.
        if permanent || self.failures == 3 {
            let (from, to) = self.outbox_range().unwrap_or((self.fed, self.fed));
            if permanent {
                self.outbox.clear();
            }
            self.emit(CaptionEvent::SegmentFailed { start: at(from), end: at(to), code: e.code.clone(), message: e.message.clone() });
            lock(&self.shared.metrics).failed_segment_count += 1;
        }
        self.retry_at = Some(Instant::now() + wait);
    }

    fn outbox_range(&self) -> Option<(u64, u64)> {
        let mut it = self.outbox.iter().filter_map(|o| match o {
            Outgoing::Audio { orig, pcm } => Some((*orig, orig + pcm.len() as u64)),
            Outgoing::Commit => None,
        });
        let first = it.next()?;
        Some(it.fold(first, |(s, _), (_, e)| (s, e)))
    }

    /// The active connection failed. Its emitted captions stand. The unfinished items are sent
    /// again to a new connection: from the start of the oldest one when it fits in
    /// `replay_limit` (its emitted text is carried over, so the new transcript continues after
    /// it), else from the end of the last caption (at most `replay_limit`; older audio is
    /// reported as lost).
    async fn connection_lost(&mut self, e: SpeechError, replay: bool) {
        let Slot::Ready(conn) = std::mem::replace(&mut self.active, Slot::Idle) else { return };
        let permanent = is_permanent_stream_error(&e.code);
        tracing::warn!(code = %e.code, permanent, "streaming recognition connection lost");
        let mut queued = VecDeque::new();
        let limit = samples(self.opts.replay_limit);
        if let Some(front) = conn.items.front() {
            let whole: u64 = conn.sent_between(front.orig_start, u64::MAX).iter().map(|(_, n)| n).sum();
            let from = if whole <= limit {
                self.carry = Some((front.emitted.clone(), front.emitted_end));
                front.orig_start
            } else {
                front.emitted_end.max(front.orig_start)
            };
            let after: u64 = conn.sent_between(from, u64::MAX).iter().map(|(_, n)| n).sum();
            let skip = if !replay || permanent { after } else { after.saturating_sub(limit) };
            // The first `skip` samples (in sending order) are given up.
            let mut left = skip;
            let mut lost: Option<(u64, u64)> = None;
            for item in &conn.items {
                let mut any = false;
                for (o, n) in conn.sent_between(item.orig_start.max(from), item.orig_end) {
                    let take = left.min(n);
                    left -= take;
                    if take > 0 {
                        lost = Some((lost.map_or(o, |(s, _)| s), o + take));
                    }
                    if take < n {
                        let (orig, pcm) = self.ring.range(o + take, o + n);
                        queued.push_back(Outgoing::Audio { orig, pcm });
                        any = true;
                    }
                }
                if item.committed && any {
                    queued.push_back(Outgoing::Commit);
                }
            }
            if let Some((a, b)) = lost {
                self.carry = None;
                self.lost(a, b, &e.code, &e.message);
            }
        }
        for o in self.outbox.drain(..) {
            queued.push_back(o);
        }
        self.outbox = queued;
        self.failures += 1;
        if permanent {
            self.permanent_error = true;
            self.outbox.clear();
            self.carry = None;
            self.retry_at = Some(Instant::now() + Duration::from_secs(30));
            return;
        }
        if self.outbox.is_empty() && !self.gate_open {
            // Nothing to say right now: reconnect when speech starts.
            self.failures = 0;
            return;
        }
        self.retry_at = Some(Instant::now() + backoff(self.failures));
    }

    async fn housekeeping(&mut self) {
        if let Slot::Ready(conn) = &self.active
            && conn.stalled(&self.opts)
        {
            self.connection_lost(SpeechError::new("timeout", "流式识别服务长时间没有响应。"), true).await;
            return;
        }
        if matches!(self.active, Slot::Idle)
            && let Some(t) = self.retry_at
            && Instant::now() >= t
            && (!self.outbox.is_empty() || self.gate_open)
        {
            self.connect();
        }
        self.maybe_rotate(false);
    }

    /// Replaces an old connection: at a pause (`at_pause`) once `rotate_after` has passed, or
    /// anywhere after `rotate_force`. The old one finishes its items in the background.
    fn maybe_rotate(&mut self, at_pause: bool) {
        let Slot::Ready(conn) = &self.active else { return };
        let age = conn.opened_at.elapsed();
        let due = (at_pause && age >= self.opts.rotate_after) || age >= self.opts.rotate_force;
        if !due {
            return;
        }
        let Slot::Ready(mut conn) = std::mem::replace(&mut self.active, Slot::Idle) else { return };
        tracing::info!(age_s = age.as_secs(), "rotating the streaming recognition connection");
        let _ = conn.commit();
        let _ = conn.commands.send(StreamCommand::Finish);
        conn.deadline = Some(Instant::now() + self.opts.drain_timeout);
        self.drains.push_back(conn);
        if self.gate_open {
            self.connect();
        }
    }

    // ----- results ------------------------------------------------------------------------

    async fn apply(&mut self, conn: &mut Conn, ev: StreamEvent) {
        match ev {
            StreamEvent::Partial { text, stash } => {
                let sent = conn.sent;
                let Some(item) = conn.items.front_mut() else { return };
                let heard = if item.committed { item.sent_end } else { sent };
                let n = text.chars().count() + stash.chars().count();
                while item.appear.len() < n {
                    item.appear.push(heard);
                }
                item.text = text;
                item.stash = stash;
                lock(&self.shared.metrics).partial_count += 1;
                self.cut_confirmed(conn).await;
                self.show_partial(conn);
            }
            StreamEvent::Completed { transcript } => {
                let Some(item) = conn.items.pop_front() else { return };
                let end_ref = if item.committed { item.sent_end } else { conn.sent };
                self.complete(conn, item, Some(transcript), end_ref).await;
                self.show_partial(conn);
            }
            StreamEvent::ItemFailed { code } => {
                tracing::warn!(%code, "streaming item failed");
                let Some(item) = conn.items.pop_front() else { return };
                let end_ref = if item.committed { item.sent_end } else { conn.sent };
                let (from, to) = (item.emitted_end.max(item.orig_start), item.orig_end);
                let nothing = format!("{}{}", item.text, item.stash).trim().is_empty();
                self.complete(conn, item, None, end_ref).await;
                if nothing {
                    self.lost(from, to, &code, "这段语音识别失败。");
                }
            }
            StreamEvent::Finished => {}
        }
    }

    /// Emits the confirmed text of the front item that reached a sentence end or the length limit.
    async fn cut_confirmed(&mut self, conn: &mut Conn) {
        loop {
            let Some(item) = conn.items.front() else { return };
            let rest = remainder(&item.text, &item.emitted).to_string();
            let Some((cut, kind)) = next_cut(&rest, self.opts.cut, false) else { return };
            let piece = rest[..cut].to_string();
            let item = conn.items.front().expect("front");
            let chars_done = item.emitted.chars().count() + piece.chars().count();
            let total = item.text.chars().count() + item.stash.chars().count();
            let end_ref = if item.committed { item.sent_end } else { conn.sent };
            let end = self.estimate_end(conn, item, chars_done, total, end_ref);
            let reason = if kind == CutKind::Punctuation { FinalizeReason::PunctuationStable } else { FinalizeReason::MaxSentenceLength };
            let start = item.emitted_end.max(item.orig_start);
            let item = conn.items.front_mut().expect("front");
            item.emitted.push_str(&piece);
            item.emitted_end = end;
            self.final_caption(piece, start, end, reason).await;
        }
    }

    /// Emits the rest of an item: the completed transcript, or (without one) the known text.
    async fn complete(&mut self, conn: &Conn, item: Item, transcript: Option<String>, end_ref: u64) {
        let full = match transcript {
            Some(t) if !t.trim().is_empty() || item.text.trim().is_empty() => t,
            _ => format!("{}{}", item.text, item.stash),
        };
        let rest = remainder(&full, &item.emitted).to_string();
        let pieces = split_all(&rest, self.opts.cut);
        if pieces.is_empty() {
            if item.text.is_empty() && item.emitted.is_empty() {
                lock(&self.shared.metrics).empty_candidate_count += 1;
            }
            return;
        }
        let mut start = item.emitted_end.max(item.orig_start);
        let speech_end = self.speech_end_before(item.orig_end, start).unwrap_or(item.orig_end);
        let mut done = item.emitted.chars().count();
        let total = (done + rest.chars().count()).max(1);
        let n = pieces.len();
        for (i, piece) in pieces.into_iter().enumerate() {
            done += piece.chars().count();
            let end = if i + 1 == n { speech_end.max(start) } else { self.estimate_end(conn, &item, done, total, end_ref) };
            let reason = if i + 1 == n { FinalizeReason::Silence } else { FinalizeReason::PunctuationStable };
            self.final_caption(piece, start, end, reason).await;
            start = end;
        }
    }

    /// Emits whatever a finished (or abandoned) connection still holds, in order.
    async fn flush_conn(&mut self, mut conn: Box<Conn>) {
        while let Some(item) = conn.items.pop_front() {
            let end_ref = if item.committed { item.sent_end } else { conn.sent };
            self.complete(&conn, item, None, end_ref).await;
        }
    }

    /// Where the `chars_done`-th character of `item` ends, in input samples: the audio position
    /// when it first appeared (less the server's lag), or its share of the item's audio when no
    /// anchor exists (`total` characters over the audio up to `end_ref`).
    fn estimate_end(&self, conn: &Conn, item: &Item, chars_done: usize, total: usize, end_ref: u64) -> u64 {
        let sent = match chars_done.checked_sub(1).and_then(|i| item.appear.get(i)) {
            Some(&heard) => heard.saturating_sub(samples(SERVER_LAG)).max(item.sent_start),
            None => {
                let span = end_ref.saturating_sub(item.sent_start);
                item.sent_start + (span as f64 * chars_done as f64 / total.max(1) as f64).round() as u64
            }
        };
        let est = conn.to_orig(sent.min(end_ref));
        let lo = item.emitted_end.max(item.orig_start);
        let hi = item.orig_end.max(lo);
        self.snap(est, lo, hi).clamp(lo, hi)
    }

    /// Moves an estimate to the nearest VAD speech end within 1 s, if any.
    fn snap(&self, est: u64, lo: u64, hi: u64) -> u64 {
        let window = u64::from(SAMPLE_RATE);
        self.speech_segments
            .iter()
            .map(|&(_, end)| end)
            .filter(|&e| e > lo && e <= hi && e.abs_diff(est) <= window)
            .min_by_key(|&e| e.abs_diff(est))
            .unwrap_or(est)
    }

    /// The last VAD speech end in `(after, before]`.
    fn speech_end_before(&self, before: u64, after: u64) -> Option<u64> {
        self.speech_segments.iter().rev().map(|&(_, e)| e).find(|&e| e > after && e <= before)
    }

    async fn final_caption(&mut self, text: String, start: u64, end: u64, reason: FinalizeReason) {
        let text = self.context.finish(text.trim().to_string());
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let start = start.max(self.last_final_end);
        let end = end.max(start);
        self.last_final_end = end;
        let speaker = match self.speakers.as_mut() {
            Some(labeler) => {
                let (_, pcm) = self.ring.range(start, end);
                labeler.label_samples(i16_to_f32(&pcm).into()).await
            }
            None => None,
        };
        {
            let mut a = lock(&self.shared.audio);
            a.finalized = a.finalized.max(end.saturating_sub(a.discarded));
        }
        {
            let mut m = lock(&self.shared.metrics);
            m.final_count += 1;
            m.final_latency_ms = self.fed.saturating_sub(end) * 1000 / u64::from(SAMPLE_RATE);
            m.final_latency_total_ms += m.final_latency_ms;
        }
        let language = kiku_core::segment_language(&self.language, text);
        self.emit(CaptionEvent::Final { text: text.to_string(), start: at(start), end: at(end), reason, speaker, language });
    }

    fn show_partial(&self, conn: &Conn) {
        let Some(item) = conn.items.front() else { return };
        let stable = remainder(&item.text, &item.emitted).trim_start().to_string();
        let tail = item.stash.clone();
        if stable.is_empty() && tail.trim().is_empty() {
            return;
        }
        self.emit(CaptionEvent::Partial { partial_text: tail, stable_text: stable });
    }

    fn activity(&self) {
        self.emit(CaptionEvent::Partial { partial_text: String::new(), stable_text: String::new() });
    }

    fn lost(&mut self, from: u64, to: u64, code: &str, message: &str) {
        if to <= from {
            return;
        }
        lock(&self.shared.audio).discarded += to - from;
        lock(&self.shared.metrics).failed_segment_count += 1;
        self.emit(CaptionEvent::SegmentFailed { start: at(from), end: at(to), code: code.to_string(), message: message.to_string() });
    }

    // ----- stop ---------------------------------------------------------------------------

    /// Commits and finishes every connection and waits (bounded) for the last results.
    async fn finish(&mut self, cancel: CancellationToken) {
        self.vad.flush();
        while let Some(seg) = self.vad.pop() {
            self.on_segment(seg);
        }
        self.commit();
        let deadline = Instant::now() + if cancel.is_cancelled() { self.opts.stop_timeout } else { self.opts.stop_timeout * 3 };
        // Audio still waiting for a connection gets one chance to go out.
        if !self.outbox.is_empty() && matches!(self.active, Slot::Idle) {
            self.connect();
        }
        loop {
            match &mut self.active {
                Slot::Connecting { .. } => {}
                Slot::Ready(_) => {
                    let Slot::Ready(mut conn) = std::mem::replace(&mut self.active, Slot::Idle) else { unreachable!() };
                    let _ = conn.commit();
                    let _ = conn.commands.send(StreamCommand::Finish);
                    conn.deadline = Some(deadline);
                    self.drains.push_back(conn);
                }
                Slot::Idle if self.drains.is_empty() => break,
                Slot::Idle => {}
            }
            tokio::select! {
                signal = self.next_signal() => {
                    let lost_connect = matches!(signal, Signal::Connected(Err(_)));
                    self.on_signal(signal).await;
                    if lost_connect {
                        // No second try at stop.
                        self.retry_at = None;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    tracing::warn!("stop timed out waiting for streaming results");
                    if let Slot::Ready(conn) = std::mem::replace(&mut self.active, Slot::Idle) {
                        self.drains.push_back(conn);
                    }
                    while let Some(conn) = self.drains.pop_front() {
                        self.flush_conn(conn).await;
                    }
                    break;
                }
            }
            if matches!(self.active, Slot::Idle) && self.drains.is_empty() {
                break;
            }
        }
        if let Some((from, to)) = self.outbox_range() {
            self.outbox.clear();
            self.lost(from, to, "unavailable", "停止时语音识别连接不可用，最后这段语音没有识别。");
        }
        if let Slot::Connecting { task, .. } = std::mem::replace(&mut self.active, Slot::Idle) {
            task.abort();
        }
    }

    fn emit(&self, event: CaptionEvent) {
        let _ = self.events.send(event);
    }
}

/// Reconnect backoff: 0.5 s, 1 s, 2 s, 4 s, then 8 s.
fn backoff(failures: u32) -> Duration {
    Duration::from_millis(500u64 << failures.saturating_sub(1).min(4))
}

#[cfg(test)]
mod tests;
