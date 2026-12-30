//! Chromium cookie stores: a SQLite `cookies` table whose values are encrypted with OSCrypt. Ports
//! `ChromiumCookies.ts`.
//!
//! - macOS and Linux use AES-128-CBC with a fixed IV of sixteen spaces.
//! - Windows uses AES-256-GCM (nonce, ciphertext, 16-byte tag).
//! - Chromium 127+ (schema 24+) prefixes the plaintext with SHA-256 of the host, which we verify
//!   and strip.

use aes::Aes128;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use cipher::block_padding::Pkcs7;
use cipher::{BlockDecryptMut, KeyIvInit};
use sha2::{Digest, Sha256};

use crate::snapshot::snapshot;
use crate::{CookieReadResult, ImportError, ImportedCookie, SameSite, cookie_scope};

/// OSCrypt's CBC mode uses a fixed IV of sixteen spaces, not a per-record one.
const AES_CBC_IV: [u8; 16] = [0x20; 16];
const GCM_NONCE_LEN: usize = 12;
const GCM_TAG_LEN: usize = 16;
/// Seconds between the Windows epoch (1601) Chromium counts from and the Unix epoch.
const WEBKIT_EPOCH_OFFSET_SECONDS: i64 = 11_644_473_600;
/// Schema at which Chromium began binding a cookie's value to its host with a SHA-256 prefix.
const DOMAIN_BOUND_SCHEMA: i64 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Mac,
    Linux,
    Windows,
}

/// The keys OSCrypt may have used, by record prefix. Each source resolves only what its platform
/// needs.
#[derive(Clone, Default)]
pub(crate) struct ChromiumKeys {
    pub cbc_v10: Option<[u8; 16]>,
    pub cbc_v11: Option<[u8; 16]>,
    /// Some Linux clients encrypt with an empty passphrase; retried on failure (crbug.com/1195256).
    pub cbc_empty: Option<[u8; 16]>,
    pub gcm_v10: Option<[u8; 32]>,
}

fn strip_domain_binding(plaintext: &[u8], domain: &str, schema_version: i64) -> Option<Vec<u8>> {
    if schema_version < DOMAIN_BOUND_SCHEMA {
        return Some(plaintext.to_vec());
    }
    let hash = Sha256::digest(domain.as_bytes());
    if plaintext.len() >= 32 && plaintext[..32] == hash[..] {
        Some(plaintext[32..].to_vec())
    } else {
        None
    }
}

fn decrypt_cbc(
    payload: &[u8],
    key: &[u8; 16],
    domain: &str,
    schema_version: i64,
) -> Option<String> {
    let plaintext = cbc::Decryptor::<Aes128>::new(key.into(), &AES_CBC_IV.into())
        .decrypt_padded_vec_mut::<Pkcs7>(payload)
        .ok()?;
    let value = strip_domain_binding(&plaintext, domain, schema_version)?;
    Some(String::from_utf8_lossy(&value).into_owned())
}

fn decrypt_gcm(
    payload: &[u8],
    key: &[u8; 32],
    domain: &str,
    schema_version: i64,
) -> Option<String> {
    if payload.len() < GCM_NONCE_LEN + GCM_TAG_LEN {
        return None;
    }
    let (nonce, ciphertext) = payload.split_at(GCM_NONCE_LEN);
    let cipher = Aes256Gcm::new(key.into());
    let plaintext = cipher.decrypt(Nonce::from_slice(nonce), ciphertext).ok()?;
    let value = strip_domain_binding(&plaintext, domain, schema_version)?;
    Some(String::from_utf8_lossy(&value).into_owned())
}

/// Decrypts one `encrypted_value`. `None` when no held key can read it.
pub(crate) fn decrypt_chromium_value(
    encrypted: &[u8],
    keys: &ChromiumKeys,
    domain: &str,
    schema_version: i64,
    platform: Platform,
) -> Option<String> {
    if encrypted.is_empty() {
        return Some(String::new());
    }
    let prefix: Vec<u8> = encrypted.iter().take(3).copied().collect();
    let payload = encrypted.get(3..).unwrap_or(&[]);

    // Windows v10 uses AES-256-GCM; app-bound v20 records carry no key we can read.
    if platform == Platform::Windows {
        return match (prefix.as_slice(), keys.gcm_v10) {
            (b"v10", Some(key)) => decrypt_gcm(payload, &key, domain, schema_version),
            _ => None,
        };
    }

    if prefix == b"v10" {
        let key = keys.cbc_v10?;
        return decrypt_cbc(payload, &key, domain, schema_version).or_else(|| {
            keys.cbc_empty.and_then(|e| decrypt_cbc(payload, &e, domain, schema_version))
        });
    }
    if prefix == b"v11" {
        let key = keys.cbc_v11?;
        return decrypt_cbc(payload, &key, domain, schema_version).or_else(|| {
            keys.cbc_empty.and_then(|e| decrypt_cbc(payload, &e, domain, schema_version))
        });
    }
    // A value with no known prefix is stored in the clear on macOS and Linux.
    strip_domain_binding(encrypted, domain, schema_version)
        .map(|value| String::from_utf8_lossy(&value).into_owned())
}

fn same_site_from_column(value: i64) -> SameSite {
    match value {
        0 => SameSite::NoRestriction,
        1 => SameSite::Lax,
        2 => SameSite::Strict,
        _ => SameSite::Unspecified,
    }
}

fn to_unix_seconds(webkit_seconds: i64) -> Option<i64> {
    (webkit_seconds > 0).then_some(webkit_seconds - WEBKIT_EPOCH_OFFSET_SECONDS)
}

pub(crate) fn read_chromium_cookies(
    database: &std::path::Path,
    keys: &ChromiumKeys,
    platform: Platform,
) -> Result<CookieReadResult, ImportError> {
    let conn = snapshot(database)?;

    // Chromium razes a damaged jar to a file with no tables and rebuilds it on its next write.
    let table = "select 1 from sqlite_master where type = 'table' and name = 'cookies'";
    match conn.query_row(table, [], |_| Ok(())) {
        Ok(()) => {}
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(CookieReadResult::default()),
        // Locked or damaged is not the same as empty.
        Err(_) => return Err(ImportError::ReadFailed),
    }

    let schema_version: i64 = conn
        .query_row("select value from meta where key = 'version' limit 1", [], |row| {
            // meta.value may be stored as text or integer.
            let raw: rusqlite::types::Value = row.get(0)?;
            Ok(match raw {
                rusqlite::types::Value::Integer(n) => n,
                rusqlite::types::Value::Text(t) => t.trim().parse().unwrap_or(0),
                _ => 0,
            })
        })
        .unwrap_or(0);

    let top_frame =
        if schema_version >= 15 { "top_frame_site_key" } else { "'' as top_frame_site_key" };
    let sql = format!(
        "select host_key, name, value, encrypted_value, path, \
         expires_utc / 1000000 as expires_seconds, is_secure, is_httponly, samesite, {top_frame} \
         from cookies",
    );

    let mut statement = conn.prepare(&sql).map_err(|_| ImportError::ReadFailed)?;
    let rows = statement
        .query_map([], |row| {
            Ok(ChromiumRow {
                host_key: row.get("host_key")?,
                name: row.get("name")?,
                value: row.get("value")?,
                encrypted_value: row.get("encrypted_value")?,
                path: row.get("path")?,
                expires_seconds: row.get("expires_seconds")?,
                is_secure: row.get("is_secure")?,
                is_httponly: row.get("is_httponly")?,
                samesite: row.get("samesite")?,
                top_frame_site_key: row.get("top_frame_site_key")?,
            })
        })
        .map_err(|_| ImportError::ReadFailed)?;

    let mut result = CookieReadResult::default();
    for row in rows {
        let row = row.map_err(|_| ImportError::ReadFailed)?;
        // A partitioned cookie we cannot represent; count it as skipped.
        if !row.top_frame_site_key.is_empty() {
            result.undecryptable += 1;
            continue;
        }
        let value = if row.encrypted_value.is_empty() {
            Some(row.value.clone())
        } else {
            decrypt_chromium_value(
                &row.encrypted_value,
                keys,
                &row.host_key,
                schema_version,
                platform,
            )
        };
        let Some(value) = value else {
            result.undecryptable += 1;
            continue;
        };
        let secure = row.is_secure == 1;
        let (url, domain) = cookie_scope(&row.host_key, &row.path, secure);
        result.cookies.push(ImportedCookie {
            url,
            name: row.name,
            value,
            domain,
            path: row.path,
            secure,
            http_only: row.is_httponly == 1,
            expiration: to_unix_seconds(row.expires_seconds),
            same_site: same_site_from_column(row.samesite),
        });
    }
    Ok(result)
}

struct ChromiumRow {
    host_key: String,
    name: String,
    value: String,
    encrypted_value: Vec<u8>,
    path: String,
    expires_seconds: i64,
    is_secure: i64,
    is_httponly: i64,
    samesite: i64,
    top_frame_site_key: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncryptMut;

    fn encrypt_cbc(key: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
        let mut out = b"v10".to_vec();
        out.extend(
            cbc::Encryptor::<Aes128>::new(key.into(), &AES_CBC_IV.into())
                .encrypt_padded_vec_mut::<Pkcs7>(plaintext),
        );
        out
    }

    fn encrypt_gcm(key: &[u8; 32], nonce: &[u8; 12], plaintext: &[u8]) -> Vec<u8> {
        let cipher = Aes256Gcm::new(key.into());
        let sealed = cipher.encrypt(Nonce::from_slice(nonce), plaintext).unwrap();
        let mut out = b"v10".to_vec();
        out.extend_from_slice(nonce);
        out.extend(sealed);
        out
    }

    #[test]
    fn cbc_round_trips_a_value() {
        let key = [7u8; 16];
        let keys = ChromiumKeys { cbc_v10: Some(key), ..Default::default() };
        let blob = encrypt_cbc(&key, b"session=abc123");
        let value = decrypt_chromium_value(&blob, &keys, "example.com", 20, Platform::Linux);
        assert_eq!(value.as_deref(), Some("session=abc123"));
    }

    #[test]
    fn cbc_falls_back_to_the_empty_passphrase_key() {
        let empty = [9u8; 16];
        let keys =
            ChromiumKeys { cbc_v10: Some([1u8; 16]), cbc_empty: Some(empty), ..Default::default() };
        let blob = encrypt_cbc(&empty, b"k=v");
        assert_eq!(
            decrypt_chromium_value(&blob, &keys, "a.test", 20, Platform::Linux).as_deref(),
            Some("k=v"),
        );
    }

    #[test]
    fn gcm_round_trips_on_windows() {
        let key = [3u8; 32];
        let keys = ChromiumKeys { gcm_v10: Some(key), ..Default::default() };
        let blob = encrypt_gcm(&key, &[5u8; 12], b"token=xyz");
        assert_eq!(
            decrypt_chromium_value(&blob, &keys, "a.test", 20, Platform::Windows).as_deref(),
            Some("token=xyz"),
        );
    }

    #[test]
    fn domain_binding_is_stripped_and_enforced() {
        let key = [7u8; 16];
        let keys = ChromiumKeys { cbc_v10: Some(key), ..Default::default() };
        let domain = "example.com";
        let mut bound = Sha256::digest(domain.as_bytes()).to_vec();
        bound.extend_from_slice(b"value");
        let blob = encrypt_cbc(&key, &bound);
        // Schema 24+ verifies and strips the host hash.
        assert_eq!(
            decrypt_chromium_value(&blob, &keys, domain, 24, Platform::Linux).as_deref(),
            Some("value"),
        );
        // A value bound to another host is rejected.
        assert_eq!(decrypt_chromium_value(&blob, &keys, "other.test", 24, Platform::Linux), None);
    }

    #[test]
    fn a_wrong_key_does_not_decrypt() {
        let keys = ChromiumKeys { cbc_v10: Some([2u8; 16]), ..Default::default() };
        let blob = encrypt_cbc(&[7u8; 16], b"secret");
        assert_eq!(decrypt_chromium_value(&blob, &keys, "a.test", 20, Platform::Linux), None);
    }

    #[test]
    fn empty_value_decrypts_to_empty_string() {
        let keys = ChromiumKeys::default();
        assert_eq!(
            decrypt_chromium_value(&[], &keys, "a.test", 20, Platform::Linux).as_deref(),
            Some(""),
        );
    }

    #[test]
    fn reads_a_synthetic_database() {
        let key = [7u8; 16];
        let dir = std::env::temp_dir().join(format!("t3code-chrome-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("Cookies");
        let _ = std::fs::remove_file(&path);
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "create table meta (key text, value text); insert into meta values ('version','20');
             create table cookies (host_key text, name text, value text, encrypted_value blob,
               path text, expires_utc integer, is_secure integer, is_httponly integer,
               samesite integer, top_frame_site_key text);",
        )
        .unwrap();
        let encrypted = encrypt_cbc(&key, b"yes");
        db.execute(
            "insert into cookies values ('.example.com','sid','',?1,'/',0,1,1,1,'')",
            [&encrypted],
        )
        .unwrap();
        // A partitioned cookie is skipped.
        db.execute(
            "insert into cookies values ('a.test','p','plain',x'','/',0,0,0,0,'https://top.test')",
            [],
        )
        .unwrap();
        // One that is held is not reported as empty.
        db.execute_batch("begin exclusive").unwrap();
        let held = read_chromium_cookies(&path, &ChromiumKeys::default(), Platform::Linux);
        assert_eq!(held.err(), Some(ImportError::ReadFailed));
        drop(db);

        let keys = ChromiumKeys { cbc_v10: Some(key), ..Default::default() };
        let result = read_chromium_cookies(&path, &keys, Platform::Linux).unwrap();
        assert_eq!(result.cookies.len(), 1);
        assert_eq!(result.undecryptable, 1);
        let cookie = &result.cookies[0];
        assert_eq!(cookie.name, "sid");
        assert_eq!(cookie.value, "yes");
        assert_eq!(cookie.url, "https://example.com/");
        assert_eq!(cookie.domain.as_deref(), Some(".example.com"));
        assert!(cookie.secure && cookie.http_only);
        assert_eq!(cookie.same_site, SameSite::Lax);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
