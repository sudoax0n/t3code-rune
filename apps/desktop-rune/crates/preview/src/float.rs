//! A page or device over the chat while the panel does not show it. Follows
//! `apps/web/src/components/preview/ThreadPreviewMiniPlayer.tsx` and `agentOpenedPreviews.ts`.

use rune::{Color, Cursor, Cx, Drag, El, Phase, Tx, col, el, row};
use t3_core::intent::{OpenPanel, Panel};
use t3_core::{App, ThreadRef, motion};
use t3_device::DeviceKey;
use t3_prefs::{client, t};
use t3_ui::{Button, ButtonKind, ButtonSize, Icon, icon};

use crate::float_layout::{Edge, Frame, Source, moved, place, resized};
use crate::sessions::{Nav, Session, TabId};
use crate::state::{self, Browser, browser, browser_mut};
use crate::stream::Size;
use crate::{pages, toolbar, web_tabs};

const LAYER: &str = "browser-float-layer";
const RADIUS: f32 = 12.0;
/// What a page that fills the panel gets before there was one.
pub const USUAL_ROOM: [f32; 2] = [1280.0, 800.0];

/// An agent or another client wants a page seen. The right panel answers: it shows the tab, or
/// lets it [`float`].
pub struct Revealed {
    pub thread: ThreadRef,
    pub tab: TabId,
    /// Asked for in so many words, whatever the setting says.
    pub force: bool,
}

/// The person wants the page of this thread's panel over the chat, and the panel closed.
pub struct FloatRequested(pub ThreadRef);

pub struct DockDevice {
    pub host: ThreadRef,
    pub thread: ThreadRef,
    pub target: t3_device::Target,
}

pub struct Float {
    /// Whose tab it is: the chat's own thread, or a side chat in its panel.
    pub thread: ThreadRef,
    content: Content,
    /// As the person left them. A small chat shows less without changing it.
    position: Option<[f32; 2]>,
    width: Option<f32>,
    /// The frame that the drag under way began with.
    grip: Option<Frame>,
}

enum Content {
    Page { tab: TabId, known: bool, opener: Option<TabId> },
    Device(DeviceKey),
}

impl Float {
    pub fn page(&self) -> Option<&TabId> {
        match &self.content {
            Content::Page { tab, .. } => Some(tab),
            Content::Device(_) => None,
        }
    }
}

/// Shows a tab of `thread` over the chat of `host`, where the one before it was.
pub fn float(app: &mut App, tx: &mut Tx, host: &ThreadRef, thread: &ThreadRef, tab: &str) {
    let page = Content::Page { tab: tab.into(), known: false, opener: None };
    replace(app, host, thread, page);
    state::sync(app, tx);
}

pub fn float_device(app: &mut App, tx: &mut Tx, host: &ThreadRef, thread: &ThreadRef) {
    if let Some(key) = t3_device::active_key(app, thread) {
        replace(app, host, thread, Content::Device(key));
        t3_device::set_floating(app, thread, true);
        tx.animated();
    }
}

fn replace(app: &mut App, host: &ThreadRef, thread: &ThreadRef, content: Content) {
    let before = browser_mut(app).floats.remove(host);
    let mut next =
        Float { thread: thread.clone(), content, position: None, width: None, grip: None };
    if let Some(old) = before {
        next.position = old.position;
        if old.page().is_some() == next.page().is_some() {
            next.width = old.width;
        }
        if old.page().is_none() && (old.thread != *thread || next.page().is_some()) {
            t3_device::set_floating(app, &old.thread, false);
        }
    }
    browser_mut(app).floats.insert(host.clone(), next);
}

/// Stop showing a device when it returns to its panel, or its session ends.
pub fn hide_device(app: &mut App, tx: &mut Tx, thread: &ThreadRef, key: Option<&DeviceKey>) {
    let host = browser(app).floats.iter().find_map(|(host, float)| {
        let Content::Device(device) = &float.content else { return None };
        (float.thread == *thread && key.is_none_or(|k| k == device)).then(|| host.clone())
    });
    if let Some(host) = host {
        close(app, tx, &host);
    }
}

/// Shows the page of the panel's tab over the chat of `host`, if it has one.
pub fn float_current(app: &mut App, tx: &mut Tx, host: &ThreadRef, thread: &ThreadRef) {
    let shown = browser(app).threads.get(thread).filter(|entry| !entry.blank);
    let tab = shown.and_then(|entry| entry.tabs.active()).filter(|tab| tab.nav_status != Nav::Idle);
    if let Some(tab) = tab.map(|tab| tab.tab_id.clone()) {
        float(app, tx, host, thread, &tab);
    }
}

/// The panel of `host` closed on the browser of `thread`.
pub fn panel_closed(app: &mut App, tx: &mut Tx, host: &ThreadRef, thread: &ThreadRef) {
    if client::settings(app).browser_auto_show_floating_preview {
        float_current(app, tx, host, thread);
    }
}

/// Tells of the tabs an agent wants seen, unless the setting says to leave them in the panel.
pub fn reveal(app: &mut App, tx: &mut Tx, thread: &ThreadRef, tabs: Vec<(TabId, bool)>) {
    let shows = client::settings(app).browser_auto_show_floating_preview;
    for (tab, force) in tabs.into_iter().filter(|(_, force)| shows || *force) {
        app.emit(tx, Revealed { thread: thread.clone(), tab, force });
    }
}

/// A page that opened another gives way to it, and has its place back once that one closes. A
/// closed page nothing else opened ends its float.
pub fn settle(browser: &mut Browser) {
    let Browser { threads, floats, .. } = browser;
    floats.retain(|_, float| {
        let Content::Page { tab, known, opener } = &mut float.content else { return true };
        let Some(tabs) = threads.get(&float.thread).map(|entry| &entry.tabs) else { return true };
        let find = |tab: &TabId| tabs.visible().find(|session| session.tab_id == *tab);
        let popup = tabs.active().filter(|child| child.opener_tab_id.as_ref() == Some(tab));
        let gone = *known && find(tab).is_none();
        let parent = opener.as_ref().filter(|_| gone).and_then(find);
        let Some(shown) = popup.or(parent).or_else(|| find(tab)) else {
            // One not listed yet is still to come.
            return !*known;
        };
        *tab = shown.tab_id.clone();
        (*known, *opener) = (true, shown.opener_tab_id.clone());
        true
    });
}

fn close(app: &mut App, tx: &mut Tx, host: &ThreadRef) {
    if let Some(Float { thread, content: Content::Device(_), .. }) =
        browser_mut(app).floats.remove(host)
    {
        t3_device::set_floating(app, &thread, false);
    }
    tx.animated();
}

/// Gives the page or device back to the panel, which opens for it.
pub fn dock(app: &mut App, tx: &mut Tx, host: &ThreadRef) {
    let Some(Float { thread, content, .. }) = browser_mut(app).floats.remove(host) else { return };
    let panel = match content {
        Content::Page { tab, .. } => {
            state::select_tab(app, tx, &thread, &tab);
            Panel::Browser { url: None }
        }
        Content::Device(key) => {
            t3_device::set_floating(app, &thread, false);
            if let Some(target) = t3_device::Target::find(app, &thread, &key) {
                app.emit(tx, DockDevice { host: host.clone(), thread, target });
            }
            return;
        }
    };
    app.emit(tx, OpenPanel { thread, panel });
}

/// Draws the page or device that floats over the chat of `host`. Fills the room it may move in.
pub fn view(app: &App, cx: &mut Cx<App>, host: &ThreadRef) -> El {
    let layer = el().key(LAYER).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    let Some(float) = browser(app).floats.get(host) else { return layer };
    let thread = &float.thread;
    if let Content::Device(key) = &float.content {
        let Some(room) = cx.layout_size(LAYER) else { return layer };
        let Some((body, aspect)) = t3_device::floating(app, cx, thread, key) else { return layer };
        let source = Source { width: aspect, height: 1.0, bar: 0.0 };
        let frame = place(float.width, float.position, source, room, &hanging(cx));
        return layer.child(player(app, host, body, frame, source, room, true));
    }
    let (shown, hidden, source) = (host.clone(), host.clone(), thread.clone());
    let mut holder = el()
        .key(format!("browser-float-{}-{}-{}", host.environment, host.thread, thread.thread))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .on_mount(move |app: &mut App, tx: &mut Tx| state::show_floating(app, tx, &shown))
        .on_unmount(move |app: &mut App, tx: &mut Tx| {
            state::hide_floating(app, tx, &hidden, &source);
        });
    if browser(app).over.as_ref() == Some(host)
        && let Some(tab) = browser(app).tab()
        && let Some(room) = cx.layout_size(LAYER)
    {
        let bar = pages::control_bar(app);
        let size = page_size(app, tab);
        let bar_height = if bar.is_some() { pages::CONTROL_BAR } else { 0.0 };
        let source = Source { width: size.width, height: size.height, bar: bar_height };
        let frame = place(float.width, float.position, source, room, &hanging(cx));
        let body = col().w_full().h_full().child(pages::body(app, &float.thread)).children(bar);
        holder = holder.child(player(app, host, body, frame, source, room, false));
    }
    layer.child(holder)
}

fn page_size(app: &App, tab: &Session) -> Size {
    let streamed = || browser(app).live.as_ref().and_then(|live| live.viewport);
    let size = if tab.is_own() { web_tabs::page_size(app) } else { streamed() };
    size.unwrap_or_else(|| {
        let [width, height] =
            toolbar::size(&tab.viewport).map_or(USUAL_ROOM, |size| size.map(|side| side as f32));
        Size { width, height }
    })
}

/// What the window draws over the top of the chat.
fn hanging(cx: &Cx<App>) -> Vec<Frame> {
    let read = |key: &str| cx.window_layout_with(key, |rect| rect.map(f32::round));
    let Some([left, top, ..]) = read(LAYER) else { return Vec::new() };
    ["thread-details-card", "thread-find-place"]
        .into_iter()
        .filter_map(read)
        .map(|[x, y, width, height]| Frame { x: x - left, y: y - top, width, height })
        .collect()
}

fn player(
    app: &App,
    host: &ThreadRef,
    body: El,
    frame: Frame,
    source: Source,
    room: [f32; 2],
    device: bool,
) -> El {
    let c = &app.colors;
    // A page in a web view gets the pointer wherever nothing is drawn over it.
    let own = !device && browser(app).tab().is_some_and(Session::is_own);
    let film = if own { c.canvas.alpha(0.01) } else { Color::TRANSPARENT };
    let page = col().w_full().h_full().clip_rounded(RADIUS).fill(c.canvas).child(body);
    let edges = EDGES.iter().map(|(edge, cursor)| {
        let host = host.clone();
        handle(*edge, frame).fill(film).cursor(*cursor).on_drag(
            move |app: &mut App, drag: &mut Drag, tx: &mut Tx| {
                pull(app, tx, &host, frame, drag, |float, start| {
                    let next = resized(start, *edge, [drag.dx, drag.dy], source, room);
                    (float.position, float.width) = (Some([next.x, next.y]), Some(next.width));
                });
            },
        )
    });
    let frame_el = el()
        .key("browser-float")
        .absolute(frame.x, frame.y)
        .size(frame.width, frame.height)
        .hit()
        .role("region")
        .label(t(
            app,
            if device { "Floating device preview" } else { "Floating browser preview" },
            &[],
        ))
        .transition(motion::popup(1.0, 0.0));
    // Drawn again on top, as the page covers it in the corners.
    let border = el()
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .radius(RADIUS)
        .border(1.0, c.overlay_border);
    t3_ui::surface(app, frame_el, RADIUS).child(page).child(border).children(edges).child(
        controls(app, host, frame, room, !device && browser(app).recording.is_some()).fill(film),
    )
}

fn pull(
    app: &mut App,
    tx: &mut Tx,
    host: &ThreadRef,
    shown: Frame,
    drag: &Drag,
    change: impl FnOnce(&mut Float, Frame),
) {
    let Some(float) = browser_mut(app).floats.get_mut(host) else { return };
    match drag.phase {
        Phase::Down => float.grip = Some(shown),
        Phase::Move => match float.grip {
            Some(start) => change(float, start),
            None => tx.live_only(),
        },
        Phase::Up => float.grip = None,
    }
}

const EDGES: [(Edge, Cursor); 8] = [
    ([0.0, -1.0], Cursor::ResizeNs),
    ([0.0, 1.0], Cursor::ResizeNs),
    ([-1.0, 0.0], Cursor::ResizeEw),
    ([1.0, 0.0], Cursor::ResizeEw),
    ([-1.0, -1.0], Cursor::ResizeNwse),
    ([1.0, 1.0], Cursor::ResizeNwse),
    ([1.0, -1.0], Cursor::ResizeNesw),
    ([-1.0, 1.0], Cursor::ResizeNesw),
];

/// Lies over the border, half of it outside.
fn handle([across, down]: Edge, frame: Frame) -> El {
    let corner = across != 0.0 && down != 0.0;
    let (reach, thick) = if corner { (8.0, 16.0) } else { (4.0, 8.0) };
    let along = |pull: f32, side: f32| match pull {
        -1.0 => (-reach, thick),
        1.0 => (side - reach, thick),
        _ => (0.0, side),
    };
    let ((x, width), (y, height)) = (along(across, frame.width), along(down, frame.height));
    el().key(format!("browser-float-edge-{across}-{down}")).absolute(x, y).size(width, height)
}

/// A dot in the corner to drag by. The pointer over it brings the buttons, and a grip in its place.
fn controls(app: &App, host: &ThreadRef, frame: Frame, room: [f32; 2], recording: bool) -> El {
    let c = &app.colors;
    let button =
        |icon, label: &str, tip: &str, key: &str, act: fn(&mut App, &mut Tx, &ThreadRef)| {
            let host = host.clone();
            Button::icon(icon, t(app, label, &[]))
                .key(key)
                .kind(ButtonKind::Ghost)
                .size(ButtonSize::Xs)
                .tooltip(t(app, tip, &[]))
                .on_press(move |app, tx| act(app, tx, &host))
                .build(app)
        };
    let dot = el()
        .key("dot")
        .pin(None, Some(4.0), Some(4.0), None)
        .size(8.0, 8.0)
        .radius(4.0)
        .fill(if recording { c.error } else { c.text.alpha(0.25) })
        .border(1.0, c.canvas.alpha(0.7))
        .group_opacity(1.0, 0.0);
    let panel = "Open preview in right panel";
    let shut = "Close floating preview";
    let (pop, tip) = if crate::picture::showing(app) {
        ("Close popped-out preview", "Close separate window")
    } else {
        ("Pop preview into separate window", "Pop into separate window")
    };
    let buttons = row().key("buttons").h(32.0).padding(3.0).gap(2.0).items_center();
    let buttons = t3_ui::surface(app, buttons, 8.0)
        .group_opacity(0.0, 1.0)
        .child(button(Icon::PanelRight, panel, "Open in right panel", "browser-float-dock", dock))
        .child(button(Icon::SquareArrowOutUpRight, pop, tip, "browser-float-pop", |app, tx, _| {
            crate::picture::toggle(app, tx)
        }))
        .child(button(Icon::X, shut, shut, "browser-float-close", close))
        .child(icon(Icon::GripVertical, 14.0).color(c.text_muted));
    let host = host.clone();
    row()
        .key("browser-float-handle")
        .pin(None, Some(8.0), Some(8.0), None)
        .hover_group()
        .cursor(Cursor::Grab)
        .on_drag(move |app: &mut App, drag: &mut Drag, tx: &mut Tx| {
            pull(app, tx, &host, frame, drag, |float, start| {
                float.position = Some(moved(start, [drag.dx, drag.dy], room));
            });
        })
        .child(buttons)
        .child(dot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_popup_takes_the_place_of_its_page_and_gives_it_back() {
        let mut browser = Browser::default();
        let thread = |id: &str| ThreadRef { environment: "local".into(), thread: id.into() };
        let tab = |id: &str, opener: Option<&str>| Session {
            tab_id: id.into(),
            opener_tab_id: opener.map(Into::into),
            ..Session::default()
        };
        let float = |tab: &str| Float {
            thread: thread("side"),
            content: Content::Page { tab: tab.into(), known: false, opener: None },
            position: None,
            width: None,
            grip: None,
        };
        browser.floats.insert(thread("main"), float("page"));
        let shown = |browser: &mut Browser| {
            settle(browser);
            browser.floats.get(&thread("main")).and_then(Float::page).map(ToString::to_string)
        };
        browser.threads.entry(thread("side")).or_default();
        assert_eq!(shown(&mut browser).as_deref(), Some("page"), "it is still to come");
        let tabs = |browser: &mut Browser, change: fn(&mut crate::sessions::Tabs)| {
            change(&mut browser.threads.get_mut(&thread("side")).unwrap().tabs);
        };
        let open = |browser: &mut Browser, session: Session| {
            browser.threads.get_mut(&thread("side")).unwrap().tabs.open_own(session);
        };
        open(&mut browser, tab("page", None));
        assert_eq!(shown(&mut browser).as_deref(), Some("page"));
        open(&mut browser, tab("other", None));
        assert_eq!(shown(&mut browser).as_deref(), Some("page"));
        open(&mut browser, tab("popup", Some("page")));
        assert_eq!(shown(&mut browser).as_deref(), Some("popup"));
        tabs(&mut browser, |tabs| tabs.remove(&"popup".into()));
        assert_eq!(shown(&mut browser).as_deref(), Some("page"));
        tabs(&mut browser, |tabs| tabs.remove(&"page".into()));
        assert_eq!(shown(&mut browser), None);
    }
}
