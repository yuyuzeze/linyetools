//! Meeting audio: WASAPI (Windows) or Core Audio (macOS) capture (system loopback and microphone), clock-driven mixing with
//! fan-out, a microphone level meter, device enumeration, and WAV I/O. Everything downstream works
//! in 16 kHz mono i16.

pub mod capture;
pub mod devices;
pub mod meter;
pub mod mixer;
pub mod render;
pub mod timeline;
pub mod wav;

#[cfg(target_os = "macos")]
mod macos;

pub const SAMPLE_RATE: u32 = 16_000;

pub use devices::{find_vb_cable_input, render_devices, vb_cable_output_present, RenderDevice};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AudioError {
    #[error("{0}")]
    Device(String),
    #[error("{0}")]
    Io(String),
}
