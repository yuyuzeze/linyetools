//! API keys and endpoints, encrypted with DPAPI for the current Windows user under
//! `%LOCALAPPDATA%\KikuCaption\secrets\`:
//!
//! * translation: `translation.key` / `translation.endpoint`. Same entropy and scope as the .NET
//!   `DpapiTranslationSecretStore`, so existing secrets decrypt unchanged.
//! * speech recognition API (LLM API caption mode): `asr.key` / `asr.endpoint`, with their own
//!   entropy so a file copied between the two names never decrypts.
//!
//! * provider profiles: `provider-<id>.url` / `provider-<id>.key`, entropy
//!   `KikuCaption.Provider.<id>.v1` (a file renamed to another provider never decrypts).
//!
//! Outside Windows there is no DPAPI: saving fails with [`SecretError::Encrypt`].

use std::path::{Path, PathBuf};

const TRANSLATION_ENTROPY: &[u8] = b"KikuCaption.Translation.ApiKey.v1";
const ASR_ENTROPY: &[u8] = b"KikuCaption.Asr.ApiKey.v1";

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
    #[error("无效的服务商 ID。")]
    InvalidId,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// One encrypted file.
struct Secret {
    path: PathBuf,
    entropy: std::borrow::Cow<'static, [u8]>,
}

impl Secret {
    fn exists(&self) -> bool {
        self.path.exists()
    }

    fn save(&self, value: &str) -> Result<(), SecretError> {
        let cipher = dpapi::protect(value.as_bytes(), &self.entropy).ok_or(SecretError::Encrypt)?;
        crate::user::write_atomic(&self.path, &cipher)?;
        Ok(())
    }

    /// `None` when absent. A decryption failure leaves the file in place so the user can retry
    /// or re-enter the value.
    fn read(&self) -> Result<Option<String>, SecretError> {
        if !self.path.exists() {
            return Ok(None);
        }
        let cipher = std::fs::read(&self.path)?;
        let plain = dpapi::unprotect(&cipher, &self.entropy).ok_or(SecretError::Decrypt)?;
        String::from_utf8(plain).map(Some).map_err(|_| SecretError::Decrypt)
    }

    fn delete(&self) -> std::io::Result<()> {
        remove_if_exists(&self.path)
    }

    fn save_key(&self, key: &str) -> Result<(), SecretError> {
        if key.is_empty() {
            return Err(SecretError::Empty);
        }
        self.save(key)
    }

    fn read_key(&self) -> Result<String, SecretError> {
        self.read()?.ok_or(SecretError::NotConfigured)
    }

    /// The endpoint can embed a credential (e.g. a function key), so it is encrypted too.
    fn save_endpoint(&self, endpoint: &str) -> Result<(), SecretError> {
        if endpoint.trim().is_empty() {
            return Err(SecretError::Empty);
        }
        self.save(endpoint)
    }
}

pub struct SecretStore {
    dir: PathBuf,
    key: Secret,
    endpoint: Secret,
    asr_key: Secret,
    asr_endpoint: Secret,
}

impl SecretStore {
    pub fn new(directory: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        let secret = |name: &str, entropy: &'static [u8]| Secret { path: directory.join(name), entropy: entropy.into() };
        Ok(Self {
            dir: directory.to_path_buf(),
            key: secret("translation.key", TRANSLATION_ENTROPY),
            endpoint: secret("translation.endpoint", TRANSLATION_ENTROPY),
            asr_key: secret("asr.key", ASR_ENTROPY),
            asr_endpoint: secret("asr.endpoint", ASR_ENTROPY),
        })
    }

    pub fn default_dir() -> PathBuf {
        crate::user::user_data_dir().join("secrets")
    }

    // ----- translation -----

    pub fn has_api_key(&self) -> bool {
        self.key.exists()
    }

    pub fn save_api_key(&self, key: &str) -> Result<(), SecretError> {
        self.key.save_key(key)
    }

    pub fn read_api_key(&self) -> Result<String, SecretError> {
        self.key.read_key()
    }

    pub fn delete_api_key(&self) -> std::io::Result<()> {
        self.key.delete()
    }

    pub fn has_endpoint(&self) -> bool {
        self.endpoint.exists()
    }

    pub fn save_endpoint(&self, endpoint: &str) -> Result<(), SecretError> {
        self.endpoint.save_endpoint(endpoint)
    }

    pub fn read_endpoint(&self) -> Result<Option<String>, SecretError> {
        self.endpoint.read()
    }

    pub fn delete_endpoint(&self) -> std::io::Result<()> {
        self.endpoint.delete()
    }

    // ----- speech recognition API (LLM API caption mode) -----

    pub fn has_asr_api_key(&self) -> bool {
        self.asr_key.exists()
    }

    pub fn save_asr_api_key(&self, key: &str) -> Result<(), SecretError> {
        self.asr_key.save_key(key)
    }

    pub fn read_asr_api_key(&self) -> Result<String, SecretError> {
        self.asr_key.read_key()
    }

    pub fn delete_asr_api_key(&self) -> std::io::Result<()> {
        self.asr_key.delete()
    }

    pub fn has_asr_endpoint(&self) -> bool {
        self.asr_endpoint.exists()
    }

    pub fn save_asr_endpoint(&self, endpoint: &str) -> Result<(), SecretError> {
        self.asr_endpoint.save_endpoint(endpoint)
    }

    pub fn read_asr_endpoint(&self) -> Result<Option<String>, SecretError> {
        self.asr_endpoint.read()
    }

    pub fn delete_asr_endpoint(&self) -> std::io::Result<()> {
        self.asr_endpoint.delete()
    }

    // ----- provider profiles -----

    fn provider(&self, id: &str, kind: &str) -> Result<Secret, SecretError> {
        if !crate::api::valid_provider_id(id) {
            return Err(SecretError::InvalidId);
        }
        Ok(Secret {
            path: self.dir.join(format!("provider-{id}.{kind}")),
            entropy: format!("KikuCaption.Provider.{id}.v1").into_bytes().into(),
        })
    }

    pub fn has_provider_key(&self, id: &str) -> bool {
        self.provider(id, "key").is_ok_and(|s| s.exists())
    }

    pub fn save_provider_key(&self, id: &str, key: &str) -> Result<(), SecretError> {
        self.provider(id, "key")?.save_key(key)
    }

    pub fn read_provider_key(&self, id: &str) -> Result<String, SecretError> {
        self.provider(id, "key")?.read_key()
    }

    pub fn delete_provider_key(&self, id: &str) -> Result<(), SecretError> {
        Ok(self.provider(id, "key")?.delete()?)
    }

    /// The base URL (or, with `ExactChatUrl`, the full chat URL). Encrypted: it can embed a credential.
    pub fn save_provider_url(&self, id: &str, url: &str) -> Result<(), SecretError> {
        self.provider(id, "url")?.save_endpoint(url)
    }

    pub fn read_provider_url(&self, id: &str) -> Result<Option<String>, SecretError> {
        self.provider(id, "url")?.read()
    }

    pub fn delete_provider_url(&self, id: &str) -> Result<(), SecretError> {
        Ok(self.provider(id, "url")?.delete()?)
    }

    /// Removes both secrets of a deleted provider.
    pub fn delete_provider(&self, id: &str) -> Result<(), SecretError> {
        self.delete_provider_key(id)?;
        self.delete_provider_url(id)
    }
}

fn remove_if_exists(p: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(windows)]
mod dpapi {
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

    pub fn protect(plain: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
        let input = blob(plain);
        let entropy = blob(entropy);
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: all blobs point at live buffers for the duration of the call.
        let ok = unsafe {
            CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        (ok != 0).then(|| take(out))
    }

    pub fn unprotect(cipher: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
        let input = blob(cipher);
        let entropy = blob(entropy);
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
    pub fn protect(_: &[u8], _: &[u8]) -> Option<Vec<u8>> {
        None
    }
    pub fn unprotect(_: &[u8], _: &[u8]) -> Option<Vec<u8>> {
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

    #[test]
    fn asr_secrets_are_separate_files_with_their_own_entropy() {
        let dir = tempfile::tempdir().unwrap();
        let s = SecretStore::new(dir.path()).unwrap();
        assert!(matches!(s.read_asr_api_key(), Err(SecretError::NotConfigured)));
        assert_eq!(s.read_asr_endpoint().unwrap(), None);
        assert!(matches!(s.save_asr_api_key(""), Err(SecretError::Empty)));
        assert!(matches!(s.save_asr_endpoint("  "), Err(SecretError::Empty)));

        s.save_api_key("translation-key").unwrap();
        s.save_asr_api_key("asr-key").unwrap();
        s.save_asr_endpoint("https://example.com/v1/chat/completions?code=x").unwrap();
        assert!(s.has_asr_api_key() && s.has_asr_endpoint() && !s.has_endpoint());
        assert_eq!(s.read_api_key().unwrap(), "translation-key");
        assert_eq!(s.read_asr_api_key().unwrap(), "asr-key");
        assert_eq!(s.read_asr_endpoint().unwrap().as_deref(), Some("https://example.com/v1/chat/completions?code=x"));
        assert!(dir.path().join("asr.key").is_file() && dir.path().join("asr.endpoint").is_file());

        // A translation ciphertext under the ASR name does not decrypt (different entropy).
        std::fs::copy(dir.path().join("translation.key"), dir.path().join("asr.key")).unwrap();
        assert!(matches!(s.read_asr_api_key(), Err(SecretError::Decrypt)));

        s.delete_asr_api_key().unwrap();
        s.delete_asr_endpoint().unwrap();
        s.delete_asr_endpoint().unwrap();
        assert!(!s.has_asr_api_key() && !s.has_asr_endpoint());
        assert!(s.has_api_key());
    }
}

#[cfg(all(test, not(windows)))]
#[test]
fn saving_without_dpapi_fails_instead_of_writing_plain_text() {
    let dir = tempfile::tempdir().unwrap();
    let s = SecretStore::new(dir.path()).unwrap();
    assert!(matches!(s.save_asr_api_key("k"), Err(SecretError::Encrypt)));
    assert!(!s.has_asr_api_key());
}

#[cfg(all(test, windows))]
#[test]
fn provider_secrets_are_per_provider() {
    let dir = tempfile::tempdir().unwrap();
    let s = SecretStore::new(dir.path()).unwrap();
    assert!(matches!(s.save_provider_key("../evil", "k"), Err(SecretError::InvalidId)));
    assert!(!s.has_provider_key("../evil"));
    assert!(matches!(s.read_provider_key("p1"), Err(SecretError::NotConfigured)));
    assert_eq!(s.read_provider_url("p1").unwrap(), None);
    s.save_provider_key("p1", "key-one").unwrap();
    s.save_provider_url("p1", "https://api.example/v1").unwrap();
    s.save_provider_key("p2", "key-two").unwrap();
    assert_eq!(s.read_provider_key("p1").unwrap(), "key-one");
    assert_eq!(s.read_provider_url("p1").unwrap().as_deref(), Some("https://api.example/v1"));
    assert!(dir.path().join("provider-p1.key").is_file());
    std::fs::copy(dir.path().join("provider-p2.key"), dir.path().join("provider-p3.key")).unwrap();
    assert!(matches!(s.read_provider_key("p3"), Err(SecretError::Decrypt)), "per-provider entropy");
    s.delete_provider("p1").unwrap();
    s.delete_provider("p1").unwrap();
    assert!(!s.has_provider_key("p1") && s.has_provider_key("p2"));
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
