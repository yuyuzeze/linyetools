//! A running push-to-talk session: microphone (always open while enabled, for the pre-roll and
//! passthrough), the output to CABLE Input (and an optional monitor), and a tokio task that turns
//! hotkey presses into utterances.
//!
//! States: `idle → recording → translating → playing → idle` (derived: recording while the key is
//! held; playing while translated speech is written to the output; translating while an utterance
//! waits for its engine). Rules ([`Core`]):
//! * a press shorter than `min_hold` is discarded (accidental tap);
//! * a press longer than `max_hold` is released automatically;
//! * at most `max_in_flight` utterances are recording/translating/playing; a press beyond that is
//!   refused with [`VoiceError::Busy`];
//! * utterances play in release order; cancel aborts every utterance and clears the queue.
//!
//! The hotkey callback only does [`SessionHandle::try_send`]; everything else runs on the task.

use crate::engine::{AudioIn, EngineEvent, EngineOutcome, VoiceEngine};
use crate::passthrough::{OutputMixer, TrackQueue};
use crate::preroll::PreRoll;
use crate::wav::Resampler;
use crate::{LastUtterance, Utterance, VoiceError, VoiceEvent, VoiceOptions, VoiceState, VoiceStatus, MIC_RATE, OUTPUT_RATE};
use kiku_audio::capture::{Capture, Source};
use kiku_audio::render::{Render, RenderTarget, Volume};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Inputs from the hotkeys and the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Press,
    Release,
    Cancel,
    /// Mute the monitor (captions running) or unmute it.
    SetMonitorMuted(bool),
}

// ----- pure state machine ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Recording,
    Translating,
}

#[derive(Debug, Clone)]
pub struct CoreUtterance {
    pub id: u64,
    pub phase: Phase,
    pub pressed_at: Instant,
    pub released_at: Option<Instant>,
    pub engine_done: bool,
}

/// What the runtime must do after an input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Start recording utterance `id` (send the pre-roll, start its engine).
    Start(u64),
    /// Release: no more audio for `id`; queue its playback.
    Commit(u64),
    /// Too short: abort `id` without output.
    Discard(u64),
    /// Refused (too many in flight).
    Reject,
}

/// Timing and queue rules, without I/O (unit-tested).
#[derive(Debug)]
pub struct Core {
    pub min_hold: Duration,
    pub max_hold: Duration,
    pub max_in_flight: usize,
    held: Option<u64>,
    utterances: Vec<CoreUtterance>,
    next_id: u64,
}

impl Core {
    pub fn new(min_hold: Duration, max_hold: Duration, max_in_flight: usize) -> Self {
        Self { min_hold, max_hold, max_in_flight: max_in_flight.max(1), held: None, utterances: Vec::new(), next_id: 1 }
    }

    pub fn held(&self) -> Option<u64> {
        self.held
    }

    pub fn get(&self, id: u64) -> Option<&CoreUtterance> {
        self.utterances.iter().find(|u| u.id == id)
    }

    pub fn ids(&self) -> Vec<u64> {
        self.utterances.iter().map(|u| u.id).collect()
    }

    /// Key down. Repeated presses while held (key repeat) are ignored.
    pub fn press(&mut self, now: Instant) -> Option<Action> {
        if self.held.is_some() {
            return None;
        }
        if self.utterances.len() >= self.max_in_flight {
            return Some(Action::Reject);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.utterances.push(CoreUtterance { id, phase: Phase::Recording, pressed_at: now, released_at: None, engine_done: false });
        self.held = Some(id);
        Some(Action::Start(id))
    }

    /// Key up.
    pub fn release(&mut self, now: Instant) -> Option<Action> {
        let id = self.held.take()?;
        let u = self.utterances.iter_mut().find(|u| u.id == id)?;
        if now.saturating_duration_since(u.pressed_at) < self.min_hold {
            self.utterances.retain(|u| u.id != id);
            return Some(Action::Discard(id));
        }
        u.phase = Phase::Translating;
        u.released_at = Some(now);
        Some(Action::Commit(id))
    }

    /// Periodic: releases a key held too long.
    pub fn tick(&mut self, now: Instant) -> Option<Action> {
        let id = self.held?;
        let u = self.get(id)?;
        if now.saturating_duration_since(u.pressed_at) >= self.max_hold { self.release(now) } else { None }
    }

    /// The engine of `id` returned (success or failure).
    pub fn engine_done(&mut self, id: u64) {
        if let Some(u) = self.utterances.iter_mut().find(|u| u.id == id) {
            u.engine_done = true;
        }
    }

    /// Playback of `id` finished: the utterance leaves the queue.
    pub fn finished(&mut self, id: u64) -> Option<CoreUtterance> {
        let at = self.utterances.iter().position(|u| u.id == id)?;
        Some(self.utterances.remove(at))
    }

    /// Cancel: every utterance (including one being recorded) goes away.
    pub fn cancel(&mut self) -> Vec<u64> {
        self.held = None;
        self.utterances.drain(..).map(|u| u.id).collect()
    }

    /// Released utterances not yet played.
    pub fn queue_len(&self) -> usize {
        self.utterances.iter().filter(|u| u.phase == Phase::Translating).count()
    }

    pub fn state(&self, playing: bool) -> VoiceState {
        if self.held.is_some() {
            VoiceState::Recording
        } else if playing {
            VoiceState::Playing
        } else if self.queue_len() > 0 {
            VoiceState::Translating
        } else {
            VoiceState::Idle
        }
    }
}

// ----- shared audio state ---------------------------------------------------------------------------

/// Touched by the capture and render threads (short critical sections only).
struct Audio {
    preroll: PreRoll,
    /// The utterance being recorded receives the microphone here.
    sink: Option<mpsc::UnboundedSender<AudioIn>>,
    to_output_rate: Resampler,
    mixer: OutputMixer,
    monitor: TrackQueue,
    monitor_on: bool,
}

impl Audio {
    fn on_mic(&mut self, samples: &[i16]) {
        match &self.sink {
            Some(tx) => {
                if tx.send(AudioIn::Pcm(samples.to_vec())).is_err() {
                    self.sink = None;
                }
            }
            None => self.preroll.push(samples),
        }
        let up = self.to_output_rate.process(samples);
        self.mixer.push_mic(&up);
    }
}

type Shared = Arc<Mutex<Audio>>;

fn lock(a: &Shared) -> std::sync::MutexGuard<'_, Audio> {
    a.lock().unwrap_or_else(|p| p.into_inner())
}

/// Devices owned by the session (dropped = stopped).
struct Devices {
    _capture: Option<Capture>,
    output: Option<Render>,
    monitor: Option<Render>,
}

enum Msg {
    Engine(u64, EngineEvent),
    Done(u64, Result<EngineOutcome, VoiceError>),
    Finished(u64),
}

struct Running {
    task: JoinHandle<()>,
    audio_tx: mpsc::UnboundedSender<AudioIn>,
    first_audio: Option<Instant>,
    /// Concrete target resolved when this utterance started.
    target_language: String,
}

/// Starts sessions.
pub struct Session;

/// Whether to open real devices (tests drive the audio by hand).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Io {
    Devices,
    Manual,
}

pub type EventSink = Arc<dyn Fn(VoiceEvent) + Send + Sync>;

/// The language the other side is speaking, read when an utterance starts. Empty means there is
/// no meeting language yet (an `auto` target then falls back to English).
pub type MeetingLanguage = Arc<dyn Fn() -> String + Send + Sync>;

impl Session {
    /// Opens the microphone and outputs and starts the session task. Must be called inside a
    /// tokio runtime. Device errors are returned here. `meeting_language` is read again for every
    /// utterance so a change of recognition language applies without restarting the session.
    pub fn start(
        options: VoiceOptions,
        engine: Arc<dyn VoiceEngine>,
        events: EventSink,
        meeting_language: MeetingLanguage,
    ) -> Result<SessionHandle, VoiceError> {
        Self::start_with_meeting_language(options, engine, events, Io::Devices, meeting_language)
    }

    pub fn start_with(options: VoiceOptions, engine: Arc<dyn VoiceEngine>, events: EventSink, io: Io) -> Result<SessionHandle, VoiceError> {
        Self::start_with_meeting_language(options, engine, events, io, Arc::new(|| String::new()))
    }

    pub fn start_with_meeting_language(
        options: VoiceOptions,
        engine: Arc<dyn VoiceEngine>,
        events: EventSink,
        io: Io,
        meeting_language: MeetingLanguage,
    ) -> Result<SessionHandle, VoiceError> {
        let options = options.normalized();
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| VoiceError::Config("内部错误：没有异步运行时。".into()))?;
        let audio: Shared = Arc::new(Mutex::new(Audio {
            preroll: PreRoll::with_duration(options.pre_roll_ms, MIC_RATE),
            sink: None,
            to_output_rate: Resampler::new(MIC_RATE, OUTPUT_RATE),
            mixer: OutputMixer::new(OUTPUT_RATE, options.passthrough),
            monitor: TrackQueue::default(),
            monitor_on: options.monitor_device_id.is_some() && !options.monitor_muted,
        }));
        let (msg_tx, msg_rx) = mpsc::unbounded_channel::<Msg>();

        let mut output_name = options.output_device_name.clone();
        let devices = match io {
            Io::Manual => Devices { _capture: None, output: None, monitor: None },
            Io::Devices => {
                let target = match &options.output_device_id {
                    Some(id) => RenderTarget::Device(id.clone()),
                    None => RenderTarget::Default,
                };
                let (a, tx) = (audio.clone(), msg_tx.clone());
                let output = Render::start(target, OUTPUT_RATE, Volume::new(1.0), move |buf| {
                    let finished = {
                        let mut g = lock(&a);
                        g.mixer.fill(buf);
                        g.mixer.take_finished()
                    };
                    for id in finished {
                        let _ = tx.send(Msg::Finished(id));
                    }
                })
                .map_err(|e| VoiceError::Audio(e.to_string()))?;
                if output_name.is_none() {
                    output_name = Some(output.device_name().to_string());
                }
                let monitor = match &options.monitor_device_id {
                    Some(id) => {
                        let a = audio.clone();
                        let mut scratch = Vec::new();
                        match Render::start(RenderTarget::Device(id.clone()), OUTPUT_RATE, Volume::new(options.monitor_volume), move |buf| {
                            scratch.clear();
                            let n = lock(&a).monitor.pull(buf, &mut scratch);
                            buf[n..].fill(0);
                        }) {
                            Ok(r) => Some(r),
                            Err(e) => {
                                // The monitor is optional: keep going without it.
                                tracing::warn!(error = %e, "voice monitor output unavailable");
                                lock(&audio).monitor_on = false;
                                None
                            }
                        }
                    }
                    None => None,
                };
                let a = audio.clone();
                let capture = Capture::start(Source::Microphone(options.microphone_device_id.clone()), move |samples| lock(&a).on_mic(samples))
                    .map_err(|e| VoiceError::Audio(e.to_string()))?;
                Devices { _capture: Some(capture), output: Some(output), monitor }
            }
        };

        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>(64);
        let status = Arc::new(Mutex::new(VoiceStatus {
            state: VoiceState::Idle,
            output_device: output_name,
            passthrough: options.passthrough,
            ..VoiceStatus::default()
        }));
        let stop = CancellationToken::new();
        let handle_msgs = msg_tx.clone();
        let worker = Worker {
            core: Core::new(options.min_hold(), options.max_hold(), options.max_in_flight),
            options,
            meeting_language,
            engine,
            events,
            audio: audio.clone(),
            msg_tx,
            running: HashMap::new(),
            status: status.clone(),
            devices,
            device_error: false,
            last_sent: None,
        };
        let task = runtime.spawn(worker.run(cmd_rx, msg_rx, stop.clone()));
        Ok(SessionHandle { cmd: cmd_tx, status, stop, task: Some(task), audio, msgs: handle_msgs })
    }
}

/// The app's handle on a running session.
pub struct SessionHandle {
    cmd: mpsc::Sender<Command>,
    status: Arc<Mutex<VoiceStatus>>,
    stop: CancellationToken,
    task: Option<JoinHandle<()>>,
    audio: Shared,
    msgs: mpsc::UnboundedSender<Msg>,
}

impl SessionHandle {
    /// Non-blocking (safe in a hotkey callback). `false` when the queue is full or stopped.
    pub fn try_send(&self, c: Command) -> bool {
        self.cmd.try_send(c).is_ok()
    }

    /// A sender for callbacks that outlive a borrow of the handle.
    pub fn sender(&self) -> mpsc::Sender<Command> {
        self.cmd.clone()
    }

    pub fn status(&self) -> VoiceStatus {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Stops the task and closes all devices.
    pub async fn shutdown(mut self) {
        self.stop.cancel();
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }

    /// Feeds microphone samples ([`Io::Manual`] sessions, tests).
    #[doc(hidden)]
    pub fn feed_mic(&self, samples: &[i16]) {
        lock(&self.audio).on_mic(samples);
    }

    /// Pulls output samples ([`Io::Manual`] sessions, tests); finished tracks are reported to
    /// the task as the render thread would.
    #[doc(hidden)]
    pub fn render(&self, out: &mut [i16]) -> Vec<u64> {
        let finished = {
            let mut g = lock(&self.audio);
            g.mixer.fill(out);
            g.mixer.take_finished()
        };
        for id in &finished {
            let _ = self.msgs.send(Msg::Finished(*id));
        }
        finished
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

struct Worker {
    core: Core,
    options: VoiceOptions,
    meeting_language: MeetingLanguage,
    engine: Arc<dyn VoiceEngine>,
    events: EventSink,
    audio: Shared,
    msg_tx: mpsc::UnboundedSender<Msg>,
    running: HashMap<u64, Running>,
    status: Arc<Mutex<VoiceStatus>>,
    devices: Devices,
    device_error: bool,
    last_sent: Option<VoiceStatus>,
}

impl Worker {
    async fn run(mut self, mut cmd_rx: mpsc::Receiver<Command>, mut msg_rx: mpsc::UnboundedReceiver<Msg>, stop: CancellationToken) {
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        self.publish();
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                c = cmd_rx.recv() => match c {
                    Some(c) => self.command(c),
                    None => break,
                },
                Some(m) = msg_rx.recv() => self.message(m),
                _ = tick.tick() => self.tick(),
            }
            self.publish();
        }
        for (_, r) in self.running.drain() {
            r.task.abort();
        }
        {
            let mut a = lock(&self.audio);
            a.sink = None;
            a.mixer.clear_tracks();
            a.monitor.clear();
        }
        // Close the devices off the async worker (joins threads).
        let devices = std::mem::replace(&mut self.devices, Devices { _capture: None, output: None, monitor: None });
        let _ = tokio::task::spawn_blocking(move || drop(devices)).await;
        tracing::info!("voice session stopped");
    }

    fn set_error(&self, e: Option<String>) {
        self.status.lock().unwrap_or_else(|p| p.into_inner()).error = e;
    }

    fn command(&mut self, c: Command) {
        let now = Instant::now();
        match c {
            Command::Press => match self.core.press(now) {
                Some(Action::Start(id)) => {
                    self.set_error(None);
                    self.start(id);
                }
                Some(Action::Reject) => self.set_error(Some(VoiceError::Busy.to_string())),
                _ => {}
            },
            Command::Release => self.release(now),
            Command::Cancel => self.cancel(),
            Command::SetMonitorMuted(muted) => {
                let mut a = lock(&self.audio);
                a.monitor_on = self.devices.monitor.is_some() && !muted;
                if muted {
                    a.monitor.clear();
                }
            }
        }
    }

    fn release(&mut self, now: Instant) {
        match self.core.release(now) {
            Some(Action::Commit(id)) => self.commit(id),
            Some(Action::Discard(id)) => {
                tracing::debug!(id, "voice press too short; discarded");
                self.abort(id);
            }
            _ => {}
        }
        // Whatever happened (e.g. the utterance already failed and left), the key is up now.
        if self.core.held().is_none() {
            let mut a = lock(&self.audio);
            a.sink = None;
            a.mixer.set_held(false);
        }
    }

    fn start(&mut self, id: u64) {
        let meeting = (self.meeting_language)();
        let target = kiku_core::resolve_voice_target(&self.options.target_language, &meeting).to_string();
        let (audio_tx, audio_rx) = mpsc::unbounded_channel();
        {
            let mut a = lock(&self.audio);
            let pre = a.preroll.take();
            if !pre.is_empty() {
                let _ = audio_tx.send(AudioIn::Pcm(pre));
            }
            a.sink = Some(audio_tx.clone());
            a.mixer.set_held(true);
            // The track opens now (press order = play order): with server-side turn detection
            // (3.8) translated speech can arrive while the key is still held.
            a.mixer.tracks.open(id);
            if a.monitor_on {
                a.monitor.open(id);
            }
        }
        let engine = self.engine.clone();
        let msgs = self.msg_tx.clone();
        let target_language = target.clone();
        let task = tokio::spawn(async move {
            let (etx, mut erx) = mpsc::unbounded_channel();
            let fut = engine.run(audio_rx, etx, target_language);
            tokio::pin!(fut);
            let result = loop {
                tokio::select! {
                    biased;
                    Some(ev) = erx.recv() => { let _ = msgs.send(Msg::Engine(id, ev)); }
                    r = &mut fut => break r,
                }
            };
            while let Ok(ev) = erx.try_recv() {
                let _ = msgs.send(Msg::Engine(id, ev));
            }
            let _ = msgs.send(Msg::Done(id, result));
        });
        self.running.insert(id, Running { task, audio_tx, first_audio: None, target_language: target });
    }

    fn commit(&mut self, id: u64) {
        let engine_done = self.core.get(id).is_some_and(|u| u.engine_done);
        let mut a = lock(&self.audio);
        a.sink = None;
        a.mixer.set_held(false);
        if engine_done {
            // The engine already failed while recording: nothing will play.
            a.mixer.tracks.end(id);
            a.monitor.end(id);
        }
        drop(a);
        if let Some(r) = self.running.get(&id) {
            let _ = r.audio_tx.send(AudioIn::End);
        }
    }

    fn abort(&mut self, id: u64) {
        if let Some(r) = self.running.remove(&id) {
            r.task.abort();
        }
        let mut a = lock(&self.audio);
        if self.core.held().is_none() {
            a.sink = None;
            a.mixer.set_held(false);
        }
        a.mixer.tracks.remove(id);
        a.monitor.remove(id);
    }

    fn cancel(&mut self) {
        let ids = self.core.cancel();
        for (_, r) in self.running.drain() {
            r.task.abort();
        }
        let mut a = lock(&self.audio);
        a.sink = None;
        a.mixer.set_held(false);
        a.mixer.clear_tracks();
        a.monitor.clear();
        drop(a);
        if !ids.is_empty() {
            tracing::info!(count = ids.len(), "voice queue cancelled");
        }
        self.set_error(None);
    }

    fn message(&mut self, m: Msg) {
        match m {
            Msg::Engine(id, EngineEvent::Audio(samples)) => {
                // Late audio of a cancelled utterance has no track and is dropped.
                if self.core.get(id).is_none() {
                    return;
                }
                if let Some(r) = self.running.get_mut(&id)
                    && r.first_audio.is_none()
                {
                    r.first_audio = Some(Instant::now());
                }
                let mut a = lock(&self.audio);
                a.mixer.tracks.push(id, &samples);
                if a.monitor_on {
                    a.monitor.push(id, &samples);
                }
            }
            Msg::Engine(..) => {}
            Msg::Done(id, result) => self.done(id, result),
            Msg::Finished(id) => {
                self.core.finished(id);
                self.running.remove(&id);
            }
        }
    }

    fn done(&mut self, id: u64, result: Result<EngineOutcome, VoiceError>) {
        let Some(u) = self.core.get(id).cloned() else { return };
        self.core.engine_done(id);
        let recorded = self.running.get(&id).map(|r| (r.first_audio, r.target_language.clone()));
        let (first_audio, target_language) = recorded.unwrap_or_else(|| {
            (None, kiku_core::resolve_voice_target(&self.options.target_language, "en").to_string())
        });
        {
            let mut a = lock(&self.audio);
            if u.phase == Phase::Recording {
                // Ended while the key is still held: stop feeding it.
                a.sink = None;
            }
            a.mixer.tracks.end(id);
            a.monitor.end(id);
        }
        match result {
            Ok(outcome) => {
                let now = Instant::now();
                let released = u.released_at.unwrap_or(now);
                let latency_ms = first_audio.unwrap_or(now).saturating_duration_since(released).as_millis() as u64;
                tracing::info!(id, latency_ms, audio = outcome.had_audio, engine = self.engine.name(), "voice utterance translated");
                self.status.lock().unwrap_or_else(|p| p.into_inner()).last = Some(LastUtterance {
                    source_text: outcome.source_text.clone(),
                    translated_text: outcome.translated_text.clone(),
                    latency_ms,
                });
                (self.events)(VoiceEvent::Utterance(Utterance {
                    source_text: outcome.source_text,
                    translated_text: outcome.translated_text,
                    source_language: self.options.source_language.clone(),
                    target_language,
                    latency_ms,
                    pressed_at: u.pressed_at,
                    held: released.saturating_duration_since(u.pressed_at),
                }));
            }
            Err(VoiceError::Cancelled) => {}
            Err(e) => {
                tracing::warn!(id, code = e.code(), "voice utterance failed");
                self.set_error(Some(e.to_string()));
            }
        }
    }

    fn tick(&mut self) {
        if let Some(Action::Commit(id)) = self.core.tick(Instant::now()) {
            tracing::info!(id, "voice key held too long; released automatically");
            self.commit(id);
        }
        let failed = self.devices.output.as_ref().is_some_and(|r| r.is_finished()) || self.devices._capture.as_ref().is_some_and(|c| c.is_finished());
        if failed && !self.device_error {
            self.device_error = true;
            self.set_error(Some("音频设备中断（麦克风或 CABLE Input 被移除？）。请关闭再打开按键同传。".into()));
            // Nothing can drain now; drop the queue so the state does not stick.
            self.cancel();
            self.set_error(Some("音频设备中断（麦克风或 CABLE Input 被移除？）。请关闭再打开按键同传。".into()));
        }
    }

    /// Recomputes the derived state and emits the status when anything changed.
    fn publish(&mut self) {
        let playing = lock(&self.audio).mixer.is_playing();
        let current = {
            let mut s = self.status.lock().unwrap_or_else(|p| p.into_inner());
            s.state = self.core.state(playing);
            s.queue_len = self.core.queue_len();
            s.clone()
        };
        if self.last_sent.as_ref() != Some(&current) {
            self.last_sent = Some(current.clone());
            (self.events)(VoiceEvent::Status(current));
        }
    }
}

/// Plays `samples` (mono, [`OUTPUT_RATE`]) once on `target` and returns when done (blocking; the
/// "试听" button). Never touches a running session.
pub fn play_once(target: RenderTarget, samples: Vec<i16>, volume: f32) -> Result<(), VoiceError> {
    let total = samples.len();
    let mut queue = TrackQueue::default();
    queue.open(0);
    queue.push(0, &samples);
    queue.end(0);
    let queue = Arc::new(Mutex::new(queue));
    let q = queue.clone();
    let render = Render::start(target, OUTPUT_RATE, Volume::new(volume), move |buf| {
        let mut done = Vec::new();
        let n = q.lock().unwrap_or_else(|p| p.into_inner()).pull(buf, &mut done);
        buf[n..].fill(0);
    })
    .map_err(|e| VoiceError::Audio(e.to_string()))?;
    let deadline = Instant::now() + Duration::from_millis((total as u64 * 1000 / OUTPUT_RATE as u64) + 2000);
    while !queue.lock().unwrap_or_else(|p| p.into_inner()).is_empty() && Instant::now() < deadline && !render.is_finished() {
        std::thread::sleep(Duration::from_millis(20));
    }
    // Let the device play out its buffer.
    std::thread::sleep(Duration::from_millis(80));
    render.stop().map_err(|e| VoiceError::Audio(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn short_presses_are_discarded() {
        let t0 = Instant::now();
        let mut c = Core::new(ms(300), Duration::from_secs(60), 2);
        assert_eq!(c.press(t0), Some(Action::Start(1)));
        assert_eq!(c.state(false), VoiceState::Recording);
        assert_eq!(c.press(t0 + ms(10)), None, "key repeat is ignored");
        assert_eq!(c.release(t0 + ms(299)), Some(Action::Discard(1)));
        assert_eq!(c.state(false), VoiceState::Idle);
        assert!(c.ids().is_empty());
        assert_eq!(c.release(t0 + ms(400)), None, "a stray release does nothing");
    }

    #[test]
    fn long_presses_are_released_automatically() {
        let t0 = Instant::now();
        let mut c = Core::new(ms(300), Duration::from_secs(5), 2);
        c.press(t0);
        assert_eq!(c.tick(t0 + ms(4999)), None);
        assert_eq!(c.tick(t0 + ms(5000)), Some(Action::Commit(1)));
        assert_eq!(c.state(false), VoiceState::Translating);
        // The physical key-up later is ignored.
        assert_eq!(c.release(t0 + ms(6000)), None);
    }

    #[test]
    fn at_most_two_in_flight_and_states_follow() {
        let t0 = Instant::now();
        let mut c = Core::new(ms(0), Duration::from_secs(60), 2);
        assert_eq!(c.press(t0), Some(Action::Start(1)));
        assert_eq!(c.release(t0 + ms(500)), Some(Action::Commit(1)));
        assert_eq!(c.press(t0 + ms(600)), Some(Action::Start(2)));
        assert_eq!(c.queue_len(), 1);
        assert_eq!(c.release(t0 + ms(900)), Some(Action::Commit(2)));
        assert_eq!(c.queue_len(), 2);
        assert_eq!(c.press(t0 + ms(1000)), Some(Action::Reject));
        assert_eq!(c.state(true), VoiceState::Playing);
        assert_eq!(c.state(false), VoiceState::Translating);
        c.engine_done(1);
        assert!(c.finished(1).is_some());
        assert_eq!(c.press(t0 + ms(1100)), Some(Action::Start(3)));
    }

    #[test]
    fn cancel_clears_everything() {
        let t0 = Instant::now();
        let mut c = Core::new(ms(0), Duration::from_secs(60), 2);
        c.press(t0);
        c.release(t0 + ms(400));
        c.press(t0 + ms(500));
        assert_eq!(c.cancel(), vec![1, 2]);
        assert_eq!(c.state(false), VoiceState::Idle);
        assert_eq!(c.held(), None);
        assert_eq!(c.release(t0 + ms(600)), None);
        assert_eq!(c.press(t0 + ms(700)), Some(Action::Start(3)));
    }

    /// Echoes: source text = number of samples received, audio = 3 samples of 42.
    struct Echo;
    #[async_trait]
    impl VoiceEngine for Echo {
        fn name(&self) -> &'static str {
            "echo"
        }
        async fn run(
            &self,
            mut audio: mpsc::UnboundedReceiver<AudioIn>,
            out: mpsc::UnboundedSender<EngineEvent>,
            _target: String,
        ) -> Result<EngineOutcome, VoiceError> {
            let pcm = crate::engine::collect_utterance(&mut audio).await?;
            let _ = out.send(EngineEvent::Audio(vec![42; 3]));
            Ok(EngineOutcome { source_text: pcm.len().to_string(), translated_text: "ok".into(), had_audio: true })
        }
    }

    struct Fails;
    #[async_trait]
    impl VoiceEngine for Fails {
        fn name(&self) -> &'static str {
            "fails"
        }
        async fn run(&self, _: mpsc::UnboundedReceiver<AudioIn>, _: mpsc::UnboundedSender<EngineEvent>, _: String) -> Result<EngineOutcome, VoiceError> {
            Err(VoiceError::Auth(401))
        }
    }

    fn collector() -> (EventSink, Arc<Mutex<Vec<VoiceEvent>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        (Arc::new(move |e| s.lock().unwrap().push(e)), seen)
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
            tokio::time::sleep(ms(5)).await;
        }
    }

    #[tokio::test]
    async fn an_utterance_with_preroll_plays_and_is_reported() {
        let (sink, seen) = collector();
        let opts = VoiceOptions { min_hold_ms: 0, pre_roll_ms: 10, passthrough: true, ..VoiceOptions::default() };
        let h = Session::start_with(opts, Arc::new(Echo), sink, Io::Manual).unwrap();
        // 10 ms pre-roll = 160 samples kept of these 1000.
        h.feed_mic(&[7; 1000]);
        assert!(h.try_send(Command::Press));
        settle().await;
        assert_eq!(h.status().state, VoiceState::Recording);
        h.feed_mic(&[8; 320]);
        // While held the output is silent (no passthrough).
        let mut out = vec![1i16; 48];
        h.render(&mut out);
        assert!(out.iter().all(|&s| s == 0));
        assert!(h.try_send(Command::Release));
        settle().await;
        let mut out = vec![0i16; 8];
        let finished = h.render(&mut out);
        assert_eq!(&out[..3], &[42, 42, 42]);
        assert_eq!(finished, vec![1]);
        // Report the finish as the render thread would.
        settle().await;
        let ev = seen.lock().unwrap().clone();
        let utt = ev
            .iter()
            .find_map(|e| if let VoiceEvent::Utterance(u) = e { Some(u.clone()) } else { None })
            .expect("utterance reported");
        assert_eq!(utt.source_text, "480", "160 pre-roll + 320 live samples");
        assert_eq!(utt.translated_text, "ok");
        assert_eq!(utt.target_language, "en");
        assert!(h.status().last.is_some());
        h.shutdown().await;
    }

    #[tokio::test]
    async fn engine_errors_surface_and_the_queue_empties() {
        let (sink, _seen) = collector();
        let opts = VoiceOptions { min_hold_ms: 0, ..VoiceOptions::default() };
        let h = Session::start_with(opts, Arc::new(Fails), sink, Io::Manual).unwrap();
        h.try_send(Command::Press);
        settle().await;
        h.try_send(Command::Release);
        settle().await;
        let mut out = vec![0i16; 8];
        assert_eq!(h.render(&mut out), vec![1]);
        let s = h.status();
        assert!(s.error.as_deref().unwrap_or_default().contains("401"), "{:?}", s.error);
        h.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_drops_queued_audio() {
        let (sink, _seen) = collector();
        let opts = VoiceOptions { min_hold_ms: 0, ..VoiceOptions::default() };
        let h = Session::start_with(opts, Arc::new(Echo), sink, Io::Manual).unwrap();
        h.try_send(Command::Press);
        settle().await;
        h.try_send(Command::Release);
        settle().await;
        h.try_send(Command::Cancel);
        settle().await;
        let mut out = vec![1i16; 8];
        assert!(h.render(&mut out).is_empty());
        assert!(out.iter().all(|&s| s == 0));
        assert_eq!(h.status().state, VoiceState::Idle);
        h.shutdown().await;
    }

    /// Server-side turn detection: speech comes back while the key is still held.
    struct Early;
    #[async_trait]
    impl VoiceEngine for Early {
        fn name(&self) -> &'static str {
            "early"
        }
        async fn run(
            &self,
            mut audio: mpsc::UnboundedReceiver<AudioIn>,
            out: mpsc::UnboundedSender<EngineEvent>,
            _target: String,
        ) -> Result<EngineOutcome, VoiceError> {
            let _ = out.send(EngineEvent::Audio(vec![9; 4]));
            crate::engine::collect_utterance(&mut audio).await?;
            Ok(EngineOutcome { source_text: "s".into(), translated_text: "t".into(), had_audio: true })
        }
    }

    #[tokio::test]
    async fn audio_arriving_while_held_is_played() {
        let (sink, _seen) = collector();
        let opts = VoiceOptions { min_hold_ms: 0, ..VoiceOptions::default() };
        let h = Session::start_with(opts, Arc::new(Early), sink, Io::Manual).unwrap();
        h.try_send(Command::Press);
        settle().await;
        let mut out = vec![0i16; 6];
        h.render(&mut out);
        assert_eq!(&out[..4], &[9; 4]);
        h.try_send(Command::Release);
        settle().await;
        assert_eq!(h.render(&mut out), vec![1]);
        settle().await;
        assert_eq!(h.status().state, VoiceState::Idle);
        h.shutdown().await;
    }

    /// Records the concrete target each utterance was started with.
    struct Note(Arc<Mutex<Vec<String>>>);
    #[async_trait]
    impl VoiceEngine for Note {
        fn name(&self) -> &'static str {
            "note"
        }
        async fn run(
            &self,
            mut audio: mpsc::UnboundedReceiver<AudioIn>,
            out: mpsc::UnboundedSender<EngineEvent>,
            target: String,
        ) -> Result<EngineOutcome, VoiceError> {
            self.0.lock().unwrap().push(target.clone());
            let _ = crate::engine::collect_utterance(&mut audio).await?;
            let _ = out.send(EngineEvent::Audio(vec![1]));
            Ok(EngineOutcome { source_text: "s".into(), translated_text: target, had_audio: true })
        }
    }

    #[tokio::test]
    async fn auto_target_is_resolved_again_for_each_utterance() {
        let noted = Arc::new(Mutex::new(Vec::new()));
        let (sink, seen) = collector();
        let step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let step2 = step.clone();
        let meeting: MeetingLanguage = Arc::new(move || match step2.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => "ja".into(),
            _ => "zh-CN".into(),
        });
        let opts = VoiceOptions { min_hold_ms: 0, target_language: "auto".into(), ..VoiceOptions::default() };
        let h = Session::start_with_meeting_language(opts, Arc::new(Note(noted.clone())), sink, Io::Manual, meeting).unwrap();
        h.try_send(Command::Press);
        settle().await;
        h.try_send(Command::Release);
        settle().await;
        h.try_send(Command::Press);
        settle().await;
        h.try_send(Command::Release);
        settle().await;
        assert_eq!(noted.lock().unwrap().as_slice(), ["ja", "zh"]);
        let targets: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| if let VoiceEvent::Utterance(u) = e { Some(u.target_language.clone()) } else { None })
            .collect();
        assert_eq!(targets, ["ja".to_string(), "zh".to_string()]);
        h.shutdown().await;
    }
}
