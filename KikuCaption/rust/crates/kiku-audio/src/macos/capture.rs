//! Capture on macOS, same contract as the WASAPI path: 16 kHz mono i16 delivered to `on_samples`
//! on the capture thread; initialization errors go through `ready`; `stop` ends the loop.
//!
//! * `Source::System`: a private, global Core Audio **process tap** that excludes our own process
//!   (so translated speech we play is not captured back), wrapped in a private aggregate device we
//!   can attach an IOProc to. Needs macOS 14.2+ and the "System Audio Recording" permission
//!   (`NSAudioCaptureUsageDescription`), not Screen Recording.
//! * `Source::Microphone(uid)`: an IOProc directly on the input device (by Core Audio device UID;
//!   a missing UID falls back to the default input device).
//!
//! The IOProc (real-time thread) downmixes to mono f32 into a lock-free ring; this thread polls
//! the ring every 10 ms, resamples with AudioConverter and calls `on_samples`.

use super::hal::{self, status_text, Scope, OWN_DEVICE_PREFIX};
use super::resample::Resampler;
use super::ring::Ring;
use crate::capture::Source;
use crate::AudioError;
use objc2::AllocAnyThread;
use objc2_core_audio::{
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceIsStackedKey, kAudioAggregateDeviceNameKey,
    kAudioAggregateDeviceSubDeviceListKey, kAudioAggregateDeviceTapAutoStartKey, kAudioAggregateDeviceTapListKey,
    kAudioAggregateDeviceUIDKey, kAudioSubTapDriftCompensationKey, kAudioSubTapUIDKey, AudioDeviceCreateIOProcID,
    AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart, AudioDeviceStop,
    AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap, AudioHardwareDestroyAggregateDevice,
    AudioHardwareDestroyProcessTap, AudioObjectID, CATapDescription,
};
use objc2_core_audio_types::{AudioBufferList, AudioTimeStamp};
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString, CFType};
use objc2_foundation::{NSArray, NSNumber, NSString};
use std::ffi::{c_void, CStr};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn err(context: &str, status: i32) -> AudioError {
    AudioError::Device(format!("{context}：{}", status_text(status)))
}

/// State shared with the IOProc. Lives in an `Arc` that outlives the IOProc registration.
struct Shared {
    ring: Ring,
}

// --- RAII guards (dropped in reverse declaration order: IOProc, then aggregate, then tap) ------

struct Tap(AudioObjectID);
impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: the id came from AudioHardwareCreateProcessTap and is destroyed once.
        unsafe { AudioHardwareDestroyProcessTap(self.0) };
    }
}

struct Aggregate(AudioObjectID);
impl Drop for Aggregate {
    fn drop(&mut self) {
        // SAFETY: the id came from AudioHardwareCreateAggregateDevice and is destroyed once.
        unsafe { AudioHardwareDestroyAggregateDevice(self.0) };
    }
}

struct IoProc {
    device: AudioObjectID,
    id: AudioDeviceIOProcID,
    started: bool,
}
impl Drop for IoProc {
    fn drop(&mut self) {
        // SAFETY: `id` was registered on `device`; AudioDeviceStop returns only after the IOProc
        // has finished its current cycle, so `Shared` is no longer accessed afterwards.
        unsafe {
            if self.started {
                AudioDeviceStop(self.device, self.id);
            }
            AudioDeviceDestroyIOProcID(self.device, self.id);
        }
    }
}

fn cf_key(k: &CStr) -> CFRetained<CFString> {
    CFString::from_str(k.to_str().unwrap_or_default())
}

/// Creates the global tap (excluding us) and a private aggregate device that exposes it as input.
fn system_tap() -> Result<(Tap, Aggregate), AudioError> {
    let exclude: Vec<objc2::rc::Retained<NSNumber>> = match hal::own_process_object() {
        Some(own) => vec![NSNumber::new_u32(own)],
        None => {
            tracing::warn!("own Core Audio process object not found; system tap will not exclude our playback");
            Vec::new()
        }
    };
    let exclude = NSArray::from_retained_slice(&exclude);
    // SAFETY: plain Objective-C initializers / setters on a freshly allocated object.
    let desc = unsafe { CATapDescription::initMonoGlobalTapButExcludeProcesses(CATapDescription::alloc(), &exclude) };
    unsafe {
        desc.setName(&NSString::from_str("KikuCaption system audio"));
        desc.setPrivate(true);
    }
    let mut tap_id: AudioObjectID = hal::UNKNOWN;
    // SAFETY: `desc` is a valid CATapDescription; `tap_id` receives the new tap.
    let status = unsafe { AudioHardwareCreateProcessTap(Some(&desc), &mut tap_id) };
    if status != 0 || tap_id == hal::UNKNOWN {
        return Err(err("无法创建系统音频捕获（需要 macOS 14.4 及以上，并允许“系统录音”权限）", status));
    }
    let tap = Tap(tap_id);
    // SAFETY: getter on a valid object.
    let tap_uid = unsafe { desc.UUID() }.UUIDString().to_string();

    let agg_uid = format!("{OWN_DEVICE_PREFIX}-tap-{}-{}", std::process::id(), tap_uid);
    let tap_uid_cf = CFString::from_str(&tap_uid);
    let yes: &CFType = CFBoolean::new(true);
    let no: &CFType = CFBoolean::new(false);
    let tap_entry: CFRetained<CFDictionary<CFString, CFType>> = CFDictionary::from_slices(
        &[&*cf_key(kAudioSubTapUIDKey), &*cf_key(kAudioSubTapDriftCompensationKey)],
        &[&*tap_uid_cf, yes],
    );
    let taps: CFRetained<CFArray<CFDictionary<CFString, CFType>>> = CFArray::from_objects(&[&*tap_entry]);
    let no_subdevices: CFRetained<CFArray<CFType>> = CFArray::empty();
    let name = CFString::from_str(&format!("{OWN_DEVICE_PREFIX} System Audio"));
    let uid = CFString::from_str(&agg_uid);
    let description: CFRetained<CFDictionary<CFString, CFType>> = CFDictionary::from_slices(
        &[
            &*cf_key(kAudioAggregateDeviceNameKey),
            &*cf_key(kAudioAggregateDeviceUIDKey),
            &*cf_key(kAudioAggregateDeviceIsPrivateKey),
            &*cf_key(kAudioAggregateDeviceIsStackedKey),
            &*cf_key(kAudioAggregateDeviceTapAutoStartKey),
            &*cf_key(kAudioAggregateDeviceSubDeviceListKey),
            &*cf_key(kAudioAggregateDeviceTapListKey),
        ],
        &[&*name, &*uid, yes, no, yes, &*no_subdevices, &*taps],
    );
    let mut agg_id: AudioObjectID = hal::UNKNOWN;
    // SAFETY: `description` is a valid CFDictionary; `agg_id` receives the new device.
    let status = unsafe { AudioHardwareCreateAggregateDevice(description.as_opaque(), NonNull::from(&mut agg_id)) };
    if status != 0 || agg_id == hal::UNKNOWN {
        return Err(err("无法创建系统音频捕获设备", status));
    }
    Ok((tap, Aggregate(agg_id)))
}

/// The saved microphone by UID, else the default input device.
fn resolve_microphone(id: &Option<String>) -> Result<AudioObjectID, AudioError> {
    if let Some(uid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && let Some(dev) = hal::device_by_uid(uid, Scope::Input)
        && hal::is_alive(dev)
    {
        return Ok(dev);
    }
    // The saved device is gone: fall back to the default input.
    hal::default_device(true)
        .filter(|&d| hal::has_streams(d, Scope::Input) && hal::is_alive(d))
        .ok_or_else(|| AudioError::Device("未找到可用的麦克风输入设备。".into()))
}

/// Real-time IOProc: average every channel of every input buffer into one mono sample per frame
/// and push it into the ring. No allocation, no locks, no panics escape.
unsafe extern "C-unwind" fn io_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `client` is `Arc::as_ptr(&Shared)`, kept alive until the IOProc is destroyed;
        // `input` is valid for this cycle; HAL IOProcs always see packed native Float32 samples.
        unsafe {
            let shared = &*client.cast::<Shared>();
            let list = input.as_ptr();
            let n = (*list).mNumberBuffers as usize;
            if n == 0 {
                return;
            }
            let buffers = std::slice::from_raw_parts((&raw const (*list).mBuffers).cast::<objc2_core_audio_types::AudioBuffer>(), n);
            let mut frames = usize::MAX;
            let mut channels = 0usize;
            for b in buffers {
                let ch = b.mNumberChannels as usize;
                if ch == 0 || b.mData.is_null() {
                    continue;
                }
                channels += ch;
                frames = frames.min(b.mDataByteSize as usize / 4 / ch);
            }
            if channels == 0 || frames == usize::MAX || frames == 0 {
                return;
            }
            let scale = 1.0 / channels as f32;
            shared.ring.push_with(frames, |f| {
                let mut sum = 0.0f32;
                for b in buffers {
                    let ch = b.mNumberChannels as usize;
                    if ch == 0 || b.mData.is_null() {
                        continue;
                    }
                    let data = b.mData.cast::<f32>();
                    for c in 0..ch {
                        sum += *data.add(f * ch + c);
                    }
                }
                sum * scale
            });
        }
    }));
    0
}

pub fn run(
    source: Source,
    stop: Arc<AtomicBool>,
    mut on_samples: impl FnMut(&[i16]),
    ready: std::sync::mpsc::Sender<Result<(), AudioError>>,
) -> Result<(), AudioError> {
    let kind = match source {
        Source::System => "system",
        Source::Microphone(_) => "microphone",
    };
    // Declaration order matters for teardown: `io` drops first, then `shared`, `agg`, `tap`.
    let mut tap_agg: Option<(Tap, Aggregate)> = None;
    let setup = |tap_agg: &mut Option<(Tap, Aggregate)>| -> Result<(AudioObjectID, f64), AudioError> {
        let device = match &source {
            Source::System => {
                let (tap, agg) = system_tap()?;
                let id = agg.0;
                *tap_agg = Some((tap, agg));
                id
            }
            Source::Microphone(id) => resolve_microphone(id)?,
        };
        let rate = hal::nominal_rate(device).unwrap_or(48_000.0);
        Ok((device, rate))
    };
    let (device, rate) = match setup(&mut tap_agg) {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e.clone()));
            return Err(e);
        }
    };
    // Two seconds of headroom at the device rate.
    let shared = Arc::new(Shared { ring: Ring::new((rate as usize).max(8_000) * 2) });
    let start = || -> Result<(IoProc, Resampler), AudioError> {
        let resampler = Resampler::new(rate)?;
        let mut id: AudioDeviceIOProcID = None;
        // SAFETY: `io_proc` matches AudioDeviceIOProc; the client pointer stays valid while the
        // IOProc exists (`shared` outlives `io`, see the guards above).
        let status = unsafe {
            AudioDeviceCreateIOProcID(device, Some(io_proc), Arc::as_ptr(&shared).cast_mut().cast(), NonNull::from(&mut id))
        };
        if status != 0 || id.is_none() {
            return Err(err("启动音频捕获失败", status));
        }
        let mut io = IoProc { device, id, started: false };
        // SAFETY: registered IOProc on a live device.
        let status = unsafe { AudioDeviceStart(device, id) };
        if status != 0 {
            return Err(err("启动音频捕获失败", status));
        }
        io.started = true;
        Ok((io, resampler))
    };
    let (io, mut resampler) = match start() {
        Ok(v) => {
            let _ = ready.send(Ok(()));
            v
        }
        Err(e) => {
            let _ = ready.send(Err(e.clone()));
            return Err(e);
        }
    };
    tracing::info!(source = kind, rate, "audio capture started (Core Audio → 16 kHz mono via AudioConverter)");

    let mut pending: Vec<f32> = Vec::with_capacity(rate as usize);
    let mut samples: Vec<i16> = Vec::with_capacity(8 * 1024);
    let mut last_alive_check = Instant::now();
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
        if last_alive_check.elapsed() >= Duration::from_millis(250) {
            last_alive_check = Instant::now();
            if !hal::is_alive(device) {
                break Err(AudioError::Device(
                    match source {
                        Source::System => "系统音频设备中断或捕获过程失败",
                        Source::Microphone(_) => "麦克风设备中断或捕获过程失败",
                    }
                    .into(),
                ));
            }
            let dropped = shared.ring.take_dropped();
            if dropped > 0 {
                tracing::warn!(source = kind, dropped, "capture ring overflowed; samples dropped");
            }
        }
        pending.clear();
        if shared.ring.pop_into(&mut pending) == 0 {
            continue;
        }
        if let Err(e) = resampler.process(&pending, &mut samples) {
            break Err(e);
        }
        if !samples.is_empty() {
            on_samples(&samples);
        }
    };
    drop(io);
    drop(tap_agg);
    tracing::info!(source = kind, ok = result.is_ok(), "audio capture stopped");
    result
}

#[cfg(test)]
mod tests {
    use crate::capture::{Capture, Source};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Needs a Mac with permission granted; run with `cargo test -p kiku-audio -- --ignored`.
    #[test]
    #[ignore]
    fn captures_system_audio_for_a_moment() {
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        let cap = Capture::start(Source::System, move |s| {
            c.fetch_add(s.len(), Ordering::Relaxed);
        })
        .expect("system tap starts");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        cap.stop().unwrap();
        // The tap delivers (silent) frames even when nothing plays.
        assert!(n.load(Ordering::Relaxed) > 8_000, "{}", n.load(Ordering::Relaxed));
    }

    #[test]
    #[ignore]
    fn captures_the_default_microphone_for_a_moment() {
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        let cap = Capture::start(Source::Microphone(None), move |s| {
            c.fetch_add(s.len(), Ordering::Relaxed);
        })
        .expect("microphone starts");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        cap.stop().unwrap();
        assert!(n.load(Ordering::Relaxed) > 8_000);
    }
}
