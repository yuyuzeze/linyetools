//! Small PNG previews of each monitor and capturable window, so the start dialog can show the
//! picture instead of only a name. Windows grabs through GDI (`StretchBlt` / `PrintWindow`), macOS
//! through ScreenCaptureKit (`SCScreenshotManager`); nothing here is logged.

use base64::Engine;
use serde::Serialize;

/// `capture_target` prefix for one monitor (`display:\\.\DISPLAY1` on Windows, the
/// `CGDirectDisplayID` on macOS: `display:69733248`).
pub const DISPLAY_PREFIX: &str = "display:";
/// Id of the virtual desktop (every monitor together). Not stored: the dialog sends `null`.
pub const DESKTOP_ID: &str = "desktop";

#[cfg_attr(not(windows), allow(dead_code))]
const THUMB_MAX_EDGE: i32 = 280;
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_WINDOWS: usize = 64;
/// Skip `PrintWindow` above this many pixels and copy the visible screen rect instead.
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_PRINT_PIXELS: i64 = 3840 * 2160;

/// One rectangle of the virtual screen, in the coordinates gdigrab uses for `-offset_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturePreview {
    /// `screen` or `window`.
    pub kind: String,
    /// Monitor: [`DISPLAY_PREFIX`] plus the device name. Whole desktop: [`DESKTOP_ID`]. Window: title.
    pub id: String,
    pub title: String,
    pub primary: bool,
    pub desktop: bool,
    /// Source size in pixels (the monitor or the window), not the thumbnail.
    pub width: i32,
    pub height: i32,
    /// `data:image/png;base64,...`, or absent when the grab failed.
    pub thumbnail: Option<String>,
}

pub fn is_display_target(target: &str) -> bool {
    target.starts_with(DISPLAY_PREFIX) && target.len() > DISPLAY_PREFIX.len()
}

/// Longest side becomes `max_edge`, aspect kept. Non-positive inputs become 1×1.
pub fn fit_edge(src_w: i32, src_h: i32, max_edge: i32) -> (i32, i32) {
    if src_w <= 0 || src_h <= 0 || max_edge <= 0 {
        return (1, 1);
    }
    let long = src_w.max(src_h);
    if long <= max_edge {
        return (src_w, src_h);
    }
    let w = ((src_w as i64) * (max_edge as i64) + (long as i64) / 2) / (long as i64);
    let h = ((src_h as i64) * (max_edge as i64) + (long as i64) / 2) / (long as i64);
    (w.max(1) as i32, h.max(1) as i32)
}

/// Even, at least 2. H.264 `yuv420p` rejects an odd size.
pub fn even_extent(value: i32) -> u32 {
    let v = u32::try_from(value).unwrap_or(2).max(2);
    (v & !1).max(2)
}

/// The gdigrab region for a `display:` target. `Ok(None)` means the whole virtual desktop.
/// `Err` means the named monitor is gone.
pub fn screen_region(target: Option<&str>) -> Result<Option<CaptureRegion>, &'static str> {
    let Some(target) = target.map(str::trim).filter(|t| is_display_target(t)) else {
        return Ok(None);
    };
    match region_for_target(target) {
        Some(region) if !is_full_desktop(&region) => Ok(Some(region)),
        Some(_) => Ok(None),
        None => Err("所选屏幕已断开或不存在。"),
    }
}

pub fn region_for_target(target: &str) -> Option<CaptureRegion> {
    let device = target.strip_prefix(DISPLAY_PREFIX)?.trim();
    if device.is_empty() {
        return None;
    }
    find_monitor(device).map(|m| CaptureRegion {
        x: m.x,
        y: m.y,
        width: even_extent(m.width),
        height: even_extent(m.height),
    })
}

pub fn is_full_desktop(region: &CaptureRegion) -> bool {
    match virtual_rect() {
        Some((x, y, w, h)) => {
            region.x == x
                && region.y == y
                && region.width == even_extent(w)
                && region.height == even_extent(h)
        }
        None => false,
    }
}

pub fn capture_previews() -> Vec<CapturePreview> {
    #[cfg(windows)]
    {
        capture_previews_win()
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac::content::capture_previews()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

struct Monitor {
    device: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    #[cfg_attr(not(windows), allow(dead_code))]
    primary: bool,
}

fn find_monitor(device: &str) -> Option<Monitor> {
    monitors()
        .into_iter()
        .find(|m| m.device.eq_ignore_ascii_case(device))
}

fn monitors() -> Vec<Monitor> {
    #[cfg(windows)]
    {
        monitors_win()
    }
    #[cfg(target_os = "macos")]
    {
        crate::mac::content::displays()
            .into_iter()
            .map(|d| Monitor { device: d.id.to_string(), x: d.x, y: d.y, width: d.width, height: d.height, primary: d.primary })
            .collect()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

fn virtual_rect() -> Option<(i32, i32, i32, i32)> {
    #[cfg(windows)]
    {
        virtual_rect_win()
    }
    #[cfg(not(windows))]
    {
        // The bounding box of every monitor (macOS display coordinates, in points).
        let all = monitors();
        let x = all.iter().map(|m| m.x).min()?;
        let y = all.iter().map(|m| m.y).min()?;
        let right = all.iter().map(|m| m.x + m.width).max()?;
        let bottom = all.iter().map(|m| m.y + m.height).max()?;
        Some((x, y, right - x, bottom - y))
    }
}

pub(crate) fn png_data_url(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    if width == 0 || height == 0 || rgba.len() != (width as usize) * (height as usize) * 4 {
        return None;
    }
    let mut buf = Vec::new();
    let mut encoder = png::Encoder::new(&mut buf, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(rgba).ok()?;
    writer.finish().ok()?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&buf);
    Some(format!("data:image/png;base64,{b64}"))
}

pub(crate) fn bgra_to_rgba(mut pixels: Vec<u8>) -> Vec<u8> {
    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    pixels
}

#[cfg_attr(not(windows), allow(dead_code))]
fn mostly_blank(rgba: &[u8]) -> bool {
    let mut dark = 0u32;
    let mut n = 0u32;
    for px in rgba.chunks_exact(4).step_by(7) {
        n += 1;
        if px[0] < 12 && px[1] < 12 && px[2] < 12 {
            dark += 1;
        }
    }
    n > 0 && dark * 100 / n >= 95
}

#[cfg(windows)]
fn capture_previews_win() -> Vec<CapturePreview> {
    let mut out = Vec::new();
    let Some(screen) = ScreenDc::get() else {
        return out;
    };
    if let Some((x, y, w, h)) = virtual_rect_win() {
        out.push(screen_card(
            DESKTOP_ID,
            true,
            false,
            w,
            h,
            blit(screen.0, x, y, w, h),
        ));
    }
    for monitor in monitors_win() {
        let id = format!("{DISPLAY_PREFIX}{}", monitor.device);
        out.push(screen_card(
            &id,
            false,
            monitor.primary,
            monitor.width,
            monitor.height,
            blit(
                screen.0,
                monitor.x,
                monitor.y,
                monitor.width,
                monitor.height,
            ),
        ));
    }
    for window in crate::windows::enumerate_windows()
        .into_iter()
        .take(MAX_WINDOWS)
    {
        if window.handle == 0 {
            continue;
        }
        let hwnd = window.handle as windows_sys::Win32::Foundation::HWND;
        if is_cloaked(hwnd) {
            continue;
        }
        let shot = window_thumb(screen.0, hwnd);
        out.push(CapturePreview {
            kind: "window".into(),
            id: window.title.clone(),
            title: window.title,
            primary: false,
            desktop: false,
            width: shot.as_ref().map(|s| s.src_w).unwrap_or(0),
            height: shot.as_ref().map(|s| s.src_h).unwrap_or(0),
            thumbnail: shot.and_then(|s| png_data_url(s.tw as u32, s.th as u32, &s.rgba)),
        });
    }
    out
}

#[cfg(windows)]
fn screen_card(
    id: &str,
    desktop: bool,
    primary: bool,
    width: i32,
    height: i32,
    shot: Option<Shot>,
) -> CapturePreview {
    CapturePreview {
        kind: "screen".into(),
        id: id.into(),
        title: String::new(),
        primary,
        desktop,
        width,
        height,
        thumbnail: shot.and_then(|s| png_data_url(s.tw as u32, s.th as u32, &s.rgba)),
    }
}

#[cfg(windows)]
struct Shot {
    src_w: i32,
    src_h: i32,
    tw: i32,
    th: i32,
    rgba: Vec<u8>,
}

#[cfg(windows)]
struct ScreenDc(windows_sys::Win32::Graphics::Gdi::HDC);

#[cfg(windows)]
impl ScreenDc {
    fn get() -> Option<Self> {
        let dc = unsafe { windows_sys::Win32::Graphics::Gdi::GetDC(std::ptr::null_mut()) };
        (!dc.is_null()).then_some(Self(dc))
    }
}

#[cfg(windows)]
impl Drop for ScreenDc {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Graphics::Gdi::ReleaseDC(std::ptr::null_mut(), self.0) };
    }
}

#[cfg(windows)]
struct MemBmp {
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    bmp: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    old: windows_sys::Win32::Graphics::Gdi::HGDIOBJ,
}

#[cfg(windows)]
impl MemBmp {
    fn new(screen: windows_sys::Win32::Graphics::Gdi::HDC, w: i32, h: i32) -> Option<Self> {
        use windows_sys::Win32::Graphics::Gdi::{
            CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, SelectObject,
        };
        unsafe {
            let dc = CreateCompatibleDC(screen);
            if dc.is_null() {
                return None;
            }
            let bmp = CreateCompatibleBitmap(screen, w, h);
            if bmp.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp);
            Some(Self { dc, bmp, old })
        }
    }

    /// The bitmap must not stay selected into a DC for `GetDIBits`.
    fn pixels(&mut self, w: i32, h: i32) -> Option<Vec<u8>> {
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDIBits, SelectObject,
        };
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            if !self.old.is_null() {
                SelectObject(self.dc, self.old);
                self.old = std::ptr::null_mut();
            }
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..BITMAPINFOHEADER::default()
                },
                ..BITMAPINFO::default()
            };
            let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
            let lines = GetDIBits(
                self.dc,
                self.bmp,
                0,
                h as u32,
                buf.as_mut_ptr().cast(),
                &mut info,
                DIB_RGB_COLORS,
            );
            (lines > 0).then_some(buf)
        }
    }
}

#[cfg(windows)]
impl Drop for MemBmp {
    fn drop(&mut self) {
        use windows_sys::Win32::Graphics::Gdi::{DeleteDC, DeleteObject, SelectObject};
        unsafe {
            if !self.old.is_null() {
                SelectObject(self.dc, self.old);
            }
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

#[cfg(windows)]
fn blit(
    screen: windows_sys::Win32::Graphics::Gdi::HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<Shot> {
    use windows_sys::Win32::Graphics::Gdi::{
        CAPTUREBLT, HALFTONE, SRCCOPY, SetStretchBltMode, StretchBlt,
    };
    if w <= 1 || h <= 1 {
        return None;
    }
    let (tw, th) = fit_edge(w, h, THUMB_MAX_EDGE);
    let mut mem = MemBmp::new(screen, tw, th)?;
    let ok = unsafe {
        SetStretchBltMode(mem.dc, HALFTONE);
        StretchBlt(
            mem.dc,
            0,
            0,
            tw,
            th,
            screen,
            x,
            y,
            w,
            h,
            SRCCOPY | CAPTUREBLT,
        )
    };
    if ok == 0 {
        return None;
    }
    let bgra = mem.pixels(tw, th)?;
    Some(Shot {
        src_w: w,
        src_h: h,
        tw,
        th,
        rgba: bgra_to_rgba(bgra),
    })
}

#[cfg(windows)]
fn window_thumb(
    screen: windows_sys::Win32::Graphics::Gdi::HDC,
    hwnd: windows_sys::Win32::Foundation::HWND,
) -> Option<Shot> {
    let rect = window_rect(hwnd)?;
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    if !(80..8_000).contains(&w) || !(60..8_000).contains(&h) {
        return None;
    }
    if (w as i64) * (h as i64) <= MAX_PRINT_PIXELS
        && let Some(shot) = print_window(screen, hwnd, w, h)
        && !mostly_blank(&shot.rgba)
    {
        return Some(shot);
    }
    blit(screen, rect.left, rect.top, w, h)
}

#[cfg(windows)]
fn print_window(
    screen: windows_sys::Win32::Graphics::Gdi::HDC,
    hwnd: windows_sys::Win32::Foundation::HWND,
    w: i32,
    h: i32,
) -> Option<Shot> {
    use windows_sys::Win32::Graphics::Gdi::{HALFTONE, SRCCOPY, SetStretchBltMode, StretchBlt};
    use windows_sys::Win32::UI::WindowsAndMessaging::PW_RENDERFULLCONTENT;
    let full = MemBmp::new(screen, w, h)?;
    let printed = unsafe { PrintWindow(hwnd, full.dc, PW_RENDERFULLCONTENT) };
    if printed == 0 {
        return None;
    }
    let (tw, th) = fit_edge(w, h, THUMB_MAX_EDGE);
    let mut thumb = MemBmp::new(screen, tw, th)?;
    let ok = unsafe {
        SetStretchBltMode(thumb.dc, HALFTONE);
        StretchBlt(thumb.dc, 0, 0, tw, th, full.dc, 0, 0, w, h, SRCCOPY)
    };
    if ok == 0 {
        return None;
    }
    // `full` stays selected until the stretch above has copied it.
    drop(full);
    let bgra = thumb.pixels(tw, th)?;
    Some(Shot {
        src_w: w,
        src_h: h,
        tw,
        th,
        rgba: bgra_to_rgba(bgra),
    })
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(
        hwnd: windows_sys::Win32::Foundation::HWND,
        hdc: windows_sys::Win32::Graphics::Gdi::HDC,
        flags: u32,
    ) -> i32;
}

#[cfg(windows)]
fn window_rect(
    hwnd: windows_sys::Win32::Foundation::HWND,
) -> Option<windows_sys::Win32::Foundation::RECT> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut rect = RECT::default();
    let ok = unsafe { GetWindowRect(hwnd, &mut rect) };
    (ok != 0).then_some(rect)
}

#[cfg(windows)]
fn is_cloaked(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    let mut cloaked = 0u32;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            4,
        )
    };
    hr == 0 && cloaked != 0
}

#[cfg(windows)]
fn virtual_rect_win() -> Option<(i32, i32, i32, i32)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    let x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let w = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let h = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    (w > 0 && h > 0).then_some((x, y, w, h))
}

#[cfg(windows)]
fn monitors_win() -> Vec<Monitor> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HMONITOR, MONITORINFOEXW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

    unsafe extern "system" fn callback(
        monitor: HMONITOR,
        _hdc: windows_sys::Win32::Graphics::Gdi::HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> i32 {
        let out = unsafe { &mut *(data as *mut Vec<Monitor>) };
        let mut info = MONITORINFOEXW {
            monitorInfo: windows_sys::Win32::Graphics::Gdi::MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let ok = unsafe { GetMonitorInfoW(monitor, (&mut info as *mut MONITORINFOEXW).cast()) };
        if ok == 0 {
            return 1;
        }
        let rect = info.monitorInfo.rcMonitor;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return 1;
        }
        let end = info
            .szDevice
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(info.szDevice.len());
        let device = String::from_utf16_lossy(&info.szDevice[..end]);
        if device.is_empty() {
            return 1;
        }
        out.push(Monitor {
            device,
            x: rect.left,
            y: rect.top,
            width,
            height,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
        1
    }

    let mut found: Vec<Monitor> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(callback),
            &mut found as *mut Vec<Monitor> as LPARAM,
        )
    };
    found.sort_by(|a, b| {
        b.primary
            .cmp(&a.primary)
            .then(a.y.cmp(&b.y))
            .then(a.x.cmp(&b.x))
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_edge_scales_the_long_side() {
        assert_eq!(fit_edge(1920, 1080, 320), (320, 180));
        assert_eq!(fit_edge(1080, 1920, 320), (180, 320));
        assert_eq!(fit_edge(100, 50, 320), (100, 50));
        assert_eq!(fit_edge(0, 10, 320), (1, 1));
    }

    #[test]
    fn even_extent_is_positive_and_even() {
        assert_eq!(even_extent(1920), 1920);
        assert_eq!(even_extent(1365), 1364);
        assert_eq!(even_extent(1), 2);
        assert_eq!(even_extent(-4), 2);
    }

    #[test]
    fn display_targets_and_missing_monitors() {
        assert!(is_display_target(r"display:\\.\DISPLAY1"));
        assert!(!is_display_target("desktop"));
        assert!(!is_display_target("display:"));
        assert!(region_for_target("notepad").is_none());
        assert!(region_for_target(r"display:\\.\KIKU_NO_SUCH").is_none());
        assert!(screen_region(None).unwrap().is_none());
        assert!(screen_region(Some("notepad")).unwrap().is_none());
        assert!(screen_region(Some(r"display:\\.\KIKU_NO_SUCH")).is_err());
    }

    #[test]
    fn thumbnail_png_is_a_data_url() {
        let rgba = [
            255u8, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let url = png_data_url(2, 2, &rgba).unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
        assert!(url.len() > 40);
        assert!(png_data_url(2, 2, &[0u8; 4]).is_none());
        let swapped = bgra_to_rgba(vec![0, 0, 255, 0]);
        assert_eq!(swapped, vec![255, 0, 0, 255]);
        assert!(mostly_blank(&[0, 0, 0, 255, 0, 0, 0, 255]));
        assert!(!mostly_blank(&[200, 10, 10, 255]));
    }

    #[test]
    #[cfg(windows)]
    fn previews_include_a_screen_when_a_monitor_exists() {
        let shots = capture_previews();
        let screens: Vec<_> = shots.iter().filter(|s| s.kind == "screen").collect();
        if screens.is_empty() {
            return;
        }
        assert!(screens.iter().any(|s| {
            s.thumbnail
                .as_deref()
                .is_some_and(|t| t.starts_with("data:image/png;base64,") && t.len() > 80)
        }));
        assert!(
            screens.iter().any(|s| s.desktop)
                || screens.iter().any(|s| s.id.starts_with(DISPLAY_PREFIX))
        );
        assert!(
            shots
                .iter()
                .filter(|s| s.kind == "window")
                .all(|s| !s.title.is_empty())
        );
    }
}
