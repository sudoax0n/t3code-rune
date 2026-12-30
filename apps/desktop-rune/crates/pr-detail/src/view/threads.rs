//! Link the open pull request to the thread beside it or another thread on this machine.

use rune::Tx;
use t3_core::{App, ThreadRef};
use t3_prefs::t;
use t3_store::{PullRequestLink, Store};
use t3_ui::{Icon, Menu, MenuItem, Placement, Toast};

use super::Scene;
use crate::forge::Link;
use crate::state::{self, Key};

const LINK: &str = "pr-link-thread";

fn linked(thread: &t3_store::Thread, link: &Link) -> bool {
    crate::link::is_linked(thread, &link.host, &link.repository, link.number)
}

pub fn items(scene: &Scene, mut menu: Menu) -> Menu {
    let app = scene.app;
    let busy = scene.pr.is_busy(LINK);
    if let Some(thread) = crate::handoff::beside(app, scene.key)
        && let Some(row) = app.get::<Store>().thread(&thread)
    {
        let remove = linked(row, &scene.pr.link);
        let (label, icon) = if remove {
            ("Unlink from this thread", Icon::Link2Off)
        } else {
            ("Link to this thread", Icon::Link2)
        };
        menu = menu.item(
            MenuItem::new(scene.t(label))
                .icon(icon)
                .disabled(busy)
                .on_select(scene.on(move |app, tx, key| change(app, tx, key, &thread, remove))),
        );
    }
    menu.item(
        MenuItem::new(scene.t("Link to thread"))
            .key("pr-link-thread-picker")
            .icon(Icon::Link2)
            .disabled(busy)
            .on_select(scene.on(|app, tx, key| {
                t3_ui::open_search_menu(app, tx, &picker_key(key));
            })),
    )
}

fn picker_key(key: &Key) -> String {
    format!("pr-link-{}-{}", key.environment, key.url)
}

pub fn picker(scene: &Scene) {
    let app = scene.app;
    let prompt = scene.t("Search threads or projects...");
    t3_ui::search_menu(
        app,
        &picker_key(scene.key),
        "pr-menu-trigger",
        prompt,
        Placement::BottomEnd,
        |menu| {
            let store = app.get::<Store>();
            let mut choices: Vec<_> =
                store.threads().filter(|(env, _)| **env == scene.key.environment).collect();
            choices.sort_by_key(|(_, thread)| std::cmp::Reverse(thread.updated_at));
            menu.items(choices.into_iter().map(|(env, thread)| {
                let mut title = if thread.title.trim().is_empty() {
                    scene.t("Untitled thread")
                } else {
                    thread.title.clone()
                };
                if let Some(project) = store.project(env, &thread.project_id) {
                    title.push_str(" · ");
                    title.push_str(&project.title);
                }
                let target = ThreadRef { environment: env.clone(), thread: thread.id.clone() };
                let already_linked = linked(thread, &scene.pr.link);
                MenuItem::new(title)
                    .key(thread.id.to_string())
                    .checked(already_linked)
                    .disabled(already_linked || scene.pr.is_busy(LINK))
                    .on_select(scene.on(move |app, tx, key| change(app, tx, key, &target, false)))
            }))
        },
    );
}

fn change(app: &mut App, tx: &mut Tx, key: &Key, thread: &ThreadRef, remove: bool) {
    let Some(pr) = state::pr(app, key) else { return };
    let Some(row) = app.get::<Store>().thread(thread) else { return };
    if pr.is_busy(LINK) || thread.environment != key.environment || linked(row, &pr.link) != remove
    {
        return;
    }
    let request = PullRequestLink {
        host: pr.link.host.clone(),
        repository: pr.link.repository.clone(),
        number: pr.link.number,
        url: pr.detail.get().map_or_else(|| key.url.to_string(), |detail| detail.url.clone()),
        repository_web_url: Some(pr.link.repository_url.clone()),
        source: "manual".into(),
        ..Default::default()
    };
    let key = key.clone();
    let Some(pr) = state::pr_mut(app, &key) else { return };
    pr.busy.insert(LINK.into(), false);
    let done = move |app: &mut App, tx: &mut Tx, result: Result<(), t3_core::RpcError>| {
        if let Some(pr) = state::pr_mut(app, &key) {
            pr.busy.remove(LINK);
        }
        tx.animated();
        match result {
            Ok(()) => state::load_threads(app, tx, &key),
            Err(error) => {
                let title = if remove {
                    "Unable to unlink pull request"
                } else {
                    "Unable to link pull request"
                };
                t3_ui::toast(
                    app,
                    tx,
                    Toast::error(t(app, title, &[])).description(error.to_string()),
                );
            }
        }
    };
    if remove {
        t3_store::unlink_pull_request(app, tx, thread, &request, done);
    } else {
        t3_store::link_pull_request(app, tx, thread, &request, done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge;
    use t3_store::Thread;

    #[test]
    fn same_number_in_another_repository_is_not_linked_here() {
        let row = Thread {
            pull_requests: Some(vec![PullRequestLink {
                host: "github.com".into(),
                repository: "Acme/App".into(),
                number: 3,
                source: "manual".into(),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let matches = |url| linked(&row, &forge::parse(url).unwrap());
        assert!(matches("https://github.com/acme/app/pull/3"));
        assert!(!matches("https://github.com/acme/other/pull/3"));
        assert!(!matches("https://gitlab.com/acme/app/-/merge_requests/3"));
    }
}
