//! The bar of tabs: picking, closing, dragging, scrolling, and the panel's own buttons.

use rune::{Cx, Drag, El, Key, KeyEvent, ScrollPos, Tx, row, text};
use t3_core::intent::Navigate;
use t3_core::{App, Route, Split, ThreadRef};
use t3_prefs::{keys, t};
use t3_ui::tab_strip::{self, GAP};
use t3_ui::{Button, ButtonSize, FieldSize, Icon, Menu, MenuItem, font, input};

use crate::reopen::closing;
use crate::state::{Surface, Tabs};
use crate::{Shown, add, frame, storage_key, titles, update};

pub const STRIP: &str = "panel-tab-strip";
const HEIGHT: f32 = 52.0;
/// Beside the bars of a split view, which are lower too.
const SPLIT_HEIGHT: f32 = 40.0;

/// The scroll position of the row of tabs.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Strip {
    offset: f32,
    max: f32,
    viewport: f32,
}

pub fn tab_key(id: &str) -> String {
    format!("panel-tab-{id}")
}

pub fn bar(app: &App, cx: &mut Cx<App>, thread: &ThreadRef, shown: &Tabs) -> El {
    let panel = app.get::<Shown>();
    let maximize = if shown.maximized {
        Button::icon(Icon::Minimize2, t(app, "Restore panel size", &[]))
    } else {
        Button::icon(Icon::Maximize2, t(app, "Maximize panel", &[]))
    };
    let command = |button: Button, id: &'static str| {
        let button = button.key(format!("panel-{id}")).size(ButtonSize::Compact);
        let button = match keys::label(app, id) {
            Some(keys) => button.shortcut(keys),
            None => button,
        };
        button.on_press(move |app, tx| {
            app.run_command(id, tx);
        })
    };
    let has_tabs = !shown.surfaces.is_empty();
    // A sheet covers the button above.
    let has_button = !crate::has_button_above(app) || frame::is_sheet(app, cx, shown);
    let toggle = (has_button && has_tabs).then(|| {
        let toggle = Button::icon(Icon::PanelRight, t(app, "Toggle right panel", &[]));
        command(toggle.pressed(true), "rightPanel.toggle").build(app)
    });
    let strip = has_tabs.then(|| strip(app, cx, thread, shown));
    let scroll_by = |left: bool| {
        let step = (panel.strip.viewport * 0.75).max(120.0);
        let to = panel.strip.offset + if left { -step } else { step };
        let (mark, label, end) = if left {
            (Icon::ChevronLeft, t(app, "Scroll tabs left", &[]), panel.strip.offset <= 0.5)
        } else {
            let end = panel.strip.offset >= panel.strip.max - 0.5;
            (Icon::ChevronRight, t(app, "Scroll tabs right", &[]), end)
        };
        Button::icon(mark, label)
            .key(if left { "panel-tabs-left" } else { "panel-tabs-right" })
            .size(ButtonSize::Xs)
            .disabled(end)
            .on_press(move |_, tx| tx.scroll_to(STRIP, to.max(0.0), 0.0))
            .build(app)
    };
    let overflows = has_tabs && panel.strip.max > 0.5;
    let clear = |app: &mut App, key: &KeyEvent, tx: &mut Tx| {
        let selected = &mut app.get_mut::<Shown>().selected;
        let clears = key.key == Key::Escape && !selected.is_empty();
        if clears {
            selected.clear();
            tx.animated();
        }
        clears
    };
    let tools = row()
        .gap(2.0)
        .items_center()
        .child(command(maximize, "rightPanel.toggleMaximized").build(app))
        .children(toggle)
        .children((!has_tabs).then(|| {
            let close = Button::icon(Icon::X, t(app, "Dismiss panel", &[]));
            command(close, "rightPanel.close").build(app)
        }));
    let tabs = row()
        .key("panel-tabs")
        .grow(1.0)
        .min_w(0.0)
        .gap(GAP)
        .items_center()
        .children(overflows.then(|| scroll_by(true)))
        .children(strip)
        .children(overflows.then(|| scroll_by(false)))
        .children(has_tabs.then(|| add::menu_button(app, thread)));
    let controls =
        row().w_full().grow(1.0).gap(8.0).items_center().on_key(clear).child(tabs).child(tools);
    let height = if Split::thread(app).is_some() { SPLIT_HEIGHT } else { HEIGHT };
    let bar = row().w_full().h(height).items_center().child(controls);
    // The right end meets the thread header's, whose button for this panel is in the same place.
    // The whole height counts: a sheet's bar is at the top of the window, beside its own buttons.
    t3_sidebar_chrome::fit_bar(app, cx, "panel-bar", [12.0, 20.0], bar)
}

fn strip(app: &App, cx: &mut Cx<App>, thread: &ThreadRef, shown: &Tabs) -> El {
    let ids: Vec<String> = shown.surfaces.iter().map(Surface::id).collect();
    let widths = |id: &String| cx.layout_size(&tab_key(id)).map_or(0.0, |[width, _]| width);
    let widths: Vec<f32> = ids.iter().map(widths).collect();
    let tabs = shown.surfaces.iter().enumerate().map(|(index, surface)| {
        if let Some((id, edit)) = &app.get::<Shown>().rename
            && *id == ids[index]
        {
            return name_field(app, id, edit);
        }
        let tab = tab(app, thread, shown, surface, &ids[index]);
        draggable(app, thread, tab, &ids[index], index, &widths)
    });
    let active = shown.active.as_deref().map(tab_key);
    let follow = move |app: &mut App, scroll: ScrollPos, tx: &mut Tx| {
        let next =
            Strip { offset: scroll.offset[0], max: scroll.max[0], viewport: scroll.viewport[0] };
        let last = std::mem::replace(&mut app.get_mut::<Shown>().strip, next);
        // The arrows take room from the strip once it overflows, as does a narrower panel.
        if let Some(active) = active.as_ref().filter(|_| next.viewport < last.viewport) {
            tx.scroll_into_view_in(STRIP, active.clone());
        }
        let ends = |strip: Strip| (strip.offset <= 0.5, strip.offset >= strip.max - 0.5);
        if ends(last) == ends(next) && last.max == next.max && last.viewport == next.viewport {
            tx.live_only();
        }
    };
    tab_strip::strip(STRIP, t(app, "Right panel", &[]), tabs).on_scroll_offset_state(follow)
}

fn tab(app: &App, owner: &ThreadRef, shown: &Tabs, surface: &Surface, id: &str) -> El {
    let c = &app.colors;
    let active = shown.active.as_deref() == Some(id);
    let preview = shown.preview.as_deref() == Some(id);
    let picked = app.get::<Shown>().selected.iter().any(|other| other == id);
    let title = titles::title(app, owner, surface);
    let ink = if active { c.text } else { c.text_muted };
    let focused = active && crate::has_focus(app);
    let close_button = {
        let (owner, id) = (owner.clone(), id.to_owned());
        let label = if matches!(surface, Surface::PullRequest { .. }) {
            t(app, "Close PR tab", &[])
        } else {
            t_close(app, &title)
        };
        let mut close = Button::icon(Icon::X, label)
            .key(format!("panel-tab-close-{id}"))
            .size(ButtonSize::Micro)
            .on_press(move |app, tx| close(app, tx, &owner, &id));
        if focused && let Some(keys) = keys::label(app, "rightPanel.close") {
            close = close.shortcut(keys);
        }
        let button = close.build(app).shrink_by(0.0);
        if focused { button.fill(c.text.alpha(0.1)) } else { button }
    };
    let mark = titles::mark(app, owner, surface, 14.0);
    let on_press = {
        let (owner, id) = (owner.clone(), id.to_owned());
        move |app: &mut App, tx: &mut Tx| {
            let range = if tx.mods().shift {
                crate::tabs(app, &owner).map(|tabs| tabs.range_to(&id))
            } else {
                None
            };
            let picks = range.is_some();
            app.get_mut::<Shown>().selected = range.unwrap_or_default();
            tx.animated();
            if !picks {
                update(app, tx, &owner, |tabs| tabs.activate(&id));
            }
        }
    };
    let middle = {
        let (owner, id) = (owner.clone(), id.to_owned());
        move |app: &mut App, tx: &mut Tx| close(app, tx, &owner, &id)
    };
    let tab = tab_strip::tab(app, tab_key(id), title.clone(), active)
        .on_press(on_press)
        .on_middle_press(middle);
    let tab = if preview {
        let (owner, id) = (owner.clone(), id.to_owned());
        tab.on_double_press(move |app: &mut App, tx: &mut Tx| {
            update(app, tx, &owner, |tabs| tabs.keep(&id));
        })
    } else if *surface == Surface::Device || surface.device().is_some() {
        let id = id.to_owned();
        tab.on_double_press(move |app: &mut App, tx: &mut Tx| rename(app, tx, &id))
    } else {
        tab
    };
    let tab = if active {
        let selection = t3_ui::motion::selection(app, &storage_key(owner), 8.0);
        let selection = if focused {
            selection.border(1.0, c.accent.alpha(0.55))
        } else {
            selection.fill(c.row_highlight)
        };
        tab.child(selection)
    } else {
        tab.hover_fill(c.hover())
    };
    let tab = if picked { tab.border(1.0, c.focus) } else { tab };
    let dot = titles::dot(app, owner, surface);
    let tab = if let Some(device) = surface.device() {
        let source = surface.source();
        let thread = source.as_ref().unwrap_or(owner);
        tab.help(format!("{title}\n{}", device.description(app, thread)))
    } else {
        tab
    };
    let name = text(title.clone())
        .key("title")
        .font(if preview { font::SMALL.italic() } else { font::SMALL })
        .color(ink)
        .truncate()
        .shrink()
        .min_w(0.0);
    let name = if surface.device().is_some() { name } else { name.help_when_truncated(title) };
    let tab = tab_strip::contents(
        tab,
        active,
        mark,
        close_button,
        name,
        dot.map(|color| t3_ui::status_dot(color, 6.0).key("dot")),
    );
    let menu_key = format!("panel-tab-menu-{id}");
    t3_ui::context_menu(app, &menu_key, tab, |menu| tab_menu(app, owner, shown, surface, id, menu))
}

fn rename(app: &mut App, tx: &mut Tx, id: &str) {
    if tx.mods().shift {
        return;
    }
    let Some(owner) = crate::current(app) else { return };
    let Some(surface) = crate::tabs(app, &owner).and_then(|tabs| tabs.surface(id)) else { return };
    let mut edit = rune::TextEdit::new(titles::title(app, &owner, surface));
    edit.set_selection(0, edit.text.len());
    app.get_mut::<Shown>().rename = Some((id.to_owned(), edit));
    tx.scroll_into_view_in(STRIP, tab_key(id));
    tx.focus_when_shown("panel-device-name", true);
}

fn finish_rename(app: &mut App, tx: &mut Tx) {
    let Some((id, edit)) = app.get_mut::<Shown>().rename.take() else { return };
    let Some(owner) = crate::current(app) else { return };
    let title = edit.text.trim();
    update(app, tx, &owner, |tabs| {
        tabs.rename_device(&id, (!title.is_empty()).then(|| title.to_owned()));
    });
}

fn name_field(app: &App, id: &str, edit: &rune::TextEdit) -> El {
    let field = input(edit, t(app, "Rename", &[]), FieldSize::Compact)
        .on_edit_opt(|app: &mut App| app.get_mut::<Shown>().rename.as_mut().map(|(_, edit)| edit))
        .on_submit(finish_rename)
        .on_blur(finish_rename)
        .on_key_preview(|app: &mut App, event: &KeyEvent, _: &mut Tx| {
            if event.key != Key::Escape {
                return false;
            }
            app.get_mut::<Shown>().rename = None;
            true
        })
        .build(&app.kit)
        .key("panel-device-name");
    row().key(tab_key(id)).w(144.0).h(28.0).child(field)
}

fn t_close(app: &App, title: &str) -> String {
    t3_prefs::t!(app, "Close {title}", title = title)
}

fn tab_menu(
    app: &App,
    owner: &ThreadRef,
    shown: &Tabs,
    surface: &Surface,
    id: &str,
    menu: Menu,
) -> Menu {
    let selected = &app.get::<Shown>().selected;
    let picked = selected.len() > 1 && selected.iter().any(|other| other == id);
    let act = |label: String, act: fn(&mut Tabs, &str)| {
        let (owner, id) = (owner.clone(), id.to_owned());
        MenuItem::new(label)
            .on_select(move |app, tx| closing(app, tx, &owner, |tabs| act(tabs, &id)))
    };
    let main_view = surface.child().map(|child| {
        MenuItem::new(t(app, "Open in main view", &[]))
            .on_select(move |app, tx| app.emit(tx, Navigate(Route::Thread(child.clone()))))
    });
    let copy_path = surface.file().map(|path| {
        let path = path.to_owned();
        MenuItem::new(t(app, "Copy path", &[]))
            .on_select(move |_, tx| t3_ui::copy(tx, path.clone()))
    });
    let close_label = if picked { "Close selected tabs" } else { "Close" };
    let close_this = {
        let (owner, id) = (owner.clone(), id.to_owned());
        MenuItem::new(t(app, close_label, &[])).on_select(move |app, tx| {
            if picked { close_picked(app, tx, &owner) } else { close(app, tx, &owner, &id) }
        })
    };
    let last = shown.surfaces.last().is_some_and(|last| last.id() == id);
    menu.maybe(main_view)
        .maybe((*surface == Surface::Device || surface.device().is_some()).then(|| {
            let id = id.to_owned();
            MenuItem::new(t(app, "Rename", &[])).on_select(move |app, tx| rename(app, tx, &id))
        }))
        .maybe(
            (shown.preview.as_deref() == Some(id))
                .then(|| act(t(app, "Keep open", &[]), Tabs::keep)),
        )
        .maybe(copy_path)
        .separator()
        .item(close_this)
        .item(
            act(t(app, "Close others", &[]), Tabs::close_others).disabled(shown.surfaces.len() < 2),
        )
        .item(act(t(app, "Close to the right", &[]), Tabs::close_right_of).disabled(last))
        .item(act(t(app, "Close all", &[]), |tabs, _| tabs.close(|_| true)))
}

fn close(app: &mut App, tx: &mut Tx, owner: &ThreadRef, id: &str) {
    closing(app, tx, owner, |tabs| tabs.close(|other| other == id));
}

/// Closes the tabs picked with shift, or the active one when there are none.
pub fn close_picked(app: &mut App, tx: &mut Tx, owner: &ThreadRef) {
    if crate::tabs(app, owner).is_some_and(|tabs| tabs.open && tabs.active().is_none()) {
        return crate::toggle(app, tx, owner);
    }
    let picked = std::mem::take(&mut app.get_mut::<Shown>().selected);
    closing(app, tx, owner, |tabs| {
        if !tabs.open {
            return;
        }
        let closing =
            if picked.is_empty() { tabs.active.clone().into_iter().collect() } else { picked };
        if !closing.is_empty() {
            tabs.close(|id| closing.iter().any(|other| other == id));
        }
    });
}

fn draggable(app: &App, owner: &ThreadRef, tab: El, id: &str, index: usize, widths: &[f32]) -> El {
    let panel = app.get::<Shown>();
    let tab = tab_strip::position(tab, panel.dragging.as_ref(), id, index, widths);
    let (owner, id, widths) = (owner.clone(), id.to_owned(), widths.to_vec());
    tab.on_drag(move |app: &mut App, pointer: &mut Drag, tx: &mut Tx| {
        let panel = app.get_mut::<Shown>();
        let Some(held) = tab_strip::drag(
            &mut panel.dragging,
            pointer,
            tx,
            panel.strip.offset,
            &id,
            index,
            &widths,
        ) else {
            return;
        };
        let picked = &panel.selected;
        let moving = if picked.contains(&held.id) { picked.clone() } else { vec![held.id] };
        update(app, tx, &owner, |tabs| {
            if let Some(target) = tabs.surfaces.get(held.to).map(Surface::id) {
                tabs.move_to(&moving, &target);
            }
        });
    })
}

/// Whether the store knows the thread's project, which changes and terminals need.
pub fn has_project(app: &App, thread: &ThreadRef) -> bool {
    t3_branch::project_folder(app, thread).is_some()
}
