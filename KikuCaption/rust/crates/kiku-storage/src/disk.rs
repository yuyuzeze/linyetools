use std::path::Path;

/// Free bytes available to the caller on the volume holding `path`. If the volume cannot be
/// queried this returns `u64::MAX` so a probe failure never blocks the user.
pub fn free_bytes(path: &Path) -> u64 {
    imp::free_bytes(path).unwrap_or(u64::MAX)
}

pub fn has_at_least_gb(path: &Path, gb: f64) -> bool {
    free_bytes(path) >= (gb * 1024.0 * 1024.0 * 1024.0) as u64
}

pub fn free_gb(path: &Path) -> f64 {
    free_bytes(path) as f64 / (1024.0 * 1024.0 * 1024.0)
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    pub fn free_bytes(path: &Path) -> Option<u64> {
        // Walk up to an existing directory: the session folder may not exist yet.
        let mut probe = Some(path);
        while let Some(p) = probe {
            if p.exists() {
                let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
                let mut available = 0u64;
                // SAFETY: `wide` is NUL-terminated and outlives the call; the out pointer is valid.
                let ok = unsafe {
                    GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, std::ptr::null_mut(), std::ptr::null_mut())
                };
                return (ok != 0).then_some(available);
            }
            probe = p.parent();
        }
        None
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn free_bytes(_: &std::path::Path) -> Option<u64> {
        None
    }
}
