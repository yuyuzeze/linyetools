//! FFmpeg capability probe (version, a real Quick Sync encode attempt) and ffprobe validation of a
//! finished recording.

use crate::process;
use serde_json::Value;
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

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProbeResult {
    pub container: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: u32,
    pub height: u32,
    pub frame_rate: Option<f64>,
    pub video_duration: Option<Duration>,
    pub audio_duration: Option<Duration>,
    pub size_bytes: u64,
    pub video_start: Option<f64>,
    pub audio_start: Option<f64>,
}

impl ProbeResult {
    pub fn has_video(&self) -> bool {
        self.video_codec.is_some()
    }
    pub fn has_audio(&self) -> bool {
        self.audio_codec.is_some()
    }
    pub fn is_playable(&self) -> bool {
        self.container.is_some() && self.has_video() && self.size_bytes > 0
    }
}

pub fn ffprobe(ffprobe: &Path, file: &Path) -> Option<ProbeResult> {
    let file_s = file.to_string_lossy();
    let args = ["-v", "quiet", "-print_format", "json", "-show_format", "-show_streams", &file_s];
    let out = process::run(ffprobe, &args, Duration::from_secs(20)).ok()?;
    if out.exit_code != Some(0) || out.stdout.trim().is_empty() {
        return None;
    }
    let mut r = parse_ffprobe_json(&out.stdout)?;
    if r.size_bytes == 0 {
        r.size_bytes = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    }
    Some(r)
}

pub fn parse_ffprobe_json(json: &str) -> Option<ProbeResult> {
    let root: Value = serde_json::from_str(json).ok()?;
    let mut r = ProbeResult::default();
    if let Some(format) = root.get("format") {
        r.container = format.get("format_name").and_then(Value::as_str).map(str::to_string);
        r.size_bytes = format.get("size").and_then(Value::as_str).and_then(|s| s.parse().ok()).unwrap_or(0);
    }
    for stream in root.get("streams").and_then(Value::as_array).into_iter().flatten() {
        let kind = stream.get("codec_type").and_then(Value::as_str);
        let codec = stream.get("codec_name").and_then(Value::as_str).map(str::to_string);
        let duration = num_str(stream, "duration").filter(|d| d.is_finite() && *d >= 0.0).map(Duration::from_secs_f64);
        match kind {
            Some("video") if r.video_codec.is_none() => {
                r.video_codec = codec;
                r.width = stream.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
                r.height = stream.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
                r.frame_rate = stream.get("r_frame_rate").and_then(Value::as_str).and_then(parse_ratio);
                r.video_duration = duration;
                r.video_start = num_str(stream, "start_time");
            }
            Some("audio") if r.audio_codec.is_none() => {
                r.audio_codec = codec;
                r.audio_duration = duration;
                r.audio_start = num_str(stream, "start_time");
            }
            _ => {}
        }
    }
    Some(r)
}

fn num_str(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_str).and_then(|s| s.parse().ok())
}

fn parse_ratio(s: &str) -> Option<f64> {
    let (n, d) = s.split_once('/')?;
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    (d != 0.0).then(|| n / d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffprobe_output() {
        let json = r#"{"streams":[
            {"codec_type":"video","codec_name":"h264","width":1920,"height":1080,"r_frame_rate":"15/1","duration":"12.000000","start_time":"0.000000"},
            {"codec_type":"audio","codec_name":"aac","duration":"11.968000","start_time":"0.021000"}],
            "format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","size":"123456"}}"#;
        let r = parse_ffprobe_json(json).unwrap();
        assert!(r.is_playable() && r.has_audio());
        assert_eq!((r.width, r.height, r.frame_rate), (1920, 1080, Some(15.0)));
        assert_eq!(r.size_bytes, 123456);
        assert_eq!(r.audio_duration, Some(Duration::from_secs_f64(11.968)));
        assert_eq!(r.audio_start, Some(0.021));
    }

    #[test]
    fn no_video_is_not_playable() {
        let r = parse_ffprobe_json(r#"{"format":{"format_name":"mp4","size":"10"},"streams":[]}"#).unwrap();
        assert!(!r.is_playable());
        assert!(parse_ffprobe_json("not json").is_none());
    }
}
