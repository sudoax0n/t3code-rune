//! Where the panel stands: beside the conversation, over it, or as a sheet in a narrow window.

use std::cell::{Cell, RefCell};

use rune::{Anim, Cx, El, Live, Transition, Tx, col, el, row};
use rune_kit::headless::Dialog;
use t3_core::intent::AttachedFile;
use t3_core::{App, Split, ThreadRef, motion};
use t3_prefs::{client, t, ui_state};
use t3_ui::{SplitAxis, SplitHandle};

use crate::state::{Surface, Tabs};
use crate::{
    SPLIT_WIDTH, Shown, WIDTH, add, current, linked, storage_key, subagents, tabs, thread_pane,
};

pub const DEFAULT_WIDTH: f32 = 540.0;
pub const SPLIT_DEFAULT_WIDTH: f32 = 420.0;
const WIDTH_LIMIT: usize = 256;
const MIN_WIDTH: f32 = 360.0;
/// What each half of a split view keeps beside the panel.
pub const HALF_WIDTH: f32 = 320.0;
/// The most that the gaps around the halves and the panel take.
const GAPS: f32 = 36.0;
/// What the conversation keeps, whatever the panel asks for.
const THREAD_WIDTH: f32 = 360.0;
/// Windows up to this wide have no room for both.
const SHEET_BELOW: f32 = 980.0;

struct Room {
    /// The conversation and the panel together.
    main: f32,
    window: f32,
    /// Another thread has the other half. The panel stands beside both, or over them.
    split: bool,
}

impl Room {
    fn read(app: &App, cx: &Cx<App>) -> Self {
        let window = cx.window_width();
        let main = cx.layout_size("main").map_or(window, |[width, _]| width);
        Self { main, window, split: Split::thread(app).is_some() }
    }

    fn widest(&self) -> f32 {
        (self.window * 0.7).floor().min(self.main - THREAD_WIDTH).max(MIN_WIDTH)
    }

    fn is_sheet(&self, tabs: &Tabs) -> bool {
        if self.split {
            return self.main < 2.0 * HALF_WIDTH + MIN_WIDTH + GAPS;
        }
        self.window <= SHEET_BELOW && !tabs.maximized
    }

    fn sheet_width(&self) -> f32 {
        if self.split {
            DEFAULT_WIDTH.min(self.window * 0.7)
        } else if self.window <= 760.0 {
            (self.window * 0.88).min(384.0)
        } else {
            (self.window * 0.42).clamp(320.0, 448.0)
        }
    }
}

pub fn is_sheet(app: &App, cx: &Cx<App>, tabs: &Tabs) -> bool {
    Room::read(app, cx).is_sheet(tabs)
}

/// How a thread's panel is on screen.
#[derive(Clone, Copy, Default, PartialEq)]
enum Form {
    #[default]
    Closed,
    Docked,
    /// Beside a split view.
    Card,
    Sheet,
}

/// The widths on screen. `Live` rather than `El::animated_width`, which forgets where it was going
/// when a second commit follows before the next frame, as an `on_mount` in the panel makes happen.
pub struct Widths {
    panel: Live<f32>,
    maximized: Cell<bool>,
    /// Whose panel was on screen last.
    owner: RefCell<String>,
    /// The next panel to show slides in. One that was open already when its thread came does not,
    /// however many times it is built before it is on screen.
    slides: Cell<bool>,
    form: Cell<Form>,
    /// The panel was last a card, and has its place beside one conversation now.
    leaves_card: Cell<bool>,
}

impl Default for Widths {
    fn default() -> Self {
        Self {
            panel: Live::new(DEFAULT_WIDTH),
            maximized: Cell::new(false),
            owner: RefCell::default(),
            slides: Cell::new(false),
            form: Cell::default(),
            leaves_card: Cell::new(false),
        }
    }
}

impl Widths {
    pub fn is_sheet(&self) -> bool {
        self.form.get() == Form::Sheet
    }

    /// Whether another thread's panel, or none, was here before.
    fn changes_owner(&self, owner: &str) -> bool {
        self.owner.replace(owner.to_owned()) != owner
    }

    /// Only a panel that was closed slides in. One that takes another form is there already.
    fn takes(&self, form: Form, opened: bool) {
        let before = self.form.replace(form);
        // Kept until the next change, as this can be built again before it is on screen.
        if opened || before != form {
            self.leaves_card.set(!opened && (before, form) == (Form::Card, Form::Docked));
        }
        if form == Form::Closed {
            self.slides.set(true);
        } else if opened || (before != form && before != Form::Closed) {
            self.slides.set(false);
        }
    }

    /// In from the right edge and out to it, solid all the way as the conversation is under it.
    fn sliding(&self, panel: El, width: f32) -> El {
        let slide = Transition::offset(width, 0.0).fade_last(0.01).springs(motion::PANEL);
        let panel = panel.transition(slide);
        if self.slides.get() { panel } else { panel.mount_whole() }
    }

    /// Maximising moves; following the pointer or the window does not, nor does the panel of a
    /// thread that was just `opened`.
    fn aim(&self, panel: f32, maximized: bool, opened: bool) {
        let toggled = self.maximized.replace(maximized) != maximized;
        if self.panel.get() == panel {
            return;
        }
        if toggled && !opened {
            self.panel.set(panel);
        } else {
            self.panel.snap(panel);
        }
    }
}

/// Fills `Slot::RightPanel`. What it returns only holds the panel's place in the row; the panel
/// itself hangs from its right edge, so it can cover the conversation without squeezing it.
pub fn docked(app: &App, cx: &mut Cx<App>) -> El {
    let widths = &app.get::<Shown>().widths;
    let Some(thread) = current(app) else {
        widths.changes_owner("");
        return el();
    };
    let owner = storage_key(&thread);
    let opened = widths.changes_owner(&owner);
    let room = Room::read(app, cx);
    app.get::<Shown>().sheet_layout.set(room.is_sheet(&Tabs::default()));
    let open = tabs(app, &thread).filter(|tabs| tabs.open);
    let form = match open {
        None => Form::Closed,
        Some(tabs) if room.is_sheet(tabs) => Form::Sheet,
        Some(_) if room.split => Form::Card,
        Some(_) => Form::Docked,
    };
    widths.takes(form, opened);
    // Beside a split view it is a card of its own, see [`drawer`].
    let shown = open.filter(|_| form == Form::Docked);
    // One per thread, so going to another thread shows its panel as it was left. It takes its
    // whole width at once and only the panel slides: a width that moved would wrap the
    // conversation's text again on every frame.
    let place = el()
        .key(format!("right-panel-{owner}"))
        .child(crate::proactive::watch(app, &thread, room.window > SHEET_BELOW))
        .h_full()
        .frame_motion(Anim::INSTANT)
        .transition(Transition::none());
    // At the right edge whether the panel is open or not. One that closes stays where it was from
    // here as it slides out, and `place` has moved by then.
    let anchor = el()
        .key("right-panel-anchor")
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .w(0.0)
        .frame_motion(Anim::INSTANT);
    let Some(shown) = shown else {
        let anchor =
            if form == Form::Closed { anchor } else { anchor.child_exit(Transition::none()) };
        return place.w(0.0).child(anchor);
    };
    let widest = room.widest();
    let key = width_key(app, &thread, WIDTH);
    let width = panel_width(app, &key, DEFAULT_WIDTH).clamp(MIN_WIDTH, widest);
    let across = if shown.maximized { room.main } else { width };
    widths.aim(across, shown.maximized, opened);
    let edge = (!shown.maximized).then(|| {
        SplitHandle::new("right-panel-edge", SplitAxis::Horizontal, width, MIN_WIDTH..=widest)
            .resizes_next()
            .reset(DEFAULT_WIDTH.min(widest))
            .on_resize(move |app, width, done, _| resize(app, &key, width, done))
            .build(app)
    });
    let panel = row()
        .key("right-panel")
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .live_width(widths.panel.smooth(motion::LAYOUT))
        .fill(app.colors.canvas)
        .hit()
        .children(edge)
        .child(contents(app, cx, &thread, shown));
    place.w(width).child(anchor.child(widths.sliding(panel, across)))
}

/// The panel beside a split view.
pub struct Drawer {
    pub width: f32,
    /// Over both halves.
    pub maximized: bool,
    /// Between the halves and the panel.
    pub edge: El,
    pub view: El,
}

/// How wide the panel is beside a split view that shares `room` with it, or none when it is closed
/// or a sheet.
pub fn drawer_width(app: &App, cx: &Cx<App>, room: f32) -> Option<f32> {
    let thread = current(app)?;
    let place = Room::read(app, cx);
    let shown = tabs(app, &thread).filter(|tabs| tabs.open)?;
    let widest = (room - 2.0 * HALF_WIDTH).max(MIN_WIDTH);
    (place.split && !place.is_sheet(shown)).then(|| {
        panel_width(app, &width_key(app, &thread, SPLIT_WIDTH), SPLIT_DEFAULT_WIDTH)
            .clamp(MIN_WIDTH, widest)
            .round()
    })
}

/// Whether the panel went from a card to its place beside one conversation. The card has to go at
/// once then.
pub fn leaves_card(app: &App) -> bool {
    app.get::<Shown>().widths.leaves_card.get()
}

/// The panel as a card beside both halves of a split view, which stay in use. `gap` is the space
/// before it, where it is dragged wider.
pub fn drawer(app: &App, cx: &mut Cx<App>, room: f32, gap: f32) -> Option<Drawer> {
    let width = drawer_width(app, cx, room)?;
    let thread = current(app)?;
    let shown = tabs(app, &thread)?;
    let widest = (room - 2.0 * HALF_WIDTH).max(MIN_WIDTH);
    let key = width_key(app, &thread, SPLIT_WIDTH);
    let edge =
        SplitHandle::new("right-panel-edge", SplitAxis::Horizontal, width, MIN_WIDTH..=widest)
            .resizes_next()
            .reset(SPLIT_DEFAULT_WIDTH.min(widest))
            .gap(gap)
            .on_resize(move |app, width, done, _| resize(app, &key, width, done))
            .build(app);
    let across = if shown.maximized { room + gap } else { width };
    let view = row()
        .key("right-panel")
        .fill(app.colors.canvas)
        .hit()
        .child(contents(app, cx, &thread, shown));
    let view = app.get::<Shown>().widths.sliding(view, across + gap);
    Some(Drawer { width, maximized: shown.maximized, edge, view })
}

fn width_key(app: &App, thread: &ThreadRef, base: &str) -> String {
    if client::settings(app).shared_panel_width {
        base.to_owned()
    } else {
        format!("{base}.{}", storage_key(thread))
    }
}

fn panel_width(app: &App, key: &str, default: f32) -> f32 {
    if let Some((dragging, width)) = &app.get::<Shown>().resizing
        && dragging == key
    {
        return *width;
    }
    ui_state::get(app, key).unwrap_or(default)
}

// Only the final width goes to disk, under the key that owned the handle.
fn resize(app: &mut App, key: &str, width: f32, done: bool) {
    if done {
        app.get_mut::<Shown>().resizing = None;
        ui_state::set(app, key, &width);
        // Keep the most recently resized threads per layout, including offline machines.
        for base in [WIDTH, SPLIT_WIDTH] {
            let Some(owner) = key.strip_prefix(base).and_then(|s| s.strip_prefix('.')) else {
                continue;
            };
            let saved = format!("{base}History");
            let mut recent: Vec<String> = ui_state::get(app, &saved).unwrap_or_default();
            recent.retain(|other| other != owner);
            recent.insert(0, owner.to_owned());
            for old in recent.iter().skip(WIDTH_LIMIT) {
                ui_state::remove(app, &format!("{base}.{old}"));
            }
            recent.truncate(WIDTH_LIMIT);
            ui_state::set(app, &saved, &recent);
        }
    } else {
        app.get_mut::<Shown>().resizing = Some((key.to_owned(), width));
    }
}

/// The overlay for narrow windows. Menus stay above it, as they are in the window's popup layer.
pub fn sheet(app: &App, cx: &mut Cx<App>) -> El {
    let layer = || el().absolute(0.0, 0.0).w_full().h_full().key("right-panel-sheet");
    let Some(thread) = current(app) else { return layer().inert() };
    let room = Room::read(app, cx);
    let Some(shown) = tabs(app, &thread).filter(|tabs| tabs.open && room.is_sheet(tabs)) else {
        return layer().inert();
    };
    let panel = row()
        .w(room.sheet_width())
        .h_full()
        .fill(app.colors.canvas)
        .child(el().w(1.0).h_full().fill(app.colors.hairline))
        .child(contents(app, cx, &thread, shown));
    let scrim = el().fill(app.kit.c.scrim).transition(Transition::opacity().springs(motion::PANEL));
    let mut layers = Vec::new();
    Dialog::new("right-panel-dialog")
        .open(true)
        .label(t(app, "Right panel", &[]))
        .click_outside(true)
        .scrim(scrim)
        .layer_box(row().justify_end().transition(motion::panel()))
        .content(panel)
        .on_close_tx(move |app: &mut App, tx: &mut Tx| {
            crate::update(app, tx, &thread, Tabs::hide);
        })
        .build(&mut layers);
    layer().children(layers)
}

fn contents(app: &App, cx: &mut Cx<App>, thread: &ThreadRef, shown: &Tabs) -> El {
    let bar = crate::tabs::bar(app, cx, thread, shown);
    let body = match shown.active() {
        // Keyed by thread too: the same kind of tab in two threads is not the same tab. Files
        // share a key, so the tree beside them holds still from one to the next.
        Some(surface) => {
            let tab = if surface.file().is_some() { "file".into() } else { surface.id() };
            col()
                .key(format!("panel-body-{}-{tab}", storage_key(thread)))
                .child(body(app, cx, thread, surface))
        }
        None => col().key("panel-launcher").child(add::launcher(app, thread)),
    };
    col()
        .key(t3_prefs::keys::RIGHT_PANEL)
        .role("complementary")
        .focusable(true)
        .on_focus_within_change(|app: &mut App, focused, _| {
            app.get_mut::<Shown>().focused = focused;
        })
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(bar)
        .child(
            el().w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(body.w_full().h_full().transition(Transition::none())),
        )
}

fn body(app: &App, cx: &mut Cx<App>, thread: &ThreadRef, surface: &Surface) -> El {
    match surface {
        Surface::FromChat { surface: inner, .. } => {
            let source = surface.source().unwrap();
            let content = body(app, cx, &source, inner);
            if !matches!(**inner, Surface::Diff) {
                return content;
            }
            let closed = source.clone();
            col()
                .w_full()
                .h_full()
                .on_mount(move |app: &mut App, _: &mut Tx| t3_store::open_thread(app, &source))
                .on_unmount(move |app: &mut App, _: &mut Tx| t3_store::close_thread(app, &closed))
                .child(content)
        }
        Surface::Diff => t3_diff::panel(app, cx, thread),
        Surface::Files => t3_files::panel(app, cx, thread),
        Surface::File { path } => t3_file_preview::panel(app, cx, thread, path),
        Surface::Attachment { id, name, mime_type, size } => {
            let (id, name, mime_type) = (id.as_str().into(), name.clone(), mime_type.clone());
            let file = AttachedFile { id, name, mime_type, size: *size };
            t3_file_preview::attachment(app, cx, thread, file)
        }
        Surface::Browser => t3_preview::panel(app, cx, thread),
        Surface::Device => t3_device::panel(app, cx, thread, None),
        Surface::DeviceTab { target, .. } => t3_device::panel(app, cx, thread, Some(&target.key)),
        Surface::Terminal => t3_terminal::panel(app, cx, thread),
        Surface::WorkflowRun { environment, run } => t3_workflows::panel(app, cx, environment, run),
        Surface::LinkedItems => linked::panel(app, thread),
        Surface::Subagents => subagents::panel(app, cx, thread),
        Surface::Thread { environment, thread: child } => {
            let child = ThreadRef {
                environment: environment.as_str().into(),
                thread: child.as_str().into(),
            };
            thread_pane::pane(app, cx, thread, &child)
        }
        Surface::PullRequest { environment, url } => {
            t3_pr_detail::panel(app, cx, &environment.as_str().into(), url)
        }
        Surface::Issue { environment, url } => {
            t3_issues::panel(app, cx, &environment.as_str().into(), url)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_sizes_survive_restart_without_accumulating_old_threads() {
        let dir = std::env::temp_dir().join(format!("width-{}", t3_store::new_id()));
        let mut app = App::default();
        t3_prefs::register_in(&mut app, &dir);
        app.insert_per_window::<Shown>();
        ui_state::set(&mut app, WIDTH, &705.0);
        ui_state::set(&mut app, SPLIT_WIDTH, &480.0);
        let key = |i: usize| format!("{WIDTH}.local:{i}");
        for i in 0..WIDTH_LIMIT {
            resize(&mut app, &key(i), 510.0, true);
        }
        resize(&mut app, &key(0), 410.0, true);
        resize(&mut app, &key(WIDTH_LIMIT), 610.0, true);
        t3_prefs::flush(&app);
        drop(app);

        let mut app = App::default();
        t3_prefs::register_in(&mut app, &dir);
        app.insert_per_window::<Shown>();
        assert_eq!(panel_width(&app, &key(1), DEFAULT_WIDTH), DEFAULT_WIDTH);
        assert_eq!(panel_width(&app, &key(0), DEFAULT_WIDTH), 410.0);
        assert_eq!(panel_width(&app, WIDTH, DEFAULT_WIDTH), 705.0);
        assert_eq!(panel_width(&app, SPLIT_WIDTH, SPLIT_DEFAULT_WIDTH), 480.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sharing_keeps_private_widths_for_each_thread_and_layout() {
        let dir = std::env::temp_dir().join(format!("width-{}", t3_store::new_id()));
        let mut app = App::default();
        t3_prefs::register_in(&mut app, &dir);
        app.insert_per_window::<Shown>();
        let first = ThreadRef { environment: "local".into(), thread: "one".into() };
        let second = ThreadRef { thread: "two".into(), ..first.clone() };
        let remote = ThreadRef { environment: "remote".into(), ..first.clone() };
        let width = |app: &App, thread: &ThreadRef| {
            panel_width(app, &width_key(app, thread, WIDTH), DEFAULT_WIDTH)
        };
        let key = width_key(&app, &first, WIDTH);
        resize(&mut app, &key, 620.0, false);
        assert_eq!(width(&app, &first), 620.0);
        assert_eq!(width(&app, &second), DEFAULT_WIDTH);
        resize(&mut app, &key, 635.0, true);
        assert_eq!(width(&app, &remote), DEFAULT_WIDTH);
        let split = width_key(&app, &first, SPLIT_WIDTH);
        resize(&mut app, &split, 410.0, true);

        let tx = &mut Tx::default();
        client::update(&mut app, tx, |s| s.shared_panel_width = true);
        let shared = width_key(&app, &second, WIDTH);
        resize(&mut app, &shared, 570.0, true);
        assert_eq!(width(&app, &first), 570.0);
        assert_eq!(width(&app, &remote), 570.0);
        client::update(&mut app, tx, |s| s.shared_panel_width = false);
        assert_eq!(width(&app, &first), 635.0);
        assert_eq!(width(&app, &second), DEFAULT_WIDTH);
        assert_eq!(panel_width(&app, &split, SPLIT_DEFAULT_WIDTH), 410.0);
        t3_prefs::flush(&app);
        let _ = std::fs::remove_dir_all(dir);
    }
}
