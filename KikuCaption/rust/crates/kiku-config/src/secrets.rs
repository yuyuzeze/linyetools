//! The translation API key and endpoint, encrypted with DPAPI for the current Windows user
//! (`%LOCALAPPDATA%\KikuCaption\secrets\translation.key` / `.endpoint`). Same entropy and scope as
//! the .NET `DpapiTranslationSecretStore`, so existing secrets decrypt unchanged.

use std::path::{Path, PathBuf};

const ENTROPY: &[u8] = b"KikuCaption.Translation.ApiKey.v1";

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("未配置 API Key。")]
    NotConfigured,
    #[error("值不能为空。")]
    Empty,
    #[error("无法解密已保存的值（可能属于其他 Windows 用户或已损坏）。")]
    Decrypt,
    #[error("加密失败。")]
    Encrypt,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub struct SecretStore {
    key_path: PathBuf,
    endpoint_path: PathBuf,
}

impl SecretStore {
    pub fn new(directory: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        Ok(Self { key_path: directory.join("translation.key"), endpoint_path: directory.join("translation.endpoint") })
    }

    pub fn default_dir() -> PathBuf {
        crate::user::user_data_dir().join("secrets")
    }

    pub fn has_api_key(&self) -> bool {
        self.key_path.exists()
    }

    pub fn save_api_key(&self, key: &str) -> Result<(), SecretError> {
        if key.is_empty() {
            return Err(SecretError::Empty);
        }
        write_encrypted(&self.key_path, key)
    }

    pub fn read_api_key(&self) -> Result<String, SecretError> {
        if !self.key_path.exists() {
            return Err(SecretError::NotConfigured);
        }
        read_encrypted(&self.key_path)
    }

    pub fn delete_api_key(&self) -> std::io::Result<()> {
        remove_if_exists(&self.key_path)
    }

    pub fn has_endpoint(&self) -> bool {
        self.endpoint_path.exists()
    }

    /// The endpoint can embed a credential (e.g. a function key), so it is encrypted too.
    pub fn save_endpoint(&self, endpoint: &str) -> Result<(), SecretError> {
        if endpoint.trim().is_empty() {
            return Err(SecretError::Empty);
        }
        write_encrypted(&self.endpoint_path, endpoint)
    }

    pub fn read_endpoint(&self) -> Result<Option<String>, SecretError> {
        if !self.endpoint_path.exists() {
            return Ok(None);
        }
        read_encrypted(&self.endpoint_path).map(Some)
    }

    pub fn delete_endpoint(&self) -> std::io::Result<()> {
        remove_if_exists(&self.endpoint_path)
    }
}

fn remove_if_exists(p: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn write_encrypted(path: &Path, value: &str) -> Result<(), SecretError> {
    let cipher = dpapi::protect(value.as_bytes()).ok_or(SecretError::Encrypt)?;
    crate::user::write_atomic(path, &cipher)?;
    Ok(())
}

/// A decryption failure leaves the file in place so the user can retry or re-enter the value.
fn read_encrypted(path: &Path) -> Result<String, SecretError> {
    let cipher = std::fs::read(path)?;
    let plain = dpapi::unprotect(&cipher).ok_or(SecretError::Decrypt)?;
    String::from_utf8(plain).map_err(|_| SecretError::Decrypt)
}

#[cfg(windows)]
mod dpapi {
    use super::ENTROPY;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
    }

    fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        // SAFETY: DPAPI allocated `out` with LocalAlloc and reported its length.
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe { LocalFree(out.pbData as _) };
        v
    }

    pub fn protect(plain: &[u8]) -> Option<Vec<u8>> {
        let input = blob(plain);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: all blobs point at live buffers for the duration of the call.
        let ok = unsafe {
            CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        (ok != 0).then(|| take(out))
    }

    pub fn unprotect(cipher: &[u8]) -> Option<Vec<u8>> {
        let input = blob(cipher);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: as above.
        let ok = unsafe {
            CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        (ok != 0).then(|| take(out))
    }
}

#[cfg(not(windows))]
mod dpapi {
    pub fn protect(_: &[u8]) -> Option<Vec<u8>> {
        None
    }
    pub fn unprotect(_: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_keeps_undecryptable_files() {
        let dir = tempfile::tempdir().unwrap();
        let s = SecretStore::new(dir.path()).unwrap();
        assert!(matches!(s.read_api_key(), Err(SecretError::NotConfigured)));
        s.save_api_key("sk-テスト").unwrap();
        assert_eq!(s.read_api_key().unwrap(), "sk-テスト");
        assert!(!std::fs::read(dir.path().join("translation.key")).unwrap().windows(2).any(|w| w == b"sk"));
        std::fs::write(dir.path().join("translation.endpoint"), b"garbage").unwrap();
        assert!(matches!(s.read_endpoint(), Err(SecretError::Decrypt)));
        assert!(s.has_endpoint());
        s.delete_api_key().unwrap();
        s.delete_api_key().unwrap();
        assert!(!s.has_api_key());
    }
}

/// Set `KIKU_DOTNET_SECRET_DIR` to a folder whose `translation.key` was written by .NET
/// `ProtectedData.Protect` (the value must be `dotnet-secret`).
#[cfg(all(test, windows))]
#[test]
fn decrypts_dotnet_protected_data() {
    let Some(dir) = std::env::var_os("KIKU_DOTNET_SECRET_DIR") else { return };
    let s = SecretStore::new(Path::new(&dir)).unwrap();
    assert_eq!(s.read_api_key().unwrap(), "dotnet-secret");
}
