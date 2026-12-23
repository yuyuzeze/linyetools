//! The single place that locates FFmpeg, so the environment check, the preflight and
//! the recorder can never disagree. Order: the configured path, `tools/ffmpeg` found by walking up
//! from the base directory (published app, then the repository), then PATH. Never runs anything.

use std::path::{Path, PathBuf};

pub const FFMPEG_EXE: &str = "ffmpeg.exe";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FFmpegResolution {
    pub ffmpeg: Option<PathBuf>,
}

pub fn resolve(configured_ffmpeg: Option<&str>, base_dir: &Path) -> FFmpegResolution {
    FFmpegResolution { ffmpeg: locate(FFMPEG_EXE, configured_ffmpeg, base_dir) }
}

fn locate(file: &str, configured: Option<&str>, base_dir: &Path) -> Option<PathBuf> {
    if let Some(c) = configured.map(str::trim).filter(|c| !c.is_empty()) {
        let p = Path::new(c);
        if p.is_file() {
            return Some(std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()));
        }
    }
    let mut dir = Some(base_dir);
    while let Some(d) = dir {
        let candidate = d.join("tools").join("ffmpeg").join(file);
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = d.parent();
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|seg| seg.join(file)).find(|c| c.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_up_to_tools_ffmpeg() {
        let root = tempfile::tempdir().unwrap();
        let tools = root.path().join("tools").join("ffmpeg");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(tools.join(FFMPEG_EXE), b"").unwrap();
        let deep = root.path().join("a").join("b");
        std::fs::create_dir_all(&deep).unwrap();

        let r = resolve(None, &deep);
        assert_eq!(r.ffmpeg.as_deref(), Some(tools.join(FFMPEG_EXE).as_path()));
    }

    #[test]
    fn configured_path_wins() {
        let root = tempfile::tempdir().unwrap();
        let custom = root.path().join("my ffmpeg");
        std::fs::create_dir_all(&custom).unwrap();
        let exe = custom.join(FFMPEG_EXE);
        std::fs::write(&exe, b"").unwrap();
        let r = resolve(Some(exe.to_str().unwrap()), root.path());
        assert_eq!(r.ffmpeg.as_deref(), Some(exe.as_path()));
    }
}
