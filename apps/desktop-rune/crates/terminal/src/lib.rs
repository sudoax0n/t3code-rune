//! The terminal: shells that run on a server, drawn natively in the bottom drawer and the right
//! panel.

mod actions;
mod boxes;
mod emulator;
mod find;
mod hover;
mod input;
mod keys;
mod layout;
mod links;
mod mouse;
mod palette;
mod pane;
mod pointer;
mod rows;
mod sequence;
mod session;
mod state;
mod view;
mod writer;

pub use state::{command_terminal, has_sessions, is_busy, running_count, script_terminal};

use rune::{Cx, El, Ime, Tx};
use t3_core::intent::{Connected, Disconnected};
use t3_core::{App, Slot, ThreadRef};

/// After `t3_store` and `t3_prefs`.
pub fn register(app: &mut App) {
    app.insert(state::Terminals::default());
    app.fill(Slot::Terminal, view::drawer);
    actions::register(app);
    app.on::<Connected>(|app, _, Connected(environment)| {
        state::connect(app, environment);
        session::reconnect(app, environment, true);
    });
    app.on::<Disconnected>(|app, _, Disconnected(environment)| {
        state::disconnect(app, environment);
        session::reconnect(app, environment, false);
    });
    t3_prefs::keys::when(app, "terminalFocus", actions::focused);
    t3_prefs::keys::when(app, "terminalOpen", |app, _| actions::drawer_open(app));
}

/// The terminal inside the right panel.
pub fn panel(app: &App, cx: &mut Cx<App>, thread: &ThreadRef) -> El {
    view::panel(app, cx, thread)
}

/// Starts a new session even when the panel already holds other terminals.
pub fn new_in_panel(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    actions::new(app, tx, &state::Place::panel(thread));
}

/// The server closes the whole draft under its thread lock, including hidden terminals.
/// Keep it recoverable until the server confirms the close.
pub fn close_sessions(
    app: &mut App,
    thread: &ThreadRef,
    done: impl FnOnce(&mut App, &mut Tx) + Send + 'static,
) {
    let mut keys = Vec::new();
    for place in [state::Place::drawer(thread), state::Place::panel(thread)] {
        keys.extend(state::layout(app, &place).ids().map(|id| state::key(&place, id)));
    }
    if keys.iter().any(|key| state::is_closing(app, key)) {
        return;
    }
    for key in &keys {
        state::closing(app, key);
    }
    let payload = serde_json::json!({ "threadId": thread.thread, "deleteHistory": true });
    app.call(&thread.environment, "terminal.close", payload, move |app, tx, reply| {
        for key in &keys {
            state::closed(app, key, reply.is_ok());
        }
        if let Err(error) = reply {
            let title = t3_prefs::t(app, "Could not close terminals", &[]);
            t3_ui::toast(app, tx, t3_ui::Toast::error(title).description(error.to_string()));
            return;
        }
        for key in keys {
            actions::forget(app, &key);
        }
        done(app, tx);
    });
}

/// Whether the thread on screen has its drawer open.
pub fn is_open(app: &App) -> bool {
    actions::drawer_open(app)
}

/// Opens a thread's terminal drawer and moves the keyboard there, starting a shell if it has none.
pub fn open(app: &mut App, tx: &mut Tx, thread: &ThreadRef) {
    actions::open(app, tx, thread);
}

/// For `rune::App::on_ime`: text from an input method, for the terminal that has the keyboard.
pub fn on_ime(app: &mut App, ime: &Ime, tx: &mut Tx) -> bool {
    input::on_ime(app, ime, tx)
}
