//! The list as it is drawn: virtual rows, search results, empty states and the row being dragged.

use std::rc::Rc;

use rune::{
    Cx, Drag, DragAutoScroll, El, GrowthSpec, Key, KeyEvent, ScrollSpec, Tx, col, el, text,
};
use t3_core::{App, ThreadRef};
use t3_prefs::{keys, t};
use t3_sidebar_chrome::{
    clear_scope, footer, header, highlighted_result, recent_searches, scope, search_query,
    set_environments_hidden,
};
use t3_sidebar_row::{GroupHeading, Place, RowLook, group_row, lazy_row, project_icon, row_key};
use t3_store::{Store, ThreadGroup, Timestamp};
use t3_thread_find::search::{self, Results};
use t3_ui::{Button, ButtonSize, Icon, font};

use crate::drag::{self, RowTag};
use crate::list::{Group, Kind, List, Row, Section};
use crate::navigate::open_thread_of;
use crate::state::{self, LIST, Sidebar};
use crate::{drafts, frame, headings, menus, select};

/// The common row, on two lines or in folders on one. Rows are measured once they are near.
const ROW_ESTIMATE: f32 = 52.0;
const FOLDER_ROW_ESTIMATE: f32 = 28.0;

#[derive(Default)]
pub struct JumpHints {
    show_at: i64,
    labels: Vec<Option<String>>,
}

/// A quick shortcut still picks a tab. Only a hold that reveals hints picks a row.
pub fn jump_active(app: &App, tx: &Tx) -> bool {
    let hints = app.get::<JumpHints>();
    !hints.labels.is_empty()
        && tx.unix_ms() >= hints.show_at
        && frame::is_shown(app)
        && t3_sidebar_chrome::is_open(app)
        && search_query(app).is_empty()
        && recent_searches(app).is_none()
}

pub fn modifiers(app: &mut App, tx: &mut Tx, mods: &rune::Mods) {
    let mut hints = JumpHints::default();
    if mods.cmd && !mods.shift && !mods.alt {
        hints.show_at = tx.unix_ms() + 200;
        // The same keys may belong to tabs or the model picker instead.
        for digit in '1'..='9' {
            let command = format!("thread.jump.{digit}");
            let label = keys::chord(app, &command).and_then(|chord| {
                let rune::ChordKey::Char(key) = chord.key() else { return None };
                let event = KeyEvent { key: Key::Command(key), mods: *mods };
                let bound = keys::command_for(app, &event, tx)?;
                // The hold has just begun, so the tab binding still owns this key.
                (bound.as_ref() == command || bound.starts_with("tabs.jump."))
                    .then(|| chord.label())
            });
            hints.labels.push(label);
        }
    }
    if hints.labels.iter().all(Option::is_none) {
        hints = JumpHints::default();
    }
    *app.get_mut::<JumpHints>() = hints;
    tx.animated();
}

pub fn hint(app: &App, label: &str, selected: bool) -> El {
    let c = &app.colors;
    let badge = rune::row()
        .h(20.0)
        .px(5.0)
        .radius(5.0)
        .fill(c.raised)
        .border(1.0, c.border)
        .center()
        .child(text(label.to_owned()).font(font::SMALL).color(c.text));
    // Cover the trailing details without taking any width from the row.
    let ground = t3_sidebar_chrome::ground(app);
    let ground = if selected { ground.mix(c.accent, c.accent_soft().a) } else { ground };
    let stops = [(0.0, ground.alpha(0.0)), (0.24, ground), (1.0, ground)];
    rune::row()
        .pin(None, Some(1.0), Some(0.0), Some(1.0))
        .w(76.0)
        .radius(8.0)
        .linear_gradient(std::f32::consts::FRAC_PI_2, stops)
        .pr(6.0)
        .items_center()
        .justify_end()
        .a11y_hidden()
        .child(badge)
}

pub fn sidebar(app: &App, cx: &mut Cx<App>) -> El {
    if !frame::is_shown(app) {
        return el();
    }
    menus::draw(app);
    // A narrow header would otherwise show past the edge of a hidden pane.
    let content = col()
        .role("navigation")
        .label(t(app, "Threads", &[]))
        .w_full()
        .h_full()
        .clip_x()
        .child(header(app, cx).key("sidebar-header"))
        .child(body(app, cx))
        .child(footer(app, cx).key("sidebar-footer"));
    let content = crate::drop_files::sidebar(app, content);
    frame::view(app, cx, content, ghost(app))
}

fn body(app: &App, cx: &Cx<App>) -> El {
    if let Some(recent) = recent_searches(app) {
        return viewport(el().w_full().child(recent)).key("sidebar-recent");
    }
    if !search_query(app).is_empty() {
        return results(app);
    }
    let list = state::list(app);
    let drafts = drafts::listed(app);
    let jump = app.get::<JumpHints>();
    let hints = if jump.show_at > cx.unix_ms() {
        cx.wake_at_unix(jump.show_at);
        &[][..]
    } else {
        jump.labels.as_slice()
    };
    let above: Vec<El> = t3_bots::sidebar_section(app)
        .into_iter()
        .chain(drafts::section(app, &drafts, hints))
        .collect();
    if list.is_empty() {
        let empty = empty(app);
        if above.is_empty() {
            return empty;
        }
        return viewport(col().w_full().children(above).child(empty)).key(LIST);
    }
    let count = list.rows.len();
    // Skip headings and stop after the last shortcut, even on a long list.
    let hints: Vec<_> = hints
        .iter()
        .skip(drafts.len())
        .zip(
            list.rows.iter().enumerate().filter(|(_, row)| matches!(row.kind, Kind::Thread { .. })),
        )
        .filter_map(|(label, (i, _))| label.clone().map(|label| (i, label)))
        .collect();
    let version = list.version;
    let settled_only = list.is_all_settled();
    let estimate = if list.in_folders { FOLDER_ROW_ESTIMATE } else { ROW_ESTIMATE };
    let keys = list.clone();
    let rows = col()
        .key("sidebar-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            count,
            estimate,
            move |_: &App, index, emit| emit(&keys.rows[index].key),
            move |app: &App, index| {
                let content = list_row(app, &list, index);
                match hints.iter().find(|(i, _)| *i == index) {
                    Some((_, label)) => {
                        let selected = matches!(
                            &list.rows[index].kind,
                            Kind::Thread { thread, .. } if open_thread_of(app) == Some(thread)
                        );
                        content.child(hint(app, label, selected))
                    }
                    None => content,
                }
            },
        )
        .virtual_rows_version(version);
    let rows = viewport(col().w_full().children(above).child(rows))
        .key(LIST)
        .focusable(true)
        .landmark_entry()
        .focus_ring(1.5, -1.5, app.colors.focus)
        .on_key(on_key)
        .label(t(app, "Threads", &[]));
    if settled_only
        && drag::active(app).is_none()
        && let Some(note) = nothing_in_projects(app, true)
    {
        return col().w_full().grow(1.0).min_h(0.0).child(note.grow(0.0)).child(rows);
    }
    rows
}

fn viewport(content: El) -> El {
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(8.0)
        .pb(8.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .scroll_anchor_off_top()
        .scroll_drag_auto_scroll(DragAutoScroll::default().on_pointer_drag(true))
        .child(content)
}

fn list_row(app: &App, list: &Rc<List>, index: usize) -> El {
    let row = &list.rows[index];
    let dragging = drag::active(app);
    let target = dragging.and_then(|drag| drag.place.as_ref()).map(|place| place.section);
    let content = match &row.kind {
        Kind::Thread { thread, group, section } => {
            let next = list.rows.get(index + 1);
            let last = !next.is_some_and(
                |next| matches!(&next.kind, Kind::Thread { group: other, .. } if other == group),
            );
            let place = match group {
                Some(group) => Place::Group { last, active: holds_open_thread(app, group) },
                None if list.in_folders => Place::Folder { foreign: *section != Section::Active },
                None if *section == Section::Working => Place::Working,
                None if *section == Section::Active => app
                    .get::<Sidebar>()
                    .returns
                    .done_until(thread, Timestamp::now())
                    .map_or(Place::List, |until| Place::Returned { until }),
                None => Place::List,
            };
            thread_row(app, thread, place)
        }
        Kind::Group(group) => group_row(app, &group_heading(app, group)),
        Kind::Shelf { section, count, open } => {
            headings::shelf(app, *section, *count, *open, target == Some(*section))
        }
        Kind::Folder(folder) => headings::folder(app, folder),
        Kind::MoreSettled(hidden) => headings::more_settled(app, &row.key, *hidden),
        Kind::MoreInFolder { folder, hidden } => {
            headings::more_in_folder(app, &row.key, folder, *hidden)
        }
        Kind::Marker(section) => headings::marker(app, *section, target == Some(*section)),
    };
    let lifted = dragging.is_some_and(|drag| is_lifted(drag, row));
    let content = if lifted { content.opacity(0.35) } else { content };
    let wrapper = el().w_full().data(RowTag(row.key.clone())).child(content);
    let wrapper = match &row.kind {
        Kind::Thread { thread, .. } => crate::drop_files::row(app, wrapper, thread, false),
        Kind::Group(_) | Kind::Folder(_) => wrapper,
        _ => return wrapper,
    };
    let wrapper = drags(wrapper, &row.key, false);
    // An element takes a press from the row in it along one axis only. Threads also go sideways,
    // to the page.
    if matches!(row.kind, Kind::Thread { .. }) {
        return drags(el().w_full().child(wrapper), &row.key, true);
    }
    wrapper
}

fn drags(row: El, key: &str, sideways: bool) -> El {
    let key = key.to_owned();
    row.claims_drag_axis(sideways).on_drag(move |app: &mut App, drag: &mut Drag, tx: &mut Tx| {
        drag::on_drag(app, tx, &key, drag);
    })
}

fn is_lifted(drag: &drag::Dragging, row: &Row) -> bool {
    match (&drag.lift, &row.kind) {
        (Some(lift), Kind::Thread { thread, .. }) => lift.threads.contains(thread),
        _ => drag.key == row.key,
    }
}

fn thread_row(app: &App, thread: &ThreadRef, place: Place) -> El {
    let sidebar = app.get::<Sidebar>();
    let look = RowLook {
        selected: open_thread_of(app) == Some(thread),
        marked: sidebar.sweep.as_ref().filter(|sweep| !sweep.threads.is_empty()).map_or_else(
            || sidebar.selection.contains(thread),
            |sweep| sweep.threads.contains(thread),
        ),
        place,
    };
    lazy_row(app, thread, look)
}

fn holds_open_thread(app: &App, group: &str) -> bool {
    let open = open_thread_of(app).and_then(|thread| app.get::<Store>().thread(thread));
    open.and_then(|thread| thread.group.as_ref()).is_some_and(|it| &*it.id == group)
}

fn group_heading(app: &App, group: &Group) -> GroupHeading {
    let section = match group.section {
        Section::Pinned => t3_sidebar_row::Section::Pinned,
        Section::Active | Section::Working => t3_sidebar_row::Section::Active,
        Section::Snoozed => t3_sidebar_row::Section::Snoozed,
        Section::Settled => t3_sidebar_row::Section::Settled,
    };
    let key = crate::list::group_key(group.section, &group.id);
    let (id, name, icon) = (group.id.clone(), group.name.clone(), group.icon.clone());
    GroupHeading {
        section,
        group: ThreadGroup { id, name, icon },
        threads: group.members.clone(),
        partial: group.partial,
        open: group.open,
        active: holds_open_thread(app, &group.id),
        on_toggle: Rc::new(move |app, tx| state::toggle(app, tx, &key)),
        new_thread: Some(crate::menus::new_thread_in_group),
    }
}

/// A copy of the dragged row that follows the pointer.
fn ghost(app: &App) -> Option<El> {
    let drag = drag::active(app)?;
    let list = state::list(app);
    let content = match &list.row(&drag.key)?.kind {
        // Not drawn as selected, since the sliding selection belongs to one row.
        Kind::Thread { thread, .. } => lazy_row(app, thread, RowLook::default()),
        Kind::Group(group) => group_row(app, &group_heading(app, group)),
        Kind::Folder(folder) => headings::folder(app, folder),
        _ => return None,
    };
    let c = &app.colors;
    let copy = el()
        .key("sidebar-ghost")
        .absolute(drag.at[0], drag.at[1])
        .w(drag.size[0])
        .radius(8.0)
        .fill(c.overlay)
        .border(1.0, c.overlay_border)
        .shadow(8.0, 24.0, c.shade())
        .raise()
        .inert()
        .a11y_hidden()
        .child(content);
    Some(copy)
}

/// What the search field finds, in the projects the filter lets through.
pub fn found(app: &App) -> Rc<Results> {
    let scope = scope(app);
    search::results(app, search_query(app), |environment, project| {
        scope.contains(environment, project)
    })
}

fn results(app: &App) -> El {
    let rows = search::list(app, &found(app), highlighted_result(app), project_icon);
    viewport(rows).key("sidebar-results")
}

/// Quiet words where the list would be, and a way out.
fn note(app: &App, words: String, action: Option<Button>) -> El {
    let c = &app.colors;
    let words = text(words).font(font::SMALL).color(c.text_muted).wrap().align(rune::Align::Center);
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(16.0)
        .py(24.0)
        .gap(8.0)
        .center_y()
        .child(words)
        .children(action.map(|action| action.size(ButtonSize::Xs).build(app)))
}

/// Says that the chosen projects have nothing to show. None when no project is chosen.
fn nothing_in_projects(app: &App, has_settled: bool) -> Option<El> {
    let scope = scope(app);
    let selected: Vec<_> = scope.selected_groups().collect();
    let words = match (selected.as_slice(), has_settled) {
        ([], _) => return None,
        ([project], settled) => {
            let name = [("project", project.title.as_str().into())];
            let words = match settled {
                true => "No active threads in {project}",
                false => "No threads in {project} yet",
            };
            t(app, words, &name)
        }
        (_, true) => t(app, "No active threads in these projects", &[]),
        (_, false) => t(app, "No threads in these projects yet", &[]),
    };
    let all = Button::new(t(app, "Show all projects", &[])).key("sidebar-empty-action");
    Some(note(app, words, Some(all.on_press(clear_scope))))
}

fn empty(app: &App) -> El {
    let scope = scope(app);
    let store = app.get::<Store>();
    let action = |label: &str| Button::new(t(app, label, &[])).key("sidebar-empty-action");
    if store.projects().next().is_none() {
        // Until a machine has sent its projects, there may well be some.
        if !store.shells().any(|(_, shell)| shell.is_loaded()) {
            return el().w_full().grow(1.0);
        }
        let add = action("Add project").lead(Icon::Plus);
        let add = add.on_press(|app, tx| {
            app.run_command("project.add", tx);
        });
        return note(app, t(app, "No projects yet", &[]), Some(add));
    }
    if let Some(note) = nothing_in_projects(app, false) {
        return note;
    }
    if !scope.hidden_environments.is_empty() {
        let show = action("Show all environments");
        let show = show.on_press(|app, tx| set_environments_hidden(app, tx, Vec::new()));
        return note(app, t(app, "No threads in the selected environments", &[]), Some(show));
    }
    note(app, t(app, "No threads yet", &[]), None)
}

/// The key that takes focus when the arrows reach a row. Group headings are left to Tab.
fn focus_key(row: &Row) -> Option<String> {
    match &row.kind {
        Kind::Thread { thread, .. } => Some(row_key(thread)),
        Kind::Shelf { .. } | Kind::Folder(_) => Some(headings::focus_key(&row.key)),
        _ => None,
    }
}

fn on_key(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Escape => select::clear(app),
        Key::Up | Key::Down | Key::Home | Key::End => {
            step(app, tx, &event.key, event.mods.shift);
            true
        }
        _ => false,
    }
}

/// Moves the keyboard's place in the list. With Shift, threads on the way are selected.
fn step(app: &mut App, tx: &mut Tx, key: &Key, selecting: bool) {
    let list = state::list(app);
    let at = match &app.get::<Sidebar>().cursor {
        Some(key) => list.position(key),
        None => open_thread_of(app).and_then(|thread| list.thread_position(thread)),
    };
    let Some((row, focus)) = next_focus(&list.rows, at, key) else { return };
    if selecting && let Kind::Thread { thread, .. } = &row.kind {
        select::extend(app, tx, thread);
    }
    app.get_mut::<Sidebar>().cursor = Some(row.key.clone());
    tx.scroll_into_view_in(LIST, row.key.clone());
    tx.focus_when_shown(focus, true);
}

fn next_focus<'a>(rows: &'a [Row], at: Option<usize>, key: &Key) -> Option<(&'a Row, String)> {
    let stop = |row: &'a Row| Some((row, focus_key(row)?));
    match (key, at) {
        (Key::Home, _) | (Key::Down, None) => rows.iter().find_map(stop),
        (Key::End, _) | (Key::Up, None) => rows.iter().rev().find_map(stop),
        (Key::Down, Some(i)) => rows[i + 1..].iter().find_map(stop).or_else(|| stop(&rows[i])),
        (Key::Up, Some(i)) => rows[..i].iter().rev().find_map(stop).or_else(|| stop(&rows[i])),
        _ => None,
    }
}
