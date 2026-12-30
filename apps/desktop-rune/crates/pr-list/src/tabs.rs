//! Pull request tabs belong to the page. Only the active detail is mounted and subscribed.

use std::rc::Rc;

use rune::{Cx, Drag, El, ScrollPos, Tx, text};
use t3_core::App;
use t3_prefs::t;
use t3_ui::{Button, ButtonSize, Icon, MenuItem, font, icon, pull_request_mark, tab_strip};

use crate::state::{Selection, state, state_mut};

const STRIP: &str = "pull-request-tabs";

#[derive(Default)]
pub struct Tabs {
    items: Vec<Selection>,
    current: Option<Selection>,
    pub open: bool,
    dragging: Option<tab_strip::Dragging>,
    scroll: f32,
    viewport: f32,
}

impl Selection {
    fn key(&self) -> String {
        format!("pr-tab-{}:{}", self.environment, self.url)
    }
}

#[derive(Clone, Copy)]
enum Close {
    One,
    Others,
    Right,
    All,
}

impl Tabs {
    pub fn active(&self) -> Option<&Selection> {
        self.current.as_ref().filter(|_| self.open)
    }

    pub fn show(&mut self, selection: Selection) {
        if !self.items.contains(&selection) {
            self.items.push(selection.clone());
        }
        self.current = Some(selection);
        self.open = true;
    }

    fn close(&mut self, tab: &Selection, how: Close) {
        let Some(index) = self.items.iter().position(|it| it == tab) else { return };
        match how {
            Close::One => {
                self.items.remove(index);
            }
            Close::Others => self.items.retain(|it| it == tab),
            Close::Right => self.items.truncate(index + 1),
            Close::All => self.items.clear(),
        }
        if !self.current.as_ref().is_some_and(|it| self.items.contains(it)) {
            self.current = self.items.get(index).or_else(|| self.items.last()).cloned();
        }
        self.open = self.current.is_some();
    }

    fn reorder(&mut self, tab: &Selection, to: usize) {
        let Some(from) = self.items.iter().position(|it| it == tab) else { return };
        if to < self.items.len() {
            let moved = self.items.remove(from);
            self.items.insert(to, moved);
        }
    }
}

pub fn reveal(app: &mut App, tx: &mut Tx) {
    // A tab picked by hand must not be replaced by an earlier link's late answer.
    state_mut(app).link_turn += 1;
    let list = state(app);
    if let Some(active) = list.tabs.active() {
        tx.scroll_into_view_in(STRIP, active.key());
        tx.focus_when_shown(active.key(), false);
        let at = list.rows().find(|row| list.is_selected(row)).map(|row| row.key());
        state_mut(app).at = at;
    }
    tx.animated();
}

pub fn reopen(app: &mut App, tx: &mut Tx) -> bool {
    if state(app).tabs.items.is_empty() {
        return false;
    }
    state_mut(app).tabs.open = true;
    reveal(app, tx);
    true
}

pub fn close_active(app: &mut App, tx: &mut Tx) {
    if let Some(tab) = state(app).tabs.active().cloned() {
        close(app, tx, &tab, Close::One);
    }
}

fn close(app: &mut App, tx: &mut Tx, tab: &Selection, how: Close) {
    let list = state_mut(app);
    list.tabs.close(tab, how);
    if list.tabs.open {
        reveal(app, tx);
    } else {
        crate::actions::close_detail(app, tx);
    }
}

pub fn strip(app: &App, cx: &mut Cx<App>) -> El {
    let tabs = &state(app).tabs;
    let widths: Rc<[f32]> = tabs
        .items
        .iter()
        .map(|it| cx.layout_size(&it.key()).map_or(0.0, |[width, _]| width))
        .collect();
    let items = tabs.items.iter().enumerate().map(|(index, item)| {
        let key = item.key();
        let tab = tab(app, item, index);
        let tab = tab_strip::position(tab, tabs.dragging.as_ref(), &key, index, &widths);
        let (held, widths) = (item.clone(), widths.clone());
        tab.on_drag(move |app: &mut App, pointer: &mut Drag, tx: &mut Tx| {
            let tabs = &mut state_mut(app).tabs;
            if let Some(drop) =
                tab_strip::drag(&mut tabs.dragging, pointer, tx, tabs.scroll, &key, index, &widths)
            {
                tabs.reorder(&held, drop.to);
                reveal(app, tx);
            }
        })
    });
    tab_strip::strip(STRIP, t(app, "Pull requests", &[]), items).on_scroll_offset_state(
        |app: &mut App, pos: ScrollPos, tx| {
            let tabs = &mut state_mut(app).tabs;
            tabs.scroll = pos.offset[0];
            if pos.viewport[0] < tabs.viewport
                && let Some(active) = tabs.active()
            {
                tx.scroll_into_view_in(STRIP, active.key());
            }
            tabs.viewport = pos.viewport[0];
            tx.live_only();
        },
    )
}

fn tab(app: &App, item: &Selection, index: usize) -> El {
    let list = state(app);
    let active = list.tabs.active() == Some(item);
    let count = list.tabs.items.len();
    let known = list.rows().find(|row| row.environment == item.environment && row.url == item.url);
    let number = item.url.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    let title = format!("#{number}");
    let label = known.map_or_else(
        || item.url.clone(),
        |row| format!("{} {title} · {}", row.repository, row.title),
    );
    let (glyph, color) = pull_request_mark(
        app,
        known.map_or("open", |row| if row.is_draft { "draft" } else { row.state.wire() }),
    );
    let c = &app.colors;
    let (activate, middle, button) = (item.clone(), item.clone(), item.clone());
    let close_button = Button::icon(Icon::X, t(app, "Close PR tab", &[]))
        .key(format!("{}-close", item.key()))
        .size(ButtonSize::Micro)
        .on_press(move |app, tx| close(app, tx, &button, Close::One))
        .build(app);
    let mark = icon(glyph, 14.0).color(color);
    let tab = tab_strip::tab(app, item.key(), label.clone(), active)
        .help(label)
        .on_press(move |app: &mut App, tx: &mut Tx| {
            state_mut(app).tabs.show(activate.clone());
            reveal(app, tx);
        })
        .on_middle_press(move |app: &mut App, tx: &mut Tx| close(app, tx, &middle, Close::One));
    let title = text(title)
        .font(font::SMALL)
        .color(if active { c.text } else { c.text_muted })
        .shrink()
        .min_w(0.0)
        .truncate();
    let tab = tab_strip::contents(tab, active, mark, close_button, title, None);
    let tab = if active { tab.fill(c.row_highlight) } else { tab.hover_fill(c.hover()) };
    let action = |label, how| {
        let target = item.clone();
        MenuItem::new(t(app, label, &[])).on_select(move |app, tx| close(app, tx, &target, how))
    };
    t3_ui::context_menu(app, &format!("{}-menu", item.key()), tab, |menu| {
        menu.item(action("Close", Close::One))
            .item(action("Close others", Close::Others).disabled(count < 2))
            .item(action("Close to the right", Close::Right).disabled(index + 1 == count))
            .item(action("Close all", Close::All))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_identity_includes_the_machine_and_survives_reorder_and_close() {
        let pr = |environment: &str, n| Selection {
            environment: environment.into(),
            url: format!("https://github.com/acme/repo/pull/{n}"),
        };
        let (a, b, c) = (pr("local", 1), pr("remote", 1), pr("local", 2));
        let mut tabs = Tabs::default();
        for tab in [&a, &b, &c, &b] {
            tabs.show(tab.clone());
        }
        tabs.reorder(&c, 0);
        assert_eq!(tabs.items, [c.clone(), a.clone(), b.clone()]);
        assert_eq!(tabs.active(), Some(&b));
        tabs.close(&a, Close::Right);
        assert_eq!(tabs.active(), Some(&a));
        tabs.close(&c, Close::Others);
        assert_eq!(tabs.active(), Some(&c));
        tabs.show(a.clone());
        tabs.close(&a, Close::One);
        assert_eq!(tabs.active(), Some(&c));
        tabs.close(&c, Close::One);
        assert!(!tabs.open);
    }
}
