//! Reads passwords the 0.3.x Electron app saved with `safeStorage` (Chromium's
//! OSCrypt), so upgrading keeps them. Read-only: nothing here encrypts.

use aws_lc_rs::{aead, cipher, pbkdf2};
use base64::Engine;
use std::num::NonZeroU32;
use std::path::Path;

/// Decrypt one stored value (the base64 after `enc:`). `dir` is the old app's data folder.
pub fn decrypt(b64: &str, dir: &Path) -> Option<String> {
    let data = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok()?;
    let (version, body) = data.split_at_checked(3)?;
    match (version, cfg!(windows)) {
        (b"v10", true) => gcm(&windows_key(dir)?, body),
        // Linux without a keyring uses Chromium's fixed fallback password.
        (b"v10", false) => cbc(b"peanuts", body),
        (b"v11", false) => cbc(linux_password()?.as_bytes(), body),
        _ => None,
    }
}

/// Linux: AES-128-CBC with a PBKDF2-SHA1 key (salt "saltysalt", 1 round) and an IV of spaces.
fn cbc(password: &[u8], body: &[u8]) -> Option<String> {
    let mut key = [0u8; 16];
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA1, NonZeroU32::MIN, b"saltysalt", password, &mut key);
    let key = cipher::PaddedBlockDecryptingKey::cbc_pkcs7(cipher::UnboundCipherKey::new(&cipher::AES_128, &key).ok()?).ok()?;
    let mut buf = body.to_vec();
    let plain = key.decrypt(&mut buf, cipher::DecryptionContext::Iv128([b' '; 16].into())).ok()?;
    String::from_utf8(plain.to_vec()).ok()
}

/// Windows: AES-256-GCM; the body is a 12-byte nonce, then ciphertext and tag.
fn gcm(key: &[u8], body: &[u8]) -> Option<String> {
    let (nonce, sealed) = body.split_at_checked(12)?;
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, key).ok()?);
    let mut buf = sealed.to_vec();
    let plain = key.open_in_place(aead::Nonce::try_assume_unique_for_key(nonce).ok()?, aead::Aad::empty(), &mut buf).ok()?;
    String::from_utf8(plain.to_vec()).ok()
}

/// The AES key from the old app's `Local State`, itself protected with DPAPI for this Windows user.
fn windows_key(dir: &Path) -> Option<Vec<u8>> {
    let state: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("Local State")).ok()?).ok()?;
    let blob = base64::engine::general_purpose::STANDARD.decode(state["os_crypt"]["encrypted_key"].as_str()?).ok()?;
    dpapi_unprotect(blob.strip_prefix(b"DPAPI")?)
}

#[cfg(windows)]
fn dpapi_unprotect(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptUnprotectData};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: `input` points at live bytes; on success Windows allocates `out`, which we copy and free.
    unsafe {
        if CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 0, &mut out) == 0 {
            return None;
        }
        let key = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Some(key)
    }
}

#[cfg(not(windows))]
fn dpapi_unprotect(_: &[u8]) -> Option<Vec<u8>> {
    None
}

/// The random password Electron keeps in the Secret Service for "Play It Up".
/// shortcut: KDE Wallet isn't searched, so KDE users re-enter passwords; add it if they report it.
fn linux_password() -> Option<String> {
    // Sets up the Secret Service as keyring-core's default store.
    keyring::Entry::store_status().as_ref().ok()?;
    let spec = std::collections::HashMap::from([("application", "Play It Up")]);
    keyring_core::Entry::search(&spec).ok()?.into_iter().find_map(|e| e.get_password().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    // Made with Python's `cryptography` the way Chromium's OSCrypt does it.
    fn body(b64: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode(b64).unwrap()[3..].to_vec()
    }

    #[test]
    fn decrypts_linux_fallback() {
        assert_eq!(cbc(b"peanuts", &body("djEwWBhs+Iq9UVoc02r+LU2Tyg==")).as_deref(), Some("hunter2"));
        assert_eq!(cbc(b"wrong", &body("djEwWBhs+Iq9UVoc02r+LU2Tyg==")), None);
        #[cfg(not(windows))]
        assert_eq!(decrypt("djEwWBhs+Iq9UVoc02r+LU2Tyg==", Path::new("/nonexistent")).as_deref(), Some("hunter2"));
    }

    #[test]
    fn decrypts_windows_gcm() {
        let b = body("djEwAAECAwQFBgcICQoLe5bYZx7RByDY67EmBMS0AbE3fAaFQ8M=");
        assert_eq!(gcm(&[0x11; 32], &b).as_deref(), Some("hunter2"));
        assert_eq!(gcm(&[0x12; 32], &b), None);
        assert_eq!(decrypt("bm9wZQ==", Path::new("/nonexistent")), None);
    }
}
