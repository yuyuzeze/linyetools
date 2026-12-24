use crate::ffi::Api;
use crate::{SHERPA_ONNX_VERSION, SherpaError};
use libloading::Library;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// File name of the sherpa-onnx C API library on this platform.
pub const LIBRARY_FILE_NAME: &str = if cfg!(windows) {
    "sherpa-onnx-c-api.dll"
} else if cfg!(target_os = "macos") {
    "libsherpa-onnx-c-api.dylib"
} else {
    "libsherpa-onnx-c-api.so"
};

/// The sherpa-onnx shared library, loaded at run time (never linked at build time: the official
/// prebuilt Windows libraries are MSVC DLLs, while the app is built with the GNU toolchain; the C
/// ABI is shared by both).
///
/// Load it once and share the `Arc`: every recognizer, VAD and embedder keeps a clone, so the
/// library stays loaded until the last native handle is freed. `SherpaRuntime` is `Send + Sync`:
/// it only holds the library handle and immutable function pointers.
pub struct SherpaRuntime {
    // Field order is drop order: the C API library is unloaded before the onnxruntime it uses.
    pub(crate) api: Api,
    _lib: Library,
    _onnxruntime: Option<Library>,
    version: String,
    onnxruntime_version: String,
    onnxruntime_path: Option<PathBuf>,
}

impl SherpaRuntime {
    /// `<base>/tools/sherpa-onnx`, where `scripts/fetch-sherpa-onnx.sh` and the installer put it.
    pub fn default_dir(base: &Path) -> PathBuf {
        base.join("tools").join("sherpa-onnx")
    }

    /// The runtime for an app whose data folder is `base`: the copy shipped inside the running
    /// macOS `.app` ([`Self::bundled_dir`]) when there is one, otherwise [`Self::default_dir`].
    pub fn app_dir(base: &Path) -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().and_then(Self::bundled_dir))
            .unwrap_or_else(|| Self::default_dir(base))
    }

    /// `Contents/Frameworks` of the `.app` whose `Contents/MacOS` is `exe_dir`, when the C API
    /// library is there. A packaged macOS app ships the runtime in its (signed, read-only) bundle;
    /// its writable data folder is elsewhere, so `default_dir` does not apply. `None` everywhere
    /// else, Windows included.
    pub fn bundled_dir(exe_dir: &Path) -> Option<PathBuf> {
        if !exe_dir.ends_with("Contents/MacOS") {
            return None;
        }
        let dir = exe_dir.parent()?.join("Frameworks");
        dir.join(LIBRARY_FILE_NAME).is_file().then_some(dir)
    }

    /// Loads [`LIBRARY_FILE_NAME`] from `lib_dir` (with its onnxruntime from the same directory)
    /// and refuses any version other than [`SHERPA_ONNX_VERSION`].
    pub fn load(lib_dir: &Path) -> Result<Arc<SherpaRuntime>, SherpaError> {
        let path = lib_dir.join(LIBRARY_FILE_NAME);
        let load_failed = |message: String| SherpaError::LoadFailed {
            path: path.clone(),
            message,
        };
        if !path.is_file() {
            return Err(load_failed(
                "file not found; run scripts/fetch-sherpa-onnx.sh".into(),
            ));
        }
        let onnxruntime =
            preload_onnxruntime(lib_dir).map_err(|e| load_failed(format!("onnxruntime: {e}")))?;
        let lib = open_library(&path).map_err(|e| load_failed(e.to_string()))?;

        let version = unsafe { read_version(&lib) }.map_err(load_failed)?;
        check_version(&version, SHERPA_ONNX_VERSION).map_err(|found| {
            SherpaError::VersionMismatch {
                path: path.clone(),
                expected: SHERPA_ONNX_VERSION.into(),
                found,
            }
        })?;

        // SAFETY: the version is pinned, so the declarations in `ffi` match the library.
        let api = unsafe { Api::resolve(&lib) }.map_err(load_failed)?;
        let onnxruntime_version = unsafe { c_string((api.get_onnxruntime_version_str)()) };
        Ok(Arc::new(SherpaRuntime {
            api,
            _lib: lib,
            _onnxruntime: onnxruntime,
            version,
            onnxruntime_version,
            onnxruntime_path: find_onnxruntime(lib_dir),
        }))
    }

    /// The loaded sherpa-onnx version (always [`SHERPA_ONNX_VERSION`]).
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The onnxruntime version sherpa-onnx was built against.
    pub fn onnxruntime_version(&self) -> &str {
        &self.onnxruntime_version
    }

    /// Full path of the onnxruntime library next to the C API library, when present. Other users of
    /// onnxruntime in this process (the `kiku-ctc` hotword path) must open exactly this file so the
    /// process keeps a single onnxruntime.
    pub fn onnxruntime_path(&self) -> Option<&Path> {
        self.onnxruntime_path.as_deref()
    }
}

impl std::fmt::Debug for SherpaRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SherpaRuntime")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// `Ok(())` when `found` is exactly the pinned version, otherwise `Err(found)`.
pub(crate) fn check_version(found: &str, expected: &str) -> Result<(), String> {
    if found.trim() == expected {
        Ok(())
    } else {
        Err(found.to_string())
    }
}

/// Reads `SherpaOnnxGetVersionStr()` before anything else is resolved, so an old library with
/// missing symbols is reported as a version mismatch.
unsafe fn read_version(lib: &Library) -> Result<String, String> {
    let get = unsafe {
        lib.get::<unsafe extern "C" fn() -> crate::ffi::cstr>(b"SherpaOnnxGetVersionStr\0")
    }
    .map_err(|e| format!("SherpaOnnxGetVersionStr: {e}"))?;
    Ok(unsafe { c_string(get()) })
}

/// The onnxruntime library in `lib_dir` (`onnxruntime.dll`; `libonnxruntime*.dylib` /
/// `libonnxruntime.so*`, preferring the names the prebuilt C API library links against).
pub(crate) fn find_onnxruntime(lib_dir: &Path) -> Option<PathBuf> {
    let preferred: &[&str] = if cfg!(windows) {
        &["onnxruntime.dll"]
    } else if cfg!(target_os = "macos") {
        &["libonnxruntime.dylib"]
    } else {
        &["libonnxruntime.so.1", "libonnxruntime.so"]
    };
    if let Some(p) = preferred.iter().map(|n| lib_dir.join(n)).find(|p| p.is_file()) {
        return Some(p);
    }
    if cfg!(windows) {
        return None;
    }
    let suffix = if cfg!(target_os = "macos") { ".dylib" } else { ".so" };
    let mut found: Vec<PathBuf> = std::fs::read_dir(lib_dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("libonnxruntime") && n.contains(suffix))
        })
        .collect();
    found.sort();
    found.into_iter().next()
}

/// Copies a C string owned by the library (NULL gives "").
pub(crate) unsafe fn c_string(p: *const std::ffi::c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

/// A model path as a UTF-8 C string (sherpa-onnx converts it to UTF-16 on Windows itself).
/// Fails with `ModelNotFound` when the file does not exist.
pub(crate) fn model_path(path: &Path) -> Result<CString, SherpaError> {
    if !path.is_file() {
        return Err(SherpaError::ModelNotFound(path.to_path_buf()));
    }
    path_cstring(path)
}

pub(crate) fn path_cstring(path: &Path) -> Result<CString, SherpaError> {
    let text = path
        .to_str()
        .ok_or_else(|| SherpaError::InvalidPath(path.to_path_buf()))?;
    CString::new(text).map_err(|_| SherpaError::InvalidPath(path.to_path_buf()))
}

/// Opens a library so that its dependencies are found next to it first.
#[cfg(windows)]
fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    use libloading::os::windows::{
        LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library as WinLibrary,
    };
    // SAFETY: loading runs the DLL's initialisers; these are the official sherpa-onnx/onnxruntime builds.
    unsafe {
        WinLibrary::load_with_flags(
            path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
    }
    .map(Library::from)
}

#[cfg(not(windows))]
fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    // SAFETY: see the Windows variant. The prebuilt .so/.dylib find onnxruntime through their rpath.
    unsafe { Library::new(path) }
}

/// Windows ships an older `onnxruntime.dll` in System32; loading ours by full path first makes the
/// C API DLL bind to it instead of whatever the default search order would find.
#[cfg(windows)]
fn preload_onnxruntime(lib_dir: &Path) -> Result<Option<Library>, libloading::Error> {
    let path = lib_dir.join("onnxruntime.dll");
    if path.is_file() {
        open_library(&path).map(Some)
    } else {
        Ok(None)
    }
}

#[cfg(not(windows))]
fn preload_onnxruntime(_lib_dir: &Path) -> Result<Option<Library>, libloading::Error> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_dir_is_contents_frameworks_with_the_library() {
        let app = tempfile::tempdir().unwrap();
        let macos = app.path().join("KikuCaption.app").join("Contents").join("MacOS");
        let frameworks = macos.parent().unwrap().join("Frameworks");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::create_dir_all(&frameworks).unwrap();
        assert_eq!(SherpaRuntime::bundled_dir(&macos), None);
        std::fs::write(frameworks.join(LIBRARY_FILE_NAME), b"lib").unwrap();
        assert_eq!(SherpaRuntime::bundled_dir(&macos), Some(frameworks.clone()));
        // A portable folder (Windows, dev builds) is never a bundle, even with a Frameworks next to it.
        assert_eq!(SherpaRuntime::bundled_dir(macos.parent().unwrap()), None);
        assert_eq!(SherpaRuntime::bundled_dir(app.path()), None);
    }

    #[test]
    fn default_dir_is_under_tools() {
        let dir = SherpaRuntime::default_dir(Path::new("app"));
        assert_eq!(dir, Path::new("app").join("tools").join("sherpa-onnx"));
    }

    #[test]
    fn finds_onnxruntime_next_to_the_c_api() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(find_onnxruntime(dir.path()), None);
        let name = if cfg!(windows) {
            "onnxruntime.dll"
        } else if cfg!(target_os = "macos") {
            "libonnxruntime.1.28.2.dylib"
        } else {
            "libonnxruntime.so.1.28.2"
        };
        std::fs::write(dir.path().join(name), b"x").unwrap();
        assert_eq!(find_onnxruntime(dir.path()), Some(dir.path().join(name)));
    }

    #[test]
    fn version_must_match_exactly() {
        assert!(check_version("2.0.4", "2.0.4").is_ok());
        assert!(check_version("2.0.4\n", "2.0.4").is_ok());
        assert_eq!(check_version("2.0.5", "2.0.4"), Err("2.0.5".into()));
        assert_eq!(check_version("", "2.0.4"), Err(String::new()));
    }

    #[test]
    fn load_from_empty_dir_reports_missing_library() {
        let dir = tempfile::tempdir().unwrap();
        let err = SherpaRuntime::load(dir.path()).unwrap_err();
        assert_eq!(err.code(), "sherpa_load_failed");
        assert!(err.to_string().contains(LIBRARY_FILE_NAME));
    }

    #[test]
    fn load_of_a_non_library_file_fails_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LIBRARY_FILE_NAME), b"not a library").unwrap();
        let err = SherpaRuntime::load(dir.path()).unwrap_err();
        assert_eq!(err.code(), "sherpa_load_failed");
    }

    #[test]
    fn model_path_requires_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.onnx");
        assert_eq!(
            model_path(&missing).unwrap_err(),
            SherpaError::ModelNotFound(missing.clone())
        );
        std::fs::write(&missing, b"x").unwrap();
        assert_eq!(
            model_path(&missing).unwrap().to_str().unwrap(),
            missing.to_str().unwrap()
        );
    }

    #[test]
    fn non_ascii_paths_are_passed_as_utf8() {
        let p = Path::new("C:/ユーザー/モデル.onnx");
        assert_eq!(
            path_cstring(p).unwrap().to_bytes(),
            "C:/ユーザー/モデル.onnx".as_bytes()
        );
    }
}
