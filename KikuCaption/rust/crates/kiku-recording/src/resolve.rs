//! The single place that locates the FFmpeg tool pair, so the environment check, the preflight and
//! the recorder can never disagree. Order: the configured path, `tools/ffmpeg` found by walking up
//! from the base directory (published app, then the repository), then PATH. Never runs anything.

use std::path::{Path, PathBuf};

pub const FFMPEG_EXE: &str = "ffmpeg.exe";
pub const FFPROBE_EXE: &str = "ffprobe.exe";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FFmpegResolution {
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
}

impl FFmpegResolution {
    /// Recording needs the pair; a lone ffmpeg is reported so the UI can warn.
    pub fn is_complete(&self) -> bool {
        self.ffmpeg.is_some() && self.ffprobe.is_some()
    }
}

pub fn resolve(configured_ffmpeg: Option<&str>, base_dir: &Path) -> FFmpegResolution {
    let ffmpeg = locate(FFMPEG_EXE, configured_ffmpeg, base_dir);
    // ffprobe must be the mate of the resolved ffmpeg: look beside it first.
    let ffprobe = match &ffmpeg {
        Some(f) => {
            let beside = f.with_file_name(FFPROBE_EXE);
            if beside.is_file() { Some(beside) } else { locate(FFPROBE_EXE, None, base_dir) }
        }
        None => locate(FFPROBE_EXE, None, base_dir),
    };
    FFmpegResolution { ffmpeg, ffprobe }
}

/// ffprobe for an already-resolved ffmpeg path.
pub fn resolve_ffprobe_beside(ffmpeg: &Path) -> Option<PathBuf> {
    let dir = ffmpeg.parent()?;
    let beside = dir.join(FFPROBE_EXE);
    if beside.is_file() { Some(beside) } else { locate(FFPROBE_EXE, None, dir) }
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
    fn walks_up_to_tools_ffmpeg_and_pairs_ffprobe() {
        let root = tempfile::tempdir().unwrap();
        let tools = root.path().join("tools").join("ffmpeg");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(tools.join(FFMPEG_EXE), b"").unwrap();
        std::fs::write(tools.join(FFPROBE_EXE), b"").unwrap();
        let deep = root.path().join("a").join("b");
        std::fs::create_dir_all(&deep).unwrap();

        let r = resolve(None, &deep);
        assert_eq!(r.ffmpeg.as_deref(), Some(tools.join(FFMPEG_EXE).as_path()));
        assert_eq!(r.ffprobe.as_deref(), Some(tools.join(FFPROBE_EXE).as_path()));
        assert!(r.is_complete());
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
