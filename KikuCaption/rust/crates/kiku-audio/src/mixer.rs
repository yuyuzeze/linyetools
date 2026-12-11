//! A meeting's audio: system loopback and/or microphone, mixed on a monotonic clock and fanned out
//! to independent consumers (speech recognition, recording). A full consumer drops its own chunk
//! (counted) and never stalls capture or the other consumer.
//!
//! A system-audio failure faults every consumer (the meeting's primary source is gone); a
//! microphone failure only silences the microphone.

use crate::capture::{Capture, Source};
use crate::timeline::{MixMetrics, MixTimeline};
use crate::AudioError;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub type Chunk = Result<Arc<[i16]>, AudioError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixOptions {
    pub record_system_audio: bool,
    pub record_microphone: bool,
    pub microphone_device_id: Option<String>,
}

impl MixOptions {
    pub fn any_input(&self) -> bool {
        self.record_system_audio || self.record_microphone
    }
}

const BRANCH_CAPACITY: usize = 256; // ~5 s of 20 ms chunks

struct Branch {
    tx: mpsc::Sender<Chunk>,
    dropped: AtomicU64,
}

impl Branch {
    fn send(&self, c: &Arc<[i16]>) {
        if self.tx.try_send(Ok(c.clone())).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct SessionMixer {
    timeline: Arc<MixTimeline>,
    started: Instant,
    stop: Arc<AtomicBool>,
    branches: Arc<Vec<Branch>>,
    system: Arc<Mutex<Option<Capture>>>,
    mic: Arc<Mutex<Option<Capture>>>,
    mix_thread: Option<JoinHandle<()>>,
}

impl SessionMixer {
    /// Starts capture and mixing. Returns one receiver per requested consumer, in order.
    /// Fails if no input is selected or the system device cannot start; a microphone that cannot
    /// start is skipped with a warning.
    pub fn start(options: &MixOptions, consumers: usize, frame_ms: u32) -> Result<(Self, Vec<mpsc::Receiver<Chunk>>), AudioError> {
        if !options.any_input() {
            return Err(AudioError::Device("至少需要一个音频输入（系统声音或麦克风）。".into()));
        }
        let timeline = Arc::new(MixTimeline::new(frame_ms, Duration::from_secs(1)));
        let mut receivers = Vec::new();
        let mut branches = Vec::new();
        for _ in 0..consumers {
            let (tx, rx) = mpsc::channel(BRANCH_CAPACITY);
            branches.push(Branch { tx, dropped: AtomicU64::new(0) });
            receivers.push(rx);
        }
        let system = if options.record_system_audio {
            let t = timeline.clone();
            Some(Capture::start(Source::System, move |pcm| t.append_system(pcm))?)
        } else {
            None
        };
        let mic = if options.record_microphone {
            let t = timeline.clone();
            match Capture::start(Source::Microphone(options.microphone_device_id.clone()), move |pcm| t.append_mic(pcm)) {
                Ok(c) => Some(c),
                Err(e) if system.is_some() => {
                    tracing::warn!(error = %e, "microphone unavailable; continuing with system audio only");
                    None
                }
                Err(e) => return Err(e),
            }
        } else {
            None
        };

        let started = Instant::now();
        let stop = Arc::new(AtomicBool::new(false));
        let branches = Arc::new(branches);
        let system = Arc::new(Mutex::new(system));
        let mic = Arc::new(Mutex::new(mic));
        let mix_thread = {
            let (t, s, b, sys, m) = (timeline.clone(), stop.clone(), branches.clone(), system.clone(), mic.clone());
            std::thread::Builder::new()
                .name("kiku-audio-mix".into())
                .spawn(move || mix_loop(&t, started, &s, &b, &sys, &m, frame_ms))
                .map_err(|e| AudioError::Device(e.to_string()))?
        };
        Ok((Self { timeline, started, stop, branches, system, mic, mix_thread: Some(mix_thread) }, receivers))
    }

    pub fn metrics(&self) -> MixMetrics {
        self.timeline.metrics(self.started.elapsed())
    }

    pub fn dropped_chunks(&self) -> Vec<u64> {
        self.branches.iter().map(|b| b.dropped.load(Ordering::Relaxed)).collect()
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Stops capture, flushes the final partial frame to every consumer and closes them.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if self.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        let end = self.started.elapsed();
        if let Some(t) = self.mix_thread.take() {
            let _ = t.join();
        }
        if let Some(c) = self.system.lock().unwrap().take() {
            let _ = c.stop();
        }
        if let Some(c) = self.mic.lock().unwrap().take() {
            let _ = c.stop();
        }
        let tail = self.timeline.flush(end);
        if !tail.is_empty() {
            let tail: Arc<[i16]> = tail.into();
            for b in self.branches.iter() {
                b.send(&tail);
            }
        }
        let m = self.metrics();
        tracing::info!(
            mixed_s = m.mixed_samples as f64 / 16000.0,
            sys_real_s = m.system_real_samples as f64 / 16000.0,
            mic_real_s = m.mic_real_samples as f64 / 16000.0,
            clipped = m.clipped_samples,
            dropped = ?self.dropped_chunks(),
            "audio mixer stopped"
        );
        // Dropping the senders (with `self`) closes the consumers.
    }
}

impl Drop for SessionMixer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn mix_loop(
    timeline: &MixTimeline,
    started: Instant,
    stop: &AtomicBool,
    branches: &[Branch],
    system: &Mutex<Option<Capture>>,
    mic: &Mutex<Option<Capture>>,
    frame_ms: u32,
) {
    let tick = Duration::from_millis(frame_ms as u64);
    while !stop.load(Ordering::Acquire) {
        let pcm = timeline.produce_up_to(started.elapsed());
        if !pcm.is_empty() {
            let chunk: Arc<[i16]> = pcm.into();
            for b in branches {
                b.send(&chunk);
            }
        }
        // Source health.
        let sys_failed = {
            let mut guard = system.lock().unwrap();
            if guard.as_ref().is_some_and(Capture::is_finished) {
                let res = guard.take().map(Capture::stop);
                Some(res.and_then(Result::err).unwrap_or_else(|| AudioError::Device("系统音频捕获意外结束。".into())))
            } else {
                None
            }
        };
        if let Some(e) = sys_failed {
            tracing::warn!(error = %e, "system audio capture ended unexpectedly; faulting consumers");
            for b in branches {
                let _ = b.tx.try_send(Err(e.clone()));
            }
            return;
        }
        {
            let mut guard = mic.lock().unwrap();
            if guard.as_ref().is_some_and(Capture::is_finished) {
                if let Some(Err(e)) = guard.take().map(Capture::stop) {
                    tracing::warn!(error = %e, "microphone ended unexpectedly; continuing without it");
                }
            }
        }
        std::thread::sleep(tick);
    }
}
