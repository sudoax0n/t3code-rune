//! Turn, thread and branch diffs with review comments.
//!
//! [`panel`] is the whole panel. [`InlineDiff`] and [`inline`] draw a short patch inside something
//! else, and [`view`] is the full diff view in the app's look for callers that keep a `DiffState`
//! of their own.

mod card;
mod comment;
mod editors;
mod file;
pub mod find;
mod gap;
mod head;
mod inline;
mod load;
mod look;
mod menus;
mod model;
mod outline;
mod panel;
mod paths;
mod picture;
mod scope;
mod tree;
mod viewed;

pub use card::{card, under_line};
pub use comment::{Quote, quote};
pub use gap::{Opener, gap};
pub use head::{FileHead, file_head, spring_under, viewed_mark};
pub use inline::{InlineDiff, inline};
pub use look::{ChangeColors, DiffId, change_colors, look, path_label, stat, status_mark, view};
pub use outline::{Node, Outline, folders, line_key, outline, tree as outline_tree};
pub use panel::panel;
pub use paths::is_image;
pub use picture::view as picture_view;

use t3_core::intent::{Connected, Navigate, OpenPanel, Panel};
use t3_core::{App, Route, ThreadRef};
use t3_prefs::client::ClientSettingsChanged;
use t3_store::DetailChanged;

use crate::model::Diffs;
use crate::scope::Scope;

pub enum Selection<'a> {
    Commit(&'a str),
    File(&'a str),
}

/// The commit or the file highlighted in the turn's outline.
pub fn selection<'a>(app: &'a App, thread: &ThreadRef) -> Option<Selection<'a>> {
    let panel = app.try_get::<Diffs>()?.panel(thread)?;
    match panel.scope.as_ref()? {
        Scope::Commit(sha) => Some(Selection::Commit(sha)),
        Scope::Turn(_) => {
            let path = panel
                .reveal
                .as_deref()
                .or_else(|| Some(panel.entry(panel.diff.visible_file())?.path.as_str()))?;
            Some(Selection::File(path))
        }
        _ => None,
    }
}

pub fn register(app: &mut App) {
    app.insert(Diffs::default());
    // Closing a pop-out goes home without another frame to unmount its panel.
    app.on_per_window::<Navigate>(|app, _, Navigate(route)| {
        if matches!(route, Route::Home)
            && let Some(window) = app.window().cloned()
        {
            app.get_mut::<Diffs>().close(Some(window));
        }
    });
    app.on::<OpenPanel>(|app, tx, open| {
        let (scope, path) = match &open.panel {
            Panel::Diff { turn, path } => {
                (turn.clone().map_or(Scope::Branch, Scope::Turn), path.clone())
            }
            Panel::Commit(sha) => (Scope::Commit(sha.clone()), None),
            _ => return,
        };
        load::open(app, &open.thread);
        let panel = app.get_mut::<Diffs>().panel_mut(&open.thread);
        if matches!(scope, Scope::Commit(_)) && panel.repository.take().is_some() {
            panel.base = None;
        }
        panel.scope = Some(scope);
        panel.reveal = path;
        load::ensure(app, &open.thread);
        load::reveal(app, tx, &open.thread);
    });
    app.on::<t3_branch::DraftMoved>(|app, _, moved| {
        // A project change on the same machine reuses the draft id.
        t3_prefs::ui_state::remove(app, &menus::base_key(&moved.from));
        if app.get::<Diffs>().panel(&moved.from).is_some() {
            let panel = app.get_mut::<Diffs>().panel_mut(&moved.from);
            panel.leave_repository();
            panel.repository = None;
            panel.repositories.clear();
            panel.ticket += 1;
            panel.asked = None;
            panel.clear();
        }
    });
    app.on::<DetailChanged>(|app, _, DetailChanged(thread)| {
        if app.get::<Diffs>().is_shown(thread) {
            load::ensure(app, thread);
        }
    });
    app.on::<Connected>(|app, _, Connected(environment)| {
        for_open_panels(app, |app, thread| {
            if thread.environment == *environment {
                load::reconnected(app, thread);
            }
        });
    });
    app.on::<ClientSettingsChanged>(|app, _, _| for_open_panels(app, load::ensure));
}

/// An automatic opening starts at the preferred scope, even after inspecting a particular turn.
pub fn select_default_scope(app: &mut App, thread: &ThreadRef) {
    load::open(app, thread);
    let panel = app.get_mut::<Diffs>().panel_mut(thread);
    panel.scope = None;
    panel.reveal = None;
}

fn for_open_panels(app: &mut App, run: impl Fn(&mut App, &ThreadRef)) {
    let threads: Vec<_> = app.get::<Diffs>().on_screen().cloned().collect();
    for thread in &threads {
        run(app, thread);
    }
}
