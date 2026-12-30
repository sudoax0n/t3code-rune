//! The bar above a thread: where it belongs, its name and menu, and the tools for its folder.

mod scripts;
mod snooze;
mod thread_menu;
mod title;
mod tools;

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use rune::{Cx, El, Live, TextEdit, Tx, el, row};
use rune_kit::{DatePickerState, TimeFieldState};
use t3_core::{App, Route, RpcError, Slot, ThreadRef};
use t3_files::open_in::{self, Target};
use t3_prefs::{keys, t};
use t3_store::{Project, ProjectScript, Store, Thread};
use t3_ui::{Toast, toast};

pub use thread_menu::tab_actions;
pub use title::{is_renaming, tab_rename};
pub use tools::tab_tools;

const BAR: &str = "thread-header";
const HEIGHT: f32 = 52.0;

#[derive(Default)]
pub(crate) struct Header {
    rename: Option<(ThreadRef, TextEdit)>,
    /// Where the title is, for the moment after a press on it in which another makes a double click.
    pressed: Option<[f32; 4]>,
    snooze: Option<snooze::Custom>,
    snooze_date: DatePickerState,
    snooze_time: TimeFieldState,
    group: Option<(ThreadRef, TextEdit)>,
    scripts: scripts::Scripts,
}

/// A narrow pop-out must not collapse the tools in a wider window.
#[derive(Default)]
struct ToolWidths(RefCell<HashMap<&'static str, Live<f32>>>);

/// How much fits. Labels go first, then the path to the thread and the tools a menu can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Width {
    Narrow,
    /// The panels and editors are in a menu. A window of 900 points with the sidebar in it.
    Folded,
    Medium,
    Wide,
}

impl Width {
    fn of(points: f32) -> Self {
        match points {
            ..540.0 => Self::Narrow,
            ..660.0 => Self::Folded,
            ..860.0 => Self::Medium,
            _ => Self::Wide,
        }
    }
}

pub fn register(app: &mut App) {
    app.insert(Header::default());
    app.insert_per_window::<ToolWidths>();
    t3_guest_share::register(app);
    app.fill(Slot::Header, view);
    thread_menu::register(app);
    scripts::register(app);
    app.command("editor.openFavorite", |app, tx| {
        if t3_right_panel::open_file_in_editor(app, tx) {
            return;
        }
        if let Some(folder) = current(app).and_then(|thread| target(app, thread)) {
            open_in::open_preferred(app, tx, &folder);
        }
    });
}

/// Runs a script of the thread's project in one of the thread's terminals.
pub fn run_script(app: &mut App, tx: &mut Tx, thread: &ThreadRef, script: &ProjectScript) {
    scripts::run(app, tx, thread, script);
}

/// The scripts a project has, its own or the server's defaults.
pub fn project_scripts(app: &App, environment: &str, project: &Project) -> Vec<ProjectScript> {
    scripts::model::of_project(app, environment, project)
}

pub(crate) fn current(app: &App) -> Option<&ThreadRef> {
    match &app.route {
        Route::Thread(thread) => Some(thread),
        _ => None,
    }
}

pub(crate) fn thread_and_project<'a>(
    app: &'a App,
    thread: &ThreadRef,
) -> Option<(&'a Arc<Thread>, &'a Arc<Project>)> {
    let store = app.get::<Store>();
    let found = store.thread(thread)?;
    Some((found, store.project(&thread.environment, &found.project_id)?))
}

/// The folder the thread works in.
pub(crate) fn folder(thread: &Thread, project: &Project) -> String {
    thread.worktree_path.clone().unwrap_or_else(|| project.workspace_root.clone())
}

/// That folder, for an editor.
pub(crate) fn target(app: &App, reference: &ThreadRef) -> Option<Target> {
    let (thread, project) = thread_and_project(app, reference)?;
    Some(Target::folder(&reference.environment, folder(thread, project)))
}

pub(crate) fn shortcut(app: &App, command: &str) -> String {
    keys::label(app, command).unwrap_or_default()
}

/// Tells the person when a command failed. Nothing is said when it worked.
pub(crate) fn report(
    title: &'static str,
) -> impl FnOnce(&mut App, &mut Tx, Result<(), RpcError>) + Send + 'static {
    move |app, tx, result| {
        if let Err(error) = result {
            let title = t(app, title, &[]);
            toast(app, tx, Toast::error(title).description(error.to_string()));
        }
    }
}

fn view(app: &App, cx: &mut Cx<App>) -> El {
    let measured = cx.layout_with(BAR, |[_, _, width, _]: [f32; 4]| Width::of(width));
    let width = measured.unwrap_or_else(|| Width::of(cx.window_width()));
    let side: f32 = if width == Width::Narrow { 12.0 } else { 20.0 };
    let bar = row().w_full().h(HEIGHT).gap(12.0).items_center();
    let bar = t3_sidebar_chrome::fit_bar(app, cx, BAR, [side; 2], bar);
    let Some(reference) = current(app) else { return bar };
    let Some((thread, project)) = thread_and_project(app, reference) else { return bar };
    let guest = t3_guest_share::indicator(app, cx, reference, width < Width::Wide);
    if t3_bots::is_bot_thread(app, reference) {
        let details = row().items_center().children(guest).child(tools::details(app, reference));
        return bar.children(t3_bots::work_header(app, reference, details));
    }

    dialogs(app);

    let bar = bar
        .hover_group()
        .child(title::crumbs(app, reference, thread, project, width))
        .children(guest)
        .child(el().grow(1.0))
        .child(tools::tools(app, cx, reference, project, width));
    if title::is_renaming(app, reference) {
        return bar;
    }
    let bar = t3_ui::context_menu(app, thread_menu::MENU, bar, |menu| {
        thread_menu::fill(app, menu, reference, thread, None)
    });
    title::second_press(app, reference);
    bar
}

fn dialogs(app: &App) {
    snooze::dialog(app);
    thread_menu::group_dialog(app);
    scripts::editor::dialog(app);
}
