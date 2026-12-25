//! Pure diagnostic helpers: disk-space severity, CPU percent, secret scanning and log retention.
//! Probes that launch a process live next to the code that already knows that process.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum EnvironmentCheckStatus {
    Ok = 0,
    Warning = 1,
    Missing = 2,
    Error = 3,
}

/// What a check is about. The UI shows `Env.Dep.<variant>`, so renaming a variant needs a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DependencyKind {
    FFmpeg,
    /// macOS: the Screen Recording permission ScreenCaptureKit needs (replaces FFmpeg there).
    ScreenCapture,
    DiskSpace,
    /// The sherpa-onnx shared runtime in `<app>/tools/sherpa-onnx`.
    SherpaRuntime,
    /// The selected local CTC recognition model.
    LocalAsrModel,
    /// Silero VAD. Local and API caption modes both use it to cut speech.
    VadModel,
    /// The speaker-embedding model behind speaker labels.
    SpeakerModel,
    /// The multimodal LLM API used by the LLM API caption mode.
    AsrApi,
    AudioOutputDevice,
    OutputDirectory,
    TranslationApi,
    Sqlite,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyCheck {
    pub kind: DependencyKind,
    pub name: String,
    pub status: EnvironmentCheckStatus,
    pub detected_version: Option<String>,
    pub detail: Option<String>,
    pub message_code: Option<String>,
    pub resolved_path: Option<String>,
    pub is_required: bool,
    pub skipped: bool,
}

impl DependencyCheck {
    pub fn ok(kind: DependencyKind, name: impl Into<String>) -> Self {
        Self {
            kind,
            name: name.into(),
            status: EnvironmentCheckStatus::Ok,
            detected_version: None,
            detail: None,
            message_code: None,
            resolved_path: None,
            is_required: false,
            skipped: false,
        }
    }
}

/// The worst status in the report. A skipped check does not affect it.
pub fn overall_status(checks: &[DependencyCheck]) -> EnvironmentCheckStatus {
    checks
        .iter()
        .filter(|c| !c.skipped)
        .map(|c| c.status)
        .max()
        .unwrap_or(EnvironmentCheckStatus::Ok)
}

pub const BYTES_PER_GB: f64 = 1024.0 * 1024.0 * 1024.0;

pub fn to_gigabytes(bytes: u64) -> f64 {
    bytes as f64 / BYTES_PER_GB
}

pub fn disk_status(free_bytes: u64, minimum_gb: f64) -> EnvironmentCheckStatus {
    if to_gigabytes(free_bytes) < minimum_gb {
        EnvironmentCheckStatus::Warning
    } else {
        EnvironmentCheckStatus::Ok
    }
}

/// Deletes `app-yyyyMMdd.log` files whose date is strictly older than `retention_days`.
/// `today` is `YYYYMMDD`. Returns how many files were removed.
pub fn cleanup_old_logs(directory: &Path, retention_days: i32, today_yyyymmdd: u32) -> usize {
    let retention_days = retention_days.max(1);
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    let cutoff = yyyymmdd_shift(today_yyyymmdd, -(retention_days as i64));
    let mut deleted = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(date) = dated_log(name) else {
            continue;
        };
        if date < cutoff && std::fs::remove_file(entry.path()).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

fn dated_log(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("app-")?.strip_suffix(".log")?;
    if rest.len() != 8 || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// Shifts a `YYYYMMDD` date by `days` using a civil calendar. Invalid dates are returned unchanged.
fn yyyymmdd_shift(date: u32, days: i64) -> u32 {
    let year = (date / 10_000) as i32;
    let month = (date / 100) % 100;
    let day = date % 100;
    let Some(naive) = chrono::NaiveDate::from_ymd_opt(year, month, day) else {
        return date;
    };
    let shifted = naive + chrono::Duration::days(days);
    shifted.format("%Y%m%d").to_string().parse().unwrap_or(date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_thresholds() {
        assert_eq!(
            disk_status((BYTES_PER_GB * 3.0) as u64, 2.0),
            EnvironmentCheckStatus::Ok
        );
        assert_eq!(
            disk_status((BYTES_PER_GB * 1.0) as u64, 2.0),
            EnvironmentCheckStatus::Warning
        );
    }

    #[test]
    fn retention_deletes_only_old_dated_logs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app-20260101.log"), b"old").unwrap();
        std::fs::write(dir.path().join("app-20261211.log"), b"today").unwrap();
        std::fs::write(dir.path().join("notes.log"), b"keep").unwrap();
        let n = cleanup_old_logs(dir.path(), 14, 20261211);
        assert_eq!(n, 1);
        assert!(!dir.path().join("app-20260101.log").exists());
        assert!(dir.path().join("app-20261211.log").exists());
        assert!(dir.path().join("notes.log").exists());
    }

    #[test]
    fn overall_status_is_the_worst_non_skipped_check() {
        let checks = vec![
            DependencyCheck {
                skipped: true,
                status: EnvironmentCheckStatus::Error,
                ..DependencyCheck::ok(DependencyKind::FFmpeg, "FFmpeg")
            },
            DependencyCheck {
                status: EnvironmentCheckStatus::Warning,
                ..DependencyCheck::ok(DependencyKind::DiskSpace, "Disk")
            },
        ];
        assert_eq!(overall_status(&checks), EnvironmentCheckStatus::Warning);
    }
}
