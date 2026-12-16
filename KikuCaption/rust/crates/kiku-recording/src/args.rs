//! FFmpeg command line. Every argument is its own token (no shell), so a window title can never
//! inject options.

use crate::{CaptureTargetType, RecordingError, RecordingOptions};

pub fn build(
    options: &RecordingOptions,
    audio_pipe: Option<&str>,
) -> Result<Vec<String>, RecordingError> {
    if options.output_path.as_os_str().is_empty() {
        return Err(RecordingError::new("no_output", "缺少输出路径。"));
    }
    let audio = options.include_system_audio && audio_pipe.is_some_and(|p| !p.is_empty());
    let mut a: Vec<String> = Vec::with_capacity(48);
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));

    push(&["-hide_banner", "-loglevel", "warning", "-y"]);
    let fps = options.frame_rate.to_string();
    push(&[
        "-thread_queue_size",
        "1024",
        "-f",
        "gdigrab",
        "-framerate",
        &fps,
    ]);
    // gdigrab treats offset as virtual-screen coordinates, and only when video_size is set.
    if options.capture_type == CaptureTargetType::Screen
        && let Some(region) = options.region
    {
        let ox = region.x.to_string();
        let oy = region.y.to_string();
        let size = format!("{}x{}", region.width, region.height);
        push(&["-offset_x", &ox, "-offset_y", &oy, "-video_size", &size]);
    }
    push(&["-i"]);
    match options.capture_type {
        CaptureTargetType::Window => {
            let title = options.target_title.as_deref().map(str::trim).unwrap_or("");
            if title.is_empty() {
                return Err(RecordingError::new("no_target", "窗口捕获需要窗口标题。"));
            }
            a.push(format!(
                "title={}",
                options.target_title.as_deref().unwrap_or_default()
            ));
        }
        CaptureTargetType::Screen => a.push("desktop".into()),
    }
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));

    let rate = options.audio_sample_rate.to_string();
    let channels = options.audio_channels.to_string();
    if audio {
        // Raw PCM: timestamps derive from the sample rate; sync comes from the continuous timeline.
        push(&[
            "-thread_queue_size",
            "1024",
            "-f",
            "s16le",
            "-ar",
            &rate,
            "-ac",
            &channels,
            "-i",
        ]);
        a.push(format!(r"\\.\pipe\{}", audio_pipe.unwrap_or_default()));
    }
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));

    push(&["-map", "0:v:0"]);
    if audio {
        push(&["-map", "1:a:0"]);
    }
    push(&["-c:v", &options.encoder]);
    match options.encoder.as_str() {
        "libx264" => push(&["-preset", "veryfast", "-crf", "23"]),
        "h264_qsv" => push(&["-global_quality", "25"]),
        _ => {}
    }
    push(&["-pix_fmt", "yuv420p", "-r", &fps]);
    if audio {
        push(&["-c:a", "aac", "-b:a", "96k", "-ar", &rate, "-ac", &channels]);
    }
    push(&["-movflags", "+faststart"]);
    a.push(options.output_path.to_string_lossy().into_owned());
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn opts(kind: CaptureTargetType) -> RecordingOptions {
        RecordingOptions::new(
            kind,
            PathBuf::from(r"C:\out dir\rec.mp4"),
            PathBuf::from("ffmpeg.exe"),
        )
    }

    #[test]
    fn screen_with_audio() {
        let args = build(&opts(CaptureTargetType::Screen), Some("kiku-audio-x")).unwrap();
        let joined = args.join(" ");
        assert!(joined.starts_with("-hide_banner -loglevel warning -y -thread_queue_size 1024 -f gdigrab -framerate 15 -i desktop"));
        assert!(joined.contains(r"-f s16le -ar 16000 -ac 1 -i \\.\pipe\kiku-audio-x"));
        assert!(joined.contains("-map 0:v:0 -map 1:a:0 -c:v libx264 -preset veryfast -crf 23"));
        assert!(joined.contains("-c:a aac -b:a 96k"));
        assert_eq!(args.last().unwrap(), r"C:\out dir\rec.mp4");
    }

    #[test]
    fn window_title_is_one_token_and_required() {
        let mut o = opts(CaptureTargetType::Window);
        o.include_system_audio = false;
        assert_eq!(build(&o, None).unwrap_err().code, "no_target");
        o.target_title = Some("会议 -i evil".into());
        o.encoder = "h264_qsv".into();
        let args = build(&o, None).unwrap();
        assert!(args.contains(&"title=会议 -i evil".to_string()));
        assert!(args.contains(&"-global_quality".to_string()));
        assert!(!args.iter().any(|x| x == "1:a:0"));
        assert!(!args.iter().any(|x| x == "-offset_x"));
    }

    #[test]
    fn screen_region_is_an_offset_before_the_input() {
        use crate::preview::CaptureRegion;
        let mut o = opts(CaptureTargetType::Screen);
        o.include_system_audio = false;
        o.region = Some(CaptureRegion {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        });
        let joined = build(&o, None).unwrap().join(" ");
        assert!(joined.contains("-offset_x -1920 -offset_y 0 -video_size 1920x1080 -i desktop"));
    }
}
