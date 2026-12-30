//! Dialogs about bots. They draw over whatever page is open, since a thread's header opens some.

mod add_pet;
pub mod create;
mod fields;
pub mod machines;
mod pet_grid;
pub mod routine;
pub mod settings;
pub mod teach;
pub mod watch;

use rune::{Cx, El, Tx, el};
use t3_core::App;
use t3_store::Id;

use crate::data::{BotRef, bots, state};

/// What the dialogs hold. It stays after they close, so they fade out with what they showed.
#[derive(Default)]
pub struct Dialogs {
    create: create::Making,
    settings: settings::Editing,
    teach: teach::Teaching,
    add_pet: add_pet::Adding,
    watch: watch::Watching,
    routine: routine::Adding,
    /// The pet the pointer is over in a grid.
    greeting: Option<Id>,
}

fn held(app: &App) -> &Dialogs {
    &bots(app).dialogs
}

fn held_mut(app: &mut App) -> &mut Dialogs {
    &mut state(app).dialogs
}

/// Close only dialogs that would still send an action to the machine we lost.
pub fn disconnected(app: &mut App, tx: &mut Tx, environment: &str) {
    let dialogs = held(app);
    let about =
        |bot: &Option<BotRef>| bot.as_ref().is_some_and(|at| &*at.environment == environment);
    let creating =
        bots(app).machines.is_empty() || dialogs.create.environment.as_deref() == Some(environment);
    let adding = dialogs.add_pet.home.as_deref() == Some(environment)
        || dialogs.add_pet.machine.as_deref() == Some(environment);
    let watching = dialogs.watch.thread.as_ref().is_some_and(|t| &*t.environment == environment)
        || about(&dialogs.watch.editing)
        || about(&dialogs.watch.picked);
    let editing = about(&dialogs.settings.at);
    for (key, affected) in [
        (create::DIALOG, creating),
        (settings::DIALOG, editing),
        (settings::DELETE, editing),
        (add_pet::DIALOG, adding),
        (teach::DIALOG, dialogs.teach.environment.as_deref() == Some(environment)),
        (routine::DIALOG, about(&dialogs.routine.of)),
        (watch::DIALOG, watching),
    ] {
        if affected && t3_ui::is_open(app, key) {
            t3_ui::close(app, tx, key);
        }
    }
}

pub fn draw(app: &App, _: &mut Cx<App>) -> El {
    create::draw(app);
    settings::draw(app);
    teach::draw(app);
    add_pet::draw(app);
    watch::draw(app);
    routine::draw(app);
    el()
}
