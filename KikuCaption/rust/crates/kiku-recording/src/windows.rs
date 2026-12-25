//! Visible top-level windows that can be captured by title (gdigrab `title=` on Windows; on macOS
//! the ScreenCaptureKit window labelled `"<title> - <app>"`, see [`crate::capture_plan::window_label`]).

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureTarget {
    /// `HWND` on Windows, `CGWindowID` on macOS.
    pub handle: isize,
    pub title: String,
}

#[cfg_attr(not(windows), allow(dead_code))]
const EXCLUDED: [&str; 4] = ["Program Manager", "Default IME", "MSCTFIME UI", "Windows Input Experience"];

/// Visible titled windows, one per distinct title, sorted case-insensitively.
#[cfg(windows)]
pub fn enumerate_windows() -> Vec<CaptureTarget> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextLengthW, GetWindowTextW, IsWindowVisible};

    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> i32 {
        // SAFETY: lparam is the &mut Vec passed to EnumWindows below, alive for the whole call.
        let out = unsafe { &mut *(lparam as *mut Vec<CaptureTarget>) };
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return 1;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if n <= 0 {
                return 1;
            }
            let title = String::from_utf16_lossy(&buf[..n as usize]);
            if title.trim().is_empty() || EXCLUDED.iter().any(|e| e.eq_ignore_ascii_case(&title)) {
                return 1;
            }
            out.push(CaptureTarget { handle: hwnd as isize, title });
        }
        1
    }

    let mut found: Vec<CaptureTarget> = Vec::new();
    // SAFETY: the callback only touches `found` during this synchronous call.
    unsafe { EnumWindows(Some(callback), &mut found as *mut _ as LPARAM) };
    let mut seen = std::collections::HashSet::new();
    found.retain(|t| seen.insert(t.title.clone()));
    found.sort_by_key(|t| t.title.to_lowercase());
    found
}

/// Needs the Screen Recording permission; without it the list is empty (never prompts).
#[cfg(target_os = "macos")]
pub fn enumerate_windows() -> Vec<CaptureTarget> {
    crate::mac::content::enumerate_windows()
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn enumerate_windows() -> Vec<CaptureTarget> {
    Vec::new()
}

pub fn window_exists(title: &str) -> bool {
    !title.trim().is_empty() && enumerate_windows().iter().any(|t| t.title == title)
}
