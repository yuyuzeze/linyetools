//! Thin, typed helpers over the Core Audio HAL property API (`AudioObjectGetPropertyData`).

use objc2_core_audio::{
    kAudioDevicePropertyDeviceIsAlive, kAudioDevicePropertyDeviceUID, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertyStreams, kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyDevices, kAudioHardwarePropertyTranslatePIDToProcessObject, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject, kAudioObjectUnknown, AudioObjectGetPropertyData,
    AudioObjectGetPropertyDataSize, AudioObjectID, AudioObjectPropertyAddress, AudioObjectPropertyScope,
    AudioObjectPropertySelector,
};
use objc2_core_foundation::{CFRetained, CFString};
use std::ffi::c_void;
use std::ptr::NonNull;

pub(crate) type OSStatus = i32;

pub(crate) const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;
pub(crate) const UNKNOWN: AudioObjectID = kAudioObjectUnknown;

/// Prefix of the private aggregate devices we create for system capture; hidden from lists.
pub(crate) const OWN_DEVICE_PREFIX: &str = "KikuCaption";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Scope {
    Global,
    Input,
    Output,
}

impl Scope {
    fn raw(self) -> AudioObjectPropertyScope {
        match self {
            Scope::Global => kAudioObjectPropertyScopeGlobal,
            Scope::Input => kAudioObjectPropertyScopeInput,
            Scope::Output => kAudioObjectPropertyScopeOutput,
        }
    }
}

fn address(selector: AudioObjectPropertySelector, scope: Scope) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: scope.raw(), mElement: kAudioObjectPropertyElementMain }
}

/// The byte size of a property's value.
pub(crate) fn size(obj: AudioObjectID, selector: AudioObjectPropertySelector, scope: Scope) -> Result<u32, OSStatus> {
    let addr = address(selector, scope);
    let mut size = 0u32;
    // SAFETY: `addr` and `size` are live locals; no qualifier.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(obj, NonNull::from(&addr), 0, std::ptr::null(), NonNull::from(&mut size))
    };
    if status == 0 { Ok(size) } else { Err(status) }
}

/// A fixed-size property value (`T` must be the plain C type Core Audio writes, e.g. `u32`, `f64`
/// or a pointer).
pub(crate) fn get<T: Copy>(obj: AudioObjectID, selector: AudioObjectPropertySelector, scope: Scope) -> Result<T, OSStatus> {
    get_qualified::<T, ()>(obj, selector, scope, None)
}

/// Like [`get`], with a qualifier (e.g. a pid for `TranslatePIDToProcessObject`).
pub(crate) fn get_qualified<T: Copy, Q>(
    obj: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: Scope,
    qualifier: Option<&Q>,
) -> Result<T, OSStatus> {
    let addr = address(selector, scope);
    let mut value = std::mem::MaybeUninit::<T>::zeroed();
    let mut size = std::mem::size_of::<T>() as u32;
    let (q_size, q_ptr) = match qualifier {
        Some(q) => (std::mem::size_of::<Q>() as u32, (q as *const Q).cast::<c_void>()),
        None => (0, std::ptr::null()),
    };
    // SAFETY: `value` has room for `size` bytes; the qualifier pointer/size describe a live value.
    let status = unsafe {
        AudioObjectGetPropertyData(
            obj,
            NonNull::from(&addr),
            q_size,
            q_ptr,
            NonNull::from(&mut size),
            NonNull::new_unchecked(value.as_mut_ptr().cast()),
        )
    };
    if status != 0 {
        return Err(status);
    }
    if size as usize != std::mem::size_of::<T>() {
        return Err(-50); // paramErr: unexpected size, do not trust the value
    }
    // SAFETY: Core Audio wrote exactly `size_of::<T>()` bytes of a `T` (zeroed beforehand anyway).
    Ok(unsafe { value.assume_init() })
}

/// An array property (e.g. the device list).
pub(crate) fn get_vec<T: Copy + Default>(obj: AudioObjectID, selector: AudioObjectPropertySelector, scope: Scope) -> Result<Vec<T>, OSStatus> {
    let bytes = size(obj, selector, scope)? as usize;
    let n = bytes / std::mem::size_of::<T>();
    let mut out = vec![T::default(); n];
    if n == 0 {
        return Ok(out);
    }
    let addr = address(selector, scope);
    let mut size = (n * std::mem::size_of::<T>()) as u32;
    // SAFETY: `out` has room for `size` bytes.
    let status = unsafe {
        AudioObjectGetPropertyData(
            obj,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(out.as_mut_ptr().cast()),
        )
    };
    if status != 0 {
        return Err(status);
    }
    // The list may have shrunk between the two calls.
    out.truncate(size as usize / std::mem::size_of::<T>());
    Ok(out)
}

/// A `CFStringRef` property (returned at +1, released here).
pub(crate) fn get_string(obj: AudioObjectID, selector: AudioObjectPropertySelector, scope: Scope) -> Option<String> {
    let raw: *const CFString = get(obj, selector, scope).ok()?;
    let raw = NonNull::new(raw.cast_mut())?;
    // SAFETY: string properties follow the Copy rule: we own the returned reference.
    let s = unsafe { CFRetained::from_raw(raw) };
    Some(s.to_string())
}

pub(crate) fn devices() -> Vec<AudioObjectID> {
    get_vec::<AudioObjectID>(SYSTEM, kAudioHardwarePropertyDevices, Scope::Global).unwrap_or_default()
}

pub(crate) fn default_device(input: bool) -> Option<AudioObjectID> {
    let sel = if input { kAudioHardwarePropertyDefaultInputDevice } else { kAudioHardwarePropertyDefaultOutputDevice };
    get::<AudioObjectID>(SYSTEM, sel, Scope::Global).ok().filter(|&d| d != UNKNOWN)
}

pub(crate) fn uid(dev: AudioObjectID) -> Option<String> {
    get_string(dev, kAudioDevicePropertyDeviceUID, Scope::Global)
}

pub(crate) fn name(dev: AudioObjectID) -> String {
    get_string(dev, kAudioObjectPropertyName, Scope::Global).unwrap_or_default()
}

pub(crate) fn is_alive(dev: AudioObjectID) -> bool {
    get::<u32>(dev, kAudioDevicePropertyDeviceIsAlive, Scope::Global).is_ok_and(|v| v != 0)
}

/// The device has at least one stream in `scope` (input = can record, output = can play).
pub(crate) fn has_streams(dev: AudioObjectID, scope: Scope) -> bool {
    size(dev, kAudioDevicePropertyStreams, scope).is_ok_and(|s| s > 0)
}

pub(crate) fn nominal_rate(dev: AudioObjectID) -> Option<f64> {
    get::<f64>(dev, kAudioDevicePropertyNominalSampleRate, Scope::Global).ok().filter(|r| *r > 0.0)
}

/// A live device by UID that has streams in `scope`.
pub(crate) fn device_by_uid(uid_wanted: &str, scope: Scope) -> Option<AudioObjectID> {
    devices().into_iter().find(|&d| has_streams(d, scope) && uid(d).as_deref() == Some(uid_wanted))
}

/// Our own process's Core Audio process object (to exclude it from the system tap).
pub(crate) fn own_process_object() -> Option<AudioObjectID> {
    let pid: i32 = std::process::id() as i32;
    get_qualified::<AudioObjectID, i32>(SYSTEM, kAudioHardwarePropertyTranslatePIDToProcessObject, Scope::Global, Some(&pid))
        .ok()
        .filter(|&o| o != UNKNOWN)
}

/// User-visible, live devices with streams in `scope`, excluding our own aggregate devices.
pub(crate) fn listed_devices(scope: Scope) -> Vec<(AudioObjectID, String, String)> {
    devices()
        .into_iter()
        .filter(|&d| has_streams(d, scope) && is_alive(d))
        .filter_map(|d| {
            let name = name(d);
            if name.starts_with(OWN_DEVICE_PREFIX) {
                return None;
            }
            Some((d, uid(d)?, name))
        })
        .collect()
}

/// Formats an OSStatus, showing four-char codes (e.g. `'!obj'`) when printable.
pub(crate) fn status_text(status: OSStatus) -> String {
    let b = status.to_be_bytes();
    if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
        format!("OSStatus {status} ('{}')", String::from_utf8_lossy(&b))
    } else {
        format!("OSStatus {status}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_text_shows_four_char_codes() {
        assert_eq!(status_text(0x216f626a), "OSStatus 560947818 ('!obj')");
        assert_eq!(status_text(-50), "OSStatus -50");
    }

    /// Enumeration must not crash even on a machine without audio hardware (CI runners).
    #[test]
    fn enumeration_is_safe_without_hardware() {
        let inputs = listed_devices(Scope::Input);
        let outputs = listed_devices(Scope::Output);
        for (d, uid, _) in inputs.iter().chain(&outputs) {
            assert!(!uid.is_empty());
            assert!(is_alive(*d));
        }
        let _ = default_device(true);
        let _ = default_device(false);
        let _ = own_process_object();
    }
}
