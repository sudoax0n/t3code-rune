//! Visits belong to the window. Hold Ctrl to walk a snapshot without visiting each stop.

use std::time::{Duration, Instant};

use rune::{Cx, El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::headless;
use t3_core::intent::{ModalChanged, Navigate};
use t3_core::{App, Route, Slot, ThreadRef};
use t3_prefs::{keys, t};
use t3_store::Store;
use t3_ui::{font, keycaps};

use crate::{row_view, search};

const LIST: &str = "recent-threads";
const NEXT: &str = "thread.recent.next";
const PREVIOUS: &str = "thread.recent.previous";

#[derive(Default)]
struct Recent {
    visits: Vec<ThreadRef>,
    open: Option<Switcher>,
}

struct Switcher {
    order: Vec<ThreadRef>,
    at: usize,
    pending: Option<Instant>,
}

pub fn register(app: &mut App) {
    app.insert_per_window::<Recent>();
    app.fill(Slot::Overlay(LIST), view);
    app.on::<Navigate>(|app, tx, _| visit(app, tx));
    app.on::<t3_composer::NewThreadShown>(|app, tx, _| visit(app, tx));
    app.on::<ModalChanged>(|app, tx, _| cancel(app, tx));
    app.on::<t3_desktop::WindowBlurred>(|app, tx, _| cancel(app, tx));
    app.on::<t3_desktop::ModifiersChanged>(|app, tx, changed| {
        if !changed.0.ctrl {
            commit(app, tx);
        }
    });
    app.command(NEXT, |app, tx| start(app, tx, false));
    app.command(PREVIOUS, |app, tx| start(app, tx, true));
}

// A chat docked beside a page does not count as visiting that thread.
fn current(app: &App) -> Option<ThreadRef> {
    match &app.route {
        Route::Thread(thread) => Some(thread.clone()),
        Route::Home => t3_composer::current(app),
        _ => None,
    }
}

fn visit(app: &mut App, tx: &mut Tx) {
    cancel(app, tx);
    if let Some(here) = current(app) {
        let visits = &mut app.get_mut::<Recent>().visits;
        visits.retain(|it| it != &here);
        visits.insert(0, here);
    }
}

fn available(store: &Store, id: &ThreadRef) -> bool {
    let Some(thread) = store.thread(id) else { return false };
    let moved = thread.handoff.as_deref().and_then(t3_machines::continues_at);
    !thread.is_archived() && moved.is_none_or(|to| store.thread(&to).is_none())
}

impl Switcher {
    fn new(app: &App, backwards: bool) -> Option<Self> {
        let store = app.get::<Store>();
        let drafts = t3_composer::unsent(app);
        let visits = &app.get::<Recent>().visits;
        let mut order: Vec<_> = visits
            .iter()
            .filter(|id| available(store, id) || drafts.iter().any(|draft| draft.thread == **id))
            .cloned()
            .collect();
        let visited = order.len();
        // Top up a short history with recently active threads. Never cut a visit.
        if visited < 10 {
            let more =
                search::newest(app, 10 - visited, |id| !order.contains(id) && available(store, id));
            order.extend(more);
        }
        let here = current(app);
        let at = if Some(order.first()?) != here.as_ref() {
            0
        } else if order.len() == 1 {
            return None;
        } else if !backwards {
            1
        } else if visited >= 2 {
            visited - 1
        } else {
            order.len() - 1
        };
        Some(Self { order, at, pending: Some(Instant::now()) })
    }

    fn show(&mut self, tx: &mut Tx) {
        self.pending = None;
        tx.scroll_into_view_in(LIST, format!("recent-{}", self.at));
        tx.animated();
    }
}

fn start(app: &mut App, tx: &mut Tx, backwards: bool) {
    if app.modal.is_some() || crate::is_open(app) {
        return;
    }
    visit(app, tx);
    let Some(open) = Switcher::new(app, backwards) else { return };
    let pending = open.pending;
    app.get_mut::<Recent>().open = Some(open);
    if !tx.mods().ctrl {
        return commit(app, tx);
    }
    t3_ui::after(app, Duration::from_millis(200), move |app, tx| {
        if let Some(open) = &mut app.get_mut::<Recent>().open
            && open.pending == pending
        {
            open.show(tx);
        }
    });
}

pub fn on_key(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    if app.get::<Recent>().open.is_none() {
        return false;
    }
    if event.key == Key::Escape {
        cancel(app, tx);
    } else if !event.mods.ctrl {
        commit(app, tx);
    } else {
        let backwards = match keys::command_for(app, event, tx).as_deref() {
            Some(NEXT) => false,
            Some(PREVIOUS) => true,
            _ if event.key == Key::Tab => event.mods.shift,
            _ if event.key == Key::Enter => {
                commit(app, tx);
                return true;
            }
            _ => return true,
        };
        let open = app.get_mut::<Recent>().open.as_mut().unwrap();
        let count = open.order.len();
        open.at = (open.at + if backwards { count - 1 } else { 1 }) % count;
        open.show(tx);
    }
    true
}

fn cancel(app: &mut App, tx: &mut Tx) {
    if app.get_mut::<Recent>().open.take().is_some() {
        tx.animated();
    }
}

fn commit(app: &mut App, tx: &mut Tx) {
    let Some(open) = app.get_mut::<Recent>().open.take() else { return };
    tx.animated();
    let target = &open.order[open.at];
    if current(app).as_ref() == Some(target) {
        return;
    }
    // It may have been archived, moved or discarded while the list was open.
    if available(app.get::<Store>(), target) {
        let route = Route::Thread(target.clone());
        match app.window_of(&route) {
            Some(window) => tx.focus_window(&**window),
            None => app.emit(tx, Navigate(route)),
        }
    } else if t3_composer::is_unsent(app, target) && !t3_composer::is_blank(app, target) {
        t3_composer::resume_draft(app, tx, target);
    }
}

fn view(app: &App, cx: &mut Cx<App>) -> El {
    let Some(open) = &app.get::<Recent>().open else { return el() };
    if open.pending.is_some() {
        return el();
    }
    let c = &app.colors;
    let (width, height) = cx.window_size();
    let title = t(app, "Recent threads", &[]);
    let rows = open.order.iter().enumerate().filter_map(|(at, id)| {
        let selected = open.at == at;
        let content = match search::thread(app, id, LIST, None, None) {
            Some(item) if available(app.get::<Store>(), id) => {
                row_view::item_row(app, &item, selected)
            }
            _ if t3_composer::is_unsent(app, id) => {
                let words = t3_composer::first_line(app, id);
                let note = t(app, "Unsent draft", &[]);
                row()
                    .child(
                        text(words).font(font::BODY).color(c.text).truncate().grow(1.0).min_w(0.0),
                    )
                    .child(text(note).font(font::SMALL).color(c.text_muted))
            }
            _ => return None,
        };
        let choice = content
            .key(format!("recent-{at}"))
            .w_full()
            .h(48.0)
            .px(8.0)
            .gap(10.0)
            .items_center()
            .radius(8.0)
            .role("option")
            .a11y_selected(selected)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                if let Some(open) = &mut app.get_mut::<Recent>().open {
                    open.at = at;
                    commit(app, tx);
                }
            });
        Some(if selected { choice.fill(c.accent_soft()) } else { choice.hover_fill(c.hover()) })
    });
    let list = col()
        .key(LIST)
        .role("listbox")
        .label(title.clone())
        .w_full()
        .min_h(0.0)
        .grow(1.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .children(rows);
    let hint =
        |label| text(t(app, label, &[])).font(font::SMALL).color(c.text_muted).truncate().shrink();
    let footer = row()
        .w_full()
        .h(38.0)
        .px(8.0)
        .items_center()
        .gap(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.hairline)
        .child(keycaps(app, if cfg!(target_os = "macos") { "⌃" } else { "Ctrl" }))
        .child(hint("Release to open"))
        .child(keycaps(app, "Esc"))
        .child(hint("Cancel"));
    let panel = col()
        .w(600.0_f32.min(width - 32.0))
        .h((78.0 + 48.0 * open.order.len() as f32).min(height * 0.8))
        .px(8.0)
        .radius(16.0)
        .fill(c.overlay)
        .border(1.0, c.overlay_border)
        .child(
            row()
                .w_full()
                .h(38.0)
                .px(8.0)
                .items_center()
                .child(text(title.clone()).font(font::LABEL).color(c.text_muted)),
        )
        .child(list)
        .child(footer);
    let dialog = headless::Dialog::new("recent")
        .open(true)
        .label(title)
        .click_outside(true)
        .scrim(el().fill(app.kit.c.scrim))
        .layer_box(col().w_full().h_full().center())
        .content(panel)
        .on_close_tx(cancel);
    app.popups(|layer| dialog.build(layer));
    el()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;
    use t3_store::fixtures;

    #[test]
    fn steps_are_not_visits_and_release_rechecks_the_target() {
        let dir = std::env::temp_dir().join(format!("recent-{}", t3_store::new_id()));
        let (mut app, mut tx) = (App::default(), Tx::default());
        t3_prefs::register_in(&mut app, &dir);
        t3_store::register(&mut app);
        t3_branch::register(&mut app);
        t3_composer_menus::register(&mut app);
        t3_model_picker::register(&mut app);
        t3_queue::register(&mut app);
        t3_requests::register(&mut app);
        t3_attachments::register(&mut app);
        t3_composer::register(&mut app);
        app.on::<Navigate>(|app, _, route| app.route = route.0.clone());
        register(&mut app);
        let fixtures = fixtures::fill(&mut app);
        let third =
            ThreadRef { environment: fixtures::ENVIRONMENT.into(), thread: "unread".into() };
        for id in [&third, &fixtures.long, &fixtures.asking, &fixtures.long] {
            app.route = Route::Thread(id.clone());
            visit(&mut app, &mut tx);
        }
        let backwards = Switcher::new(&app, true).unwrap();
        assert_eq!(backwards.order[backwards.at], third);
        let open = Switcher::new(&app, false).unwrap();
        assert_eq!(open.order[open.at], fixtures.asking);
        app.get_mut::<Recent>().open = Some(open);
        let tab = KeyEvent { key: Key::Tab, mods: Mods { ctrl: true, ..Mods::default() } };
        assert!(on_key(&mut app, &tab, &mut tx));
        let reverse = KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..tab.mods } };
        assert!(on_key(&mut app, &reverse, &mut tx));
        assert_eq!(app.get::<Recent>().open.as_ref().unwrap().at, 1);
        let escape = KeyEvent { key: Key::Escape, mods: tab.mods };
        assert!(on_key(&mut app, &escape, &mut tx));
        app.emit(&mut tx, t3_desktop::ModifiersChanged(Mods::default()));
        assert_eq!(app.route, Route::Thread(fixtures.long.clone()));

        app.get_mut::<Recent>().open = Switcher::new(&app, false);
        assert!(on_key(&mut app, &tab, &mut tx));
        assert_eq!(app.get::<Recent>().visits.len(), 3);
        app.emit(&mut tx, t3_desktop::ModifiersChanged(Mods::default()));
        assert_eq!(app.route, Route::Thread(third.clone()));

        app.get_mut::<Recent>().open = Switcher::new(&app, false);
        fixtures::fill_machine(&mut app, fixtures::ENVIRONMENT, serde_json::json!([]));
        app.emit(&mut tx, t3_desktop::ModifiersChanged(Mods::default()));
        assert_eq!(app.route, Route::Thread(third));
        assert!(app.get::<Recent>().open.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(dir);
    }
}
