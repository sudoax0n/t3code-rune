//! Resolving the OSCrypt key for Chromium cookies. The sources differ per system, so each branch is
//! compiled only where it runs: macOS reads the Keychain (which prompts the person), Windows unwraps
//! the DPAPI key from Local State, and Linux uses Chromium's documented fallback passphrase. Ports
//! `ChromiumKeys.ts`.

use crate::ImportError;
use crate::chromium::ChromiumKeys;

// Windows derives no key here; it unwraps the DPAPI key instead.
#[cfg(not(windows))]
const KEY_SALT: &[u8] = b"saltysalt";
#[cfg(target_os = "macos")]
const MAC_KEY_ITERATIONS: u32 = 1003;
#[cfg(not(any(target_os = "macos", windows)))]
const LINUX_KEY_ITERATIONS: u32 = 1;
#[cfg(not(any(target_os = "macos", windows)))]
const LINUX_FALLBACK_PASSPHRASE: &[u8] = b"peanuts";

#[cfg(not(windows))]
fn derive(passphrase: &[u8], iterations: u32) -> [u8; 16] {
    use pbkdf2::pbkdf2_hmac;
    use sha1::Sha1;

    let mut key = [0u8; 16];
    pbkdf2_hmac::<Sha1>(passphrase, KEY_SALT, iterations, &mut key);
    key
}

#[cfg(target_os = "macos")]
pub(crate) fn resolve_chromium_keys(
    keychain_service: Option<&str>,
    keychain_account: Option<&str>,
    _windows_local_state: Option<&std::path::Path>,
) -> Result<ChromiumKeys, ImportError> {
    let (Some(service), Some(account)) = (keychain_service, keychain_account) else {
        return Err(ImportError::UnsupportedPlatform);
    };
    let secret = read_keychain_secret(service, account)?;
    Ok(ChromiumKeys {
        cbc_v10: Some(derive(secret.as_bytes(), MAC_KEY_ITERATIONS)),
        ..Default::default()
    })
}

/// `security find-generic-password -w` returns the stored passphrase and triggers the system's own
/// access prompt. Its exit codes tell a missing key from a refused one without parsing messages.
#[cfg(target_os = "macos")]
fn read_keychain_secret(service: &str, account: &str) -> Result<String, ImportError> {
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-w", "-s", service, "-a", account])
        .output()
        .map_err(|_| ImportError::KeychainUnavailable)?;
    if !output.status.success() {
        // 44 is errSecItemNotFound; anything else (including a declined prompt) is a consent failure.
        return Err(match output.status.code() {
            Some(44) => ImportError::KeychainItemMissing,
            _ => ImportError::NeedsKeychainApproval,
        });
    }
    let secret = String::from_utf8_lossy(&output.stdout).trim_end_matches(['\n', '\r']).to_owned();
    if secret.is_empty() {
        return Err(ImportError::KeychainItemMissing);
    }
    Ok(secret)
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) fn resolve_chromium_keys(
    _keychain_service: Option<&str>,
    _keychain_account: Option<&str>,
    _windows_local_state: Option<&std::path::Path>,
) -> Result<ChromiumKeys, ImportError> {
    // v10 always uses the fallback passphrase; some clients encrypt with an empty one.
    Ok(ChromiumKeys {
        cbc_v10: Some(derive(LINUX_FALLBACK_PASSPHRASE, LINUX_KEY_ITERATIONS)),
        cbc_empty: Some(derive(b"", LINUX_KEY_ITERATIONS)),
        ..Default::default()
    })
}

#[cfg(windows)]
pub(crate) fn resolve_chromium_keys(
    _keychain_service: Option<&str>,
    _keychain_account: Option<&str>,
    windows_local_state: Option<&std::path::Path>,
) -> Result<ChromiumKeys, ImportError> {
    let path = windows_local_state.ok_or(ImportError::ReadFailed)?;
    let contents = std::fs::read_to_string(path).map_err(|_| ImportError::ReadFailed)?;
    let wrapped = windows_wrapped_key(&contents)?;
    Ok(ChromiumKeys { gcm_v10: Some(unwrap_dpapi_key(&wrapped)?), ..Default::default() })
}

/// The base64, DPAPI-wrapped key from Local State, with its "DPAPI" prefix removed. App-bound v20
/// keys cannot be read from another process, so they are not supported.
#[cfg(windows)]
fn windows_wrapped_key(contents: &str) -> Result<Vec<u8>, ImportError> {
    use base64::Engine;

    let state: serde_json::Value =
        serde_json::from_str(contents).map_err(|_| ImportError::ReadFailed)?;
    let os_crypt = state.get("os_crypt").ok_or(ImportError::ReadFailed)?;
    if os_crypt.get("app_bound_encrypted_key").is_some() {
        return Err(ImportError::UnsupportedPlatform);
    }
    let encoded = os_crypt
        .get("encrypted_key")
        .and_then(serde_json::Value::as_str)
        .ok_or(ImportError::ReadFailed)?;
    let wrapped = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| ImportError::ReadFailed)?;
    const DPAPI_PREFIX: &[u8] = b"DPAPI";
    if !wrapped.starts_with(DPAPI_PREFIX) {
        return Err(ImportError::ReadFailed);
    }
    Ok(wrapped[DPAPI_PREFIX.len()..].to_vec())
}

#[cfg(windows)]
fn unwrap_dpapi_key(wrapped: &[u8]) -> Result<[u8; 32], ImportError> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptUnprotectData};

    let input =
        CRYPT_INTEGER_BLOB { cbData: wrapped.len() as u32, pbData: wrapped.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` points at a live buffer for the call, and `output` is freed with LocalFree.
    unsafe {
        CryptUnprotectData(&input, None, None, None, None, 0, &mut output)
            .map_err(|_| ImportError::ReadFailed)?;
        let plain = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let key: Result<[u8; 32], _> = plain.try_into();
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        key.map_err(|_| ImportError::ReadFailed)
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn derive_matches_oscrypt_vectors() {
        // Chromium's documented Linux v10 key: PBKDF2-HMAC-SHA1("peanuts", "saltysalt", 1, 16).
        let key = derive(b"peanuts", 1);
        assert_eq!(
            key,
            [
                0xfd, 0x62, 0x1f, 0xe5, 0xa2, 0xb4, 0x02, 0x53, 0x9d, 0xfa, 0x14, 0x7c, 0xa9, 0x27,
                0x27, 0x78
            ],
        );
    }
}
