//! macOS replacement for DPAPI, built only on system frameworks:
//!
//! * **Key**: 32 random bytes (`CCRandomGenerateBytes`), stored once per user as a generic-password
//!   item (service `KikuCaption`, account `secrets-master-key`) in the default (login) Keychain via
//!   `SecItemCopyMatching` / `SecItemAdd`. Cached in-process after the first successful read.
//! * **Blob**: `"KIKU" | 0x01 | iv[16] | AES-256-CBC-PKCS7(plain) | HMAC-SHA256[32]`, encrypt-then-MAC.
//!   The MAC covers the header, the IV, the caller's `entropy` (as associated data, length-prefixed)
//!   and the ciphertext, so a blob saved under one entropy never opens under another. Encryption
//!   and MAC keys are derived from the master key with HMAC-SHA256 and distinct labels.
//!
//! Keychain calls never show UI (`kSecUseAuthenticationUIFail`): with a locked or missing login
//! keychain (e.g. a CI runner) they fail fast and `protect`/`unprotect` return `None`.

use std::ffi::c_void;
use std::sync::Mutex;

const MAGIC: &[u8; 4] = b"KIKU";
const VERSION: u8 = 1;
const HEADER_LEN: usize = 5;
const IV_LEN: usize = 16;
const TAG_LEN: usize = 32;
const KEY_LEN: usize = 32;

const SERVICE: &str = "KikuCaption";
/// Tests use their own item so they never touch the real key.
const ACCOUNT: &str = if cfg!(test) { "secrets-master-key.test" } else { "secrets-master-key" };

pub(crate) fn protect(plain: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    seal(&master_key()?, plain, entropy)
}

pub(crate) fn unprotect(cipher: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    // Reject foreign blobs (e.g. DPAPI files copied from Windows) before touching the Keychain.
    if !is_our_blob(cipher) {
        return None;
    }
    open(&master_key()?, cipher, entropy)
}

fn is_our_blob(blob: &[u8]) -> bool {
    blob.len() >= HEADER_LEN + IV_LEN + 16 + TAG_LEN && &blob[..4] == MAGIC && blob[4] == VERSION
}

// ---------------------------------------------------------------------------------------------
// Authenticated encryption (CommonCrypto)
// ---------------------------------------------------------------------------------------------

fn derive(master: &[u8; KEY_LEN], label: &[u8]) -> [u8; KEY_LEN] {
    cc::hmac_sha256(master, &[label])
}

fn mac(mac_key: &[u8; KEY_LEN], header: &[u8], iv: &[u8], entropy: &[u8], ct: &[u8]) -> [u8; TAG_LEN] {
    let ad_len = (entropy.len() as u64).to_le_bytes();
    cc::hmac_sha256(mac_key, &[header, iv, &ad_len, entropy, ct])
}

pub(super) fn seal(master: &[u8; KEY_LEN], plain: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    let enc_key = derive(master, b"KikuCaption.secrets.enc.v1");
    let mac_key = derive(master, b"KikuCaption.secrets.mac.v1");
    let mut iv = [0u8; IV_LEN];
    cc::random(&mut iv)?;
    let ct = cc::aes256_cbc(true, &enc_key, &iv, plain)?;
    let header = [MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3], VERSION];
    let tag = mac(&mac_key, &header, &iv, entropy, &ct);
    let mut out = Vec::with_capacity(HEADER_LEN + IV_LEN + ct.len() + TAG_LEN);
    out.extend_from_slice(&header);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ct);
    out.extend_from_slice(&tag);
    Some(out)
}

pub(super) fn open(master: &[u8; KEY_LEN], blob: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    if !is_our_blob(blob) {
        return None;
    }
    let (header, rest) = blob.split_at(HEADER_LEN);
    let (iv, rest) = rest.split_at(IV_LEN);
    let (ct, tag) = rest.split_at(rest.len() - TAG_LEN);
    if ct.len() % 16 != 0 {
        return None;
    }
    let enc_key = derive(master, b"KikuCaption.secrets.enc.v1");
    let mac_key = derive(master, b"KikuCaption.secrets.mac.v1");
    let expected = mac(&mac_key, header, iv, entropy, ct);
    // Constant-time comparison: verify before decrypting (no padding oracle).
    let diff = expected.iter().zip(tag).fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return None;
    }
    cc::aes256_cbc(false, &enc_key, iv, ct)
}

/// CommonCrypto lives in libSystem (always linked), so no `#[link]` attribute is needed.
mod cc {
    use super::c_void;

    const K_CC_SUCCESS: i32 = 0;
    const K_CC_ENCRYPT: u32 = 0;
    const K_CC_DECRYPT: u32 = 1;
    const K_CC_ALGORITHM_AES: u32 = 0;
    const K_CC_OPTION_PKCS7_PADDING: u32 = 1;
    const K_CC_HMAC_ALG_SHA256: u32 = 2;

    /// `CCHmacContext` is `uint32_t ctx[CC_HMAC_CONTEXT_SIZE]` with `CC_HMAC_CONTEXT_SIZE == 96`.
    #[repr(C)]
    struct CCHmacContext {
        ctx: [u32; 96],
    }

    unsafe extern "C" {
        fn CCCrypt(
            op: u32,
            alg: u32,
            options: u32,
            key: *const c_void,
            key_length: usize,
            iv: *const c_void,
            data_in: *const c_void,
            data_in_length: usize,
            data_out: *mut c_void,
            data_out_available: usize,
            data_out_moved: *mut usize,
        ) -> i32;
        fn CCHmacInit(ctx: *mut CCHmacContext, alg: u32, key: *const c_void, key_length: usize);
        fn CCHmacUpdate(ctx: *mut CCHmacContext, data: *const c_void, data_length: usize);
        fn CCHmacFinal(ctx: *mut CCHmacContext, mac_out: *mut c_void);
        fn CCRandomGenerateBytes(bytes: *mut c_void, count: usize) -> i32;
    }

    pub fn random(out: &mut [u8]) -> Option<()> {
        // SAFETY: `out` is a valid writable buffer of `out.len()` bytes.
        (unsafe { CCRandomGenerateBytes(out.as_mut_ptr().cast(), out.len()) } == K_CC_SUCCESS).then_some(())
    }

    /// HMAC-SHA256 over the concatenation of `parts`.
    pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut ctx = CCHmacContext { ctx: [0; 96] };
        let mut out = [0u8; 32];
        // SAFETY: `ctx` is a correctly sized context owned by this frame; every pointer/length
        // pair describes a live slice; `out` holds the 32 bytes SHA-256 produces.
        unsafe {
            CCHmacInit(&mut ctx, K_CC_HMAC_ALG_SHA256, key.as_ptr().cast(), key.len());
            for p in parts {
                CCHmacUpdate(&mut ctx, p.as_ptr().cast(), p.len());
            }
            CCHmacFinal(&mut ctx, out.as_mut_ptr().cast());
        }
        ctx.ctx.fill(0);
        out
    }

    pub fn aes256_cbc(encrypt: bool, key: &[u8; 32], iv: &[u8], input: &[u8]) -> Option<Vec<u8>> {
        debug_assert_eq!(iv.len(), 16);
        // PKCS7 adds at most one block.
        let mut out = vec![0u8; input.len() + 16];
        let mut moved = 0usize;
        // SAFETY: key is 32 bytes (AES-256), iv is one block, `out` has room for the padded
        // result and `moved` receives the byte count actually written.
        let status = unsafe {
            CCCrypt(
                if encrypt { K_CC_ENCRYPT } else { K_CC_DECRYPT },
                K_CC_ALGORITHM_AES,
                K_CC_OPTION_PKCS7_PADDING,
                key.as_ptr().cast(),
                key.len(),
                iv.as_ptr().cast(),
                input.as_ptr().cast(),
                input.len(),
                out.as_mut_ptr().cast(),
                out.len(),
                &mut moved,
            )
        };
        if status != K_CC_SUCCESS || moved > out.len() {
            return None;
        }
        out.truncate(moved);
        Some(out)
    }
}

// ---------------------------------------------------------------------------------------------
// Master key in the Keychain (Security.framework + CoreFoundation)
// ---------------------------------------------------------------------------------------------

static MASTER: Mutex<Option<[u8; KEY_LEN]>> = Mutex::new(None);

/// The per-user key: from the cache, else from the Keychain, else freshly generated and stored.
/// `None` when the Keychain is unavailable (nothing is cached then, so a later call retries).
fn master_key() -> Option<[u8; KEY_LEN]> {
    let mut cached = MASTER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = *cached {
        return Some(k);
    }
    let key = match keychain::read(SERVICE, ACCOUNT) {
        Ok(Some(bytes)) if bytes.len() == KEY_LEN => bytes.try_into().ok()?,
        Ok(Some(_)) => {
            // Something else under our name: never overwrite it silently.
            tracing::warn!("Keychain item for the secrets key has an unexpected size");
            return None;
        }
        Ok(None) => {
            let mut fresh = [0u8; KEY_LEN];
            cc::random(&mut fresh)?;
            match keychain::add(SERVICE, ACCOUNT, &fresh) {
                Ok(()) => fresh,
                // Another process created it in between: use theirs.
                Err(keychain::ERR_SEC_DUPLICATE_ITEM) => match keychain::read(SERVICE, ACCOUNT) {
                    Ok(Some(bytes)) if bytes.len() == KEY_LEN => bytes.try_into().ok()?,
                    _ => return None,
                },
                Err(status) => {
                    tracing::warn!(status, "could not store the secrets key in the Keychain");
                    return None;
                }
            }
        }
        Err(status) => {
            tracing::warn!(status, "could not read the secrets key from the Keychain");
            return None;
        }
    };
    *cached = Some(key);
    Some(key)
}

pub(super) mod keychain {
    use super::c_void;

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFIndex = isize;
    type CFTypeID = usize;
    type OSStatus = i32;

    pub const ERR_SEC_SUCCESS: OSStatus = 0;
    pub const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    pub const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    /// Opaque stand-in for `CFDictionaryKeyCallBacks` / `CFDictionaryValueCallBacks`: only the
    /// addresses of the framework's statics are used.
    #[repr(C)]
    struct Opaque {
        _private: [u8; 0],
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: Opaque;
        static kCFTypeDictionaryValueCallBacks: Opaque;
        static kCFBooleanTrue: CFTypeRef;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: CFIndex,
            key_callbacks: *const Opaque,
            value_callbacks: *const Opaque,
        ) -> CFDictionaryRef;
        fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
        fn CFDataGetBytePtr(data: CFDataRef) -> *const u8;
        fn CFDataGetLength(data: CFDataRef) -> CFIndex;
        fn CFDataGetTypeID() -> CFTypeID;
        fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
        fn CFStringCreateWithBytes(
            allocator: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecClass: CFStringRef;
        static kSecClassGenericPassword: CFStringRef;
        static kSecAttrService: CFStringRef;
        static kSecAttrAccount: CFStringRef;
        static kSecAttrLabel: CFStringRef;
        static kSecValueData: CFStringRef;
        static kSecReturnData: CFStringRef;
        static kSecMatchLimit: CFStringRef;
        static kSecMatchLimitOne: CFStringRef;
        static kSecUseAuthenticationUI: CFStringRef;
        static kSecUseAuthenticationUIFail: CFStringRef;
        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    }

    /// An owned Core Foundation object (+1 retain count), released on drop.
    struct Owned(CFTypeRef);

    impl Owned {
        fn new(p: CFTypeRef) -> Option<Self> {
            (!p.is_null()).then_some(Self(p))
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: we hold the +1 reference returned by a Create/Copy function.
            unsafe { CFRelease(self.0) };
        }
    }

    fn cf_string(s: &str) -> Option<Owned> {
        // SAFETY: `s` is valid UTF-8 of the given length; CF copies the bytes.
        Owned::new(unsafe {
            CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as CFIndex, K_CF_STRING_ENCODING_UTF8, 0)
        })
    }

    fn cf_data(b: &[u8]) -> Option<Owned> {
        // SAFETY: CF copies `b`.
        Owned::new(unsafe { CFDataCreate(std::ptr::null(), b.as_ptr(), b.len() as CFIndex) })
    }

    fn dictionary(pairs: &[(CFStringRef, CFTypeRef)]) -> Option<Owned> {
        let keys: Vec<*const c_void> = pairs.iter().map(|p| p.0).collect();
        let values: Vec<*const c_void> = pairs.iter().map(|p| p.1).collect();
        // SAFETY: keys/values are live CF objects for the duration of the call; the CFType
        // callbacks make the dictionary retain them.
        Owned::new(unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                pairs.len() as CFIndex,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        })
    }

    /// The item's data, `Ok(None)` when there is no such item, `Err(OSStatus)` otherwise.
    pub fn read(service: &str, account: &str) -> Result<Option<Vec<u8>>, OSStatus> {
        const ALLOC: OSStatus = -108; // memFullErr
        let service = cf_string(service).ok_or(ALLOC)?;
        let account = cf_string(account).ok_or(ALLOC)?;
        // SAFETY: the `kSec*` / `kCF*` statics are immutable CF constants exported by the frameworks.
        let query = unsafe {
            dictionary(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
                (kSecReturnData, kCFBooleanTrue),
                (kSecMatchLimit, kSecMatchLimitOne),
                (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
            ])
        }
        .ok_or(ALLOC)?;
        let mut result: CFTypeRef = std::ptr::null();
        // SAFETY: `query` is a valid dictionary; on success `result` receives a +1 CFData.
        let status = unsafe { SecItemCopyMatching(query.0, &mut result) };
        match status {
            ERR_SEC_SUCCESS => {
                let Some(data) = Owned::new(result) else { return Err(ERR_SEC_ITEM_NOT_FOUND) };
                // SAFETY: `data` is a live CF object; we check it is a CFData before reading it.
                unsafe {
                    if CFGetTypeID(data.0) != CFDataGetTypeID() {
                        return Err(-50); // errSecParam
                    }
                    let len = CFDataGetLength(data.0).max(0) as usize;
                    let ptr = CFDataGetBytePtr(data.0);
                    if ptr.is_null() {
                        return Ok(Some(Vec::new()));
                    }
                    Ok(Some(std::slice::from_raw_parts(ptr, len).to_vec()))
                }
            }
            ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            other => Err(other),
        }
    }

    pub fn add(service: &str, account: &str, secret: &[u8]) -> Result<(), OSStatus> {
        const ALLOC: OSStatus = -108;
        let service = cf_string(service).ok_or(ALLOC)?;
        let account = cf_string(account).ok_or(ALLOC)?;
        let label = cf_string("KikuCaption secrets key").ok_or(ALLOC)?;
        let data = cf_data(secret).ok_or(ALLOC)?;
        // SAFETY: as in `read`.
        let attrs = unsafe {
            dictionary(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
                (kSecAttrLabel, label.0),
                (kSecValueData, data.0),
                (kSecUseAuthenticationUI, kSecUseAuthenticationUIFail),
            ])
        }
        .ok_or(ALLOC)?;
        // SAFETY: `attrs` is a valid dictionary; we do not ask for a result.
        let status = unsafe { SecItemAdd(attrs.0, std::ptr::null_mut()) };
        if status == ERR_SEC_SUCCESS { Ok(()) } else { Err(status) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; KEY_LEN] = [7; KEY_LEN];

    #[test]
    fn seal_and_open_round_trip_with_an_injected_key() {
        for plain in [&b""[..], b"k", b"sixteen bytes!!!", "密钥 sk-0123456789abcdef".as_bytes()] {
            let blob = seal(&KEY, plain, b"ctx").unwrap();
            assert_eq!(&blob[..5], b"KIKU\x01");
            assert_eq!((blob.len() - HEADER_LEN - IV_LEN - TAG_LEN) % 16, 0);
            assert_eq!(open(&KEY, &blob, b"ctx").unwrap(), plain);
            // Short plaintexts can occur in random bytes by chance (one byte: ~25 % per blob).
            if plain.len() >= 8 {
                assert!(!blob.windows(plain.len()).any(|w| w == plain), "no plaintext in the blob");
            }
        }
        // A fresh IV every time.
        assert_ne!(seal(&KEY, b"same", b"").unwrap(), seal(&KEY, b"same", b"").unwrap());
    }

    #[test]
    fn entropy_key_and_tampering_are_all_detected() {
        let blob = seal(&KEY, b"secret value", b"KikuCaption.Asr.ApiKey.v1").unwrap();
        assert!(open(&KEY, &blob, b"KikuCaption.Translation.ApiKey.v1").is_none(), "other entropy");
        assert!(open(&KEY, &blob, b"").is_none());
        assert!(open(&[8; KEY_LEN], &blob, b"KikuCaption.Asr.ApiKey.v1").is_none(), "other key");
        for i in 0..blob.len() {
            let mut bad = blob.clone();
            bad[i] ^= 0x01;
            assert!(open(&KEY, &bad, b"KikuCaption.Asr.ApiKey.v1").is_none(), "flip at {i}");
        }
        assert!(open(&KEY, &blob[..blob.len() - 1], b"KikuCaption.Asr.ApiKey.v1").is_none());
        assert!(open(&KEY, b"", b"").is_none());
    }

    #[test]
    fn dpapi_blobs_are_not_ours() {
        // A DPAPI blob starts with version 1 and the provider GUID {df9d8cd0-1501-11d1-8c7a-00c04fc297eb}.
        let mut dpapi = vec![1, 0, 0, 0, 0xd0, 0x8c, 0x9d, 0xdf, 0x01, 0x15, 0xd1, 0x11];
        dpapi.resize(200, 0);
        assert!(!is_our_blob(&dpapi));
        assert!(unprotect(&dpapi, b"").is_none());
    }

    /// Runs `f` on a helper thread and gives up after a few seconds: a Keychain call must never
    /// hang the test run (CI runners may have no unlocked login keychain).
    fn with_timeout<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(15)).ok()
    }

    #[test]
    fn keychain_backed_protect_round_trips_when_a_keychain_is_available() {
        let Some(result) = with_timeout(|| {
            let blob = protect(b"keychain round trip", b"entropy")?;
            Some((master_key(), unprotect(&blob, b"entropy"), unprotect(&blob, b"other")))
        }) else {
            eprintln!("skipped: Keychain call timed out");
            return;
        };
        let Some((key, plain, wrong)) = result else {
            eprintln!("skipped: no usable Keychain (protect returned None)");
            return;
        };
        assert!(key.is_some(), "the key is cached after a successful protect");
        assert_eq!(plain.as_deref(), Some(&b"keychain round trip"[..]));
        assert!(wrong.is_none());
        // Stable across reads from the Keychain itself (bypassing the cache).
        let stored = with_timeout(|| keychain::read(SERVICE, ACCOUNT)).and_then(|r| r.ok()).flatten();
        if let Some(stored) = stored {
            assert_eq!(stored.as_slice(), key.unwrap().as_slice());
        }
    }
}
