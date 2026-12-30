//! Safari can use the Mac's passkeys even when this app lacks the browser entitlement or
//! the page runs on a server. Only the person can send a page there.

use url::Url;

use crate::address;

fn destination(raw: &str, same_machine: bool) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    // A server's localhost would refer to a different site on the Mac.
    let local = address::is_local(&url);
    if local && !same_machine {
        return None;
    }
    (url.scheme() == "https" || (url.scheme() == "http" && local)).then_some(url)
}

#[cfg(target_os = "macos")]
pub fn action(app: &t3_core::App, tab: &crate::sessions::Session) -> Option<t3_ui::MenuItem> {
    use crate::state::{browser, is_incognito};
    use t3_prefs::t;
    use t3_ui::{Confirm, MenuItem, confirm};

    if is_incognito(app, tab.profile_id.as_deref()) {
        return None;
    }
    let thread = browser(app).shown.as_ref()?;
    let same_machine = crate::web_tabs::usable(app, &thread.environment);
    let url = destination(tab.url()?, same_machine)?;
    let host = address::host(url.as_str());
    let remote = tab.on_server();
    let item = MenuItem::new(t(app, "Use a passkey in Safari", &[])).key("browser-passkey");
    Some(item.on_select(move |app, tx| {
        let title = t3_prefs::t!(app, "Open {host} in Safari?", host = host.clone());
        let body = if remote {
            "This tab runs on the server and can’t use your Mac’s passkeys. You’ll sign in only in Safari."
        } else {
            "You’ll sign in to the site only in Safari."
        };
        let url = url.clone();
        let question = Confirm::new(title)
            .body(t(app, body, &[]))
            .action(t(app, "Open in Safari", &[]))
            .on_confirm(move |app, _| launch(app, &url));
        confirm(app, tx, question);
    }))
}

#[cfg(target_os = "macos")]
fn launch(app: &t3_core::App, url: &Url) {
    let Some(handle) = app.handle.clone() else { return };
    t3_web_view::open_in_safari(url.as_str(), move |ok| {
        if !ok {
            handle.update(|app: &mut t3_core::App, tx| {
                let title = t3_prefs::t(app, "Could not open Safari", &[]);
                t3_ui::toast(app, tx, t3_ui::Toast::error(title));
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safari_only_gets_web_authentication_pages_on_the_right_machine() {
        let site = "https://login.example.org/check?from=store#account";
        assert_eq!(destination(site, false).unwrap().as_str(), site);
        for local in ["http://localhost:8080/", "https://[::1]/", "https://127.0.0.1/"] {
            assert!(destination(local, true).is_some());
            assert!(destination(local, false).is_none());
        }
        for refused in [
            "http://example.org/",
            "https://me:pw@example.org/",
            "file:///tmp/page.html",
            "javascript:alert(1)",
            "t3code://pair",
        ] {
            assert!(destination(refused, true).is_none());
        }
    }
}
