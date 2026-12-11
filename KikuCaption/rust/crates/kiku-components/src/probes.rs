//! Environment facts for the status page and for preflight. A missing tool is a result, not a panic.
//! FFmpeg is located with the same resolver the recorder uses.

use kiku_core::diagnostics::{disk_status, DependencyCheck, DependencyKind, EnvironmentCheckStatus};
use kiku_recording::resolve;
use kiku_speech::whisper;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRun {
    pub started: bool,
    pub exit_code: i32,
    pub stdout: String,
}

pub fn version_token(text: &str, marker: &str) -> Option<String> {
    let at = text.find(marker)?;
    let token = text[at + marker.len()..].split_whitespace().next()?;
    (!token.is_empty()).then(|| token.to_string())
}

pub fn classify_tool(kind: DependencyKind, name: &str, path: Option<&Path>, run: Option<&ToolRun>, marker: &str) -> DependencyCheck {
    let Some(path) = path else {
        return DependencyCheck {
            kind,
            name: name.into(),
            status: EnvironmentCheckStatus::Missing,
            message_code: Some(format!("EnvMsg.{name}.Missing")),
            ..DependencyCheck::ok(kind, name)
        };
    };
    let resolved = Some(path.display().to_string());
    match run {
        Some(run) if run.started && run.exit_code == 0 => {
            let version = version_token(&run.stdout, marker);
            DependencyCheck {
                kind,
                name: name.into(),
                status: EnvironmentCheckStatus::Ok,
                detected_version: version.clone().or_else(|| Some(name.into())),
                message_code: Some(format!("EnvMsg.{name}.Ok")),
                resolved_path: resolved,
                ..DependencyCheck::ok(kind, name)
            }
        }
        _ => DependencyCheck {
            kind,
            name: name.into(),
            status: EnvironmentCheckStatus::Error,
            message_code: Some(format!("EnvMsg.{name}.NotRunnable")),
            resolved_path: resolved,
            ..DependencyCheck::ok(kind, name)
        },
    }
}

/// `-version`, bounded by `timeout`. A missing file is not launched.
pub fn run_version(exe: &Path, timeout: Duration) -> ToolRun {
    if !exe.is_file() {
        return ToolRun { started: false, exit_code: -1, stdout: String::new() };
    }
    // Hidden: the app is a GUI process, so a console child would flash a window.
    let mut child = match kiku_recording::process::hidden(exe)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return ToolRun { started: false, exit_code: -1, stdout: String::new() },
    };
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout.as_mut() {
            use std::io::Read;
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    let bytes = reader.join().unwrap_or_default();
    match status {
        Some(status) => ToolRun { started: true, exit_code: status.code().unwrap_or(-1), stdout: String::from_utf8_lossy(&bytes).into_owned() },
        None => ToolRun { started: true, exit_code: -1, stdout: String::new() },
    }
}

#[derive(Debug, Clone)]
pub struct EnvironmentFacts {
    pub base_dir: PathBuf,
    pub ffmpeg_configured: Option<String>,
    pub output_directory: PathBuf,
    pub database_path: PathBuf,
    pub minimum_free_gb: f64,
    pub worker: Option<PathBuf>,
    pub model_directory: Option<PathBuf>,
    pub speech_required: bool,
    pub has_output_device: bool,
    pub translation_ready: bool,
}

pub fn check_environment(facts: &EnvironmentFacts, launch_tools: bool) -> Vec<DependencyCheck> {
    let resolution = resolve::resolve(facts.ffmpeg_configured.as_deref(), &facts.base_dir);
    let ffmpeg = tool_row(DependencyKind::FFmpeg, "FFmpeg", resolution.ffmpeg.as_deref(), launch_tools, "ffmpeg version ");
    let ffprobe = tool_row(DependencyKind::FFprobe, "FFprobe", resolution.ffprobe.as_deref(), launch_tools, "ffprobe version ");
    let checks = vec![
        DependencyCheck {
            kind: DependencyKind::DotNetRuntime,
            name: "Runtime".into(),
            status: EnvironmentCheckStatus::Ok,
            detected_version: Some(env!("CARGO_PKG_VERSION").into()),
            message_code: Some("EnvMsg.Runtime.Ok".into()),
            ..DependencyCheck::ok(DependencyKind::DotNetRuntime, "Runtime")
        },
        ffmpeg,
        ffprobe,
        disk_check(&facts.output_directory, facts.minimum_free_gb),
        output_check(&facts.output_directory),
        sqlite_check(&facts.database_path),
        presence(DependencyKind::WhisperWorker, "kiku-worker", facts.worker.as_deref(), facts.speech_required, "EnvMsg.Worker"),
        presence(DependencyKind::WhisperModel, "Whisper small", whisper::resolve_model(facts.model_directory.as_deref(), "small").as_deref(), facts.speech_required, "EnvMsg.Model"),
        DependencyCheck {
            kind: DependencyKind::AudioOutputDevice,
            name: "WASAPI".into(),
            status: if facts.has_output_device { EnvironmentCheckStatus::Ok } else { EnvironmentCheckStatus::Missing },
            is_required: true,
            message_code: Some(if facts.has_output_device { "EnvMsg.Audio.Ok" } else { "EnvMsg.Audio.Missing" }.into()),
            ..DependencyCheck::ok(DependencyKind::AudioOutputDevice, "WASAPI")
        },
        DependencyCheck {
            kind: DependencyKind::TranslationApi,
            name: "Translation".into(),
            status: if facts.translation_ready { EnvironmentCheckStatus::Ok } else { EnvironmentCheckStatus::Warning },
            is_required: false,
            message_code: Some(if facts.translation_ready { "EnvMsg.Translation.Ok" } else { "EnvMsg.Translation.Unavailable" }.into()),
            ..DependencyCheck::ok(DependencyKind::TranslationApi, "Translation")
        },
    ];
    checks
}

fn tool_row(kind: DependencyKind, name: &str, path: Option<&Path>, launch: bool, marker: &str) -> DependencyCheck {
    match path {
        None => classify_tool(kind, name, None, None, marker),
        Some(path) if !launch => DependencyCheck {
            kind,
            name: name.into(),
            status: EnvironmentCheckStatus::Ok,
            resolved_path: Some(path.display().to_string()),
            message_code: Some(format!("EnvMsg.{name}.Present")),
            ..DependencyCheck::ok(kind, name)
        },
        Some(path) => {
            let run = run_version(path, Duration::from_secs(10));
            classify_tool(kind, name, Some(path), Some(&run), marker)
        }
    }
}

fn disk_check(path: &Path, minimum_gb: f64) -> DependencyCheck {
    let free = kiku_storage::free_bytes(path);
    let status = disk_status(free, minimum_gb);
    DependencyCheck {
        kind: DependencyKind::DiskSpace,
        name: "Disk".into(),
        status,
        detail: Some(format!("{:.1} GB", kiku_core::diagnostics::to_gigabytes(free))),
        message_code: Some(if status == EnvironmentCheckStatus::Ok { "EnvMsg.Disk.Ok" } else { "EnvMsg.Disk.Low" }.into()),
        is_required: true,
        ..DependencyCheck::ok(DependencyKind::DiskSpace, "Disk")
    }
}

fn output_check(dir: &Path) -> DependencyCheck {
    let writable = std::fs::create_dir_all(dir)
        .and_then(|_| {
            let probe = dir.join(".kiku-write-probe");
            std::fs::write(&probe, b"ok")?;
            let _ = std::fs::remove_file(probe);
            Ok(())
        })
        .is_ok();
    DependencyCheck {
        kind: DependencyKind::OutputDirectory,
        name: "Output".into(),
        status: if writable { EnvironmentCheckStatus::Ok } else { EnvironmentCheckStatus::Error },
        resolved_path: Some(dir.display().to_string()),
        is_required: true,
        message_code: Some(if writable { "EnvMsg.Output.Ok" } else { "EnvMsg.Output.NotWritable" }.into()),
        ..DependencyCheck::ok(DependencyKind::OutputDirectory, "Output")
    }
}

fn sqlite_check(path: &Path) -> DependencyCheck {
    let ok = kiku_storage::TranscriptStore::new(path).initialize().is_ok();
    DependencyCheck {
        kind: DependencyKind::Sqlite,
        name: "SQLite".into(),
        status: if ok { EnvironmentCheckStatus::Ok } else { EnvironmentCheckStatus::Error },
        resolved_path: Some(path.display().to_string()),
        is_required: true,
        message_code: Some(if ok { "EnvMsg.Sqlite.Ok" } else { "EnvMsg.Sqlite.Failed" }.into()),
        ..DependencyCheck::ok(DependencyKind::Sqlite, "SQLite")
    }
}

fn presence(kind: DependencyKind, name: &str, path: Option<&Path>, required: bool, code_prefix: &str) -> DependencyCheck {
    if !required {
        return DependencyCheck {
            kind,
            name: name.into(),
            status: EnvironmentCheckStatus::Ok,
            skipped: true,
            message_code: Some("EnvMsg.Skipped.RecordingMode".into()),
            ..DependencyCheck::ok(kind, name)
        };
    }
    match path.filter(|p| p.exists()) {
        Some(path) => DependencyCheck {
            kind,
            name: name.into(),
            status: EnvironmentCheckStatus::Ok,
            resolved_path: Some(path.display().to_string()),
            is_required: true,
            message_code: Some(format!("{code_prefix}.Ok")),
            ..DependencyCheck::ok(kind, name)
        },
        None => DependencyCheck {
            kind,
            name: name.into(),
            status: EnvironmentCheckStatus::Missing,
            is_required: true,
            message_code: Some(format!("{code_prefix}.Missing")),
            ..DependencyCheck::ok(kind, name)
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_missing_tool() {
        assert_eq!(version_token("ffmpeg version n7.1 shared", "ffmpeg version ").as_deref(), Some("n7.1"));
        let missing = classify_tool(DependencyKind::FFmpeg, "FFmpeg", None, None, "ffmpeg version ");
        assert_eq!(missing.status, EnvironmentCheckStatus::Missing);
        assert!(!missing.is_required);
        let broken = classify_tool(
            DependencyKind::FFmpeg,
            "FFmpeg",
            Some(Path::new("ffmpeg.exe")),
            Some(&ToolRun { started: false, exit_code: -1, stdout: String::new() }),
            "ffmpeg version ",
        );
        assert_eq!(broken.status, EnvironmentCheckStatus::Error);
        let ok = classify_tool(
            DependencyKind::FFmpeg,
            "FFmpeg",
            Some(Path::new("ffmpeg.exe")),
            Some(&ToolRun { started: true, exit_code: 0, stdout: "ffmpeg version n7.1".into() }),
            "ffmpeg version ",
        );
        assert_eq!(ok.detected_version.as_deref(), Some("n7.1"));
    }

    #[test]
    fn recording_only_skips_the_worker_and_sqlite_opens() {
        let dir = tempfile::tempdir().unwrap();
        let facts = EnvironmentFacts {
            base_dir: dir.path().to_path_buf(),
            ffmpeg_configured: None,
            output_directory: dir.path().join("out"),
            database_path: dir.path().join("kikucaption.db"),
            minimum_free_gb: 0.0,
            worker: None,
            model_directory: None,
            speech_required: false,
            has_output_device: true,
            translation_ready: false,
        };
        let checks = check_environment(&facts, false);
        let worker = checks.iter().find(|c| c.kind == DependencyKind::WhisperWorker).unwrap();
        assert!(worker.skipped);
        let sqlite = checks.iter().find(|c| c.name == "SQLite").unwrap();
        assert_eq!(sqlite.status, EnvironmentCheckStatus::Ok);
        assert!(facts.database_path.is_file());
    }
}
