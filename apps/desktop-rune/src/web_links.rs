//! Pages handed to the Mac by another app. Keep them on this computer, even when a remote
//! thread is in front. In particular, don't send sign-in links or Finder paths to another host.

use std::collections::VecDeque;

use rune::Tx;
use serde_json::json;
use t3_backend::{LOCAL, Phase};
use t3_core::intent::{OpenPanel, Panel};
use t3_core::{App, EnvironmentId, ThreadRef};
use t3_desktop::WebLink;
use t3_prefs::{client, t};
use t3_store::{ShellChanged, Store};
use t3_ui::{Toast, toast};

#[derive(Default)]
struct Incoming {
    pages: VecDeque<WebLink>,
    busy: bool,
}

pub fn register(app: &mut App) {
    app.insert(Incoming::default());
    app.on::<WebLink>(|app, tx, page| {
        app.get_mut::<Incoming>().pages.push_back(page.clone());
        deliver(app, tx);
    });
    app.on::<ShellChanged>(|app, tx, _| deliver(app, tx));
    app.on::<t3_backend::Changed>(|app, tx, _| deliver(app, tx));
}

fn failed(app: &mut App, tx: &mut Tx) {
    t3_desktop::raise(app);
    let title = t(app, "Could not open the link", &[]);
    toast(app, tx, Toast::error(title));
}

/// Queue launch events until the local project snapshot arrives. Open one at a time so several
/// files opened together share one browser and keep their order.
fn deliver(app: &mut App, tx: &mut Tx) {
    let incoming = app.get::<Incoming>();
    if incoming.busy || incoming.pages.is_empty() {
        return;
    }
    let local = t3_backend::connection(app, LOCAL);
    if local.is_none_or(|it| {
        !it.enabled || matches!(it.status.phase, Phase::Blocked | Phase::Reconnecting)
    }) {
        app.get_mut::<Incoming>().pages.clear();
        return failed(app, tx);
    }
    let Some(home) = local.and_then(|it| it.environment.clone()) else { return };
    if !app.environments.contains_key(&home)
        || !app.get::<Store>().shell(&home).is_some_and(|shell| shell.is_loaded())
    {
        return;
    }
    while let Some(page) = app.get_mut::<Incoming>().pages.pop_front() {
        if let WebLink::Url(url) = &page
            && client::settings(app).pull_request_links_open_in_app
            && t3_pr_detail::can_open(app, &home, url)
        {
            t3_desktop::raise(app);
            t3_pr_list::open(app, tx, &home, url);
            continue;
        }
        if let Some(thread) = t3_right_panel::front_browser(app)
            && thread.environment == home
        {
            if let Some(window) = app.window_of(app.front_route()) {
                tx.focus_window(&**window);
            } else {
                t3_desktop::raise(app);
            }
            if let WebLink::Url(url) = page {
                show(app, tx, thread, url, false);
                continue;
            }
            return open(app, tx, thread, page, false);
        }
        app.get_mut::<Incoming>().busy = true;
        t3_desktop::raise(app);
        let environment = home.clone();
        app.call(&home, "projects.ensureScratch", json!({}), move |app, tx, reply| {
            let project = reply.ok().and_then(|r| r["projectId"].as_str().map(str::to_owned));
            if let Some(project) = project.filter(|id| !id.is_empty() && here(app, &environment)) {
                let thread = t3_composer::new_thread(app, tx, &environment, &project.into());
                if thread.environment == environment {
                    return open(app, tx, thread, page, true);
                }
            }
            failed(app, tx);
            next(app, tx);
        });
        return;
    }
}

fn here(app: &App, environment: &EnvironmentId) -> bool {
    app.environments.contains_key(environment)
        && t3_backend::connection(app, LOCAL).and_then(|it| it.environment.as_ref())
            == Some(environment)
}

fn open(app: &mut App, tx: &mut Tx, thread: ThreadRef, page: WebLink, maximize: bool) {
    match page {
        WebLink::Url(url) => {
            show(app, tx, thread, url, maximize);
            next(app, tx);
        }
        WebLink::File(path) => {
            app.get_mut::<Incoming>().busy = true;
            let resource = json!({ "_tag": "media-file", "threadId": thread.thread, "path": path });
            app.call(
                &thread.environment.clone(),
                "assets.createUrl",
                json!({ "resource": resource }),
                move |app, tx, reply| {
                    let asset = reply.ok();
                    let path = asset.as_ref().and_then(|value| value["relativeUrl"].as_str());
                    if let Some(path) =
                        path.filter(|s| s.starts_with('/') && here(app, &thread.environment))
                    {
                        let base = &app.environments[&thread.environment].http_base;
                        let url = format!("{}{path}", base.trim_end_matches('/'));
                        show(app, tx, thread, url, maximize);
                    } else {
                        failed(app, tx);
                    }
                    next(app, tx);
                },
            );
        }
    }
}

fn next(app: &mut App, tx: &mut Tx) {
    app.get_mut::<Incoming>().busy = false;
    deliver(app, tx);
}

fn show(app: &mut App, tx: &mut Tx, thread: ThreadRef, url: String, maximize: bool) {
    let panel = Panel::Browser { url: Some(url) };
    app.emit(tx, OpenPanel { thread: thread.clone(), panel });
    if maximize
        && t3_composer::current(app).as_ref() == Some(&thread)
        && !t3_right_panel::is_maximized(app, &thread)
    {
        app.run_command("rightPanel.toggleMaximized", tx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_requests_need_a_project_on_the_receiving_machine() {
        let mut app = App::default();
        t3_store::register(&mut app);
        let home = t3_store::fixtures::fill(&mut app).long.environment;
        let pr = "https://github.com/acme/atlas/pull/42/files#diff";
        assert!(t3_pr_detail::can_open(&app, &home, pr));
        assert!(!t3_pr_detail::can_open(&app, &"elsewhere".into(), pr));
        let disguised = "https://github.com:x@example.org/acme/atlas/pull/42";
        assert!(!t3_pr_detail::can_open(&app, &home, disguised));
        assert!(!t3_pr_detail::can_open(&app, &home, "https://github.com/acme/atlas/issues/42"));
        assert!(!t3_pr_detail::can_open(&app, &home, "https://example.org/acme/atlas/pull/42"));
    }
}
