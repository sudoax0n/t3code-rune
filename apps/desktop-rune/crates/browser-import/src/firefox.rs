//! Firefox-family cookie stores: an unencrypted `moz_cookies` SQLite table. Ports
//! `FirefoxCookies.ts`. Covers Firefox and Zen.

use crate::snapshot::snapshot;
use crate::{CookieReadResult, ImportError, ImportedCookie, SameSite, cookie_scope};

/// Schemas 10 to 14 defaulted sameSite to Lax; rawSameSite preserves the declared value.
const RAW_SAMESITE_FIRST_SCHEMA: i64 = 10;
const RAW_SAMESITE_LAST_SCHEMA: i64 = 14;
/// Schema 16+ stores expiry in milliseconds; older schemas use seconds.
const EXPIRY_MILLISECONDS_SCHEMA: i64 = 16;

fn same_site_from_column(value: Option<i64>, raw: Option<i64>) -> SameSite {
    // Schema 9 added the column with no default, so older rows carry NULL.
    match value {
        None => SameSite::Unspecified,
        // Schema 10 to 14 wrote Lax as the default; the raw value tells a real Lax from the default.
        Some(1) if raw == Some(0) => SameSite::Unspecified,
        Some(0) => SameSite::NoRestriction,
        Some(1) => SameSite::Lax,
        Some(2) => SameSite::Strict,
        _ => SameSite::Unspecified,
    }
}

fn expiry_to_seconds(expiry: i64, schema_version: i64) -> Option<i64> {
    if expiry <= 0 {
        return None;
    }
    Some(if schema_version >= EXPIRY_MILLISECONDS_SCHEMA { expiry / 1000 } else { expiry })
}

pub(crate) fn read_firefox_cookies(
    database: &std::path::Path,
) -> Result<CookieReadResult, ImportError> {
    let conn = snapshot(database)?;

    let schema_version: i64 =
        conn.query_row("pragma user_version", [], |row| row.get(0)).unwrap_or(0);
    let has_raw_same_site =
        (RAW_SAMESITE_FIRST_SCHEMA..=RAW_SAMESITE_LAST_SCHEMA).contains(&schema_version);
    let raw_column = if has_raw_same_site { "rawSameSite" } else { "null as rawSameSite" };
    // Only default-container cookies: the web view cannot represent Firefox containers.
    let sql = format!(
        "select host, name, value, path, expiry, isSecure, isHttpOnly, sameSite, {raw_column} \
         from moz_cookies where originAttributes = ''",
    );

    let mut statement = conn.prepare(&sql).map_err(|_| ImportError::ReadFailed)?;
    let rows = statement
        .query_map([], |row| {
            Ok(FirefoxRow {
                host: row.get("host")?,
                name: row.get("name")?,
                value: row.get("value")?,
                path: row.get("path")?,
                expiry: row.get("expiry")?,
                is_secure: row.get("isSecure")?,
                is_http_only: row.get("isHttpOnly")?,
                same_site: row.get("sameSite")?,
                raw_same_site: row.get("rawSameSite")?,
            })
        })
        .map_err(|_| ImportError::ReadFailed)?;

    let mut result = CookieReadResult::default();
    for row in rows {
        let row = row.map_err(|_| ImportError::ReadFailed)?;
        let secure = row.is_secure == 1;
        let (url, domain) = cookie_scope(&row.host, &row.path, secure);
        result.cookies.push(ImportedCookie {
            url,
            name: row.name,
            value: row.value,
            domain,
            path: row.path,
            secure,
            http_only: row.is_http_only == 1,
            expiration: expiry_to_seconds(row.expiry, schema_version),
            same_site: same_site_from_column(row.same_site, row.raw_same_site),
        });
    }
    Ok(result)
}

struct FirefoxRow {
    host: String,
    name: String,
    value: String,
    path: String,
    expiry: i64,
    is_secure: i64,
    is_http_only: i64,
    same_site: Option<i64>,
    raw_same_site: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_site_handling_matches_firefox() {
        assert_eq!(same_site_from_column(None, None), SameSite::Unspecified);
        assert_eq!(same_site_from_column(Some(1), Some(0)), SameSite::Unspecified);
        assert_eq!(same_site_from_column(Some(1), Some(1)), SameSite::Lax);
        assert_eq!(same_site_from_column(Some(0), None), SameSite::NoRestriction);
        assert_eq!(same_site_from_column(Some(2), None), SameSite::Strict);
    }

    #[test]
    fn expiry_units_follow_the_schema() {
        assert_eq!(expiry_to_seconds(0, 20), None);
        assert_eq!(expiry_to_seconds(1_700_000_000, 15), Some(1_700_000_000));
        assert_eq!(expiry_to_seconds(1_700_000_000_000, 16), Some(1_700_000_000));
    }

    #[test]
    fn reads_a_synthetic_database() {
        let dir = std::env::temp_dir().join(format!("t3code-firefox-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("cookies.sqlite");
        let _ = std::fs::remove_file(&path);
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "pragma user_version = 16;
             create table moz_cookies (host text, name text, value text, path text, expiry integer,
               isSecure integer, isHttpOnly integer, sameSite integer, rawSameSite integer,
               originAttributes text);",
        )
        .unwrap();
        db.execute(
            "insert into moz_cookies values
               ('.site.test','sid','v1','/',1700000000000,1,1,2,2,''),
               ('other.test','x','y','/',0,0,0,0,0,'^userContextId=2')",
            [],
        )
        .unwrap();
        drop(db);

        let result = read_firefox_cookies(&path).unwrap();
        // The container cookie is excluded.
        assert_eq!(result.cookies.len(), 1);
        let cookie = &result.cookies[0];
        assert_eq!(cookie.name, "sid");
        assert_eq!(cookie.url, "https://site.test/");
        assert_eq!(cookie.domain.as_deref(), Some(".site.test"));
        assert_eq!(cookie.expiration, Some(1_700_000_000));
        assert_eq!(cookie.same_site, SameSite::Strict);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
