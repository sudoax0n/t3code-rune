//! Safari's `Cookies.binarycookies` format. Ports `SafariCookies.ts`. The header and page sizes are
//! big-endian; page bodies are little-endian. Reading the file on macOS needs Full Disk Access.

use crate::{ImportError, ImportedCookie, SameSite, cookie_scope};

/// Safari's timestamps count seconds from 2001-01-01, not the Unix epoch.
const APPLE_EPOCH_OFFSET_SECONDS: i64 = 978_307_200;
const PAGE_HEADER_SIZE: usize = 12;
const RECORD_HEADER_SIZE: usize = 56;
const FLAG_SECURE: u32 = 0x1;
const FLAG_HTTP_ONLY: u32 = 0x4;

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap()))
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn le_f64(bytes: &[u8], at: usize) -> Option<f64> {
    bytes.get(at..at + 8).map(|s| f64::from_le_bytes(s.try_into().unwrap()))
}

fn read_cstring(bytes: &[u8], start: usize) -> String {
    let slice = bytes.get(start..).unwrap_or(&[]);
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).into_owned()
}

fn fail() -> ImportError {
    ImportError::ReadFailed
}

pub(crate) fn parse_binary_cookies(buffer: &[u8]) -> Result<Vec<ImportedCookie>, ImportError> {
    if buffer.len() < 8 || &buffer[0..4] != b"cook" {
        return Err(fail());
    }
    let page_count = be_u32(buffer, 4).ok_or_else(fail)? as usize;
    // subarray clamps silently elsewhere, so reject truncated page tables up front.
    let table_end =
        8usize.checked_add(page_count.checked_mul(4).ok_or_else(fail)?).ok_or_else(fail)?;
    if table_end > buffer.len() {
        return Err(fail());
    }
    let mut page_sizes = Vec::with_capacity(page_count);
    for index in 0..page_count {
        page_sizes.push(be_u32(buffer, 8 + index * 4).ok_or_else(fail)? as usize);
    }

    let mut cookies = Vec::new();
    let mut page_start = table_end;
    for page_size in page_sizes {
        if page_size < PAGE_HEADER_SIZE {
            return Err(fail());
        }
        let page_end = page_start.checked_add(page_size).ok_or_else(fail)?;
        if page_end > buffer.len() {
            return Err(fail());
        }
        let page = &buffer[page_start..page_end];
        page_start = page_end;

        let cookie_count = le_u32(page, 4).ok_or_else(fail)? as usize;
        let offset_table_end = PAGE_HEADER_SIZE
            .checked_add(cookie_count.checked_mul(4).ok_or_else(fail)?)
            .ok_or_else(fail)?;
        if offset_table_end > page.len() {
            return Err(fail());
        }

        // Reject offsets into the header, table, or earlier records, so no cookie is fabricated.
        let mut records: Vec<(usize, usize)> = Vec::with_capacity(cookie_count);
        for index in 0..cookie_count {
            let cookie_start = le_u32(page, 8 + index * 4).ok_or_else(fail)? as usize;
            if cookie_start < offset_table_end
                || cookie_start.checked_add(RECORD_HEADER_SIZE).ok_or_else(fail)? > page.len()
            {
                return Err(fail());
            }
            let record_size = le_u32(page, cookie_start).ok_or_else(fail)? as usize;
            let cookie_end = cookie_start.checked_add(record_size).ok_or_else(fail)?;
            if record_size < RECORD_HEADER_SIZE || cookie_end > page.len() {
                return Err(fail());
            }
            records.push((cookie_start, cookie_end));
        }
        // Once sorted by start, any overlap shows between neighbours.
        let mut sorted = records.clone();
        sorted.sort_by_key(|range| range.0);
        let mut previous_end = 0;
        for &(start, end) in &sorted {
            if start < previous_end {
                return Err(fail());
            }
            previous_end = end;
        }

        for (cookie_start, cookie_end) in records {
            let cookie = &page[cookie_start..cookie_end];
            let flags = le_u32(cookie, 8).ok_or_else(fail)?;
            let offsets = [
                le_u32(cookie, 16).ok_or_else(fail)? as usize,
                le_u32(cookie, 20).ok_or_else(fail)? as usize,
                le_u32(cookie, 24).ok_or_else(fail)? as usize,
                le_u32(cookie, 28).ok_or_else(fail)? as usize,
            ];
            if offsets.iter().any(|&offset| offset < RECORD_HEADER_SIZE || offset >= cookie.len()) {
                return Err(fail());
            }
            let expiry = le_f64(cookie, 40).ok_or_else(fail)?;
            let domain = read_cstring(cookie, offsets[0]);
            let name = read_cstring(cookie, offsets[1]);
            let path = read_cstring(cookie, offsets[2]);
            let value = read_cstring(cookie, offsets[3]);
            if domain.is_empty() || name.is_empty() {
                continue;
            }
            let path = if path.is_empty() { "/".to_owned() } else { path };
            let secure = flags & FLAG_SECURE != 0;
            // Far beyond any real date, but still exact in an f64 and safe to add to.
            if !expiry.is_finite() || expiry > 1e15 {
                return Err(fail());
            }
            let expiration =
                (expiry > 0.0).then(|| expiry.floor() as i64 + APPLE_EPOCH_OFFSET_SECONDS);
            let (url, scope_domain) = cookie_scope(&domain, &path, secure);
            cookies.push(ImportedCookie {
                url,
                name,
                value,
                domain: scope_domain,
                path,
                secure,
                http_only: flags & FLAG_HTTP_ONLY != 0,
                expiration,
                // Safari's SameSite flag encoding is undocumented; Lax avoids widening scope.
                same_site: SameSite::Lax,
            });
        }
    }

    // Pages end with an 8-byte checksum and an optional length-prefixed plist.
    let trailer = buffer.len() - page_start;
    let valid_trailer = trailer == 0
        || trailer == 8
        || (trailer >= 12
            && be_u32(buffer, page_start + 8)
                .and_then(|length| (length as usize).checked_add(12))
                .is_some_and(|expected| trailer == expected));
    if !valid_trailer {
        return Err(fail());
    }
    Ok(cookies)
}

/// Reads and parses Safari's cookie jar, mapping a permission denial to [`ImportError::NeedsFullDiskAccess`].
pub(crate) fn read_safari_cookies(
    path: &std::path::Path,
) -> Result<Vec<ImportedCookie>, ImportError> {
    let bytes = std::fs::read(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => ImportError::NeedsFullDiskAccess,
        _ => ImportError::ReadFailed,
    })?;
    parse_binary_cookies(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds one Safari record with the given fields.
    fn record(
        domain: &str,
        name: &str,
        path: &str,
        value: &str,
        flags: u32,
        expiry: f64,
    ) -> Vec<u8> {
        let header = RECORD_HEADER_SIZE;
        let mut strings = Vec::new();
        let mut push = |text: &str| -> u32 {
            let at = header + strings.len();
            strings.extend_from_slice(text.as_bytes());
            strings.push(0);
            at as u32
        };
        let url_offset = push(domain);
        let name_offset = push(name);
        let path_offset = push(path);
        let value_offset = push(value);

        let mut record = vec![0u8; header];
        let size = (header + strings.len()) as u32;
        record[0..4].copy_from_slice(&size.to_le_bytes());
        record[8..12].copy_from_slice(&flags.to_le_bytes());
        record[16..20].copy_from_slice(&url_offset.to_le_bytes());
        record[20..24].copy_from_slice(&name_offset.to_le_bytes());
        record[24..28].copy_from_slice(&path_offset.to_le_bytes());
        record[28..32].copy_from_slice(&value_offset.to_le_bytes());
        record[40..48].copy_from_slice(&expiry.to_le_bytes());
        record.extend_from_slice(&strings);
        record
    }

    fn page(records: &[Vec<u8>]) -> Vec<u8> {
        let header = PAGE_HEADER_SIZE;
        let table = records.len() * 4;
        let mut offsets = Vec::new();
        let mut body = Vec::new();
        for record in records {
            offsets.push((header + table + body.len()) as u32);
            body.extend_from_slice(record);
        }
        let mut page = vec![0u8; 4]; // page tag, ignored by the reader
        page.extend_from_slice(&(records.len() as u32).to_le_bytes());
        for offset in offsets {
            page.extend_from_slice(&offset.to_le_bytes());
        }
        page.extend_from_slice(&0u32.to_le_bytes()); // end-of-offset-table marker
        page.extend_from_slice(&body);
        page
    }

    fn file(pages: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"cook".to_vec();
        out.extend_from_slice(&(pages.len() as u32).to_be_bytes());
        for page in pages {
            out.extend_from_slice(&(page.len() as u32).to_be_bytes());
        }
        for page in pages {
            out.extend_from_slice(page);
        }
        out.extend_from_slice(&[0u8; 8]); // checksum trailer
        out
    }

    #[test]
    fn parses_synthetic_cookies() {
        let records = vec![
            record(".apple.test", "sid", "/", "abc", FLAG_SECURE | FLAG_HTTP_ONLY, 700_000_000.0),
            record("host.test", "x", "", "y", 0, 0.0),
        ];
        let bytes = file(&[page(&records)]);
        let cookies = parse_binary_cookies(&bytes).unwrap();
        assert_eq!(cookies.len(), 2);

        let secure = &cookies[0];
        assert_eq!(secure.name, "sid");
        assert_eq!(secure.url, "https://apple.test/");
        assert_eq!(secure.domain.as_deref(), Some(".apple.test"));
        assert!(secure.secure && secure.http_only);
        assert_eq!(secure.expiration, Some(700_000_000 + APPLE_EPOCH_OFFSET_SECONDS));
        assert_eq!(secure.same_site, SameSite::Lax);

        let plain = &cookies[1];
        assert_eq!(plain.url, "http://host.test/");
        assert_eq!(plain.path, "/");
        assert_eq!(plain.expiration, None);
    }

    #[test]
    fn rejects_an_impossible_expiry() {
        for expiry in [f64::INFINITY, f64::NAN, f64::MAX] {
            let bytes = file(&[page(&[record("a.test", "x", "/", "y", 0, expiry)])]);
            assert!(matches!(parse_binary_cookies(&bytes), Err(ImportError::ReadFailed)));
        }
    }

    #[test]
    fn rejects_a_bad_magic() {
        assert!(matches!(parse_binary_cookies(b"nope____"), Err(ImportError::ReadFailed)));
    }

    #[test]
    fn rejects_a_truncated_page_table() {
        let mut bytes = b"cook".to_vec();
        bytes.extend_from_slice(&9u32.to_be_bytes()); // claims nine pages
        assert!(matches!(parse_binary_cookies(&bytes), Err(ImportError::ReadFailed)));
    }
}
