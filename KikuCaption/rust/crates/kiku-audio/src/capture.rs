//! WASAPI shared-mode capture of system audio (loopback on the default render device) or a
//! microphone, delivered as 16 kHz mono i16. The Windows audio engine does the format conversion
//! and resampling (AUTOCONVERTPCM + SRC_DEFAULT_QUALITY), so there is no resampler in-process.

use crate::AudioError;
#[cfg(windows)]
use crate::SAMPLE_RATE;
#[cfg(windows)]
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Loopback of the default render device (what the user hears).
    System,
    /// A capture device by WASAPI endpoint id (Windows) or Core Audio device UID (macOS); `None`
    /// or a missing id falls back to the default communications (then multimedia) input, or the
    /// default input device on macOS.
    Microphone(Option<String>),
}

/// A running capture thread. Dropping it stops the capture.
pub struct Capture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), AudioError>>>,
}

impl Capture {
    /// Starts capturing on a dedicated thread. `on_samples` receives each packet (16 kHz mono i16)
    /// on that thread and must not block. Initialization errors are returned here, synchronously.
    pub fn start(source: Source, on_samples: impl FnMut(&[i16]) + Send + 'static) -> Result<Self, AudioError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let s = stop.clone();
        let thread = std::thread::Builder::new()
            .name(match source {
                Source::System => "kiku-capture-system".into(),
                Source::Microphone(_) => "kiku-capture-mic".into(),
            })
            .spawn(move || imp::run(source, s, on_samples, ready_tx))
            .map_err(|e| AudioError::Device(format!("无法启动音频线程：{e}")))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self { stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(thread.join().ok().and_then(|r| r.err()).unwrap_or_else(|| AudioError::Device("音频线程意外退出。".into()))),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Stops and returns the thread's result (an error if the device failed mid-stream).
    pub fn stop(mut self) -> Result<(), AudioError> {
        self.stop_inner()
    }

    fn stop_inner(&mut self) -> Result<(), AudioError> {
        self.stop.store(true, Ordering::Release);
        match self.thread.take() {
            Some(t) => t.join().unwrap_or_else(|_| Err(AudioError::Device("音频线程崩溃。".into()))),
            None => Ok(()),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.stop_inner();
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn bytes_to_i16(bytes: &[u8], out: &mut Vec<i16>) {
    out.clear();
    out.extend(bytes.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]])));
}

#[cfg(windows)]
mod imp {
    use super::*;
    use wasapi::{Direction, SampleType, StreamMode, WaveFormat};

    fn err(context: &str, e: impl std::fmt::Display) -> AudioError {
        AudioError::Device(format!("{context}：{e}"))
    }

    pub(crate) fn resolve_device(source: &Source) -> Result<wasapi::Device, AudioError> {
        let en = wasapi::DeviceEnumerator::new().map_err(|e| err("无法枚举音频设备", e))?;
        match source {
            Source::System => en
                .get_default_device(Direction::Render)
                .map_err(|e| err("无法初始化系统音频捕获设备（可能没有可用的输出设备）", e)),
            Source::Microphone(id) => {
                if let Some(id) = id.as_deref().filter(|s| !s.trim().is_empty())
                    && let Ok(d) = en.get_device(id)
                        && matches!(d.get_state(), Ok(wasapi::DeviceState::Active)) {
                            return Ok(d);
                        }
                    // The saved device is gone: fall back to the default input.
                en.get_default_device_for_role(Direction::Capture, wasapi::Role::Communications)
                    .or_else(|_| en.get_default_device_for_role(Direction::Capture, wasapi::Role::Multimedia))
                    .map_err(|_| AudioError::Device("未找到可用的麦克风输入设备。".into()))
            }
        }
    }

    pub fn run(
        source: Source,
        stop: Arc<AtomicBool>,
        mut on_samples: impl FnMut(&[i16]),
        ready: std::sync::mpsc::Sender<Result<(), AudioError>>,
    ) -> Result<(), AudioError> {
        let _ = wasapi::initialize_mta();
        let setup = || -> Result<_, AudioError> {
            let device = resolve_device(&source)?;
            let mut client = device.get_iaudioclient().map_err(|e| err("无法打开音频设备", e))?;
            let format = WaveFormat::new(16, 16, SampleType::Int, SAMPLE_RATE as usize, 1, None);
            let (default_period, _) = client.get_device_period().map_err(|e| err("无法读取设备周期", e))?;
            let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: default_period * 4 };
            client
                .initialize_client(&format, Direction::Capture, mode, None)
                .map_err(|e| err("启动音频捕获失败", e))?;
            let event = client.set_get_eventhandle().map_err(|e| err("启动音频捕获失败", e))?;
            let capture = client.get_audiocaptureclient().map_err(|e| err("启动音频捕获失败", e))?;
            client.start_stream().map_err(|e| err("启动音频捕获失败", e))?;
            Ok((client, event, capture))
        };
        let (client, event, capture) = match setup() {
            Ok(v) => {
                let _ = ready.send(Ok(()));
                v
            }
            Err(e) => {
                let _ = ready.send(Err(e.clone()));
                return Err(e);
            }
        };
        tracing::info!(source = ?source_kind(&source), "audio capture started (16 kHz mono via WASAPI autoconvert)");
        let mut bytes = VecDeque::with_capacity(64 * 1024);
        let mut samples = Vec::with_capacity(8 * 1024);
        let result = loop {
            if stop.load(Ordering::Acquire) {
                break Ok(());
            }
            // Loopback signals nothing while no app plays audio; a timeout is not an error.
            let _ = event.wait_for_event(100);
            if let Err(e) = capture.read_from_device_to_deque(&mut bytes) {
                break Err(err(
                    match source {
                        Source::System => "系统音频设备中断或捕获过程失败",
                        Source::Microphone(_) => "麦克风设备中断或捕获过程失败",
                    },
                    e,
                ));
            }
            if bytes.len() >= 2 {
                let even = bytes.len() & !1;
                let chunk: Vec<u8> = bytes.drain(..even).collect();
                bytes_to_i16(&chunk, &mut samples);
                on_samples(&samples);
            }
        };
        let _ = client.stop_stream();
        tracing::info!(source = ?source_kind(&source), ok = result.is_ok(), "audio capture stopped");
        result
    }

    fn source_kind(s: &Source) -> &'static str {
        match s {
            Source::System => "system",
            Source::Microphone(_) => "microphone",
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    pub use crate::macos::capture::run;
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::*;
    pub fn run(
        _: Source,
        _: Arc<AtomicBool>,
        _: impl FnMut(&[i16]),
        ready: std::sync::mpsc::Sender<Result<(), AudioError>>,
    ) -> Result<(), AudioError> {
        let e = AudioError::Device("音频捕获仅支持 Windows。".into());
        let _ = ready.send(Err(e.clone()));
        Err(e)
    }
}
