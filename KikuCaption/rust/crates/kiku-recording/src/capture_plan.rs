//! Pure parts of the macOS (ScreenCaptureKit + AVAssetWriter) recorder: target parsing, output
//! size and bitrate, and the audio timestamps. Platform independent so they are tested everywhere.

use std::time::Duration;

/// The H.264 encoder name reported on macOS (VideoToolbox through AVAssetWriter, no FFmpeg).
pub const MAC_ENCODER: &str = "videotoolbox";

/// Largest output the recorder asks for; bigger sources are scaled down (aspect kept). 4K keeps
/// every Mac's hardware H.264 encoder in range and the files reasonable.
pub const MAX_OUTPUT: (u32, u32) = (3840, 2160);

/// `display:<CGDirectDisplayID>` → the id. Anything else (empty, the whole desktop) → `None`.
pub fn display_id(target: Option<&str>) -> Option<u32> {
    target?.trim().strip_prefix(crate::preview::DISPLAY_PREFIX)?.trim().parse().ok()
}

/// How a window is named in the picker and in `capture_target`: `"<title> - <app>"`, like a
/// Windows title bar. `None` for an untitled window (not offered, as on Windows).
pub fn window_label(title: &str, app: &str) -> Option<String> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let app = app.trim();
    Some(if app.is_empty() || app == title { title.to_string() } else { format!("{title} - {app}") })
}

/// Pixel size to record: the source (points × backing scale) fitted inside [`MAX_OUTPUT`],
/// aspect kept, even (H.264 4:2:0) and at least 2×2.
pub fn output_size(points_w: f64, points_h: f64, scale: f64) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let (w, h) = (points_w * scale, points_h * scale);
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 {
        return (2, 2);
    }
    let fit = (MAX_OUTPUT.0 as f64 / w).min(MAX_OUTPUT.1 as f64 / h).min(1.0);
    let even = |v: f64| ((v.round() as u32) & !1).max(2);
    (even(w * fit), even(h * fit))
}

/// Frame rate actually requested from ScreenCaptureKit (1–60).
pub fn frame_rate(requested: u32) -> u32 {
    requested.clamp(1, 60)
}

/// Average H.264 bitrate for screen content: 0.1 bit per pixel per frame, 1–24 Mbit/s.
pub fn video_bitrate(width: u32, height: u32, fps: u32) -> u32 {
    let bits = width as u64 * height as u64 * frame_rate(fps) as u64 / 10;
    bits.clamp(1_000_000, 24_000_000) as u32
}

/// `samples` at `rate` Hz expressed in `timescale` ticks, rounded to nearest (exact for the
/// nanosecond host clock: one 16 kHz sample is 62 500 ns).
pub fn samples_to_ticks(samples: u64, rate: u32, timescale: i32) -> i64 {
    if rate == 0 || timescale <= 0 {
        return 0;
    }
    let num = samples as u128 * timescale as u128;
    ((num + rate as u128 / 2) / rate as u128) as i64
}

/// A media timestamp as CoreMedia keeps it (`value / timescale` seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticks {
    pub value: i64,
    pub timescale: i32,
}

impl Ticks {
    /// `self + samples / rate`, on `self`'s timescale.
    pub fn plus_samples(self, samples: u64, rate: u32) -> Ticks {
        Ticks { value: self.value + samples_to_ticks(samples, rate, self.timescale), timescale: self.timescale }
    }

    /// `self + d`, on `self`'s timescale.
    pub fn plus(self, d: Duration) -> Ticks {
        let ticks = (d.as_nanos() * self.timescale.max(1) as u128 + 500_000_000) / 1_000_000_000;
        Ticks { value: self.value + ticks as i64, timescale: self.timescale }
    }

    /// `self - earlier`, floored at zero (different timescales are converted).
    pub fn since(self, earlier: Ticks) -> Duration {
        let a = self.value as f64 / self.timescale.max(1) as f64;
        let b = earlier.value as f64 / earlier.timescale.max(1) as f64;
        let d = a - b;
        if d.is_finite() && d > 0.0 { Duration::from_secs_f64(d) } else { Duration::ZERO }
    }
}

/// The closing video sample: the last captured picture repeated so the video *media* (not only
/// the edit list) ends exactly at `end`. Placed one frame interval before `end` (but after the
/// last frame), with an explicit duration up to `end`. `None` when `end` is not after `last`.
/// Returns (presentation time, duration) on `end`'s timescale.
pub fn closing_frame(last: Ticks, end: Ticks, fps: u32) -> Option<(Ticks, Ticks)> {
    let scale = end.timescale.max(1);
    let last_value = if last.timescale == scale {
        last.value
    } else {
        (last.value as i128 * scale as i128 / last.timescale.max(1) as i128) as i64
    };
    let interval = (scale as i64 / frame_rate(fps) as i64).max(1);
    let at = (end.value - interval).max(last_value + 1);
    (at < end.value).then(|| (Ticks { value: at, timescale: scale }, Ticks { value: end.value - at, timescale: scale }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_targets_parse_to_ids() {
        assert_eq!(display_id(Some("display:69733248")), Some(69733248));
        assert_eq!(display_id(Some(" display: 1 ")), Some(1));
        assert_eq!(display_id(Some("display:")), None);
        assert_eq!(display_id(Some("display:\\\\.\\DISPLAY1")), None);
        assert_eq!(display_id(Some("Safari")), None);
        assert_eq!(display_id(None), None);
    }

    #[test]
    fn window_labels_read_like_title_bars() {
        assert_eq!(window_label("Weekly sync", "zoom.us").as_deref(), Some("Weekly sync - zoom.us"));
        assert_eq!(window_label("Finder", "Finder").as_deref(), Some("Finder"));
        assert_eq!(window_label(" Notes ", "").as_deref(), Some("Notes"));
        assert_eq!(window_label("  ", "Safari"), None);
    }

    #[test]
    fn output_is_even_scaled_and_capped() {
        assert_eq!(output_size(1440.0, 900.0, 2.0), (2880, 1800));
        assert_eq!(output_size(1920.0, 1080.0, 1.0), (1920, 1080));
        // 5K (2560×1440 points at 2×) → fitted inside 3840×2160.
        assert_eq!(output_size(2560.0, 1440.0, 2.0), (3840, 2160));
        // A tall window keeps its aspect and stays even.
        let (w, h) = output_size(801.0, 3001.0, 2.0);
        assert_eq!((w % 2, h % 2), (0, 0));
        assert!(h <= 2160 && w < h);
        assert_eq!(output_size(0.0, 100.0, 2.0), (2, 2));
        assert_eq!(output_size(101.0, 51.0, f64::NAN), (100, 50));
    }

    #[test]
    fn bitrate_and_frame_rate_are_bounded() {
        assert_eq!(frame_rate(0), 1);
        assert_eq!(frame_rate(15), 15);
        assert_eq!(frame_rate(240), 60);
        assert_eq!(video_bitrate(1920, 1080, 15), 3_110_400);
        assert_eq!(video_bitrate(320, 240, 1), 1_000_000);
        assert_eq!(video_bitrate(3840, 2160, 60), 24_000_000);
    }

    #[test]
    fn the_closing_frame_ends_the_video_at_the_stop_time() {
        let ns = |v: i64| Ticks { value: v, timescale: 1_000_000_000 };
        // Static screen: last frame 2 s before the end, 15 fps → one interval before the end.
        let (at, dur) = closing_frame(ns(1_000_000_000), ns(3_000_000_000), 15).unwrap();
        assert_eq!((at.value, dur.value), (2_933_333_334, 66_666_666));
        assert_eq!(at.value + dur.value, 3_000_000_000);
        // A frame just before the end: the copy still comes after it and ends at `end`.
        let (at, dur) = closing_frame(ns(2_990_000_000), ns(3_000_000_000), 15).unwrap();
        assert_eq!((at.value, dur.value), (2_990_000_001, 9_999_999));
        assert_eq!(closing_frame(ns(3_000_000_000), ns(3_000_000_000), 15), None);
        // Different timescales are converted.
        let (at, _) = closing_frame(Ticks { value: 60, timescale: 600 }, ns(3_000_000_000), 1).unwrap();
        assert_eq!(at.value, 2_000_000_000);
    }

    #[test]
    fn audio_timestamps_follow_the_sample_count() {
        let epoch = Ticks { value: 5_000_000_000, timescale: 1_000_000_000 };
        assert_eq!(samples_to_ticks(1, 16_000, 1_000_000_000), 62_500);
        assert_eq!(epoch.plus_samples(16_000, 16_000).value, 6_000_000_000);
        assert_eq!(epoch.plus_samples(320, 16_000).value, 5_020_000_000);
        // Other timescales round to nearest.
        assert_eq!(samples_to_ticks(1, 16_000, 600), 0);
        assert_eq!(samples_to_ticks(27, 16_000, 600), 1);
        assert_eq!(samples_to_ticks(16_000, 16_000, 48_000), 48_000);
        assert_eq!(samples_to_ticks(5, 0, 600), 0);
        assert_eq!(epoch.plus(Duration::from_millis(1500)).value, 6_500_000_000);
        assert_eq!(Ticks { value: 6_250_000_000, timescale: 1_000_000_000 }.since(epoch), Duration::from_millis(1250));
        assert_eq!(epoch.since(Ticks { value: 6, timescale: 1 }), Duration::ZERO);
    }
}
