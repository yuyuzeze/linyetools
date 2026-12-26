//! The macOS screen recorder: an `SCStream` (one display or one window) delivers frames to an
//! AVAssetWriter H.264 input; the meeting audio goes through the same [`AudioTimeline`] as on
//! Windows and is written as AAC with timestamps derived from the sample count, on the stream's
//! host-time clock, so audio and video share one timeline and the audio never drifts.
//!
//! Recording epoch = presentation time of the first captured frame. `start` and `stop` block
//! (stream start up to ~15 s, finishing the file up to ~35 s); call them from a blocking context.

use super::content::{self, display_filter, filter_geometry, window_filter};
use super::writer::{cm_time, ticks, Writer};
use super::{ns_error_text, require_screen_capture, wait, SendBox};
use crate::capture_plan::{self, Ticks};
use crate::source::{start_pump, stop_pump, Pump, RecorderState, RecordingAudio};
use crate::timeline::{AudioTimeline, AudioTimelineMetrics, SAMPLE_RATE};
use crate::{mp4, CaptureTargetType, RecordingError, RecordingOptions, RecordingResult};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime};
use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamFrameInfoStatus,
    SCStreamOutput, SCStreamOutputType,
};
use std::ptr::NonNull;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_CLOCK_ERROR_MS: f64 = 2000.0;
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(5);

fn host_now() -> CMTime {
    // SAFETY: the host time clock is a process-wide singleton.
    unsafe { CMClock::host_time_clock().time() }
}

#[derive(Clone, Copy)]
struct Epoch {
    pts: Ticks,
    instant: Instant,
}

/// Writer state shared with the capture queue and the audio thread.
struct Session {
    writer: Option<Writer>,
    epoch: Option<Epoch>,
    last_frame: Option<(CFRetained<CMSampleBuffer>, Ticks)>,
    /// Set by `stop`: later callbacks append nothing.
    closed: bool,
    /// The stop time, set first thing in `stop`: frames captured after it are not written
    /// (the stream keeps delivering until `stopCapture` completes).
    cutoff: Option<Ticks>,
}

// SAFETY: every access to the writer, its inputs and the retained frame goes through the
// `Shared::session` mutex, so they are used by one thread at a time; AVAssetWriter and CoreMedia
// buffers may be used from any thread when access is serialized.
unsafe impl Send for Session {}

struct Shared {
    session: Mutex<Session>,
    started: Condvar,
    timeline: Option<Arc<AudioTimeline>>,
    frames: AtomicU64,
    dropped_frames: AtomicU64,
    stream_stopped: AtomicBool,
    stream_error: Mutex<Option<String>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn on_video(&self, frame: &CMSampleBuffer) {
        if !frame_is_complete(frame) {
            return;
        }
        // SAFETY: plain read of a valid sample buffer.
        let Some(pts) = ticks(unsafe { frame.presentation_time_stamp() }) else {
            return;
        };
        let mut s = self.lock();
        if s.closed || s.cutoff.is_some_and(|end| pts.since(end) > Duration::ZERO || pts == end) {
            return;
        }
        let Some(writer) = s.writer.as_ref() else {
            return;
        };
        // Only frames newer than everything written so far (and not before the epoch) go in:
        // ScreenCaptureKit can hand over an older frame after a newer one, and a real-time
        // AVAssetWriter input would place it before the session start, lengthening the media.
        let newest = s.last_frame.as_ref().map(|(_, t)| *t).or(s.epoch.map(|e| e.pts));
        if newest.is_some_and(|newest| pts.since(newest).is_zero()) {
            self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if s.epoch.is_none() {
            writer.start_session(cm_time(pts));
            // Align the monotonic audio clock with the frame's host time (delivery lag ≤ 3 s).
            let lag = ticks(host_now()).map(|now| now.since(pts)).unwrap_or_default().min(Duration::from_secs(3));
            let instant = Instant::now().checked_sub(lag).unwrap_or_else(Instant::now);
            if let Some(t) = &self.timeline {
                t.reset(); // drop the warm-up backlog, as on Windows at FFmpeg launch
            }
            s.epoch = Some(Epoch { pts, instant });
            self.started.notify_all();
        }
        let writer = s.writer.as_ref().expect("writer");
        if writer.append_video(frame) {
            self.frames.fetch_add(1, Ordering::Relaxed);
            // SAFETY: `frame` is valid; the retain keeps it alive past the callback.
            let held = unsafe { CFRetained::retain(NonNull::from(frame)) };
            s.last_frame = Some((held, pts));
        } else {
            self.dropped_frames.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn on_stopped(&self, why: String) {
        tracing::warn!(error = %why, "ScreenCaptureKit stream stopped");
        *self.stream_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(why);
        self.stream_stopped.store(true, Ordering::SeqCst);
        self.started.notify_all();
    }
}

/// `SCStreamFrameInfoStatus == Complete` (idle / blank frames carry no new picture).
fn frame_is_complete(frame: &CMSampleBuffer) -> bool {
    // SAFETY: the attachments array of a valid sample buffer is a CFArray of CFDictionary, toll-free
    // bridged to NSArray<NSDictionary>; it lives as long as `frame`.
    unsafe {
        if !frame.is_valid() || frame.image_buffer().is_none() {
            return false;
        }
        let Some(attachments) = frame.sample_attachments_array(false) else {
            return true;
        };
        let array: &NSArray<NSDictionary<NSString, NSNumber>> = &*(CFRetained::as_ptr(&attachments).as_ptr() as *const _);
        let Some(first) = array.firstObject() else {
            return true;
        };
        match first.objectForKey(SCStreamFrameInfoStatus) {
            Some(status) => status.as_isize() == SCFrameStatus::Complete.0,
            None => true,
        }
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; StreamOutput does not implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "KikuCaptionStreamOutput"]
    #[ivars = Arc<Shared>]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output_sample_buffer(&self, _stream: &SCStream, sample_buffer: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen {
                self.ivars().on_video(sample_buffer);
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop_with_error(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().on_stopped(ns_error_text(error));
        }
    }
);

impl StreamOutput {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

pub struct ScreenRecorder {
    options: RecordingOptions,
    shared: Arc<Shared>,
    stream: Option<Retained<SCStream>>,
    output: Option<Retained<StreamOutput>>,
    _queue: Option<DispatchRetained<DispatchQueue>>,
    timeline: Option<Arc<AudioTimeline>>,
    pump: Option<Pump>,
    audio_thread: Option<JoinHandle<PendingAudio>>,
    stop_flag: Arc<AtomicBool>,
    audio_faulted: Arc<AtomicBool>,
    epoch: Option<Epoch>,
    result: Option<RecordingResult>,
}

// SAFETY: SCStream's start/stop methods may be called from any thread; the delegate object and the
// dispatch queue are only retained here (ScreenCaptureKit calls them on its queue), and all shared
// state is behind `Shared`'s mutexes and atomics.
unsafe impl Send for ScreenRecorder {}

impl ScreenRecorder {
    pub fn start(mut options: RecordingOptions, audio: RecordingAudio) -> Result<Self, RecordingError> {
        options.encoder = capture_plan::MAC_ENCODER.into();
        require_screen_capture()?;
        if let Some(dir) = std::path::absolute(&options.output_path).ok().as_deref().and_then(|p| p.parent()) {
            std::fs::create_dir_all(dir)
                .map_err(|e| RecordingError::new("output_dir_failed", format!("无法创建录制输出目录：{e}")))?;
        }
        let filter = resolve_filter(&options)?;
        let (pw, ph, scale) = filter_geometry(&filter);
        let (width, height) = capture_plan::output_size(pw, ph, scale);
        let fps = capture_plan::frame_rate(options.frame_rate);
        let writer = Writer::create(&options.output_path, width, height, fps, options.include_system_audio)?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let mut pump = None;
        let mut timeline = None;
        if options.include_system_audio {
            let t = Arc::new(AudioTimeline::new(20, Duration::from_secs(1)));
            // Warm audio capture up BEFORE the stream so its cold start is over by the epoch.
            match start_pump(audio, t.clone(), stop_flag.clone()) {
                Ok(p) => pump = Some(p),
                Err(e) => {
                    writer.cancel();
                    return Err(e);
                }
            }
            timeline = Some(t);
        }
        let shared = Arc::new(Shared {
            session: Mutex::new(Session { writer: Some(writer), epoch: None, last_frame: None, closed: false, cutoff: None }),
            started: Condvar::new(),
            timeline: timeline.clone(),
            frames: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            stream_stopped: AtomicBool::new(false),
            stream_error: Mutex::new(None),
        });
        let mut rec = Self {
            options,
            shared,
            stream: None,
            output: None,
            _queue: None,
            timeline,
            pump,
            audio_thread: None,
            stop_flag,
            audio_faulted: Arc::new(AtomicBool::new(false)),
            epoch: None,
            result: None,
        };
        match rec.start_stream(&filter, width, height, fps) {
            Ok(()) => {
                tracing::info!(width, height, fps, target = ?rec.options.capture_type, "recording started (ScreenCaptureKit)");
                Ok(rec)
            }
            Err(e) => {
                rec.abort();
                Err(e)
            }
        }
    }

    fn start_stream(&mut self, filter: &SCContentFilter, width: u32, height: u32, fps: u32) -> Result<(), RecordingError> {
        let output = StreamOutput::new(self.shared.clone());
        let queue = DispatchQueue::new("app.kikucaption.capture", None);
        // SAFETY: configuration setters on a fresh object; the stream keeps the filter, the
        // configuration and (weakly) the delegate, which `self.output` keeps alive.
        let stream = unsafe {
            let config = SCStreamConfiguration::new();
            config.setWidth(width as usize);
            config.setHeight(height as usize);
            config.setMinimumFrameInterval(cm_time(Ticks { value: 1, timescale: fps as i32 }));
            config.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            config.setShowsCursor(true);
            config.setScalesToFit(true);
            config.setPreservesAspectRatio(true);
            config.setQueueDepth(6);
            config.setCapturesAudio(false);
            let delegate = ProtocolObject::from_ref(&*output);
            let stream = SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), filter, &config, Some(delegate));
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), SCStreamOutputType::Screen, Some(&queue))
                .map_err(|e| RecordingError::new("capture_start_failed", format!("无法添加屏幕输出：{}", ns_error_text(&e))))?;
            stream
        };
        self.output = Some(output);
        self._queue = Some(queue);
        let (tx, rx) = mpsc::channel::<SendBox<Option<String>>>();
        let handler = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: null on success, otherwise a valid error.
            let why = unsafe { error.as_ref() }.map(ns_error_text);
            let _ = tx.send(SendBox(why));
        });
        // SAFETY: the handler is copied by ScreenCaptureKit.
        unsafe { stream.startCaptureWithCompletionHandler(Some(&handler)) };
        self.stream = Some(stream);
        if let Some(why) = wait(&rx, Duration::from_secs(10), "启动屏幕捕获")? {
            if !super::screen_capture_allowed() {
                return Err(super::permission_error());
            }
            return Err(RecordingError::new("capture_start_failed", format!("无法开始屏幕捕获：{why}")));
        }

        // The first frame fixes the recording epoch.
        let deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
        let mut s = self.shared.lock();
        while s.epoch.is_none() && !self.shared.stream_stopped.load(Ordering::SeqCst) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            s = self.shared.started.wait_timeout(s, left).unwrap_or_else(|p| p.into_inner()).0;
        }
        let Some(epoch) = s.epoch else {
            drop(s);
            let why = self.shared.stream_error.lock().unwrap_or_else(|p| p.into_inner()).clone();
            return Err(RecordingError::new(
                "capture_no_frames",
                match why {
                    Some(why) => format!("屏幕捕获已停止：{why}"),
                    None => "5 秒内没有收到任何画面（目标窗口可能已最小化或被关闭）。".into(),
                },
            ));
        };
        drop(s);
        self.epoch = Some(epoch);

        if let Some(timeline) = self.timeline.clone() {
            let (shared, stop, faulted) = (self.shared.clone(), self.stop_flag.clone(), self.audio_faulted.clone());
            self.audio_thread = Some(
                std::thread::Builder::new()
                    .name("kiku-rec-audio".into())
                    .spawn(move || audio_loop(shared, timeline, epoch, stop, faulted))
                    .expect("spawn audio loop"),
            );
        }
        Ok(())
    }

    pub fn state(&self) -> RecorderState {
        if self.result.is_some() { RecorderState::Stopped } else { RecorderState::Recording }
    }

    /// True while the capture stream runs and the writer has not failed.
    pub fn is_running(&mut self) -> bool {
        self.result.is_none()
            && !self.shared.stream_stopped.load(Ordering::SeqCst)
            && self.shared.lock().writer.as_ref().is_some_and(|w| w.failed().is_none())
    }

    pub fn audio_metrics(&self) -> Option<AudioTimelineMetrics> {
        let epoch = self.epoch?;
        self.timeline.as_ref().map(|t| t.metrics(epoch.instant.elapsed()))
    }

    /// Stops gracefully: the audio is padded to the session end, the stream stops, the last
    /// picture is held to the end, the file is finished and then checked.
    pub fn stop(mut self) -> RecordingResult {
        self.stop_inner()
    }

    fn stop_inner(&mut self) -> RecordingResult {
        if let Some(r) = &self.result {
            return r.clone();
        }
        let end = ticks(host_now());
        self.shared.lock().cutoff = end;
        self.stop_flag.store(true, Ordering::SeqCst);
        stop_pump(self.pump.take());
        let audio_pending = self.audio_thread.take().and_then(|t| t.join().ok());
        self.stop_stream();

        let mut finish_error = None;
        let (writer, last_frame, epoch) = {
            let mut s = self.shared.lock();
            s.closed = true;
            (s.writer.take(), s.last_frame.take(), s.epoch)
        };
        let end = match (end, epoch) {
            (Some(end), Some(epoch)) if end.since(epoch.pts) > Duration::ZERO => Some(end),
            _ => None,
        };
        if let Some(writer) = writer {
            if let (Some(epoch), Some(end), Some(mut pending)) = (epoch, end, audio_pending) {
                if let Some(t) = self.timeline.as_ref().filter(|_| !self.audio_faulted.load(Ordering::SeqCst)) {
                    pending.push(t.flush(end.since(epoch.pts)), epoch.pts);
                    // The stream has stopped, so only audio is left: give the encoder up to 2 s.
                    let deadline = Instant::now() + Duration::from_secs(2);
                    loop {
                        if let Err(why) = pending.drain(&writer) {
                            tracing::warn!(error = %why, "could not write the final audio");
                            break;
                        }
                        if pending.pieces.is_empty() || Instant::now() >= deadline {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                if !pending.pieces.is_empty() || pending.dropped > 0 {
                    tracing::warn!(left = pending.pieces.len(), dropped = pending.dropped, "recording audio incomplete");
                }
            }
            // Hold the last picture until the end (a static screen delivers no new frames), with
            // an explicit duration so the video media ends at the stop time, like the audio.
            if let (Some((frame, at)), Some(end)) = (last_frame.as_ref(), end) {
                if let Some((hold, duration)) = capture_plan::closing_frame(*at, end, self.options.frame_rate) {
                    if !writer.append_video_copy(frame, cm_time(hold), cm_time(duration)) {
                        tracing::warn!("could not hold the last frame to the end");
                    }
                }
            }
            drop(last_frame);
            if epoch.is_some() {
                if let Err(why) = writer.finish(end.map(cm_time)) {
                    finish_error = Some(why);
                }
            } else {
                writer.cancel();
                finish_error = Some("没有收到任何画面".into());
            }
        }
        let result = self.build_result(finish_error);
        tracing::info!(
            complete = result.is_complete,
            bytes = result.file_size_bytes,
            frames = self.shared.frames.load(Ordering::Relaxed),
            dropped = self.shared.dropped_frames.load(Ordering::Relaxed),
            "recording stopped"
        );
        self.result = Some(result.clone());
        result
    }

    fn stop_stream(&mut self) {
        if let Some(stream) = self.stream.take() {
            if !self.shared.stream_stopped.load(Ordering::SeqCst) {
                let (tx, rx) = mpsc::channel::<SendBox<()>>();
                let handler = RcBlock::new(move |_error: *mut NSError| {
                    let _ = tx.send(SendBox(()));
                });
                // SAFETY: the handler is copied by ScreenCaptureKit.
                unsafe { stream.stopCaptureWithCompletionHandler(Some(&handler)) };
                if wait(&rx, Duration::from_secs(5), "停止屏幕捕获").is_err() {
                    tracing::warn!("ScreenCaptureKit stream did not confirm the stop");
                }
            }
            if let Some(output) = &self.output {
                // SAFETY: the output was added to this stream in `start_stream`.
                let _ = unsafe { stream.removeStreamOutput_type_error(ProtocolObject::from_ref(&**output), SCStreamOutputType::Screen) };
            }
        }
    }

    fn build_result(&self, finish_error: Option<String>) -> RecordingResult {
        let o = &self.options;
        let size = std::fs::metadata(&o.output_path).map(|m| m.len()).unwrap_or(0);
        let info = if size > 0 { mp4::inspect(&o.output_path) } else { None };
        let (is_complete, message) = if size == 0 {
            (false, "输出为 0 字节，录制失败。".to_string())
        } else {
            let complete = finish_error.is_none() && info.as_ref().is_some_and(mp4::Mp4Info::is_playable);
            let msg = if complete {
                "录制完成，MP4 可播放。".to_string()
            } else if let Some(why) = &finish_error {
                format!("MP4 写入未正常完成（{why}），标记为可能不完整。")
            } else if info.is_none() {
                "无法读取 MP4 进行校验，标记为可能不完整。".to_string()
            } else {
                "MP4 校验未通过（可能不可播放或缺少视频流）。".to_string()
            };
            (complete, msg)
        };
        RecordingResult {
            output_path: o.output_path.clone(),
            is_complete,
            encoder: o.encoder.clone(),
            exit_code: None,
            file_size_bytes: size,
            video_duration: info.as_ref().and_then(|p| p.video_duration),
            audio_duration: info.as_ref().and_then(|p| p.audio_duration),
            message,
        }
    }

    /// Failed start: tear everything down and discard the partial file.
    fn abort(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        stop_pump(self.pump.take());
        if let Some(t) = self.audio_thread.take() {
            let _ = t.join();
        }
        self.stop_stream();
        let writer = {
            let mut s = self.shared.lock();
            s.closed = true;
            s.last_frame = None;
            s.writer.take()
        };
        if let Some(w) = writer {
            w.cancel();
        }
        let _ = std::fs::remove_file(&self.options.output_path);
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

/// The display (`display:<id>`, else the main display) or the window (by picker label) to record.
fn resolve_filter(options: &RecordingOptions) -> Result<Retained<SCContentFilter>, RecordingError> {
    let content = content::shareable_content()?;
    match options.capture_type {
        CaptureTargetType::Window => {
            let title = options.target_title.as_deref().map(str::trim).unwrap_or_default();
            content::labelled_windows(&content)
                .into_iter()
                .find(|(_, label)| label == title)
                .map(|(w, _)| window_filter(&w))
                .ok_or_else(|| RecordingError::new("target_missing", "目标窗口不存在或已关闭。"))
        }
        CaptureTargetType::Screen => {
            // SAFETY: property reads on objects owned by `content`.
            let displays = unsafe { content.displays().to_vec() };
            let wanted = capture_plan::display_id(options.target_title.as_deref());
            let main = objc2_core_graphics::CGMainDisplayID();
            let pick = match wanted {
                Some(id) => displays.iter().find(|d| unsafe { d.displayID() } == id),
                None => displays.iter().find(|d| unsafe { d.displayID() } == main).or(displays.first()),
            };
            pick.map(|d| display_filter(d))
                .ok_or_else(|| RecordingError::new("target_missing", "所选屏幕已断开或不存在。"))
        }
    }
}

/// Audio produced but not yet accepted by the encoder, oldest first, with its timestamps.
#[derive(Default)]
struct PendingAudio {
    pieces: VecDeque<(Vec<i16>, Ticks)>,
    /// Samples produced so far (the next piece starts at epoch + written / 16 kHz).
    written: u64,
    dropped: u64,
}

impl PendingAudio {
    fn push(&mut self, pcm: Vec<i16>, epoch: Ticks) {
        if pcm.is_empty() {
            return;
        }
        let at = epoch.plus_samples(self.written, SAMPLE_RATE as u32);
        self.written += pcm.len() as u64;
        self.pieces.push_back((pcm, at));
        // Bounded: past MAX_PENDING the oldest pieces go (the track then has a gap, never a shift).
        while self.pieces.iter().map(|(p, _)| p.len() as u64).sum::<u64>() > MAX_PENDING_SAMPLES {
            if let Some((p, _)) = self.pieces.pop_front() {
                self.dropped += p.len() as u64;
            }
        }
    }

    /// Hands pieces to the writer in order until it is busy. `Err` when the writer failed.
    fn drain(&mut self, writer: &Writer) -> Result<(), String> {
        while let Some((pcm, at)) = self.pieces.front() {
            if !writer.append_pcm(pcm, cm_time(*at))? {
                break;
            }
            self.pieces.pop_front();
        }
        Ok(())
    }
}

const MAX_PENDING_SAMPLES: u64 = SAMPLE_RATE * 5;

/// Writes exactly the PCM due per the monotonic clock, timestamped from the sample count. Pieces
/// the encoder is not ready for wait in order for the next round (never dropped while < 5 s).
fn audio_loop(shared: Arc<Shared>, timeline: Arc<AudioTimeline>, epoch: Epoch, stop: Arc<AtomicBool>, faulted: Arc<AtomicBool>) -> PendingAudio {
    let mut pending = PendingAudio::default();
    while !stop.load(Ordering::SeqCst) {
        pending.push(timeline.produce_up_to(epoch.instant.elapsed()), epoch.pts);
        let result = {
            let s = shared.lock();
            match (&s.writer, s.closed) {
                (Some(w), false) => pending.drain(w),
                _ => Ok(()),
            }
        };
        if let Err(why) = result {
            tracing::warn!(error = %why, "recording audio could not be written; stopping recording audio");
            faulted.store(true, Ordering::SeqCst);
            return pending;
        }
        if timeline.metrics(epoch.instant.elapsed()).clock_error_ms > MAX_CLOCK_ERROR_MS {
            tracing::warn!("audio timeline fell behind real time (>2 s); stopping recording audio");
            faulted.store(true, Ordering::SeqCst);
            return pending;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    pending
}
