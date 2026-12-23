//! Audio endpoint discovery for the settings page and diagnostics.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputDevice {
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDevice {
    pub id: String,
    pub name: String,
    pub is_default_communications: bool,
}

#[cfg(windows)]
mod imp {
    use super::*;
    use wasapi::{DeviceEnumerator, DeviceState, Direction, Role};

    fn com() {
        let _ = wasapi::initialize_mta();
    }

    pub fn default_output() -> Option<OutputDevice> {
        com();
        let en = DeviceEnumerator::new().ok()?;
        let d = en.get_default_device_for_role(Direction::Render, Role::Multimedia).ok()?;
        Some(OutputDevice {
            name: d.get_friendlyname().unwrap_or_default(),
            is_active: matches!(d.get_state(), Ok(DeviceState::Active)),
        })
    }

    pub fn default_communications_capture_id() -> Option<String> {
        com();
        DeviceEnumerator::new().ok()?.get_default_device_for_role(Direction::Capture, Role::Communications).ok()?.get_id().ok()
    }

    pub fn capture_devices() -> Vec<CaptureDevice> {
        com();
        let default_id = default_communications_capture_id();
        let Ok(en) = DeviceEnumerator::new() else { return vec![] };
        let Ok(coll) = en.get_device_collection(Direction::Capture) else { return vec![] };
        let mut out = Vec::new();
        for d in &coll {
            let Ok(d) = d else { continue };
            if !matches!(d.get_state(), Ok(DeviceState::Active)) {
                continue;
            }
            let Ok(id) = d.get_id() else { continue };
            out.push(CaptureDevice {
                is_default_communications: default_id.as_deref() == Some(id.as_str()),
                name: d.get_friendlyname().unwrap_or_default(),
                id,
            });
        }
        out
    }

    pub fn render_devices() -> Result<Vec<super::RenderDevice>, crate::AudioError> {
        use wasapi::{DeviceState, Direction, Role};
        com();
        let en = DeviceEnumerator::new().map_err(|e| crate::AudioError::Device(e.to_string()))?;
        let default_id = en.get_default_device_for_role(Direction::Render, Role::Multimedia).ok().and_then(|d| d.get_id().ok());
        let coll = en.get_device_collection(Direction::Render).map_err(|e| crate::AudioError::Device(e.to_string()))?;
        let mut out = Vec::new();
        for d in &coll {
            let Ok(d) = d else { continue };
            if !matches!(d.get_state(), Ok(DeviceState::Active)) {
                continue;
            }
            let Ok(id) = d.get_id() else { continue };
            let name = d.get_friendlyname().unwrap_or_default();
            out.push(super::RenderDevice {
                is_default: default_id.as_deref() == Some(id.as_str()),
                is_vb_cable: super::is_cable_input_name(&name),
                name,
                id,
            });
        }
        Ok(out)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    //! Core Audio HAL: devices with input (capture) or output (render) streams, by device UID.
    //! macOS has no separate "communications" default; the default input device stands in.
    use super::*;
    use crate::macos::hal::{self, Scope};

    pub fn default_output() -> Option<OutputDevice> {
        let d = hal::default_device(false)?;
        Some(OutputDevice { name: hal::name(d), is_active: hal::is_alive(d) })
    }

    pub fn default_communications_capture_id() -> Option<String> {
        hal::uid(hal::default_device(true)?)
    }

    pub fn capture_devices() -> Vec<CaptureDevice> {
        let default_id = default_communications_capture_id();
        hal::listed_devices(Scope::Input)
            .into_iter()
            .map(|(_, id, name)| CaptureDevice { is_default_communications: default_id.as_deref() == Some(id.as_str()), name, id })
            .collect()
    }

    pub fn render_devices() -> Result<Vec<super::RenderDevice>, crate::AudioError> {
        let default_id = hal::default_device(false).and_then(hal::uid);
        Ok(hal::listed_devices(Scope::Output)
            .into_iter()
            .map(|(_, id, name)| super::RenderDevice {
                is_default: default_id.as_deref() == Some(id.as_str()),
                is_vb_cable: super::is_cable_input_name(&name),
                name,
                id,
            })
            .collect())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::*;
    pub fn default_output() -> Option<OutputDevice> {
        None
    }
    pub fn default_communications_capture_id() -> Option<String> {
        None
    }
    pub fn capture_devices() -> Vec<CaptureDevice> {
        vec![]
    }
    pub fn render_devices() -> Result<Vec<super::RenderDevice>, crate::AudioError> {
        Ok(Vec::new())
    }
}

pub use imp::{capture_devices, default_communications_capture_id, default_output, render_devices};

/// An enabled playback endpoint. `id` is the WASAPI endpoint id the render path opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    /// Friendly name contains "CABLE Input" (VB-Audio's playback side).
    pub is_vb_cable: bool,
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())
}

pub(crate) fn is_cable_input_name(name: &str) -> bool {
    contains_ignore_ascii_case(name, "CABLE Input")
}

pub(crate) fn is_cable_output_name(name: &str) -> bool {
    contains_ignore_ascii_case(name, "CABLE Output")
}

/// The first enabled render endpoint whose name contains "CABLE Input".
pub fn find_vb_cable_input() -> Option<RenderDevice> {
    render_devices().ok()?.into_iter().find(|d| d.is_vb_cable)
}

/// A capture endpoint whose name contains "CABLE Output" is present.
pub fn vb_cable_output_present() -> bool {
    capture_devices().iter().any(|d| is_cable_output_name(&d.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cable_names_match_the_official_friendly_names() {
        assert!(is_cable_input_name("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(is_cable_input_name("cable input"));
        assert!(!is_cable_input_name("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(!is_cable_input_name("CABLE-A Input"));
        assert!(is_cable_output_name("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(!is_cable_output_name("Microphone (Realtek)"));
    }
}
