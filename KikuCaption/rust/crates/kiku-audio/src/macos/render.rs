//! Playback on macOS with an AudioToolbox `AudioQueue`, same contract as the WASAPI path: mono
//! i16 at the caller's rate (the queue converts to the device format), pulled from `fill` on the
//! render thread, software volume applied after it.
//!
//! The queue's callbacks are scheduled on this thread's run loop, so `fill` runs here (never on a
//! Core Audio real-time thread) and the loop can watch the stop flag and the device's liveness.

use super::hal::{self, status_text, Scope};
use super::resample::mono_i16;
use crate::render::{apply_volume, RenderTarget, Volume};
use crate::AudioError;
use objc2_audio_toolbox::{
    kAudioQueueProperty_CurrentDevice, AudioQueueAllocateBuffer, AudioQueueBufferRef, AudioQueueDispose,
    AudioQueueEnqueueBuffer, AudioQueueNewOutput, AudioQueueRef, AudioQueueSetProperty, AudioQueueStart,
    AudioQueueStop,
};
use objc2_core_audio::AudioObjectID;
use objc2_core_foundation::{kCFRunLoopCommonModes, kCFRunLoopDefaultMode, CFRetained, CFRunLoop, CFString};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BUFFERS: usize = 3;
/// Per-buffer duration: 3 × 20 ms keeps latency low and survives scheduling hiccups.
const BUFFER_MS: u32 = 20;

fn err(context: &str, status: i32) -> AudioError {
    AudioError::Device(format!("{context}：{}", status_text(status)))
}

struct Ctx<F: FnMut(&mut [i16])> {
    fill: F,
    volume: Volume,
    scratch: Vec<i16>,
    stopping: bool,
}

/// Fills one queue buffer from `fill` and re-enqueues it. Runs on the render thread's run loop.
unsafe extern "C-unwind" fn output_callback<F: FnMut(&mut [i16])>(user: *mut c_void, queue: AudioQueueRef, buffer: AudioQueueBufferRef) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `user` is the `Ctx<F>` owned by `run`, which outlives the queue; `buffer` is one of
        // the queue's buffers, handed to us exclusively until we enqueue it again.
        unsafe { fill_buffer::<F>(&mut *user.cast::<Ctx<F>>(), queue, buffer) };
    }));
}

/// SAFETY: `buffer` must be a valid queue buffer of `queue` not currently enqueued.
unsafe fn fill_buffer<F: FnMut(&mut [i16])>(ctx: &mut Ctx<F>, queue: AudioQueueRef, buffer: AudioQueueBufferRef) -> i32 {
    if ctx.stopping {
        return 0;
    }
    // SAFETY: per the function contract.
    unsafe {
        let b = &mut *buffer;
        let frames = (b.mAudioDataBytesCapacity / 2) as usize;
        if ctx.scratch.len() < frames {
            ctx.scratch.resize(frames, 0);
        }
        let samples = &mut ctx.scratch[..frames];
        samples.fill(0);
        (ctx.fill)(samples);
        apply_volume(samples, ctx.volume.get());
        std::ptr::copy_nonoverlapping(samples.as_ptr(), b.mAudioData.as_ptr().cast::<i16>(), frames);
        b.mAudioDataByteSize = (frames * 2) as u32;
        AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null())
    }
}

struct Queue(AudioQueueRef);
impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: the queue came from AudioQueueNewOutput; disposing also frees its buffers.
        unsafe {
            AudioQueueStop(self.0, true);
            AudioQueueDispose(self.0, true);
        }
    }
}

/// The device to play on (for its name and liveness) and, for an explicit target, its UID.
fn resolve(target: &RenderTarget) -> Result<(AudioObjectID, Option<String>), AudioError> {
    match target {
        RenderTarget::Default => hal::default_device(false)
            .map(|d| (d, None))
            .ok_or_else(|| AudioError::Device("没有可用的音频输出设备。".into())),
        RenderTarget::Device(uid) => {
            // No fallback, as on Windows: playing into the wrong device would be a surprise.
            let d = hal::device_by_uid(uid, Scope::Output).ok_or_else(|| AudioError::Device("找不到所选的音频输出设备。".into()))?;
            if !hal::is_alive(d) {
                return Err(AudioError::Device("所选的音频输出设备未启用或已拔出。".into()));
            }
            Ok((d, Some(uid.clone())))
        }
    }
}

pub fn run<F: FnMut(&mut [i16])>(
    target: RenderTarget,
    sample_rate: u32,
    stop: Arc<AtomicBool>,
    volume: Volume,
    fill: F,
    ready: std::sync::mpsc::Sender<Result<String, AudioError>>,
) -> Result<(), AudioError> {
    // Boxed so its address is stable for the queue callbacks; dropped after the queue (below).
    let mut ctx = Box::new(Ctx { fill, volume, scratch: Vec::new(), stopping: false });
    let ctx_ptr: *mut Ctx<F> = &mut *ctx;
    let setup = || -> Result<(String, AudioObjectID, Queue), AudioError> {
        let (device, uid) = resolve(&target)?;
        let name = hal::name(device);
        let format = mono_i16(sample_rate as f64);
        let run_loop: CFRetained<CFRunLoop> = CFRunLoop::current().ok_or_else(|| AudioError::Device("无法获取运行循环。".into()))?;
        let mut queue: AudioQueueRef = std::ptr::null_mut();
        // SAFETY: `format` is a valid PCM description; callbacks run on this thread's run loop in
        // the common modes; `ctx_ptr` stays valid until the queue is disposed.
        let status = unsafe {
            AudioQueueNewOutput(
                NonNull::from(&format),
                Some(output_callback::<F>),
                ctx_ptr.cast(),
                Some(&run_loop),
                kCFRunLoopCommonModes,
                0,
                NonNull::from(&mut queue),
            )
        };
        if status != 0 || queue.is_null() {
            return Err(err("无法打开音频输出设备", status));
        }
        let queue = Queue(queue);
        if let Some(uid) = uid {
            let uid = CFString::from_str(&uid);
            let raw: *const CFString = &*uid;
            // SAFETY: the property value is a CFStringRef; the queue retains/copies it.
            let status = unsafe {
                AudioQueueSetProperty(
                    queue.0,
                    kAudioQueueProperty_CurrentDevice,
                    NonNull::from(&raw).cast(),
                    std::mem::size_of::<*const CFString>() as u32,
                )
            };
            if status != 0 {
                return Err(err("无法切换到所选的音频输出设备", status));
            }
        }
        let bytes = (sample_rate * BUFFER_MS / 1000).max(64) * 2;
        for _ in 0..BUFFERS {
            let mut buffer: AudioQueueBufferRef = std::ptr::null_mut();
            // SAFETY: valid queue; `buffer` receives a queue-owned buffer.
            let status = unsafe { AudioQueueAllocateBuffer(queue.0, bytes, NonNull::from(&mut buffer)) };
            if status != 0 || buffer.is_null() {
                return Err(err("启动音频播放失败", status));
            }
            // Prime with silence-or-data before starting.
            // SAFETY: fresh buffer, not enqueued; `ctx_ptr` is valid and not otherwise borrowed now.
            let status = unsafe { fill_buffer(&mut *ctx_ptr, queue.0, buffer) };
            if status != 0 {
                return Err(err("启动音频播放失败", status));
            }
        }
        // SAFETY: valid, primed queue; start as soon as possible.
        let status = unsafe { AudioQueueStart(queue.0, std::ptr::null()) };
        if status != 0 {
            return Err(err("启动音频播放失败", status));
        }
        Ok((name, device, queue))
    };
    let (name, device, queue) = match setup() {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e.clone()));
            return Err(e);
        }
    };
    let _ = ready.send(Ok(name));
    tracing::info!(rate = sample_rate, "audio render started (AudioQueue)");
    let mut last_alive_check = Instant::now();
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        // Runs the queue's callbacks (registered in the common modes) for up to 50 ms.
        // SAFETY: reading an immutable CF constant.
        let mode = unsafe { kCFRunLoopDefaultMode };
        let r = CFRunLoop::run_in_mode(mode, 0.05, false);
        if r.0 == 1 {
            // kCFRunLoopRunFinished: nothing to wait on; avoid spinning.
            std::thread::sleep(Duration::from_millis(10));
        }
        if last_alive_check.elapsed() >= Duration::from_millis(200) {
            last_alive_check = Instant::now();
            if !hal::is_alive(device) {
                break Err(AudioError::Device("音频输出设备中断。".into()));
            }
        }
    };
    // SAFETY: no callback is running (they only run inside `run_in_mode` on this thread).
    unsafe { (*ctx_ptr).stopping = true };
    drop(queue);
    drop(ctx);
    tracing::info!(ok = result.is_ok(), "audio render stopped");
    result
}
