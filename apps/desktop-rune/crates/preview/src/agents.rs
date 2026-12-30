//! The way from a page of the person's own to the browser agents work in. The two keep their cookies
//! apart, so an agent only has the sign-ins made in the second.

use std::time::Instant;

use rune::Tx;
use serde_json::json;
use t3_core::{App, ThreadRef};
use t3_prefs::server;

use crate::state::{browser, browser_mut, failed, report_profiles, sync};

/// Whether the server of the panel's thread runs a browser. Agents have no other.
pub fn has_browser(app: &App) -> bool {
    let thread = browser(app).shown.as_ref();
    thread.is_some_and(|thread| server::capability(app, &thread.environment, "serverBrowser"))
}

/// A remote page moves to the environment. For local work keep the original tab as before.
pub fn open(app: &mut App, tx: &mut Tx) {
    let Some((thread, tab)) = browser(app).shown.clone().zip(browser(app).tab()) else { return };
    let moving = crate::web_tabs::can_move(app, &thread.environment).then(|| tab.clone());
    let mut input = json!({
        "threadId": thread.thread, "runtime": "server", "url": tab.url(), "viewport": tab.viewport,
    });
    // The server takes these as absent, not as null.
    if let Some(profile) = &tab.profile_id {
        input["profileId"] = profile.as_str().into();
    }
    if let Some(zoom) = tab.zoom_factor {
        input["zoomFactor"] = zoom.into();
    }
    if let Some(scheme) = &tab.color_scheme {
        input["colorScheme"] = scheme.as_str().into();
    }
    let entry = browser_mut(app).threads.entry(thread.clone()).or_default();
    if entry.opening.is_some() {
        return;
    }
    let started = Instant::now();
    entry.opening = Some(started);
    if moving.is_some() {
        let owner = thread.clone();
        t3_ui::after(app, crate::state::MOVE_TIMEOUT, move |app, tx| {
            expire(app, tx, &owner, started);
        });
    }
    report_profiles(app, &thread.environment);
    let owner = thread.clone();
    app.call(&thread.environment, "preview.open", input, move |app, tx, reply| {
        let still_here = browser(app).shown.as_ref() == Some(&owner);
        let entry = browser_mut(app).threads.entry(owner).or_default();
        // A timed-out move must not take focus or close a tab after a retry.
        if entry.opening != Some(started) {
            return;
        }
        entry.opening = None;
        match reply {
            Ok(snapshot) => {
                let activate = moving.as_ref().is_none_or(|source| {
                    still_here
                        && entry.tabs.active().is_some_and(|tab| {
                            tab == source || snapshot["tabId"].as_str() == Some(tab.tab_id.as_ref())
                        })
                });
                entry.tabs.answered(&snapshot, activate);
                if let Some(source) = moving
                    && activate
                    && let Some(id) = snapshot["tabId"].as_str()
                {
                    entry.opening = Some(started);
                    entry.moving = Some((source, id.into()));
                }
                sync(app, tx);
            }
            Err(why) => failed(app, tx, "Unable to open browser", &why.to_string()),
        }
    });
    sync(app, tx);
}

fn expire(app: &mut App, tx: &mut Tx, owner: &ThreadRef, started: Instant) {
    let Some(entry) = browser_mut(app).threads.get_mut(owner) else { return };
    if entry.opening == Some(started) {
        entry.opening = None;
        entry.moving = None;
        failed(app, tx, "Unable to open browser", "The request timed out.");
    }
}

/// A successful open can still be loading. Wait for its navigation before closing the source.
pub fn settle(app: &mut App) {
    let state = browser_mut(app);
    let Some(entry) = state.shown.as_ref().and_then(|owner| state.threads.get_mut(owner)) else {
        return;
    };
    let Some((source, id)) = entry.moving.as_ref() else { return };
    let destination = entry.tabs.active().filter(|tab| tab.on_server() && tab.tab_id == *id);
    if destination.is_some_and(|tab| tab.is_loading()) {
        return;
    }
    let close = destination
        .is_some_and(|tab| matches!(tab.nav_status, crate::sessions::Nav::Success { .. }))
        && entry.tabs.get(&source.tab_id) == Some(source);
    let source = source.tab_id.clone();
    entry.moving = None;
    entry.opening = None;
    if close {
        entry.tabs.remove(&source);
        crate::web_tabs::end(app, &source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::{Nav, Session};
    use crate::state::Browser;

    #[test]
    fn a_timed_out_move_allows_retry_and_cannot_close_the_source_later() {
        let mut app = App::default();
        app.insert(Browser::default());
        t3_ui::register(&mut app);
        let thread = ThreadRef { environment: "remote".into(), thread: "thread".into() };
        let state = browser_mut(&mut app);
        state.shown = Some(thread.clone());
        let entry = state.threads.entry(thread.clone()).or_default();
        entry.tabs.open_own(Session { tab_id: "source".into(), ..Session::default() });
        let started = Instant::now();
        entry.opening = Some(started);
        entry.moving = Some((entry.tabs.active().unwrap().clone(), "destination".into()));
        expire(&mut app, &mut Tx::default(), &thread, started);
        let entry = browser(&app).thread().unwrap();
        assert!(entry.opening.is_none() && entry.moving.is_none());
        assert!(entry.tabs.get("source").is_some());
    }

    #[test]
    fn a_move_waits_for_the_server_and_keeps_a_source_that_changed() {
        let mut app = App::default();
        let thread = ThreadRef { environment: "remote".into(), thread: "thread".into() };
        app.insert(Browser::default());
        let owner = browser_mut(&mut app);
        owner.shown = Some(thread.clone());
        let entry = owner.threads.entry(thread.clone()).or_default();
        let url = "http://localhost:3333/";
        let ready = Nav::Success { url: url.into(), title: "Shop".into() };
        entry.tabs.open_own(Session {
            tab_id: "local".into(),
            nav_status: ready.clone(),
            ..Session::default()
        });
        let source = entry.tabs.active().unwrap().clone();
        let mut destination = Session {
            tab_id: "remote".into(),
            runtime: Some("server".into()),
            nav_status: Nav::Loading { url: url.into(), title: String::new() },
            ..Session::default()
        };
        entry.tabs.answered(&json!(destination), true);
        entry.moving = Some((source.clone(), destination.tab_id.clone()));
        settle(&mut app);
        let entry = browser_mut(&mut app).threads.get_mut(&thread).unwrap();
        assert!(entry.moving.is_some());
        entry.tabs.own_mut("local").unwrap().zoom_factor = Some(1.5);
        destination.nav_status = ready;
        entry.tabs.answered(&json!(destination), true);
        settle(&mut app);
        let entry = browser_mut(&mut app).threads.get_mut(&thread).unwrap();
        assert!(entry.moving.is_none());
        let changed = entry.tabs.get("local").unwrap().clone();
        entry.moving = Some((changed, destination.tab_id.clone()));
        settle(&mut app);
        let tabs = &browser(&app).thread().unwrap().tabs;
        assert!(tabs.get("local").is_none());
        assert_eq!(tabs.active(), Some(&destination));
    }
}
