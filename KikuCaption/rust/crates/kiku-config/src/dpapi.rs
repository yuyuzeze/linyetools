//! Encryption of small secrets for the current user.
//!
//! * Windows: DPAPI (`CryptProtectData`), current-user scope.
//! * macOS: [`mac`] — a per-user random key kept in the login Keychain, and authenticated
//!   encryption with CommonCrypto (AES-256-CBC, then HMAC-SHA256 over everything). Blobs start
//!   with their own magic, so they are never mistaken for DPAPI blobs (and vice versa).
//! * Elsewhere every call fails, so callers refuse to write plain text.

#[cfg(windows)]
pub(crate) fn protect(plain: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = blob(plain);
    let entropy = blob(entropy);
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: both blobs point at live buffers for the duration of the call.
    let ok = unsafe {
        CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
    };
    (ok != 0).then(|| take(out))
}

#[cfg(windows)]
pub(crate) fn unprotect(cipher: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = blob(cipher);
    let entropy = blob(entropy);
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: as above. DPAPI allocates `out` with LocalAlloc.
    let ok = unsafe {
        CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
    };
    (ok != 0).then(|| take(out))
}

#[cfg(windows)]
fn blob(data: &[u8]) -> windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB {
    windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

#[cfg(windows)]
fn take(out: windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB) -> Vec<u8> {
    use windows_sys::Win32::Foundation::LocalFree;
    // SAFETY: DPAPI allocated `out` with LocalAlloc and reported its length.
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(out.pbData as _) };
    v
}

#[cfg(target_os = "macos")]
mod mac;

#[cfg(target_os = "macos")]
pub(crate) use mac::{protect, unprotect};

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn protect(_: &[u8], _: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn unprotect(_: &[u8], _: &[u8]) -> Option<Vec<u8>> {
    None
}
