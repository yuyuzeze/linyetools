//! Pure diagnostic helpers: disk-space severity, CPU percent, secret scanning and log retention.
//! Probes that launch a process live next to the code that already knows that process.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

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
    FFprobe,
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

/// 100 × cpuDelta / (elapsed × logical cores), clamped to 0..=100.
pub fn cpu_percent(cpu_delta: Duration, elapsed: Duration, logical_cores: i32) -> f64 {
    if elapsed.is_zero() || logical_cores <= 0 {
        return 0.0;
    }
    let pct = 100.0 * cpu_delta.as_secs_f64() / (elapsed.as_secs_f64() * f64::from(logical_cores));
    pct.clamp(0.0, 100.0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFinding {
    pub file: String,
    pub line: usize,
    pub pattern: &'static str,
}

/// Likely secret *values*. Bare header names (`Authorization`, `api-key`) are not findings.
pub fn scan_text(file: &str, content: &str) -> Vec<ScanFinding> {
    let mut findings = Vec::new();
    for (index, line) in content.split('\n').enumerate() {
        if has_bearer_token(line) {
            findings.push(ScanFinding {
                file: file.into(),
                line: index + 1,
                pattern: "bearer-token",
            });
        }
        if has_api_key_assignment(line) {
            findings.push(ScanFinding {
                file: file.into(),
                line: index + 1,
                pattern: "api-key-assignment",
            });
        }
        if has_openai_key(line) {
            findings.push(ScanFinding {
                file: file.into(),
                line: index + 1,
                pattern: "openai-style-key",
            });
        }
    }
    findings
}

fn has_bearer_token(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let Some(at) = lower.find("authorization") else {
        return false;
    };
    let rest = lower[at + "authorization".len()..].trim_start();
    let Some(rest) = rest.strip_prefix([':', '=']).map(str::trim_start) else {
        return false;
    };
    let Some(token) = rest.strip_prefix("bearer").map(str::trim_start) else {
        return false;
    };
    token
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(12)
        .count()
        >= 12
}

fn has_api_key_assignment(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let Some(at) = find_api_key_word(&lower) else {
        return false;
    };
    let mut rest = lower[at..].trim_start_matches(['"', '\'']).trim_start();
    rest = rest
        .strip_prefix([':', '='])
        .map(str::trim_start)
        .unwrap_or("");
    rest = rest.trim_start_matches(['"', '\'']);
    rest.chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .take(16)
        .count()
        >= 16
}

fn find_api_key_word(lower: &str) -> Option<usize> {
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if lower[i..].starts_with("api") {
            let after = i + 3;
            let word_end =
                if lower[after..].starts_with("-key") || lower[after..].starts_with("_key") {
                    after + 4
                } else if lower[after..].starts_with("key") {
                    after + 3
                } else {
                    i += 1;
                    continue;
                };
            let boundary_before = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let boundary_after =
                word_end >= bytes.len() || !bytes[word_end].is_ascii_alphanumeric();
            if boundary_before && boundary_after {
                return Some(word_end);
            }
        }
        i += 1;
    }
    None
}

fn has_openai_key(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while let Some(rel) = line[i..].find("sk-") {
        let at = i + rel;
        let boundary = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        if boundary {
            let token = &line[at + 3..];
            let len = token
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .count();
            let end = at + 3 + len;
            let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if len >= 16 && after_ok {
                return true;
            }
        }
        i = at + 3;
    }
    false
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
    fn disk_and_cpu_thresholds() {
        assert_eq!(
            disk_status((BYTES_PER_GB * 3.0) as u64, 2.0),
            EnvironmentCheckStatus::Ok
        );
        assert_eq!(
            disk_status((BYTES_PER_GB * 1.0) as u64, 2.0),
            EnvironmentCheckStatus::Warning
        );
        assert_eq!(
            cpu_percent(Duration::from_millis(500), Duration::from_secs(1), 4),
            12.5
        );
        assert_eq!(
            cpu_percent(Duration::from_secs(10), Duration::from_secs(1), 1),
            100.0
        );
        assert_eq!(cpu_percent(Duration::from_secs(1), Duration::ZERO, 4), 0.0);
    }

    #[test]
    fn scanner_ignores_header_names_and_catches_values() {
        let text = "Authorization: Bearer\napi-key header\nAuthorization: Bearer abcdefghijkl\nsk-abcdefghijklmnopqrst";
        let found = scan_text("appsettings.json", text);
        assert!(
            found
                .iter()
                .any(|f| f.pattern == "bearer-token" && f.line == 3)
        );
        assert!(found.iter().any(|f| f.pattern == "openai-style-key"));
        assert!(!found.iter().any(|f| f.line == 1 || f.line == 2));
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
