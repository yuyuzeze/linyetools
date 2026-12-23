//! macOS audio on system frameworks only:
//!
//! * Core Audio HAL (`AudioObject*` properties) for devices, defaults and IOProcs;
//! * Core Audio process taps (`CATapDescription` + `AudioHardwareCreateProcessTap`, macOS 14.2+)
//!   for system audio, so no screen-recording permission and no virtual driver is needed;
//! * AudioToolbox `AudioConverter` for resampling to 16 kHz, `AudioQueue` for playback.
//!
//! Real-time rule: IOProcs run on Core Audio's real-time thread. They only downmix into a
//! preallocated lock-free ring ([`ring::Ring`]); conversion and the caller's callback run on our own
//! thread, like the WASAPI path.

pub(crate) mod capture;
pub(crate) mod hal;
pub(crate) mod render;
pub(crate) mod resample;
pub(crate) mod ring;
