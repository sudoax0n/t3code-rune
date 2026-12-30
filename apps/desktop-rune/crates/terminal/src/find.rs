//! Searching a terminal's screen and history.

use std::time::Duration;

use rune::{TextEdit, Tx};
use t3_core::App;
use t3_ui::after;

use crate::session::{self, Key};
use crate::state::Terminals;

/// While output streams in, matches catch up this often.
const REFRESH: Duration = Duration::from_millis(250);

pub struct Find {
    pub key: Key,
    waiting: bool,
}

pub fn open(app: &mut App, tx: &mut Tx, key: &Key) {
    let selected = session::get(app, key)
        .and_then(|session| session.shared.engine.lock().selected_text())
        .filter(|text| !text.contains('\n'));
    let terminals = app.get_mut::<Terminals>();
    if let Some(text) = selected {
        terminals.query = TextEdit::new(text);
    }
    terminals.query.anchor = 0;
    terminals.query.focus = terminals.query.text.len();
    if let Some(before) = terminals.find.replace(Find { key: key.clone(), waiting: false })
        && before.key != *key
    {
        forget(app, &before.key);
    }
    search(app);
    tx.focus_when_shown(FIELD, false);
}

pub const FIELD: &str = "terminal-find-field";

pub fn close(app: &mut App, tx: &mut Tx) {
    if let Some(find) = app.get_mut::<Terminals>().find.take() {
        forget(app, &find.key);
        tx.focus(find.key.element(), false);
    }
}

fn forget(app: &App, key: &Key) {
    if let Some(session) = session::get(app, key) {
        session.shared.engine.lock().find("");
    }
}

/// Looks for what the field says. The match it is on stays, and if there is none it goes to the
/// newest one.
pub fn search(app: &mut App) {
    let Terminals { find: Some(find), query, .. } = app.get::<Terminals>() else { return };
    let Some(session) = session::get(app, &find.key) else { return };
    session.shared.engine.lock().find(&query.text.to_string());
}

pub fn step(app: &mut App, older: bool) {
    let Some(find) = &app.get::<Terminals>().find else { return };
    if let Some(session) = session::get(app, &find.key) {
        session.shared.engine.lock().find_next(older);
    }
}

pub fn refresh_soon(app: &mut App, key: &Key) {
    let Terminals { find: Some(find), query, .. } = app.get_mut::<Terminals>() else { return };
    if find.waiting || find.key != *key || query.text.is_empty() {
        return;
    }
    find.waiting = true;
    after(app, REFRESH, |app, _| {
        if let Some(find) = &mut app.get_mut::<Terminals>().find {
            find.waiting = false;
            search(app);
        }
    });
}
