//! What can be captured: displays (Core Graphics geometry, no permission needed), and through
//! ScreenCaptureKit the shareable displays and windows, their content filters and thumbnails.

use super::{ns_error_text, screen_capture_allowed, wait, SendBox};
use crate::capture_plan;
use crate::preview::{self, CapturePreview, DISPLAY_PREFIX};
use crate::windows::CaptureTarget;
use crate::RecordingError;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_core_graphics::{CGDisplayBounds, CGError, CGGetActiveDisplayList, CGMainDisplayID};
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::{
    kCVPixelFormatType_32BGRA, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStreamConfiguration, SCWindow,
};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const THUMB_MAX_EDGE: i32 = 280;
const MAX_WINDOWS: usize = 64;
/// Smallest window offered (points); smaller ones are status items, tooltips and the like.
const MIN_WINDOW_EDGE: f64 = 40.0;

/// One active display in global display coordinates (points, origin top-left of the main display).
pub(crate) struct DisplayInfo {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
}

pub(crate) fn displays() -> Vec<DisplayInfo> {
    let mut ids = [0u32; 32];
    let mut count = 0u32;
    // SAFETY: the buffer holds 32 ids and `count` receives how many were written.
    let status = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if status != CGError::Success {
        return Vec::new();
    }
    let main = CGMainDisplayID();
    let mut out: Vec<DisplayInfo> = ids[..count.min(32) as usize]
        .iter()
        .map(|&id| {
            let b = CGDisplayBounds(id);
            DisplayInfo {
                id,
                x: b.origin.x.round() as i32,
                y: b.origin.y.round() as i32,
                width: b.size.width.round() as i32,
                height: b.size.height.round() as i32,
                primary: id == main,
            }
        })
        .collect();
    out.sort_by_key(|d| !d.primary);
    out
}

/// The current shareable displays and on-screen windows (desktop windows excluded).
pub(crate) fn shareable_content() -> Result<Retained<SCShareableContent>, RecordingError> {
    let (tx, rx) = mpsc::channel::<SendBox<Result<Retained<SCShareableContent>, String>>>();
    let handler = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        // SAFETY: ScreenCaptureKit passes either a valid content object or an error (or nulls).
        let result = match unsafe { Retained::retain(content) } {
            Some(content) => Ok(content),
            None => Err(unsafe { Retained::retain(error) }
                .map(|e| ns_error_text(&e))
                .unwrap_or_else(|| "未知错误".into())),
        };
        let _ = tx.send(SendBox(result));
    });
    // SAFETY: the handler is a valid block; ScreenCaptureKit copies it.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(true, true, &handler);
    }
    match wait(&rx, Duration::from_secs(10), "读取可录制的屏幕和窗口")? {
        Ok(content) => Ok(content),
        Err(_) if !screen_capture_allowed() => Err(super::permission_error()),
        Err(why) => Err(RecordingError::new("capture_content_failed", format!("无法读取可录制的屏幕和窗口：{why}"))),
    }
}

/// Normal (layer 0), titled, not tiny windows with their picker labels.
pub(crate) fn labelled_windows(content: &SCShareableContent) -> Vec<(Retained<SCWindow>, String)> {
    // SAFETY: property reads on objects owned by `content`.
    unsafe {
        content
            .windows()
            .iter()
            .filter(|w| w.windowLayer() == 0 && w.isOnScreen())
            .filter(|w| {
                let f = w.frame();
                f.size.width >= MIN_WINDOW_EDGE && f.size.height >= MIN_WINDOW_EDGE
            })
            .filter_map(|w| {
                let title = w.title().map(|t| t.to_string()).unwrap_or_default();
                let app = w.owningApplication().map(|a| a.applicationName().to_string()).unwrap_or_default();
                capture_plan::window_label(&title, &app).map(|label| (w, label))
            })
            .collect()
    }
}

/// The picker's window list: one per distinct label, sorted case-insensitively. Empty without the
/// Screen Recording permission (this never prompts).
pub(crate) fn enumerate_windows() -> Vec<CaptureTarget> {
    if !screen_capture_allowed() {
        return Vec::new();
    }
    let Ok(content) = shareable_content() else {
        return Vec::new();
    };
    let mut out: Vec<CaptureTarget> = labelled_windows(&content)
        .into_iter()
        // SAFETY: plain property read.
        .map(|(w, title)| CaptureTarget { handle: unsafe { w.windowID() } as isize, title })
        .collect();
    let mut seen = std::collections::HashSet::new();
    out.retain(|t| seen.insert(t.title.clone()));
    out.sort_by_key(|t| t.title.to_lowercase());
    out
}

pub(crate) fn display_filter(display: &SCDisplay) -> Retained<SCContentFilter> {
    // SAFETY: a display from the current shareable content, no excluded windows. The caption
    // overlay is recorded like on Windows (gdigrab captures everything on screen).
    unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), display, &NSArray::new()) }
}

pub(crate) fn window_filter(window: &SCWindow) -> Retained<SCContentFilter> {
    // SAFETY: a window from the current shareable content.
    unsafe { SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), window) }
}

/// Source size in pixels of what `filter` captures: (points width, points height, backing scale).
pub(crate) fn filter_geometry(filter: &SCContentFilter) -> (f64, f64, f64) {
    // SAFETY: property reads (macOS 14+, the app's minimum).
    unsafe {
        let rect = filter.contentRect();
        (rect.size.width, rect.size.height, filter.pointPixelScale() as f64)
    }
}

/// Pixels of a BGRA sample buffer, rows packed (width × 4 bytes).
fn bgra_pixels(sample: &CMSampleBuffer) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: the image buffer is locked read-only while its rows are copied, then unlocked.
    unsafe {
        let image = sample.image_buffer()?;
        let pb: &objc2_core_video::CVPixelBuffer = &image;
        if CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) != 0 {
            return None;
        }
        let (w, h, stride) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb), CVPixelBufferGetBytesPerRow(pb));
        let base = CVPixelBufferGetBaseAddress(pb) as *const u8;
        let mut out = None;
        if !base.is_null() && w > 0 && h > 0 && stride >= w * 4 {
            let mut pixels = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                pixels.extend_from_slice(std::slice::from_raw_parts(base.add(row * stride), w * 4));
            }
            out = Some((w as u32, h as u32, pixels));
        }
        CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly);
        out
    }
}

type Shot = mpsc::Receiver<Option<(u32, u32, Vec<u8>)>>;

/// Starts one asynchronous ScreenCaptureKit screenshot at thumbnail size.
fn request_thumbnail(filter: &SCContentFilter, src_w: f64, src_h: f64) -> Shot {
    let (tx, rx) = mpsc::channel();
    let (tw, th) = preview::fit_edge(src_w.round() as i32, src_h.round() as i32, THUMB_MAX_EDGE);
    let handler = RcBlock::new(move |sample: *mut CMSampleBuffer, _error: *mut NSError| {
        // SAFETY: a valid sample buffer for the duration of the handler, or null on failure.
        let pixels = unsafe { sample.as_ref() }.and_then(bgra_pixels);
        let _ = tx.send(pixels);
    });
    // SAFETY: configuration setters on a fresh object; the handler is copied by ScreenCaptureKit.
    unsafe {
        let config = SCStreamConfiguration::new();
        config.setWidth(tw.max(2) as usize);
        config.setHeight(th.max(2) as usize);
        config.setPixelFormat(kCVPixelFormatType_32BGRA);
        config.setShowsCursor(false);
        SCScreenshotManager::captureSampleBufferWithFilter_configuration_completionHandler(filter, &config, Some(&handler));
    }
    rx
}

fn thumbnail(shot: &Shot, deadline: Instant) -> Option<String> {
    let left = deadline.saturating_duration_since(Instant::now());
    let (w, h, bgra) = shot.recv_timeout(left).ok()??;
    preview::png_data_url(w, h, &preview::bgra_to_rgba(bgra))
}

fn display_card(info: &DisplayInfo, width: i32, height: i32, thumbnail: Option<String>) -> CapturePreview {
    CapturePreview {
        kind: "screen".into(),
        id: format!("{DISPLAY_PREFIX}{}", info.id),
        title: String::new(),
        primary: info.primary,
        desktop: false,
        width,
        height,
        thumbnail,
    }
}

/// Every display, then every capturable window, with thumbnails. There is no "whole desktop"
/// card: one ScreenCaptureKit stream records one display. Without the Screen Recording permission
/// the displays are listed without pictures and macOS is asked to show its consent prompt.
pub(crate) fn capture_previews() -> Vec<CapturePreview> {
    let infos = displays();
    if !screen_capture_allowed() {
        let _ = objc2_core_graphics::CGRequestScreenCaptureAccess();
        return infos.iter().map(|d| display_card(d, d.width, d.height, None)).collect();
    }
    let content = match shareable_content() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(code = e.code, "shareable content unavailable for previews");
            return infos.iter().map(|d| display_card(d, d.width, d.height, None)).collect();
        }
    };
    // SAFETY: property reads on objects owned by `content`.
    let sc_displays: Vec<Retained<SCDisplay>> = unsafe { content.displays().to_vec() };

    let mut pending = Vec::new();
    for info in &infos {
        // SAFETY: plain property read.
        let display = sc_displays.iter().find(|d| unsafe { d.displayID() } == info.id);
        match display {
            Some(display) => {
                let filter = display_filter(display);
                let (w, h, scale) = filter_geometry(&filter);
                let (pw, ph) = ((w * scale).round() as i32, (h * scale).round() as i32);
                pending.push((display_card(info, pw, ph, None), Some(request_thumbnail(&filter, pw as f64, ph as f64))));
            }
            None => pending.push((display_card(info, info.width, info.height, None), None)),
        }
    }
    for (window, label) in labelled_windows(&content).into_iter().take(MAX_WINDOWS) {
        if pending.iter().any(|(card, _)| card.kind == "window" && card.id == label) {
            continue;
        }
        let filter = window_filter(&window);
        let (w, h, scale) = filter_geometry(&filter);
        let (pw, ph) = ((w * scale).round() as i32, (h * scale).round() as i32);
        let card = CapturePreview {
            kind: "window".into(),
            id: label.clone(),
            title: label,
            primary: false,
            desktop: false,
            width: pw,
            height: ph,
            thumbnail: None,
        };
        pending.push((card, Some(request_thumbnail(&filter, pw as f64, ph as f64))));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    pending
        .into_iter()
        .map(|(mut card, shot)| {
            card.thumbnail = shot.as_ref().and_then(|s| thumbnail(s, deadline));
            card
        })
        .collect()
}
