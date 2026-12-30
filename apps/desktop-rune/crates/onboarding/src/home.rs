//! What the home page shows before there is anything to write in.

use rune::{Cx, El, Tx, col, el, row, text};
use t3_backend::ThreadCopy;
use t3_composer::Away;
use t3_core::intent::Navigate;
use t3_core::{App, EnvironmentId, Route};
use t3_prefs::{server, t};
use t3_store::Store;
use t3_ui::{Button, ButtonKind, ButtonSize, Icon, font, motion};

use crate::connection;
use crate::welcome_view::HEADLINE;

/// A computer that keeps a folder for threads without a project.
fn scratch_environment(app: &App) -> Option<EnvironmentId> {
    let has = |id: &EnvironmentId| {
        let root = server::config(app, id).and_then(|config| config.get("scratchWorkspaceRoot"));
        app.environments.contains_key(id) && root.is_some_and(|root| root.is_string())
    };
    server::primary_environment(app).filter(has).or_else(|| {
        let mut offering = app.environments.keys().filter(|id| has(id));
        let only = offering.next().cloned();
        only.filter(|_| offering.next().is_none())
    })
}

/// Whether the home route has nothing to write in, so [`page`] stands in for the composer.
pub fn shows(app: &App) -> bool {
    app.route == Route::Home && app.get::<Store>().projects().next().is_none()
}

/// The home page while there are no projects.
pub fn page(app: &App, _: &mut Cx<App>) -> El {
    let c = &app.colors;
    if connection::inline(app)
        && let Some(progress) = connection::content(app)
    {
        return progress;
    }
    if app.environments.is_empty() {
        return col().w_full().h_full().fill(c.canvas).children(unreachable(app));
    }
    let store = app.get::<Store>();
    let known = |id: &EnvironmentId| store.shell(id).is_some_and(|shell| shell.is_loaded());
    if !app.environments.keys().any(known) {
        return el().w_full().h_full().fill(c.canvas);
    }
    let scratch = scratch_environment(app).is_some();
    let help = if scratch {
        "Add a project, or start without one."
    } else {
        "Add a project to start your first thread."
    };
    let run = |command: &'static str| {
        move |app: &mut App, tx: &mut Tx| {
            app.run_command(command, tx);
        }
    };
    let add = Button::new(t(app, "Add project", &[]))
        .key("add-project")
        .size(ButtonSize::Md)
        .lead(Icon::Plus)
        .primary()
        .on_press(run("project.add"))
        .build(app);
    let without = scratch.then(|| {
        Button::new(t(app, "Start without a project", &[]))
            .key("start-without-project")
            .kind(ButtonKind::Secondary)
            .size(ButtonSize::Md)
            .lead(Icon::MessageSquareDashed)
            .on_press(run("chat.newWithoutProject"))
            .build(app)
            .transition(motion::swap())
    });
    let copy = t3_backend::thread_copy(app).map(|status| {
        copy_button(app, status, "Copy from T3 Code", ButtonSize::Md).lead(Icon::History).build(app)
    });
    let title = text(t(app, "What should we work on?", &[]));
    let column = col()
        .max_w(448.0)
        .px(32.0)
        .py(48.0)
        .items_center()
        .child(title.font(HEADLINE).color(c.text).role("heading"))
        .child(text(t(app, help, &[])).font(font::BODY).color(c.text_muted).mt(8.0).wrap())
        .child(
            row()
                .mt(24.0)
                .gap(8.0)
                .justify_center()
                .flex_wrap()
                .child(add)
                .children(without)
                .children(copy),
        )
        .transition(motion::rise());
    col().key("no-projects").w_full().h_full().fill(c.canvas).center().child(column)
}

/// Brings in what the official T3 Code app has on this computer.
pub fn copy_button(app: &App, status: ThreadCopy, words: &str, size: ButtonSize) -> Button {
    let copying = status == ThreadCopy::Copying;
    let words = if copying { "Copying…" } else { words };
    Button::new(t(app, words, &[]))
        .key("home-copy-threads")
        .kind(ButtonKind::Secondary)
        .size(size)
        .busy(copying)
        .on_press(t3_backend::copy_threads)
}

/// Why there is no computer to work on.
fn unreachable(app: &App) -> Option<El> {
    let Some(info) = t3_backend::connections(app).find(|info| info.enabled) else {
        let environments = Button::new(t(app, "Open Environments", &[]))
            .key("open-environments")
            .size(ButtonSize::Md)
            .primary()
            .on_press(|app, tx| app.emit(tx, Navigate(Route::Settings("connections"))));
        let words = t(app, "Turn it back on, or connect a different computer.", &[]);
        let title = t(app, "This computer is off", &[]);
        return Some(connection::message(app, "off", title, Some(words), vec![environments]));
    };
    // The server is down on purpose, for as long as the copy takes.
    if &*info.id == t3_backend::LOCAL && t3_backend::thread_copy(app) == Some(ThreadCopy::Copying) {
        let title = t(app, "Copying from T3 Code", &[]);
        let words = t(app, "This can take a few minutes.", &[]);
        return Some(connection::message(app, "copying", title, Some(words), Vec::new()));
    }
    let away = Away::of(info)?;
    let title = away.title(app, &info.label);
    let reason = info.status.failure.as_ref().map(|failure| failure.message.show(app));
    let retry = connection::retry(app, info, away.retry());
    Some(connection::message(app, "unreachable", title, reason, vec![retry]))
}
