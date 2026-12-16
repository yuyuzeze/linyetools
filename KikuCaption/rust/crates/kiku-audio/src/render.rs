//! WASAPI shared-mode playback to one render endpoint (by id, e.g. VB-CABLE "CABLE Input", or the
//! default speakers), fed by a pull callback in mono i16 at a chosen rate. The Windows audio engine
//! converts to the device mix format (AUTOCONVERTPCM + SRC_DEFAULT_QUALITY), like capture does.
//!
//! The callback runs on the render thread and must not block: it fills the requested number of
//! samples (silence when there is nothing to play). A software volume is applied after it.

use crate::AudioError;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Where to play.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderTarget {
    /// The default multimedia output (speakers / headphones).
    Default,
    /// A render endpoint by WASAPI id. Unlike capture there is **no** fallback: playing translated
    /// speech into the wrong device (e.g. the speakers instead of CABLE Input) would be a surprise.
    Device(String),
}

/// A shared software volume (0.0..=1.0), adjustable while playing.
#[derive(Debug, Clone)]
pub struct Volume(Arc<AtomicU32>);

impl Volume {
    pub fn new(v: f32) -> Self {
        Self(Arc::new(AtomicU32::new(v.clamp(0.0, 1.0).to_bits())))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

impl Default for Volume {
    fn default() -> Self {
        Self::new(1.0)
    }
}

/// Scales samples in place; 1.0 leaves them untouched.
pub fn apply_volume(samples: &mut [i16], volume: f32) {
    if volume >= 0.999 {
        return;
    }
    if volume <= 0.001 {
        samples.fill(0);
        return;
    }
    for s in samples.iter_mut() {
        *s = (*s as f32 * volume).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
    }
}

/// A running render thread. Dropping it stops playback.
pub struct Render {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), AudioError>>>,
    device_name: String,
    volume: Volume,
}

impl Render {
    /// Opens `target` in shared mode at `sample_rate` mono i16 and starts pulling from `fill`.
    /// Initialization errors (device missing, format refused) are returned synchronously.
    pub fn start(target: RenderTarget, sample_rate: u32, volume: Volume, fill: impl FnMut(&mut [i16]) + Send + 'static) -> Result<Self, AudioError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (s, v) = (stop.clone(), volume.clone());
        let thread = std::thread::Builder::new()
            .name("kiku-render".into())
            .spawn(move || imp::run(target, sample_rate, s, v, fill, ready_tx))
            .map_err(|e| AudioError::Device(format!("无法启动音频播放线程：{e}")))?;
        match ready_rx.recv() {
            Ok(Ok(device_name)) => Ok(Self { stop, thread: Some(thread), device_name, volume }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(thread.join().ok().and_then(|r| r.err()).unwrap_or_else(|| AudioError::Device("音频播放线程意外退出。".into()))),
        }
    }

    /// The endpoint's friendly name (for status display).
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn volume(&self) -> &Volume {
        &self.volume
    }

    /// The thread ended (the device was removed or failed).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    pub fn stop(mut self) -> Result<(), AudioError> {
        self.stop_inner()
    }

    fn stop_inner(&mut self) -> Result<(), AudioError> {
        self.stop.store(true, Ordering::Release);
        match self.thread.take() {
            Some(t) => t.join().unwrap_or_else(|_| Err(AudioError::Device("音频播放线程崩溃。".into()))),
            None => Ok(()),
        }
    }
}

impl Drop for Render {
    fn drop(&mut self) {
        let _ = self.stop_inner();
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use wasapi::{DeviceState, Direction, Role, SampleType, StreamMode, WaveFormat};

    fn err(context: &str, e: impl std::fmt::Display) -> AudioError {
        AudioError::Device(format!("{context}：{e}"))
    }

    fn resolve(target: &RenderTarget) -> Result<wasapi::Device, AudioError> {
        let en = wasapi::DeviceEnumerator::new().map_err(|e| err("无法枚举音频设备", e))?;
        match target {
            RenderTarget::Default => en
                .get_default_device_for_role(Direction::Render, Role::Multimedia)
                .map_err(|e| err("没有可用的音频输出设备", e)),
            RenderTarget::Device(id) => {
                let d = en.get_device(id).map_err(|_| AudioError::Device("找不到所选的音频输出设备。".into()))?;
                if !matches!(d.get_state(), Ok(DeviceState::Active)) {
                    return Err(AudioError::Device("所选的音频输出设备未启用或已拔出。".into()));
                }
                Ok(d)
            }
        }
    }

    pub fn run(
        target: RenderTarget,
        sample_rate: u32,
        stop: Arc<AtomicBool>,
        volume: Volume,
        mut fill: impl FnMut(&mut [i16]),
        ready: std::sync::mpsc::Sender<Result<String, AudioError>>,
    ) -> Result<(), AudioError> {
        let _ = wasapi::initialize_mta();
        let setup = || -> Result<_, AudioError> {
            let device = resolve(&target)?;
            let name = device.get_friendlyname().unwrap_or_default();
            let mut client = device.get_iaudioclient().map_err(|e| err("无法打开音频输出设备", e))?;
            let format = WaveFormat::new(16, 16, SampleType::Int, sample_rate as usize, 1, None);
            let (default_period, _) = client.get_device_period().map_err(|e| err("无法读取设备周期", e))?;
            // Two periods (~20 ms) of buffer: low latency, still robust against scheduling hiccups.
            let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: default_period * 2 };
            client.initialize_client(&format, Direction::Render, mode, None).map_err(|e| err("启动音频播放失败", e))?;
            let event = client.set_get_eventhandle().map_err(|e| err("启动音频播放失败", e))?;
            let render = client.get_audiorenderclient().map_err(|e| err("启动音频播放失败", e))?;
            Ok((name, client, event, render))
        };
        let (name, client, event, render) = match setup() {
            Ok(v) => v,
            Err(e) => {
                let _ = ready.send(Err(e.clone()));
                return Err(e);
            }
        };
        let mut samples: Vec<i16> = Vec::with_capacity(8 * 1024);
        let mut bytes: Vec<u8> = Vec::with_capacity(16 * 1024);
        let mut write = |frames: usize| -> Result<(), AudioError> {
            if frames == 0 {
                return Ok(());
            }
            samples.clear();
            samples.resize(frames, 0);
            fill(&mut samples);
            apply_volume(&mut samples, volume.get());
            bytes.clear();
            bytes.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
            render.write_to_device(&bytes, None).map_err(|e| err("音频输出设备中断", e))
        };
        // Prime the buffer with silence-or-data before starting, as WASAPI expects.
        let primed = client
            .get_available_space_in_frames()
            .map_err(|e| err("启动音频播放失败", e))
            .and_then(|n| write(n as usize))
            .and_then(|_| client.start_stream().map_err(|e| err("启动音频播放失败", e)));
        if let Err(e) = primed {
            let _ = ready.send(Err(e.clone()));
            return Err(e);
        }
        let _ = ready.send(Ok(name.clone()));
        tracing::info!(rate = sample_rate, "audio render started");
        let result = loop {
            if stop.load(Ordering::Acquire) {
                break Ok(());
            }
            if event.wait_for_event(200).is_err() {
                // No event for 200 ms: the endpoint stalled or was removed. Check it is still usable.
                if client.get_available_space_in_frames().is_err() {
                    break Err(AudioError::Device("音频输出设备中断。".into()));
                }
                continue;
            }
            let frames = match client.get_available_space_in_frames() {
                Ok(n) => n as usize,
                Err(e) => break Err(err("音频输出设备中断", e)),
            };
            if let Err(e) = write(frames) {
                break Err(e);
            }
        };
        let _ = client.stop_stream();
        tracing::info!(ok = result.is_ok(), "audio render stopped");
        result
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn run(
        _: RenderTarget,
        _: u32,
        _: Arc<AtomicBool>,
        _: Volume,
        _: impl FnMut(&mut [i16]),
        ready: std::sync::mpsc::Sender<Result<String, AudioError>>,
    ) -> Result<(), AudioError> {
        let e = AudioError::Device("音频播放仅支持 Windows。".into());
        let _ = ready.send(Err(e.clone()));
        Err(e)
    }
}

/// Render endpoints that are active: `(id, friendly name)`.
// TODO(integrate): devices.rs (grok) provides `render_devices()` / `find_vb_cable_input()`; switch
// callers to those and remove this helper.
pub fn active_render_endpoints() -> Vec<(String, String)> {
    #[cfg(windows)]
    {
        let _ = wasapi::initialize_mta();
        let Ok(en) = wasapi::DeviceEnumerator::new() else { return vec![] };
        let Ok(coll) = en.get_device_collection(wasapi::Direction::Render) else { return vec![] };
        let mut out = Vec::new();
        for d in &coll {
            let Ok(d) = d else { continue };
            if !matches!(d.get_state(), Ok(wasapi::DeviceState::Active)) {
                continue;
            }
            if let Ok(id) = d.get_id() {
                out.push((id, d.get_friendlyname().unwrap_or_default()));
            }
        }
        out
    }
    #[cfg(not(windows))]
    {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_scales_and_clamps() {
        let mut s = [1000i16, -1000, i16::MAX];
        apply_volume(&mut s, 0.5);
        assert_eq!(s, [500, -500, 16384]);
        let mut s = [1000i16];
        apply_volume(&mut s, 1.0);
        assert_eq!(s, [1000]);
        apply_volume(&mut s, 0.0);
        assert_eq!(s, [0]);
        let v = Volume::new(3.0);
        assert_eq!(v.get(), 1.0);
        v.set(-1.0);
        assert_eq!(v.get(), 0.0);
    }

    /// Plays 300 ms of a quiet tone on the default speakers. Ignored by default (needs a device);
    /// run with `cargo test -p kiku-audio render -- --ignored`.
    #[test]
    #[ignore]
    fn plays_a_tone_on_the_default_device() {
        let mut t = 0f32;
        let r = Render::start(RenderTarget::Default, 24_000, Volume::new(0.2), move |buf| {
            for s in buf.iter_mut() {
                *s = ((t * 440.0 * std::f32::consts::TAU / 24_000.0).sin() * 8000.0) as i16;
                t += 1.0;
            }
        })
        .expect("render starts");
        assert!(!r.device_name().is_empty());
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!r.is_finished());
        r.stop().unwrap();
    }
}
