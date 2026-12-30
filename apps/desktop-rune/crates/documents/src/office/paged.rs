//! White pages one under the other, shrunk to fit the width.

use rune::{Color, El, GrowthSpec, ScrollPos, ScrollSource, ScrollSpec, col, el, row};
use t3_core::App;
use t3_prefs::t;

use super::{Document, slides};
use crate::chrome;
use crate::state::{self, Entry, Id};

const GAP: f32 = 16.0;

/// Remembers how wide the last layout was, which is only known after it.
#[derive(Default)]
pub struct Fit(f32);

impl Fit {
    fn scale(&self, width: f32) -> f32 {
        ((self.0 - 2.0 * GAP) / width.max(1.0)).clamp(0.05, 1.0)
    }
}

/// Several slides may fit at once. Keep a button's choice until the user scrolls.
#[derive(Default)]
pub struct Position {
    pub chosen: Option<usize>,
    first: usize,
    bottom: bool,
}

impl Position {
    pub fn current(&self, count: usize) -> usize {
        self.chosen.unwrap_or(if self.bottom { count.saturating_sub(1) } else { self.first })
    }

    fn scrolled(&mut self, pos: ScrollPos) -> bool {
        let bottom = pos.max[1] > 0.0 && pos.offset[1] >= pos.max[1] - 1.0;
        let changed = self.bottom != bottom;
        self.bottom = bottom;
        let manual = matches!(pos.source, ScrollSource::Direct | ScrollSource::Momentum);
        (manual && self.chosen.take().is_some()) || changed
    }
}

pub fn page_key(id: Id, index: usize) -> String {
    format!("office-page-{id}-{index}")
}

pub struct Pages {
    pub count: usize,
    pub size: fn(&Document, usize) -> [f32; 2],
    /// Slides never grow past their size. Text does when its font runs wider than the one the
    /// page was written in.
    pub fixed: bool,
    /// Fills a page, at a scale.
    pub draw: fn(&App, &Document, usize, f32) -> El,
}

pub fn view(app: &App, id: Id, fit: &Fit, pages: Pages) -> El {
    let Pages { count, size, fixed, draw } = pages;
    let measured = fit.0 > 0.0;
    let version = (measured, fit.0.to_bits());
    let list = col()
        .key("pages")
        .w_full()
        .selection_group(true)
        .growth(GrowthSpec::default())
        .virtual_rows(
            if measured { count } else { 0 },
            900.0,
            move |_: &App, index| page_key(id, index).into(),
            move |app: &App, index| {
                let Some(doc) = state::office(app, id) else {
                    return row();
                };
                let [width, height] = size(doc, index);
                let scale = doc.fit().map_or(1.0, |fit| fit.scale(width));
                let sheet = el().key("sheet").w(width * scale).fill(Color::WHITE).shadow(
                    1.0,
                    6.0,
                    app.colors.shade(),
                );
                let sheet = if fixed {
                    sheet.h(height * scale).clip_rounded(0.0)
                } else {
                    sheet.min_h(height * scale)
                };
                let sheet = sheet.child(draw(app, doc, index, scale));
                let sheet = match doc {
                    Document::Slides(deck) => {
                        match deck.slides.get(index).and_then(|slide| slides::footer(app, slide)) {
                            Some(footer) => col().w(width * scale).child(sheet).child(footer),
                            None => sheet,
                        }
                    }
                    _ => sheet,
                };
                let bottom = if index + 1 == count { GAP } else { 0.0 };
                row().w_full().justify_center().pt(GAP).pb(bottom).child(sheet)
            },
        )
        .virtual_rows_version(version);
    let list = if fixed {
        let height = move |app: &App, index: usize| {
            let doc = state::office(app, id)?;
            // Only the sheet has a known height. Layout measures any notes below it.
            let [width, height] = size(doc, index);
            let bottom = if index + 1 == count { GAP } else { 0.0 };
            Some(height * doc.fit()?.scale(width) + GAP + bottom)
        };
        list.virtual_row_heights(height)
            .virtual_row_heights_version(version)
            .visible_rows_inset(24.0, 0.0)
            .on_visible_rows(move |app: &mut App, visible| {
                let Some(Document::Slides(deck)) = state::office_mut(app, id) else { return false };
                let Some(position) = &mut deck.position else { return false };
                if visible.is_empty() {
                    return false;
                }
                let before = position.current(count);
                if position.chosen.is_some_and(|at| !visible.contains(&at)) {
                    position.chosen = None;
                }
                position.first = visible.start;
                position.current(count) != before
            })
    } else {
        list
    };
    col()
        .key(format!("pages-{id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .focusable(true)
        .fill(app.colors.canvas)
        .on_scroll_offset_state(move |app: &mut App, pos: ScrollPos, tx| {
            let Some(doc) = state::office_mut(app, id) else { return };
            let mut changed = false;
            if let Document::Slides(deck) = doc
                && let Some(position) = &mut deck.position
            {
                changed = position.scrolled(pos);
            }
            if let Some(fit) = doc.fit_mut()
                && fit.0 != pos.viewport[0]
            {
                fit.0 = pos.viewport[0];
                changed = true;
            }
            if changed { tx.instant() } else { tx.live_only() }
        })
        .child(list)
}

/// How many pages, and that they are shown to fit.
pub fn bar(app: &App, entry: &Entry, [one, many]: [&str; 2], count: usize) -> El {
    let count = chrome::count(app, one, many, count);
    let size = chrome::size(app, entry.size());
    let line = format!("{count} · {size} · {}", t(app, "Fit to width", &[]));
    chrome::bar(app).child(chrome::status(app, line))
}
