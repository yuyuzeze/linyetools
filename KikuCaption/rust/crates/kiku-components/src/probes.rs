//! Environment facts for the status page and for preflight. A missing tool is a result, not a panic.
//! FFmpeg is located with the same resolver the recorder uses (Windows; macOS records with
//! ScreenCaptureKit and reports the Screen Recording permission instead).

use crate::catalog::{ModelCatalog, ModelCatalogEntry, SILERO_VAD, SPEAKER_CAMPPLUS};
use kiku_core::CaptionMode;
use kiku_core::diagnostics::{
    DependencyCheck, DependencyKind, EnvironmentCheckStatus, disk_status,
};
use kiku_recording::resolve;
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

pub fn classify_tool(
    kind: DependencyKind,
    name: &str,
    path: Option<&Path>,
    run: Option<&ToolRun>,
    marker: &str,
) -> DependencyCheck {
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
        return ToolRun {
            started: false,
            exit_code: -1,
            stdout: String::new(),
        };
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
        Err(_) => {
            return ToolRun {
                started: false,
                exit_code: -1,
                stdout: String::new(),
            };
        }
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
        Some(status) => ToolRun {
            started: true,
            exit_code: status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&bytes).into_owned(),
        },
        None => ToolRun {
            started: true,
            exit_code: -1,
            stdout: String::new(),
        },
    }
}

/// The sherpa-onnx shared libraries the app loads at run time, per platform.
#[cfg(windows)]
pub const SHERPA_RUNTIME_FILES: &[&str] = &["sherpa-onnx-c-api.dll", "onnxruntime.dll"];
#[cfg(target_os = "macos")]
pub const SHERPA_RUNTIME_FILES: &[&str] = &["libsherpa-onnx-c-api.dylib", "libonnxruntime.dylib"];
#[cfg(all(unix, not(target_os = "macos")))]
pub const SHERPA_RUNTIME_FILES: &[&str] = &["libsherpa-onnx-c-api.so", "libonnxruntime.so"];

/// `<base>/tools/sherpa-onnx`.
pub fn sherpa_runtime_dir(base: &Path) -> PathBuf {
    base.join("tools").join("sherpa-onnx")
}

/// The runtime as found on disk. Nothing is loaded: this is a file check only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SherpaRuntimeProbe {
    pub directory: PathBuf,
    /// Required libraries that are absent (empty = complete).
    pub missing: Vec<String>,
    /// From `version.txt` (first line) or a `sherpa-onnx-v<version>…` file name, when present.
    pub version: Option<String>,
}

impl SherpaRuntimeProbe {
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty()
    }
}

pub fn probe_sherpa_runtime(directory: &Path) -> SherpaRuntimeProbe {
    let missing = SHERPA_RUNTIME_FILES
        .iter()
        .filter(|name| !runtime_file_present(directory, name))
        .map(|name| name.to_string())
        .collect();
    SherpaRuntimeProbe {
        directory: directory.to_path_buf(),
        missing,
        version: runtime_version(directory),
    }
}

/// `name` exists in `directory`. On macOS/Linux the prebuilt archives may ship onnxruntime only
/// under a versioned name (`libonnxruntime.1.23.2.dylib`, `libonnxruntime.so.1.23.2`), which the C
/// API library binds to through its rpath, so any `libonnxruntime*` library counts.
fn runtime_file_present(directory: &Path, name: &str) -> bool {
    if directory.join(name).is_file() {
        return true;
    }
    if cfg!(windows) || !name.starts_with("libonnxruntime") {
        return false;
    }
    let suffix = if cfg!(target_os = "macos") { ".dylib" } else { ".so" };
    std::fs::read_dir(directory).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("libonnxruntime") && n.contains(suffix) && e.path().is_file()
        })
    })
}

fn runtime_version(directory: &Path) -> Option<String> {
    if let Ok(text) = std::fs::read_to_string(directory.join("version.txt")) {
        let line = text
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('v');
        if !line.is_empty() {
            return Some(line.to_string());
        }
    }
    std::fs::read_dir(directory)
        .ok()?
        .flatten()
        .find_map(|e| version_from_name(&e.file_name().to_string_lossy()))
}

/// `sherpa-onnx-v2.0.4-win-x64-…` → `2.0.4`.
fn version_from_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix("sherpa-onnx-v")?;
    let version: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let version = version.trim_end_matches('.');
    version.contains('.').then(|| version.to_string())
}

#[derive(Debug, Clone)]
pub struct EnvironmentFacts {
    pub base_dir: PathBuf,
    pub ffmpeg_configured: Option<String>,
    pub output_directory: PathBuf,
    pub database_path: PathBuf,
    pub minimum_free_gb: f64,
    /// Usually [`sherpa_runtime_dir`]`(base_dir)`.
    pub sherpa_runtime_dir: PathBuf,
    /// `<app>/models/sherpa` (see [`crate::model_directory`]).
    pub model_directory: Option<PathBuf>,
    pub caption_mode: CaptionMode,
    /// Catalog id from the user settings (`LocalAsrModel`).
    pub local_asr_model: String,
    pub speaker_labels: bool,
    pub speech_required: bool,
    pub has_output_device: bool,
    /// The user turned translation on. When off, the translation row is omitted.
    pub translation_enabled: bool,
    /// The translation feature's provider and key are configured (independent of the switch).
    pub translation_configured: bool,
    /// LLM API endpoint, model and key are configured (only checked in `LlmApi` mode).
    pub asr_api_ready: bool,
}

pub fn check_environment(facts: &EnvironmentFacts, launch_tools: bool) -> Vec<DependencyCheck> {
    let recorder = if kiku_recording::USES_SYSTEM_RECORDER {
        screen_capture_row(kiku_recording::screen_capture_allowed())
    } else {
        let resolution = resolve::resolve(facts.ffmpeg_configured.as_deref(), &facts.base_dir);
        tool_row(
            DependencyKind::FFmpeg,
            "FFmpeg",
            resolution.ffmpeg.as_deref(),
            launch_tools,
            "ffmpeg version ",
        )
    };
    let mut checks = vec![
        recorder,
        disk_check(&facts.output_directory, facts.minimum_free_gb),
        output_check(&facts.output_directory),
        sqlite_check(&facts.database_path),
    ];
    checks.extend(speech_checks(facts));
    checks.push(DependencyCheck {
        kind: DependencyKind::AudioOutputDevice,
        name: "WASAPI".into(),
        status: if facts.has_output_device {
            EnvironmentCheckStatus::Ok
        } else {
            EnvironmentCheckStatus::Missing
        },
        is_required: true,
        message_code: Some(
            if facts.has_output_device {
                "EnvMsg.Audio.Ok"
            } else {
                "EnvMsg.Audio.Missing"
            }
            .into(),
        ),
        ..DependencyCheck::ok(DependencyKind::AudioOutputDevice, "WASAPI")
    });
    if facts.translation_enabled {
        checks.push(DependencyCheck {
            kind: DependencyKind::TranslationApi,
            name: "Translation".into(),
            status: if facts.translation_configured {
                EnvironmentCheckStatus::Ok
            } else {
                EnvironmentCheckStatus::Warning
            },
            is_required: false,
            message_code: Some(
                if facts.translation_configured {
                    "EnvMsg.Translation.Ok"
                } else {
                    "EnvMsg.Translation.Unavailable"
                }
                .into(),
            ),
            ..DependencyCheck::ok(DependencyKind::TranslationApi, "Translation")
        });
    }
    // Rows that do not apply to the current mode are not shown.
    checks.retain(|c| !c.skipped);
    checks
}

/// Runtime, recognition model / VAD / API for the caption mode, and the optional speaker model.
fn speech_checks(facts: &EnvironmentFacts) -> Vec<DependencyCheck> {
    let speech = facts.speech_required;
    let catalog = ModelCatalog::new(facts.model_directory.clone());
    let local = facts.caption_mode == CaptionMode::LocalCtc;
    let mut checks = vec![runtime_check(
        &probe_sherpa_runtime(&facts.sherpa_runtime_dir),
        speech,
    )];
    checks.push(match ModelCatalog::find(&facts.local_asr_model) {
        Some(entry) => model_check(
            DependencyKind::LocalAsrModel,
            &catalog,
            &entry,
            speech && local,
            true,
            "EnvMsg.LocalModel",
        ),
        None if speech && local => DependencyCheck {
            status: EnvironmentCheckStatus::Error,
            is_required: true,
            detail: Some(facts.local_asr_model.clone()),
            message_code: Some("EnvMsg.LocalModel.Unknown".into()),
            ..DependencyCheck::ok(DependencyKind::LocalAsrModel, "LocalAsrModel")
        },
        None => skipped(DependencyKind::LocalAsrModel, "LocalAsrModel"),
    });
    let vad = ModelCatalog::find(SILERO_VAD).expect("the catalog has the VAD");
    checks.push(model_check(
        DependencyKind::VadModel,
        &catalog,
        &vad,
        speech,
        true,
        "EnvMsg.Vad",
    ));
    checks.push(if speech && !local {
        DependencyCheck {
            status: if facts.asr_api_ready {
                EnvironmentCheckStatus::Ok
            } else {
                EnvironmentCheckStatus::Missing
            },
            is_required: true,
            message_code: Some(
                if facts.asr_api_ready {
                    "EnvMsg.AsrApi.Ok"
                } else {
                    "EnvMsg.AsrApi.Missing"
                }
                .into(),
            ),
            ..DependencyCheck::ok(DependencyKind::AsrApi, "AsrApi")
        }
    } else {
        skipped(DependencyKind::AsrApi, "AsrApi")
    });
    let speaker = ModelCatalog::find(SPEAKER_CAMPPLUS).expect("the catalog has the speaker model");
    checks.push(model_check(
        DependencyKind::SpeakerModel,
        &catalog,
        &speaker,
        speech && facts.speaker_labels,
        false,
        "EnvMsg.Speaker",
    ));
    checks
}

fn runtime_check(probe: &SherpaRuntimeProbe, required: bool) -> DependencyCheck {
    let name = "sherpa-onnx";
    if !required {
        return skipped(DependencyKind::SherpaRuntime, name);
    }
    let complete = probe.is_complete();
    DependencyCheck {
        status: if complete {
            EnvironmentCheckStatus::Ok
        } else {
            EnvironmentCheckStatus::Missing
        },
        detected_version: probe.version.clone(),
        detail: (!complete).then(|| probe.missing.join(", ")),
        resolved_path: Some(probe.directory.display().to_string()),
        is_required: true,
        message_code: Some(
            if complete {
                "EnvMsg.Sherpa.Ok"
            } else {
                "EnvMsg.Sherpa.Missing"
            }
            .into(),
        ),
        ..DependencyCheck::ok(DependencyKind::SherpaRuntime, name)
    }
}

/// A catalog component: `<prefix>.Ok` / `<prefix>.Missing`. A missing optional component is a
/// warning; one that is not needed in the current mode is skipped.
fn model_check(
    kind: DependencyKind,
    catalog: &ModelCatalog,
    entry: &ModelCatalogEntry,
    needed: bool,
    required: bool,
    prefix: &str,
) -> DependencyCheck {
    if !needed {
        return skipped(kind, &entry.component_id);
    }
    let base = DependencyCheck {
        is_required: required,
        detail: Some(entry.component_id.clone()),
        ..DependencyCheck::ok(kind, &entry.component_id)
    };
    match catalog.installed_files(entry) {
        Some(_) => DependencyCheck {
            resolved_path: catalog.install_dir(entry).map(|p| p.display().to_string()),
            message_code: Some(format!("{prefix}.Ok")),
            ..base
        },
        None => DependencyCheck {
            status: if required {
                EnvironmentCheckStatus::Missing
            } else {
                EnvironmentCheckStatus::Warning
            },
            message_code: Some(format!("{prefix}.Missing")),
            ..base
        },
    }
}

fn skipped(kind: DependencyKind, name: &str) -> DependencyCheck {
    DependencyCheck {
        skipped: true,
        message_code: Some("EnvMsg.Skipped.NotNeeded".into()),
        ..DependencyCheck::ok(kind, name)
    }
}

fn tool_row(
    kind: DependencyKind,
    name: &str,
    path: Option<&Path>,
    launch: bool,
    marker: &str,
) -> DependencyCheck {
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

/// macOS records with ScreenCaptureKit (no FFmpeg): the row is the Screen Recording permission.
/// Missing permission is a warning, like a missing FFmpeg on Windows (captions still work).
fn screen_capture_row(allowed: bool) -> DependencyCheck {
    DependencyCheck {
        status: if allowed {
            EnvironmentCheckStatus::Ok
        } else {
            EnvironmentCheckStatus::Warning
        },
        detected_version: Some("ScreenCaptureKit".into()),
        message_code: Some(
            if allowed {
                "EnvMsg.ScreenCapture.Ok"
            } else {
                "EnvMsg.ScreenCapture.Denied"
            }
            .into(),
        ),
        ..DependencyCheck::ok(DependencyKind::ScreenCapture, "ScreenCapture")
    }
}

fn disk_check(path: &Path, minimum_gb: f64) -> DependencyCheck {
    let free = kiku_storage::free_bytes(path);
    let status = disk_status(free, minimum_gb);
    DependencyCheck {
        kind: DependencyKind::DiskSpace,
        name: "Disk".into(),
        status,
        detail: Some(format!(
            "{:.1} GB",
            kiku_core::diagnostics::to_gigabytes(free)
        )),
        message_code: Some(
            if status == EnvironmentCheckStatus::Ok {
                "EnvMsg.Disk.Ok"
            } else {
                "EnvMsg.Disk.Low"
            }
            .into(),
        ),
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
        status: if writable {
            EnvironmentCheckStatus::Ok
        } else {
            EnvironmentCheckStatus::Error
        },
        resolved_path: Some(dir.display().to_string()),
        is_required: true,
        message_code: Some(
            if writable {
                "EnvMsg.Output.Ok"
            } else {
                "EnvMsg.Output.NotWritable"
            }
            .into(),
        ),
        ..DependencyCheck::ok(DependencyKind::OutputDirectory, "Output")
    }
}

fn sqlite_check(path: &Path) -> DependencyCheck {
    let ok = kiku_storage::TranscriptStore::new(path)
        .initialize()
        .is_ok();
    DependencyCheck {
        kind: DependencyKind::Sqlite,
        name: "SQLite".into(),
        status: if ok {
            EnvironmentCheckStatus::Ok
        } else {
            EnvironmentCheckStatus::Error
        },
        resolved_path: Some(path.display().to_string()),
        is_required: true,
        message_code: Some(
            if ok {
                "EnvMsg.Sqlite.Ok"
            } else {
                "EnvMsg.Sqlite.Failed"
            }
            .into(),
        ),
        ..DependencyCheck::ok(DependencyKind::Sqlite, "SQLite")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_missing_tool() {
        assert_eq!(
            version_token("ffmpeg version n7.1 shared", "ffmpeg version ").as_deref(),
            Some("n7.1")
        );
        let missing = classify_tool(
            DependencyKind::FFmpeg,
            "FFmpeg",
            None,
            None,
            "ffmpeg version ",
        );
        assert_eq!(missing.status, EnvironmentCheckStatus::Missing);
        assert!(!missing.is_required);
        let broken = classify_tool(
            DependencyKind::FFmpeg,
            "FFmpeg",
            Some(Path::new("ffmpeg.exe")),
            Some(&ToolRun {
                started: false,
                exit_code: -1,
                stdout: String::new(),
            }),
            "ffmpeg version ",
        );
        assert_eq!(broken.status, EnvironmentCheckStatus::Error);
        let ok = classify_tool(
            DependencyKind::FFmpeg,
            "FFmpeg",
            Some(Path::new("ffmpeg.exe")),
            Some(&ToolRun {
                started: true,
                exit_code: 0,
                stdout: "ffmpeg version n7.1".into(),
            }),
            "ffmpeg version ",
        );
        assert_eq!(ok.detected_version.as_deref(), Some("n7.1"));
    }

    fn facts(dir: &Path) -> EnvironmentFacts {
        EnvironmentFacts {
            base_dir: dir.to_path_buf(),
            ffmpeg_configured: None,
            output_directory: dir.join("out"),
            database_path: dir.join("kikucaption.db"),
            minimum_free_gb: 0.0,
            sherpa_runtime_dir: sherpa_runtime_dir(dir),
            model_directory: Some(crate::model_directory(dir, None)),
            caption_mode: CaptionMode::LocalCtc,
            local_asr_model: crate::PARAKEET_JA.into(),
            speaker_labels: true,
            speech_required: true,
            has_output_device: true,
            translation_enabled: false,
            translation_configured: false,
            asr_api_ready: false,
        }
    }

    fn find(checks: &[DependencyCheck], kind: DependencyKind) -> &DependencyCheck {
        checks.iter().find(|c| c.kind == kind).unwrap()
    }

    fn install_vad(dir: &Path) {
        let models = crate::model_directory(dir, None);
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(models.join("silero_vad.onnx"), b"vad").unwrap();
    }

    #[test]
    fn screen_capture_row_reports_the_permission() {
        let ok = screen_capture_row(true);
        assert_eq!((ok.kind, ok.status), (DependencyKind::ScreenCapture, EnvironmentCheckStatus::Ok));
        assert_eq!(ok.message_code.as_deref(), Some("EnvMsg.ScreenCapture.Ok"));
        let denied = screen_capture_row(false);
        assert_eq!(denied.status, EnvironmentCheckStatus::Warning);
        assert!(!denied.is_required);
        assert_eq!(denied.message_code.as_deref(), Some("EnvMsg.ScreenCapture.Denied"));
    }

    #[test]
    fn the_recorder_row_matches_the_platform() {
        let dir = tempfile::tempdir().unwrap();
        let checks = check_environment(&facts(dir.path()), false);
        let has = |kind| checks.iter().any(|c: &DependencyCheck| c.kind == kind);
        if cfg!(target_os = "macos") {
            assert!(has(DependencyKind::ScreenCapture) && !has(DependencyKind::FFmpeg));
        } else {
            assert!(has(DependencyKind::FFmpeg) && !has(DependencyKind::ScreenCapture));
        }
    }

    #[test]
    fn recording_only_skips_speech_and_sqlite_opens() {
        let dir = tempfile::tempdir().unwrap();
        let facts = EnvironmentFacts {
            speech_required: false,
            ..facts(dir.path())
        };
        let checks = check_environment(&facts, false);
        for kind in [
            DependencyKind::SherpaRuntime,
            DependencyKind::LocalAsrModel,
            DependencyKind::VadModel,
            DependencyKind::AsrApi,
            DependencyKind::SpeakerModel,
            DependencyKind::TranslationApi,
        ] {
            assert!(checks.iter().all(|c| c.kind != kind), "{kind:?}");
        }
        assert_eq!(
            find(&checks, DependencyKind::Sqlite).status,
            EnvironmentCheckStatus::Ok
        );
        assert!(facts.database_path.is_file());
    }

    #[test]
    fn local_mode_requires_runtime_model_and_vad_and_warns_for_the_speaker_model() {
        let dir = tempfile::tempdir().unwrap();
        let checks = check_environment(&facts(dir.path()), false);
        let runtime = find(&checks, DependencyKind::SherpaRuntime);
        assert_eq!(runtime.status, EnvironmentCheckStatus::Missing);
        assert!(runtime.is_required);
        assert_eq!(
            find(&checks, DependencyKind::LocalAsrModel)
                .message_code
                .as_deref(),
            Some("EnvMsg.LocalModel.Missing")
        );
        let vad = find(&checks, DependencyKind::VadModel);
        assert_eq!(
            (vad.status, vad.is_required, vad.skipped),
            (EnvironmentCheckStatus::Missing, true, false)
        );
        assert!(checks.iter().all(|c| c.kind != DependencyKind::AsrApi));
        let speaker = find(&checks, DependencyKind::SpeakerModel);
        assert_eq!(
            (speaker.status, speaker.is_required),
            (EnvironmentCheckStatus::Warning, false)
        );

        let no_labels = EnvironmentFacts {
            speaker_labels: false,
            ..facts(dir.path())
        };
        assert!(
            check_environment(&no_labels, false)
                .iter()
                .all(|c| c.kind != DependencyKind::SpeakerModel)
        );
        let unknown = EnvironmentFacts {
            local_asr_model: "whisper-small".into(),
            ..facts(dir.path())
        };
        let row = check_environment(&unknown, false)
            .into_iter()
            .find(|c| c.kind == DependencyKind::LocalAsrModel)
            .unwrap();
        assert_eq!(
            (row.status, row.message_code.as_deref()),
            (
                EnvironmentCheckStatus::Error,
                Some("EnvMsg.LocalModel.Unknown")
            )
        );
    }

    #[test]
    fn api_mode_requires_vad_and_api_but_not_the_local_model() {
        let dir = tempfile::tempdir().unwrap();
        install_vad(dir.path());
        let api = EnvironmentFacts {
            caption_mode: CaptionMode::LlmApi,
            asr_api_ready: true,
            ..facts(dir.path())
        };
        let checks = check_environment(&api, false);
        assert!(
            checks
                .iter()
                .all(|c| c.kind != DependencyKind::LocalAsrModel)
        );
        let vad = find(&checks, DependencyKind::VadModel);
        assert_eq!(
            (vad.status, vad.message_code.as_deref()),
            (EnvironmentCheckStatus::Ok, Some("EnvMsg.Vad.Ok"))
        );
        assert_eq!(
            find(&checks, DependencyKind::AsrApi).status,
            EnvironmentCheckStatus::Ok
        );
        let not_ready = EnvironmentFacts {
            asr_api_ready: false,
            ..api
        };
        assert_eq!(
            find(
                &check_environment(&not_ready, false),
                DependencyKind::AsrApi
            )
            .status,
            EnvironmentCheckStatus::Missing
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_versioned_onnxruntime_dylib_counts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("libsherpa-onnx-c-api.dylib"), b"lib").unwrap();
        assert_eq!(probe_sherpa_runtime(dir.path()).missing, ["libonnxruntime.dylib"]);
        std::fs::write(dir.path().join("libonnxruntime.1.23.2.dylib"), b"lib").unwrap();
        assert!(probe_sherpa_runtime(dir.path()).is_complete());
    }

    #[test]
    fn runtime_probe_checks_files_and_reads_a_version() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = sherpa_runtime_dir(dir.path());
        std::fs::create_dir_all(&runtime).unwrap();
        assert_eq!(
            probe_sherpa_runtime(&runtime).missing.len(),
            SHERPA_RUNTIME_FILES.len()
        );
        for name in SHERPA_RUNTIME_FILES {
            std::fs::write(runtime.join(name), b"lib").unwrap();
        }
        let probe = probe_sherpa_runtime(&runtime);
        assert!(probe.is_complete());
        assert_eq!(probe.version, None);
        std::fs::write(runtime.join("sherpa-onnx-v2.0.4-win-x64.txt"), b"").unwrap();
        assert_eq!(
            probe_sherpa_runtime(&runtime).version.as_deref(),
            Some("2.0.4")
        );
        std::fs::write(runtime.join("version.txt"), "v2.0.5\n").unwrap();
        assert_eq!(
            probe_sherpa_runtime(&runtime).version.as_deref(),
            Some("2.0.5")
        );
        let check = find(
            &check_environment(&facts(dir.path()), false),
            DependencyKind::SherpaRuntime,
        )
        .clone();
        assert_eq!(
            (check.status, check.detected_version.as_deref()),
            (EnvironmentCheckStatus::Ok, Some("2.0.5"))
        );
        assert_eq!(version_from_name("sherpa-onnx-c-api.dll"), None);
    }

    #[test]
    fn translation_row_only_when_the_switch_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let off = check_environment(&facts(dir.path()), false);
        assert!(off.iter().all(|c| c.kind != DependencyKind::TranslationApi));
        let enabled = EnvironmentFacts {
            translation_enabled: true,
            ..facts(dir.path())
        };
        let missing_checks = check_environment(&enabled, false);
        let missing = find(&missing_checks, DependencyKind::TranslationApi);
        assert_eq!(
            (missing.status, missing.message_code.as_deref()),
            (
                EnvironmentCheckStatus::Warning,
                Some("EnvMsg.Translation.Unavailable")
            )
        );
        let ready = EnvironmentFacts {
            translation_configured: true,
            ..enabled
        };
        let ready_checks = check_environment(&ready, false);
        assert_eq!(
            find(&ready_checks, DependencyKind::TranslationApi).status,
            EnvironmentCheckStatus::Ok
        );
    }
}
