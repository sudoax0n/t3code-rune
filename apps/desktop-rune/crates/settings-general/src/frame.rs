//! The page heading, the scroller and the navigation beside it.

use rune::{Cx, El, Key, KeyEvent, ScrollPos, ScrollSpec, TextEdit, Tx, col, row, text};
use t3_core::intent::Navigate;
use t3_core::{App, Route};
use t3_prefs::t;
use t3_ui::{Button, ButtonKind, ButtonSize, Icon, font, scroll_bar};

use crate::{Settings, jump, nav, notice, pages, scope_menus, sections};

pub const FRAME: &str = "settings-frame";
pub const CONTENT: &str = "settings-content";
/// Below this the navigation shrinks to icons.
const RAIL_BELOW: f32 = 768.0;
pub const HEADER: f32 = 56.0;
const PAGE_WIDTH: f32 = 760.0;
const GUTTER: f32 = 24.0;

pub fn scroller_key(section: &str) -> String {
    format!("settings-scroll-{section}")
}

/// Runs when settings open, change page or close.
pub fn arrive(app: &mut App, tx: &mut Tx, route: Option<&Route>) {
    let settings = app.get_mut::<Settings>();
    let Some(Route::Settings(section)) = route else {
        settings.jump = None;
        settings.mark = None;
        settings.search_open = false;
        settings.query = TextEdit::default();
        return;
    };
    let section = sections::find(section).map_or(*section, |section| section.id);
    settings.search_open = false;
    settings.mark = None;
    if settings.jump.is_some_and(|jump| jump.entry.section != section) {
        settings.jump = None;
    }
    if settings.jump.is_none() {
        let offset = settings.offsets.get(section).copied().unwrap_or_default();
        tx.scroll_to_instant(scroller_key(section), 0.0, offset);
    }
    if !tx.focus_within(FRAME) {
        tx.focus_when_shown(FRAME, false);
    }
    // The list has to be on screen before it can scroll.
    tx.after_presented(move |_: &mut App, _, tx| nav::reveal(tx, section));
}

/// Navigation and search around a settings page.
pub fn frame(app: &App, cx: &mut Cx<App>, section: &'static str, content: El) -> El {
    let narrow = cx
        .layout_with(FRAME, |[_, _, width, _]: [f32; 4]| width > 0.0 && width < RAIL_BELOW)
        .unwrap_or(cx.window_width() < RAIL_BELOW);
    let section = sections::find(section).map_or(section, |section| section.id);
    let page = col()
        .key("settings-main")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(header(app, section, cx.window_width() < 480.0))
        .child(page(app, section, content));
    let body =
        row().w_full().grow(1.0).min_h(0.0).child(nav::view(app, section, narrow)).child(page);
    let frame = col()
        .key(FRAME)
        .w_full()
        .h_full()
        .focusable(true)
        .focus_ring(0.0, 0.0, app.colors.focus)
        .role("group")
        .label(t(app, "Settings", &[]))
        .on_key(on_key)
        .child(body);
    if narrow && app.get::<Settings>().search_open {
        return frame.child(nav::overlay(app, section));
    }
    frame
}

fn on_key(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    if page_keys(app, event, tx) {
        return true;
    }
    let slash = matches!(&event.key, Key::Text(typed) if typed == "/") && !tx.text_focused();
    if !slash && !(event.is_command('f') && !event.mods.shift) {
        return false;
    }
    nav::focus_search(app, tx);
    true
}

/// Settings open with focus on the frame, outside the page. The page keys would then move the list
/// of pages, the first thing that scrolls.
fn page_keys(app: &App, event: &KeyEvent, tx: &mut Tx) -> bool {
    let mods = event.mods;
    let plain = !(mods.cmd || mods.ctrl || mods.alt || mods.shift || mods.logo);
    let elsewhere = tx.text_focused() || tx.focus_within(nav::NAV) || tx.focus_within(CONTENT);
    let Some(Route::Settings(section)) = app.modal else { return false };
    if !plain || elsewhere {
        return false;
    }
    let page = scroller_key(sections::find(section).map_or(section, |section| section.id));
    match event.key {
        Key::PageUp => tx.scroll_page(page, -1),
        Key::PageDown => tx.scroll_page(page, 1),
        Key::Home => tx.scroll_to_instant(page, 0.0, 0.0),
        Key::End => tx.scroll_to_bottom_instant(page),
        _ => return false,
    }
    true
}

fn header(app: &App, section: &'static str, compact: bool) -> El {
    let c = &app.colors;
    let here = sections::find(section);
    let title = here.map_or_else(String::new, |section| t(app, section.label, &[]));
    let back = sections::parent(section).map(|parent| {
        Button::icon(Icon::ChevronLeft, t(app, parent.label, &[]))
            .key(format!("settings-crumb-{}", parent.id))
            .size(ButtonSize::Sm)
            .on_press(|app, tx| app.emit(tx, Navigate(Route::Settings(parent.id))))
            .build(app)
            // Its mark, not its box, stands on the line the cards start from.
            .ml(-8.0)
    });
    let title = text(title.clone())
        .key(title)
        .font(font::TITLE)
        .color(c.text_strong)
        .truncate()
        .shrink()
        .role("heading")
        .level(1);
    let restore = (section == "general").then(|| pages::restore::button(app, compact));
    let close = Button::icon(Icon::X, t(app, "Close settings", &[]))
        .key("settings-close")
        .kind(ButtonKind::GhostMuted)
        .size(ButtonSize::Sm)
        .on_press(App::close_modal)
        .build(app);
    let buttons = row()
        .pin(None, Some(0.0), Some(12.0), Some(0.0))
        .gap(4.0)
        .items_center()
        .children(restore)
        .child(close);
    // The title stands over the cards, which keep to the middle of a wide window.
    let title = row()
        .w_full()
        .max_w(PAGE_WIDTH)
        .h_full()
        .pr(match (section, compact) {
            ("general", true) => 64.0,
            ("general", false) => 176.0,
            _ => 32.0,
        })
        .gap(4.0)
        .items_center()
        .children(back)
        .child(title);
    col().w_full().h(HEADER).px(GUTTER).items_center().child(title).child(buttons)
}

fn page(app: &App, section: &'static str, content: El) -> El {
    let blocked = notice::view(app, section);
    let sentence =
        (!sections::is_device_only(section)).then(|| scope_menus::sentence(app, section));
    let content = match blocked {
        Some(blocked) => blocked,
        None => col().key(format!("settings-page-{section}")).w_full().child(content),
    };
    let page = col()
        .key(CONTENT)
        .w_full()
        .max_w(PAGE_WIDTH)
        .gap(24.0)
        .children(sentence.flatten())
        .child(content)
        .children(jump::mark(app, CONTENT));
    let scroller = col()
        .key(scroller_key(section))
        .w_full()
        .h_full()
        .items_center()
        .px(GUTTER)
        .pt(8.0)
        .pb(40.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(16.0)
        .on_scroll_offset_state(move |app: &mut App, at: ScrollPos, tx: &mut Tx| {
            tx.live_only();
            app.get_mut::<Settings>().offsets.insert(section, at.offset[1]);
        })
        // The enclosing modal already fades in. Keep its text in the same layer.
        .child(page);
    col().w_full().grow(1.0).min_h(0.0).child(scroll_bar(app, scroller))
}
