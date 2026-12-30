//! Bringing closed tabs back, the last one first and in whatever thread it was, by the rules of the
//! web app's `closedViewStore.ts` and `reopenClosedView.ts`.

use rune::Tx;
use serde::{Deserialize, Serialize};
use t3_core::intent::Navigate;
use t3_core::{App, EnvironmentId, Route, ThreadRef};
use t3_prefs::{keys, ui_state};
use t3_preview::PageClosed;
use t3_store::{Id, Store};

use crate::state::{Surface, Tabs};
use crate::{current, destination, show, tabs, update};

const SAVED: &str = "rightPanel.closed";
const LIMIT: usize = 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Closed {
    environment: EnvironmentId,
    thread: Id,
    surface: Surface,
    /// The name a person gave the device's tab.
    title: Option<String>,
    /// One page of the browser, when that was closed and not the whole tab.
    page: Option<t3_preview::Page>,
}

impl Closed {
    fn owner(&self) -> ThreadRef {
        ThreadRef { environment: self.environment.clone(), thread: self.thread.clone() }
    }

    fn is_same(&self, other: &Self) -> bool {
        let page = |closed: &Self| closed.page.as_ref().map(|page| page.tab_id.clone());
        self.owner() == other.owner()
            && self.surface.id() == other.surface.id()
            && page(self) == page(other)
    }
}

/// The last closed comes first.
#[derive(Default)]
struct History(Vec<Closed>);

impl History {
    fn remember(&mut self, closed: Closed) {
        self.0.retain(|known| !known.is_same(&closed));
        self.0.insert(0, closed);
        self.0.truncate(LIMIT);
    }

    /// Takes the first one that can come back, and drops those that are open again before it.
    fn next(&mut self, state: impl Fn(&Closed) -> State) -> Option<Closed> {
        let mut at = 0;
        while let Some(closed) = self.0.get(at) {
            match state(closed) {
                State::Ready => return Some(self.0.remove(at)),
                State::Open => drop(self.0.remove(at)),
                State::Gone => at += 1,
                State::Loading => return None,
            }
        }
        None
    }
}

#[derive(Clone, Copy)]
enum State {
    Ready,
    Open,
    /// Its thread is not there. It is kept, since the thread may come back.
    Gone,
    /// Nobody knows yet whether its thread is there, and an older tab must not jump the queue.
    Loading,
}

pub fn register(app: &mut App) {
    let history = History(ui_state::get(app, SAVED).unwrap_or_default());
    app.insert(history);
    app.on::<PageClosed>(|app, _, closed| {
        let (owner, surface) = destination(app, &closed.thread, Surface::Browser);
        remember(app, &owner, surface, None, Some(closed.page.clone()));
    });
    app.command("view.reopenClosed", |app, tx| {
        if !tx.key_repeat() {
            reopen(app, tx);
        }
    });
    keys::only_when(app, "view.reopenClosed", |app, _| !app.get::<History>().0.is_empty());
}

/// [`update`] for a change that closes tabs, which can then be brought back.
pub fn closing(app: &mut App, tx: &mut Tx, owner: &ThreadRef, change: impl FnOnce(&mut Tabs)) {
    let before = tabs(app, owner).cloned().unwrap_or_default();
    update(app, tx, owner, change);
    let stays =
        |surface: &Surface| tabs(app, owner).is_some_and(|tabs| tabs.surfaces.contains(surface));
    if before.open && before.active().is_some_and(|active| !stays(active)) {
        crate::focus_active(app, tx, owner);
    }
    let mut closed: Vec<Surface> =
        before.surfaces.iter().filter(|surface| !stays(surface)).cloned().collect();
    // The tab that was in front is the first to come back.
    closed.sort_by_key(|surface| before.active.as_ref() == Some(&surface.id()));
    for surface in closed {
        let title = before.device_title.clone().filter(|_| surface == Surface::Device);
        remember(app, owner, surface, title, None);
    }
}

fn remember(
    app: &mut App,
    owner: &ThreadRef,
    surface: Surface,
    title: Option<String>,
    page: Option<t3_preview::Page>,
) {
    // Closing a terminal ends what ran in it, so there is nothing to bring back.
    if surface.shows(&Surface::Terminal) {
        return;
    }
    let ThreadRef { environment, thread } = owner.clone();
    app.get_mut::<History>().remember(Closed { environment, thread, surface, title, page });
    save(app);
}

/// For a tab whose content is gone for good.
pub fn forget(app: &mut App, owner: &ThreadRef, surface: &Surface) {
    let id = surface.id();
    let is_it = |closed: &Closed| closed.owner() == *owner && closed.surface.id() == id;
    app.get_mut::<History>().0.retain(|closed| !is_it(closed));
    save(app);
}

fn save(app: &mut App) {
    let kept = |closed: &&Closed| {
        let profile = closed.page.as_ref().map(|page| page.profile_id.as_deref());
        !profile.is_some_and(|profile| t3_preview::is_incognito(app, profile))
    };
    let kept: Vec<Closed> = app.get::<History>().0.iter().filter(kept).cloned().collect();
    ui_state::set(app, SAVED, &kept);
}

fn state(app: &App, closed: &Closed) -> State {
    let owner = closed.owner();
    let store = app.get::<Store>();
    let exists = |thread: &ThreadRef| {
        store.thread(thread).is_some() || t3_branch::draft(app, thread).is_some()
    };
    let content = closed.surface.child().or_else(|| closed.surface.source());
    if !exists(&owner) || content.is_some_and(|thread| !exists(&thread)) {
        let shell = store.shell(&owner.environment);
        let loading = shell.is_some_and(|shell| !shell.is_loaded())
            || shell.is_some() && !app.environments.contains_key(&owner.environment);
        return if loading { State::Loading } else { State::Gone };
    }
    let shown = tabs(app, &owner).filter(|tabs| tabs.open);
    let is_open = shown.is_some_and(|tabs| tabs.surface(&closed.surface.id()).is_some());
    if is_open && closed.page.is_none() { State::Open } else { State::Ready }
}

fn reopen(app: &mut App, tx: &mut Tx) {
    let mut history = std::mem::take(app.get_mut::<History>());
    let next = history.next(|closed| state(app, closed));
    app.insert(history);
    let Some(closed) = next else { return save(app) };
    let owner = closed.owner();
    let content = closed.surface.source().unwrap_or_else(|| owner.clone());
    let needs_folder = closed.surface.file().is_some() || closed.surface.shows(&Surface::Files);
    if needs_folder && t3_branch::project_folder(app, &content).is_none() {
        return defer(app, closed);
    }
    save(app);
    show(app, tx, &owner, closed.surface.clone());
    if closed.title.is_some() {
        update(app, tx, &owner, |tabs| tabs.device_title.clone_from(&closed.title));
    }
    if let Some(page) = closed.page.clone() {
        t3_preview::reopen(app, tx, &content, page, move |app, _| defer(app, closed));
    }
    if current(app).as_ref() == Some(&owner) {
        return;
    }
    if app.get::<Store>().thread(&owner).is_some() {
        app.emit(tx, Navigate(Route::Thread(owner)));
    } else {
        t3_composer::resume_draft(app, tx, &owner);
    }
}

/// Puts one that could not come back behind the others.
fn defer(app: &mut App, closed: Closed) {
    app.get_mut::<History>().0.push(closed);
    save(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(thread: &str, path: &str) -> Closed {
        let surface = Surface::File { path: path.into() };
        Closed {
            environment: "local".into(),
            thread: thread.into(),
            surface,
            title: None,
            page: None,
        }
    }

    fn page(tab: &str) -> Closed {
        let page = t3_preview::Page { tab_id: tab.into(), ..Default::default() };
        Closed { surface: Surface::Browser, page: Some(page), ..file("a", "") }
    }

    #[test]
    fn the_last_twenty_come_back_newest_first_and_once() {
        let mut history = History::default();
        for number in 0..25 {
            history.remember(file("a", &number.to_string()));
        }
        history.remember(file("a", "20"));
        history.remember(file("b", "20"));
        history.remember(page("one"));
        history.remember(page("two"));
        assert_eq!(history.0.len(), LIMIT);
        let next: Vec<_> = (0..5).filter_map(|_| history.next(|_| State::Ready)).collect();
        let wanted = [page("two"), page("one"), file("b", "20"), file("a", "20"), file("a", "24")];
        assert_eq!(next, wanted);
    }

    #[test]
    fn open_ones_are_dropped_missing_ones_wait_and_loading_ones_hold_the_queue() {
        let all = ["open", "gone", "ready"].map(|path| file("a", path));
        let state = |closed: &Closed| match closed.surface.file() {
            Some("open") => State::Open,
            Some("gone") => State::Gone,
            Some("loading") => State::Loading,
            _ => State::Ready,
        };
        let mut history = History(all.to_vec());
        assert_eq!(history.next(state), Some(file("a", "ready")));
        assert_eq!(history.0, [file("a", "gone")]);

        let mut history = History(vec![file("a", "loading"), file("a", "ready")]);
        assert_eq!(history.next(state), None);
        assert_eq!(history.0.len(), 2);
    }
}
