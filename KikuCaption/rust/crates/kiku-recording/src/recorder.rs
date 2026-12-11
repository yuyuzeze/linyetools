//! The screen recorder: FFmpeg process lifecycle, the audio pump (meeting mix or own loopback),
//! the clock-driven audio output loop, graceful stop and result validation.
//!
//! `start` and `stop` block (pipe connect up to 10 s, FFmpeg shutdown up to ~20 s); call them from
//! a blocking context (e.g. `tokio::task::spawn_blocking`).

use crate::job::JobObject;
use crate::pipe::{PipeServer, PipeWriteError, PipeWriter};
use crate::probe::{self, ProbeResult};
use crate::timeline::{to_le_bytes, AudioTimeline, AudioTimelineMetrics};
use crate::{args, process, resolve, windows, CaptureTargetType, RecordingError, RecordingOptions, RecordingResult};
use kiku_audio::capture::{Capture, Source};
use kiku_audio::mixer::Chunk;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const STDERR_CAP: usize = 20_000;
const STALL: Duration = Duration::from_secs(3);
const MAX_CLOCK_ERROR_MS: f64 = 2000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderState {
    Recording,
    Stopped,
}

/// Where the recording's audio comes from.
pub enum RecordingAudio {
    /// The session mixer's recording branch (system + microphone), so exactly one loopback exists
    /// and the recording hears the same mix as the live captions.
    Mixed(tokio::sync::mpsc::Receiver<Chunk>),
    /// Open a system loopback just for the recording.
    OwnLoopback,
}

enum Pump {
    Thread(JoinHandle<()>),
    Capture(Capture),
}

pub struct ScreenRecorder {
    options: RecordingOptions,
    ffprobe: Option<PathBuf>,
    child: Option<Child>,
    job: Option<JobObject>,
    stderr: Arc<Mutex<String>>,
    stderr_thread: Option<JoinHandle<()>>,
    timeline: Option<Arc<AudioTimeline>>,
    clock: Instant,
    stop_flag: Arc<AtomicBool>,
    audio_faulted: Arc<AtomicBool>,
    pump: Option<Pump>,
    output: Option<JoinHandle<Option<PipeWriter>>>,
    result: Option<RecordingResult>,
}

impl ScreenRecorder {
    pub fn start(options: RecordingOptions, audio: RecordingAudio) -> Result<Self, RecordingError> {
        if !options.ffmpeg_path.is_file() {
            return Err(RecordingError::new("ffmpeg_missing", format!("未找到 FFmpeg：{}", options.ffmpeg_path.display())));
        }
        if options.capture_type == CaptureTargetType::Window
            && !options.target_title.as_deref().is_some_and(windows::window_exists)
        {
            return Err(RecordingError::new("target_missing", "目标窗口不存在或已关闭。"));
        }
        if let Some(dir) = std::path::absolute(&options.output_path).ok().as_deref().and_then(|p| p.parent()) {
            std::fs::create_dir_all(dir)
                .map_err(|e| RecordingError::new("output_dir_failed", format!("无法创建录制输出目录：{e}")))?;
        }

        let mut rec = Self {
            ffprobe: resolve::resolve_ffprobe_beside(&options.ffmpeg_path),
            options,
            child: None,
            job: None,
            stderr: Arc::new(Mutex::new(String::new())),
            stderr_thread: None,
            timeline: None,
            clock: Instant::now(),
            stop_flag: Arc::new(AtomicBool::new(false)),
            audio_faulted: Arc::new(AtomicBool::new(false)),
            pump: None,
            output: None,
            result: None,
        };
        match rec.start_inner(audio) {
            Ok(()) => {
                tracing::info!(encoder = %rec.options.encoder, target = ?rec.options.capture_type, "recording started");
                Ok(rec)
            }
            Err(e) => {
                rec.abort();
                Err(e)
            }
        }
    }

    fn start_inner(&mut self, audio: RecordingAudio) -> Result<(), RecordingError> {
        let mut server = None;
        if self.options.include_system_audio {
            let s = PipeServer::create()?;
            let timeline = Arc::new(AudioTimeline::new(20, Duration::from_secs(1)));
            // Warm audio capture up BEFORE FFmpeg so its cold start is over by the recording epoch.
            self.pump = Some(start_pump(audio, timeline.clone(), self.stop_flag.clone())?);
            self.timeline = Some(timeline);
            server = Some(s);
        }

        let argv = args::build(&self.options, server.as_ref().map(PipeServer::name))?;
        let mut child = process::hidden(&self.options.ffmpeg_path)
            .args(&argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| RecordingError::new("ffmpeg_start_failed", format!("无法启动 FFmpeg 进程：{e}")))?;
        match JobObject::kill_on_close().and_then(|j| j.assign(&child).map(|_| j)) {
            Ok(j) => self.job = Some(j),
            Err(e) => tracing::warn!(error = %e, "Job Object unavailable; relying on explicit kill"),
        }
        if let Some(err) = child.stderr.take() {
            let buf = self.stderr.clone();
            self.stderr_thread = Some(std::thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    tracing::debug!(target: "ffmpeg", "{line}");
                    let mut b = buf.lock().unwrap_or_else(|p| p.into_inner());
                    b.push_str(&line);
                    b.push('\n');
                    if b.len() > STDERR_CAP {
                        let mut cut = b.len() - STDERR_CAP / 2;
                        while !b.is_char_boundary(cut) {
                            cut += 1;
                        }
                        b.drain(..cut);
                    }
                }
            }));
        }
        self.child = Some(child);

        if let (Some(server), Some(timeline)) = (server, self.timeline.clone()) {
            // Recording epoch = FFmpeg launch (≈ first video frame). Drop the warm-up backlog; audio
            // captured while FFmpeg initializes is back-filled once the pipe connects.
            timeline.reset();
            self.clock = Instant::now();
            let child = self.child.as_mut().expect("child");
            let writer = server.wait_for_connection(Duration::from_secs(10), || matches!(child.try_wait(), Ok(Some(_))))?;
            let (stop, faulted, clock) = (self.stop_flag.clone(), self.audio_faulted.clone(), self.clock);
            self.output = Some(
                std::thread::Builder::new()
                    .name("kiku-rec-audio".into())
                    .spawn(move || output_loop(writer, timeline, clock, stop, faulted))
                    .expect("spawn output loop"),
            );
        }
        Ok(())
    }

    pub fn state(&self) -> RecorderState {
        if self.result.is_some() { RecorderState::Stopped } else { RecorderState::Recording }
    }

    pub fn process_id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// True while FFmpeg is still running.
    pub fn is_running(&mut self) -> bool {
        self.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    pub fn audio_metrics(&self) -> Option<AudioTimelineMetrics> {
        self.timeline.as_ref().map(|t| t.metrics(self.clock.elapsed()))
    }

    /// Recent FFmpeg stderr (diagnostics only).
    pub fn stderr_tail(&self) -> String {
        self.stderr.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Stops gracefully: end the audio (tail padded to the session end, EOF so FFmpeg drains it),
    /// then 'q' to FFmpeg, kill after 15 s, then validate the file with ffprobe.
    pub fn stop(mut self) -> RecordingResult {
        self.stop_inner()
    }

    fn stop_inner(&mut self) -> RecordingResult {
        if let Some(r) = &self.result {
            return r.clone();
        }
        let end = self.clock.elapsed();
        self.stop_flag.store(true, Ordering::SeqCst);
        stop_pump(self.pump.take());
        let writer = self.output.take().and_then(|t| t.join().ok().flatten());
        if let Some(writer) = writer {
            if let Some(t) = self.timeline.as_ref().filter(|_| !self.audio_faulted.load(Ordering::SeqCst)) {
                let tail = t.flush(end);
                if !tail.is_empty() && writer.send(to_le_bytes(&tail), STALL).is_err() {
                    tracing::warn!("could not write the final audio tail");
                }
            }
            writer.close(STALL);
            std::thread::sleep(Duration::from_millis(300)); // let FFmpeg read the drained tail
        }

        if let Some(child) = self.child.as_mut() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(b"q");
                let _ = stdin.flush();
            }
            if !process::wait_timeout(child, Duration::from_secs(15)) {
                let _ = child.kill();
                process::wait_timeout(child, Duration::from_secs(5));
            }
        }
        let result = self.build_result();
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
        self.job = None;
        tracing::info!(complete = result.is_complete, exit = ?result.exit_code, bytes = result.file_size_bytes, "recording stopped");
        self.result = Some(result.clone());
        result
    }

    fn build_result(&mut self) -> RecordingResult {
        let o = &self.options;
        let exit_code = self.child.as_mut().and_then(|c| c.try_wait().ok().flatten()).and_then(|s| s.code());
        let size = std::fs::metadata(&o.output_path).map(|m| m.len()).unwrap_or(0);
        let probe: Option<ProbeResult> = match &self.ffprobe {
            Some(fp) if size > 0 => probe::ffprobe(fp, &o.output_path),
            _ => None,
        };
        let exit_ok = matches!(exit_code, Some(0) | Some(255)); // 'q' / SIGINT-style clean stops
        let (is_complete, message) = if size == 0 {
            (false, "输出为 0 字节，录制失败。")
        } else if self.ffprobe.is_some() {
            let complete = exit_ok && probe.as_ref().is_some_and(ProbeResult::is_playable);
            let msg = if complete {
                "录制完成，MP4 可播放。"
            } else if probe.is_none() {
                "无法用 ffprobe 校验，标记为可能不完整。"
            } else {
                "MP4 校验未通过（可能不可播放或缺少视频流）。"
            };
            (complete, msg)
        } else {
            (exit_ok, "缺少 ffprobe，未做可播放性校验；文件已保留。")
        };
        RecordingResult {
            output_path: o.output_path.clone(),
            is_complete,
            encoder: o.encoder.clone(),
            exit_code,
            file_size_bytes: size,
            video_duration: probe.as_ref().and_then(|p| p.video_duration),
            audio_duration: probe.as_ref().and_then(|p| p.audio_duration),
            message: message.into(),
        }
    }

    /// Failed start: tear everything down without validating.
    fn abort(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        stop_pump(self.pump.take());
        if let Some(t) = self.output.take() {
            let _ = t.join();
        }
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.job = None;
        self.result = Some(RecordingResult {
            output_path: self.options.output_path.clone(),
            is_complete: false,
            encoder: self.options.encoder.clone(),
            exit_code: None,
            file_size_bytes: 0,
            video_duration: None,
            audio_duration: None,
            message: "录制启动失败。".into(),
        });
    }
}

impl Drop for ScreenRecorder {
    fn drop(&mut self) {
        if self.result.is_none() {
            self.stop_inner();
        }
    }
}

fn start_pump(audio: RecordingAudio, timeline: Arc<AudioTimeline>, stop: Arc<AtomicBool>) -> Result<Pump, RecordingError> {
    match audio {
        RecordingAudio::OwnLoopback => Capture::start(Source::System, move |pcm| timeline.append(pcm))
            .map(Pump::Capture)
            .map_err(|e| RecordingError::new("audio_start_failed", format!("无法打开系统声音：{e}"))),
        RecordingAudio::Mixed(mut rx) => Ok(Pump::Thread(
            std::thread::Builder::new()
                .name("kiku-rec-pump".into())
                .spawn(move || {
                    use tokio::sync::mpsc::error::TryRecvError;
                    while !stop.load(Ordering::SeqCst) {
                        match rx.try_recv() {
                            Ok(Ok(pcm)) => timeline.append(&pcm),
                            Ok(Err(e)) => {
                                tracing::warn!(error = %e, "recording audio source faulted");
                                break;
                            }
                            Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(10)),
                            Err(TryRecvError::Disconnected) => break,
                        }
                    }
                })
                .expect("spawn audio pump"),
        )),
    }
}

fn stop_pump(pump: Option<Pump>) {
    match pump {
        Some(Pump::Thread(t)) => {
            let _ = t.join();
        }
        Some(Pump::Capture(c)) => {
            let _ = c.stop();
        }
        None => {}
    }
}

/// Writes exactly the PCM due per the monotonic clock. Returns the writer for the stop sequence,
/// or None once the audio path faulted (stall, broken pipe, clock error).
fn output_loop(
    writer: PipeWriter,
    timeline: Arc<AudioTimeline>,
    clock: Instant,
    stop: Arc<AtomicBool>,
    faulted: Arc<AtomicBool>,
) -> Option<PipeWriter> {
    while !stop.load(Ordering::SeqCst) {
        let pcm = timeline.produce_up_to(clock.elapsed());
        if !pcm.is_empty() {
            match writer.send(to_le_bytes(&pcm), STALL) {
                Ok(()) => {}
                Err(PipeWriteError::Stalled) => {
                    tracing::warn!("audio pipe write stalled (FFmpeg not consuming); stopping recording audio");
                    faulted.store(true, Ordering::SeqCst);
                    return None;
                }
                Err(PipeWriteError::Broken) => {
                    tracing::warn!("audio pipe broke (FFmpeg gone)");
                    faulted.store(true, Ordering::SeqCst);
                    return None;
                }
            }
        }
        if timeline.metrics(clock.elapsed()).clock_error_ms > MAX_CLOCK_ERROR_MS {
            tracing::warn!("audio timeline fell behind real time (>2 s); stopping recording audio");
            faulted.store(true, Ordering::SeqCst);
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Some(writer)
}
