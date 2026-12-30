//! Offers for the visible conversation. Keep refusals too, so reopening a thread or
//! receiving another snapshot cannot undo a choice made while the turn was running.

use std::collections::BTreeSet;

use rune::{El, Tx, el};
use serde::{Deserialize, Serialize};
use t3_core::{App, Route, Split, ThreadRef};
use t3_prefs::{client, server};
use t3_store::{DetailChanged, Id, ShellChanged, Status, Store, TaskKind, ThreadDetail};

use crate::{Surface, Tabs, apply, storage_key, subagents, tabs};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Offers {
    agents: BTreeSet<String>,
    pulls: Vec<String>,
    diff: Option<Id>,
}

impl Offers {
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty() && self.pulls.is_empty() && self.diff.is_none()
    }
}

#[derive(Default)]
struct Watching {
    owner: Option<ThreadRef>,
    enabled: bool,
    running: Option<Id>,
    timeline: Option<u64>,
    chosen: bool,
    // Links present on entry belong to the history, even if server config arrives later.
    initial_pulls: Option<Vec<String>>,
    link: Option<String>,
}

pub fn register(app: &mut App) {
    app.insert_per_window::<Watching>();
    app.on_per_window::<ShellChanged>(|app, tx, event| {
        if let Route::Thread(thread) = &app.route
            && thread.environment == event.0
        {
            observe(app, tx);
        }
    });
    app.on_per_window::<DetailChanged>(|app, tx, event| {
        if let Route::Thread(thread) = &app.route
            && *thread == event.0
            // Streaming more text into the same row cannot change an offer.
            && app.get::<Store>().detail(thread).map(ThreadDetail::timeline_revision) != app.get::<Watching>().timeline
        {
            observe(app, tx);
        }
    });
    app.on_per_window::<server::ServerConfigChanged>(|app, tx, event| {
        if let Route::Thread(thread) = &app.route
            && thread.environment == event.environment
        {
            observe(app, tx);
        }
    });
}

pub fn chose(app: &mut App, thread: &ThreadRef) {
    let watch = app.get_mut::<Watching>();
    if watch.owner.as_ref() == Some(thread) {
        watch.chosen = true;
    }
}

// Reconsider a deferred checkpoint once the toolbar has learned whether the folder uses Git.
pub fn watch(app: &App, thread: &ThreadRef, wide: bool) -> El {
    let enabled =
        wide && Split::thread(app).is_none() && client::settings(app).proactive_panels_enabled;
    let repo = if enabled { t3_branch::is_git_repo(app, thread) } else { None };
    let key = format!("panel-watch:{}:{enabled}:{repo:?}", storage_key(thread));
    let owner = thread.clone();
    el().key(key).absolute(0.0, 0.0).on_mount(move |app: &mut App, tx: &mut Tx| {
        let watch = app.get_mut::<Watching>();
        if watch.owner.as_ref() != Some(&owner) {
            *watch = Watching { owner: Some(owner.clone()), ..Watching::default() };
        }
        watch.enabled = enabled;
        observe(app, tx);
    })
}

fn observe(app: &mut App, tx: &mut Tx) {
    let Route::Thread(owner) = &app.route else { return };
    let watch = app.get::<Watching>();
    if watch.owner.as_ref() != Some(owner) || app.is_elsewhere() || Split::thread(app).is_some() {
        return;
    }
    let owner = owner.clone();
    let store = app.get::<Store>();
    let Some(row) = store.thread(&owner) else { return };
    let detail = store.detail(&owner).filter(|it| it.is_loaded());
    let running =
        row.active_run_id.clone().or_else(|| detail?.active_run().map(|it| it.id.clone()));
    let new_turn = running.is_some() && running != watch.running;
    let existing = tabs(app, &owner);
    let open = existing.is_some_and(|tabs| tabs.open);
    // A selection can predate the first snapshot, or be restored on returning to this chat.
    let chosen = (watch.chosen && (!new_turn || open || watch.initial_pulls.is_none()))
        || (open
            && (watch.initial_pulls.is_none()
                || crate::has_focus(app)
                || tx.focus_within(t3_prefs::keys::RIGHT_PANEL)));
    let link = row
        .linked_pull_request
        .as_ref()
        .or(row.branch_pull_request.as_ref())
        .map(|pr| pr.url.clone());
    let enabled = watch.enabled && client::settings(app).proactive_panels_enabled;
    let previous = watch.link.as_ref();
    let follow = previous.is_some()
        && link.is_some()
        && previous != link.as_ref()
        && matches!(existing.filter(|t| t.open).and_then(Tabs::active), Some(Surface::PullRequest { url, .. }) if Some(url) == previous);
    let mut next = (enabled || follow).then(|| existing.cloned().unwrap_or_default());
    let mut reset_diff = false;
    if let Some(next) = &mut next
        && follow
        && !chosen
        && let Some(url) = &link
    {
        next.show(Surface::PullRequest {
            environment: owner.environment.to_string(),
            url: url.clone(),
        });
    }
    let mut pulls: Vec<_> = row.shown_pull_requests().map(|pr| pr.url.clone()).collect();
    if pulls.is_empty() {
        pulls.extend(link.clone());
    }
    pulls.sort();
    let initial = watch.initial_pulls.is_none();
    let historical = watch.initial_pulls.as_ref().is_none_or(|old| old == &pulls);
    if enabled && let Some(next) = &mut next {
        let mut agents = BTreeSet::new();
        let mut active = BTreeSet::new();
        if !subagents::is_empty(app, &owner) || detail.is_some_and(|d| !d.subagents.is_empty()) {
            for (key, busy) in t3_timeline_cards::subagent_activity(store, &owner) {
                if busy {
                    active.insert(key.clone());
                }
                agents.insert(key);
            }
        }
        let busy = !active.is_empty()
            || row.running_subagent_count.unwrap_or_default() > 0
            || row.pending_background_tasks.iter().any(|task| task.kind == TaskKind::Subagent);
        if detail.is_some() && !active.is_empty() {
            let yields = next.active().and_then(Surface::child).is_none_or(|child| {
                app.window().is_some()
                    || t3_popout::is_open(app, &child)
                    || store.thread(&child).is_some_and(|child| child.is_provider_subagent())
            });
            next.offer_agents(agents, &active, chosen, yields);
        }
        if !busy && !pulls.is_empty() && !historical && server::is_loaded(app, &owner.environment) {
            let surface = match &link {
                Some(url) if pulls.len() == 1 => Surface::PullRequest {
                    environment: owner.environment.to_string(),
                    url: url.clone(),
                },
                _ => Surface::LinkedItems,
            };
            next.offer_pulls(pulls.clone(), surface, chosen || follow);
        } else if !busy
            && pulls.is_empty()
            && running.is_none()
            && let Some(detail) = detail
            && let Some(run) = detail.latest_run()
            && run.status == Status::Completed
            && row.latest_run_id.as_ref() == Some(&run.id)
            && row.status == Status::Completed
            && watch.running.as_ref() == Some(&run.id)
            && next.offers.diff.as_ref() != Some(&run.id)
            && (chosen || substantial(detail, &run.id, t3_branch::is_git_repo(app, &owner)))
        {
            reset_diff = next.offer_diff(run.id.clone(), chosen);
        }
    }
    let timeline = detail.map(ThreadDetail::timeline_revision);
    let watch = app.get_mut::<Watching>();
    if !enabled {
        watch.running = None;
    } else if running.is_some() {
        watch.running = running;
    }
    if initial || !enabled {
        watch.initial_pulls = Some(pulls);
    }
    watch.timeline = timeline;
    watch.chosen = chosen;
    if link.is_some() || timeline.is_some() {
        watch.link = link;
    }
    if reset_diff {
        t3_diff::select_default_scope(app, &owner);
    }
    if let Some(next) = next
        && tabs(app, &owner).map_or(!next.is_blank(), |before| *before != next)
    {
        apply(app, tx, &owner, |tabs| *tabs = next);
    }
}

impl Tabs {
    fn offer_agents(
        &mut self,
        ids: BTreeSet<String>,
        active: &BTreeSet<String>,
        chosen: bool,
        yields: bool,
    ) {
        let seen = &mut self.offers.agents;
        if active.is_subset(seen) {
            return;
        }
        // A later, newly active child can bring back a closed panel mid-turn.
        let reopen = !self.open && !seen.is_empty();
        seen.extend(ids);
        if (chosen && !reopen) || (self.open && self.surfaces.contains(&Surface::Subagents)) {
            return;
        }
        if self.open && !yields {
            // A side chat may have a partially typed message. Leave its composer mounted.
            self.surfaces.push(Surface::Subagents);
        } else {
            self.show(Surface::Subagents);
        }
    }

    fn offer_pulls(&mut self, links: Vec<String>, target: Surface, chosen: bool) {
        if self.offers.pulls == links {
            return;
        }
        self.offers.pulls = links;
        if !chosen && !self.surfaces.contains(&target) {
            self.show(target);
        }
    }

    fn offer_diff(&mut self, run: Id, chosen: bool) -> bool {
        if self.offers.diff.as_ref() == Some(&run) {
            return false;
        }
        self.offers.diff = Some(run);
        if chosen
            || (self.open
                && self.active().is_some_and(|tab| {
                    tab.shows(&Surface::Diff)
                        || matches!(tab, Surface::LinkedItems | Surface::PullRequest { .. })
                }))
        {
            return false;
        }
        self.show(Surface::Diff);
        true
    }
}

fn substantial(detail: &ThreadDetail, run: &Id, git: Option<bool>) -> bool {
    let mut totals = (0, 0);
    let mut tracked = false;
    for checkpoint in &detail.checkpoints {
        if checkpoint.run_id.as_ref() != Some(run) || &*checkpoint.status != "ready" {
            continue;
        }
        let scope = detail.checkpoint_scopes.iter().find(|s| s.id == checkpoint.scope_id);
        let repository = scope.is_some_and(|s| s.repository_path.is_some());
        if repository && !tracked {
            tracked = true;
            totals = (0, 0);
        }
        if !repository
            && (tracked
                || git != Some(true)
                || checkpoint.files.is_empty()
                || scope.is_some_and(|s| &*s.kind != "root_run"))
        {
            continue;
        }
        if let Some(all) = &checkpoint.files_total {
            totals.0 += all.count;
            totals.1 += all.additions + all.deletions;
        } else {
            totals.0 += checkpoint.files.len() as u64;
            totals.1 += checkpoint.files.iter().map(|f| f.additions + f.deletions).sum::<u64>();
        }
    }
    totals.0 >= 3 || totals.1 >= 50
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3_store::{Checkpoint, CheckpointFile, CheckpointScope, FileTotals};

    #[test]
    fn active_child_opens_once_and_a_manual_close_survives_another_snapshot() {
        let mut app = App::default();
        let dir = std::env::temp_dir().join(format!("offers-{}", t3_store::new_id()));
        t3_prefs::register_in(&mut app, &dir);
        t3_store::register(&mut app);
        crate::register(&mut app);
        let owner = t3_store::fixtures::fill(&mut app).long;
        app.route = Route::Thread(owner.clone());
        let tx = &mut Tx::default();
        let watch = app.get_mut::<Watching>();
        watch.owner = Some(owner.clone());
        watch.enabled = true;
        observe(&mut app, tx);
        assert!(!crate::is_open(&app, &owner));
        client::update(&mut app, tx, |s| s.proactive_panels_enabled = true);
        observe(&mut app, tx);
        assert!(tabs(&app, &owner).unwrap().is_showing(&Surface::Subagents));
        crate::update(&mut app, tx, &owner, Tabs::hide);
        app.emit(tx, ShellChanged(owner.environment.clone()));
        assert!(!crate::is_open(&app, &owner));
        t3_prefs::flush(&app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_panel_picked_before_the_first_snapshot_keeps_its_place() {
        let mut app = App::default();
        let dir = std::env::temp_dir().join(format!("offers-{}", t3_store::new_id()));
        t3_prefs::register_in(&mut app, &dir);
        t3_store::register(&mut app);
        crate::register(&mut app);
        let owner = t3_store::fixtures::fill(&mut app).long;
        app.route = Route::Thread(owner.clone());
        let tx = &mut Tx::default();
        client::update(&mut app, tx, |s| s.proactive_panels_enabled = true);
        let watch = app.get_mut::<Watching>();
        watch.owner = Some(owner.clone());
        watch.enabled = true;
        crate::update(&mut app, tx, &owner, |tabs| tabs.show(Surface::Files));
        observe(&mut app, tx);
        assert!(tabs(&app, &owner).unwrap().is_showing(&Surface::Files));
        app.emit(tx, ShellChanged(owner.environment.clone()));
        assert!(tabs(&app, &owner).unwrap().is_showing(&Surface::Files));
        t3_prefs::flush(&app);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn recording_a_declined_offer_does_not_refocus_the_launcher() {
        let size = (1100.0, 700.0);
        let scene =
            rune::App::new(rune::AppSpec::new("Panel", size, App::default, |_: &App, _| {
                rune::row()
                    .child(el().key("editor").w(300.0).h(80.0).focusable(true))
                    .child(el().key(crate::add::LAUNCHER).w(300.0).h(80.0).focusable(true))
            }));
        let mut rt = scene.headless_runtime(size, rune::Env::default());
        let dir = std::env::temp_dir().join(format!("offers-{}", t3_store::new_id()));
        let app = &mut rt.state;
        t3_prefs::register_in(app, &dir);
        t3_store::register(app);
        crate::register(app);
        let owner = t3_store::fixtures::fill(app).long;
        app.route = Route::Thread(owner.clone());
        rt.update(|app, tx| {
            client::update(app, tx, |s| s.proactive_panels_enabled = true);
            let watch = app.get_mut::<Watching>();
            watch.owner = Some(owner.clone());
            watch.enabled = true;
            crate::update(app, tx, &owner, Tabs::toggle);
        });
        rt.frame(0.016);
        rt.update(|_, tx| tx.focus("editor", false));
        rt.frame(0.016);
        rt.update(|app, tx| {
            assert!(tx.focus_within("editor"));
            observe(app, tx);
        });
        rt.frame(0.016);
        rt.update(|_, tx| assert!(tx.focus_within("editor")));
        assert!(!tabs(&rt.state, &owner).unwrap().offers.agents.is_empty());
        t3_prefs::flush(&rt.state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn past_subagents_are_not_a_new_offer() {
        let mut tabs = Tabs::default();
        tabs.offer_agents(BTreeSet::from(["done".into()]), &BTreeSet::new(), false, true);
        assert!(!tabs.open);
    }

    #[test]
    fn only_a_new_active_child_can_reopen_a_closed_panel() {
        let mut tabs = Tabs::default();
        let first = BTreeSet::from(["a".into()]);
        let both = BTreeSet::from(["a".into(), "b".into()]);
        tabs.show(Surface::Files);
        tabs.offer_agents(first.clone(), &first, true, true);
        assert!(tabs.is_showing(&Surface::Files));
        tabs.hide();
        tabs.offer_agents(first.clone(), &first, true, true);
        assert!(!tabs.open);
        tabs.offer_agents(both.clone(), &both, true, true);
        assert!(tabs.is_showing(&Surface::Subagents));
        tabs.hide();
        tabs.offer_agents(first.clone(), &first, false, true);
        assert!(!tabs.open);
    }

    #[test]
    fn side_chat_keeps_its_composer_and_existing_review_tabs_keep_their_place() {
        let mut tabs = Tabs::default();
        let chat = Surface::Thread { environment: "local".into(), thread: "other".into() };
        tabs.show(chat.clone());
        let agents = BTreeSet::from(["agent".into()]);
        tabs.offer_agents(agents.clone(), &agents, false, false);
        assert!(tabs.is_showing(&chat));
        assert!(tabs.surfaces.contains(&Surface::Subagents));
        tabs.offer_pulls(vec!["one".into()], Surface::LinkedItems, true);
        assert!(tabs.is_showing(&chat));
        tabs.offer_pulls(vec!["one".into()], Surface::LinkedItems, false);
        assert!(tabs.is_showing(&chat));
        tabs.offer_pulls(vec!["one".into(), "two".into()], Surface::LinkedItems, false);
        assert!(tabs.is_showing(&Surface::LinkedItems));
        assert!(!tabs.offer_diff("run".into(), false));
        tabs.hide();
        assert!(!tabs.offer_diff("run".into(), false));
        assert!(tabs.offer_diff("next".into(), false));
    }

    #[test]
    fn diffs_wait_for_git_and_use_full_counts_or_tracked_repository_totals() {
        let mut detail = ThreadDetail::default();
        let id = Id::from("run");
        let checkpoint = Checkpoint {
            status: "ready".into(),
            run_id: Some(id.clone()),
            files: vec![CheckpointFile { additions: 49, ..Default::default() }],
            ..Default::default()
        };
        detail.checkpoints.push(checkpoint.clone());
        assert!(!substantial(&detail, &id, Some(true)));
        detail.checkpoints[0].files[0].deletions = 1;
        assert!(!substantial(&detail, &id, None));
        assert!(substantial(&detail, &id, Some(true)));
        detail.checkpoints[0].files_total = Some(FileTotals { count: 3, ..Default::default() });
        assert!(substantial(&detail, &id, Some(true)));
        detail.checkpoint_scopes.push(CheckpointScope {
            id: "tracked".into(),
            repository_path: Some("server".into()),
            ..Default::default()
        });
        detail.checkpoints.push(Checkpoint { scope_id: "tracked".into(), ..checkpoint });
        assert!(!substantial(&detail, &id, Some(true)));
        detail.checkpoints[1].files[0].deletions = 1;
        assert!(substantial(&detail, &id, Some(false)));
    }
}
