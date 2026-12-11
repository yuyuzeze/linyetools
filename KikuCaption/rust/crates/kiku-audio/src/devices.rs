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
}

#[cfg(not(windows))]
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
}

pub use imp::{capture_devices, default_communications_capture_id, default_output};
