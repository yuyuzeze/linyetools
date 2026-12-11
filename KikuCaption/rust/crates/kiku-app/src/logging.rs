//! Daily `logs/app-YYYYMMDD.log` plus the same retention rule as the .NET app: only those dated
//! files are deleted, never meetings or databases.

use kiku_core::diagnostics::cleanup_old_logs;
use std::fs::OpenOptions;
use std::path::PathBuf;

pub fn init(base: &std::path::Path, retention_days: i32) -> PathBuf {
    let dir = base.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let today = chrono_today();
    let removed = cleanup_old_logs(&dir, retention_days, today);
    if removed > 0 {
        eprintln!("removed {removed} expired log file(s)");
    }
    let path = dir.join(format!("app-{today}.log"));
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(file)
            .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
            .try_init();
    }
    path
}

fn chrono_today() -> u32 {
    kiku_core::time::now_local().format("%Y%m%d").to_string().parse().unwrap_or(0)
}
