//! Slash commands, file, skill, thread and bot mentions: the list above the composer.
//!
//! The composer tells the list what is typed and hands it keys, and applies what it answers:
//!
//! ```ignore
//! set_context(app, &thread, Context { fork: true, ..Context::default() });
//! update(app, tx, &thread, &text, caret, true);      // after every edit
//! if on_key(app, tx, &thread, &event) { return true } // before the editor sees the key
//! col().child(menu(app, cx, &thread)).child(editor)
//!
//! app.on::<Accepted>(|app, tx, Accepted { thread, edit }| {
//!     // Replace edit.range with edit.text, draw edit.pill, run edit.action, then `update`.
//! });
//! ```

mod catalog;
mod edit;
mod files;
pub mod fold;
mod items;
mod links;
mod pulls;
mod rank;
mod state;
mod threads;
mod trigger;
mod view;

use t3_core::App;
use t3_core::intent::Disconnected;
use t3_prefs::server::ProvidersChanged;
use t3_store::ShellChanged;

pub use catalog::read as catalog;
pub use edit::{Accepted, Action, Edit, Pill, file_link, skill_instructions};
pub use items::{pull_request_context, thread_link};
pub use links::can_tag_bot;
pub use links::offered as links_available;
pub use pulls::PullRequest;
pub use state::{
    Context, SideChat, accept, active_kind, dismiss, is_open, move_highlight, on_key, reset,
    set_context, update,
};
pub use trigger::{Kind, Trigger, at_prompt_start, detect};
pub use view::menu;

pub fn register(app: &mut App) {
    app.insert(state::Menus::default());
    app.on::<ProvidersChanged>(|app, _, _| {
        catalog::changed(app);
        state::refresh(app, Kind::Mention);
    });
    app.on::<ShellChanged>(|app, _, _| {
        state::refresh(app, Kind::Mention);
        state::refresh(app, Kind::PullRequest);
    });
    t3_settings_connections::bots::on_change(app, |app, _, environment| {
        if !t3_settings_connections::bots::enabled(app, environment) {
            links::disconnected(app, environment);
        }
        state::refresh(app, Kind::Mention);
    });
    app.on::<Disconnected>(|app, _, Disconnected(environment)| {
        state::disconnected(app, environment);
    });
}
