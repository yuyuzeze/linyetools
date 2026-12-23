//! FFmpeg capability probe: version, and a real Quick Sync encode attempt.

use crate::process;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FFmpegCapabilities {
    pub version: String,
    pub has_quick_sync: bool,
}

impl FFmpegCapabilities {
    /// `h264_qsv` when Quick Sync really encodes, otherwise `libx264`.
    pub fn preferred_encoder(&self) -> &'static str {
        if self.has_quick_sync { "h264_qsv" } else { "libx264" }
    }
}

pub fn probe_capabilities(ffmpeg: &Path) -> FFmpegCapabilities {
    let version = process::run(ffmpeg, &["-hide_banner", "-version"], Duration::from_secs(15))
        .ok()
        .and_then(|o| o.stdout.lines().next().map(|l| l.trim().to_string()))
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "unknown".into());
    let qsv_args = [
        "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=320x240:r=15", "-t", "0.2",
        "-c:v", "h264_qsv", "-f", "null", "-",
    ];
    let has_quick_sync = match process::run(ffmpeg, &qsv_args, Duration::from_secs(20)) {
        Ok(o) if o.exit_code == Some(0) && !o.timed_out => true,
        Ok(o) => {
            tracing::warn!(timed_out = o.timed_out, exit = ?o.exit_code, "Quick Sync probe failed; falling back to libx264");
            false
        }
        Err(e) => {
            tracing::warn!(error = %e, "Quick Sync probe error; falling back to libx264");
            false
        }
    };
    tracing::info!(%version, has_quick_sync, "FFmpeg capability probe");
    FFmpegCapabilities { version, has_quick_sync }
}
