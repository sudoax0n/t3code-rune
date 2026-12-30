//! Bring a person's existing sign-ins from their own installed browsers into one of Rune's browser
//! profiles, so they stay signed in to their sites instead of logging in to each by hand. This is
//! the same "import from another browser" that the desktop app ships, ported from
//! `apps/desktop/src/preview/BrowserImport`.
//!
//! Everything here reads the person's own cookie stores on their own machine. The caller writes the
//! returned cookies into the profile's own cookie jar through the web view. A profile jar only
//! exists on macOS and Windows, so import has no destination on Linux.

mod chromium;
mod firefox;
mod keys;
mod safari;
mod snapshot;
mod sources;

pub use sources::{Source, SourceProfile, installed_sources, sources};

/// How a cookie limits itself to sites that may send it back. Kept distinct from `NoRestriction`:
/// guessing would widen a cookie's scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    Unspecified,
    NoRestriction,
    Lax,
    Strict,
}

/// One cookie read from a source browser, ready to write into a profile jar.
#[derive(Clone, PartialEq, Eq)]
pub struct ImportedCookie {
    pub url: String,
    pub name: String,
    pub value: String,
    /// Left `None` for host-only cookies. A supplied domain widens the cookie, and the web view
    /// rejects `__Host-` cookies that carry one.
    pub domain: Option<String>,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Unix seconds, or `None` for a session cookie.
    pub expiration: Option<i64>,
    pub same_site: SameSite,
}

/// What a read gave back, with a tally of the cookies that could not be decrypted.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CookieReadResult {
    pub cookies: Vec<ImportedCookie>,
    pub undecryptable: usize,
}

/// Why a source could not be imported from. The caller turns these into the person's own wording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportError {
    /// The chosen profile or permission to import is no longer available.
    DestinationUnavailable,
    /// This system does not keep that browser's cookies.
    UnsupportedPlatform,
    /// The browser is installed but its cookie store is not where it is expected.
    NotInstalled,
    /// macOS Full Disk Access is needed to read Safari's cookies.
    NeedsFullDiskAccess,
    /// The Keychain holds no key, or its access was refused.
    NeedsKeychainApproval,
    KeychainItemMissing,
    KeychainUnavailable,
    /// The source profile was not one this source lists.
    UnknownSourceProfile,
    /// The cookie store could not be opened or parsed.
    ReadFailed,
}

/// Reads and decrypts every cookie from one profile of one installed browser.
pub fn import(source_id: &str, profile_directory: &str) -> Result<CookieReadResult, ImportError> {
    sources::import(source_id, profile_directory)
}

/// `(url, domain)` for a cookie, matching the desktop app's `cookieScope`.
pub(crate) fn cookie_scope(host: &str, path: &str, secure: bool) -> (String, Option<String>) {
    let is_domain_cookie = host.starts_with('.');
    let bare = bare_host(host);
    // Wrap a bare IPv6 host in brackets so the URL parses.
    let authority = if bare.contains(':') && !(bare.starts_with('[') && bare.ends_with(']')) {
        format!("[{bare}]")
    } else {
        bare.to_owned()
    };
    let scheme = if secure { "https" } else { "http" };
    let domain = is_domain_cookie.then(|| host.to_owned());
    (format!("{scheme}://{authority}{path}"), domain)
}

pub(crate) fn bare_host(host: &str) -> &str {
    host.strip_prefix('.').unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_keeps_domain_only_for_domain_cookies() {
        assert_eq!(
            cookie_scope(".example.com", "/", true),
            ("https://example.com/".into(), Some(".example.com".into())),
        );
        assert_eq!(cookie_scope("example.com", "/a", false), ("http://example.com/a".into(), None));
    }

    #[test]
    fn scope_brackets_ipv6_hosts() {
        let (url, _) = cookie_scope("::1", "/", true);
        assert_eq!(url, "https://[::1]/");
        let (url, _) = cookie_scope("[::1]", "/", true);
        assert_eq!(url, "https://[::1]/");
    }
}
