//! Cells to drawn rows. A row that looks the same keeps its `Rc`, so Rune reuses its shaped text
//! and only moves it when the screen scrolls.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use rune::{Color, GridRow, LineCap, Path, Shape, Span, TextStyle};
use t3_ghostty::{Cell, CursorStyle, Match, RowId, Underline, Wide};

use crate::boxes;
use crate::emulator::Engine;
use crate::palette::Shades;

/// A cell in points. Both sides are whole device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub w: f32,
    pub h: f32,
    /// One device pixel.
    pub px: f32,
    pub style: TextStyle,
}

/// What lies over the cells. Rows count from the oldest one kept.
#[derive(Default)]
pub struct Marks<'a> {
    pub focused: bool,
    pub found: &'a [Match],
    /// The link under the pointer, one range of columns per row.
    pub link: &'a [(usize, Range<usize>)],
}

pub struct Frame {
    pub cols: u16,
    pub rows: Vec<Rc<GridRow>>,
    /// The cursor's column and row, when it is on screen.
    pub caret: Option<(u16, u16)>,
    /// What a program may have changed the theme's to.
    pub background: Color,
}

struct Kept {
    id: RowId,
    /// What lay over its cells, and that with the cells.
    over: u64,
    hash: u64,
    row: Rc<GridRow>,
}

#[derive(Default)]
pub struct RowCache {
    kept: Vec<Kept>,
    look: Option<(Metrics, Shades, u64)>,
    cells: Vec<Cell>,
    /// How many rows were built anew, for measuring.
    pub built: u64,
}

impl RowCache {
    pub fn frame(&mut self, engine: &mut Engine, metrics: Metrics, marks: &Marks) -> Frame {
        let (first, life, theme) = (engine.scrollbar().offset, engine.life, *engine.theme());
        let picture = engine.picture();
        let look = (metrics, theme.with(&picture.colors()), life);
        if self.look.as_ref() != Some(&look) {
            self.kept.clear();
        }
        let (_, shades, _) = self.look.insert(look);
        let cols = picture.columns();
        let cursor = picture.cursor();
        let shape = |style| if marks.focused { style } else { CursorStyle::Hollow };

        let mut spare: Vec<Option<Kept>> =
            std::mem::take(&mut self.kept).into_iter().map(Some).collect();
        let mut by_id: Option<HashMap<RowId, usize>> = None;
        let mut by_hash: Option<HashMap<u64, Vec<usize>>> = None;
        picture.rows(|at, view| {
            let (id, row) = (view.id(), first + at);
            let mut look = Look {
                cells: &[],
                shades,
                metrics,
                selected: view.selected(),
                found: (marks.found.iter())
                    .filter_map(|found| Some((spans(found, row, cols.into())?, found.current)))
                    .collect(),
                link: marks.link.iter().find(|(at, _)| *at == row).map(|(_, cols)| cols.clone()),
                cursor: cursor
                    .filter(|cursor| usize::from(cursor.row) == at)
                    .map(|cursor| (shape(cursor.style), cursor.column.into())),
                wraps: false,
            };
            let over = look.over();
            // Most rows are where they were.
            let here = |kept: &Option<Kept>| kept.as_ref().is_some_and(|kept| kept.id == id);
            let before = if spare.get(at).is_some_and(here) {
                Some(at)
            } else {
                let by_id = by_id.get_or_insert_with(|| {
                    let ids = spare.iter().enumerate();
                    ids.filter_map(|(at, kept)| Some((kept.as_ref()?.id, at))).collect()
                });
                by_id.get(&id).copied()
            };
            if !view.changed()
                && let Some(before) = before
                && let Some(kept) = spare[before].take_if(|kept| kept.over == over)
            {
                return self.kept.push(kept);
            }

            view.read(&mut self.cells);
            look.cells = &self.cells;
            look.wraps = view.wraps();
            let hash = look.hash(over);
            // A row may count as changed and look the same, and a full screen program scrolls by
            // drawing every row again one line up.
            let same = |kept: &mut Kept| kept.hash == hash;
            let twin = before.and_then(|before| spare[before].take_if(same)).or_else(|| {
                let by_hash = by_hash.get_or_insert_with(|| {
                    let mut by_hash: HashMap<u64, Vec<usize>> = HashMap::new();
                    for (at, kept) in spare.iter().enumerate() {
                        if let Some(kept) = kept {
                            by_hash.entry(kept.hash).or_default().push(at);
                        }
                    }
                    by_hash
                });
                by_hash.get(&hash)?.iter().find_map(|at| spare[*at].take())
            });
            let row = twin.map(|kept| kept.row).unwrap_or_else(|| {
                self.built += 1;
                Rc::new(look.draw())
            });
            self.kept.push(Kept { id, over, hash, row });
        });
        Frame {
            cols,
            rows: self.kept.iter().map(|kept| Rc::clone(&kept.row)).collect(),
            caret: cursor.map(|cursor| (cursor.column, cursor.row)),
            background: shades.theme.background,
        }
    }
}

/// The columns of a row that a match covers.
fn spans(found: &Match, row: usize, cols: usize) -> Option<Range<usize>> {
    let ((first, start), (last, end)) = (found.start, found.end);
    (first..=last).contains(&row).then(|| {
        let start = if row == first { start } else { 0 };
        let end = if row == last { end } else { cols - 1 };
        start..end.min(cols - 1) + 1
    })
}

struct Look<'a> {
    cells: &'a [Cell],
    shades: &'a Shades,
    metrics: Metrics,
    selected: Option<Range<usize>>,
    /// The bool marks the match the find bar is on.
    found: Vec<(Range<usize>, bool)>,
    link: Option<Range<usize>>,
    cursor: Option<(CursorStyle, usize)>,
    wraps: bool,
}

struct Mix(u64);

impl Mix {
    fn add(&mut self, value: u64) {
        let wide = u128::from(self.0 ^ value ^ 0x9e37_79b9_7f4a_7c15) * 0xa076_1d64_78bd_642f;
        self.0 = (wide >> 64) as u64 ^ wide as u64 ^ value.rotate_left(32);
    }

    fn range(&mut self, range: &Range<usize>) {
        self.add((range.start as u64) << 32 | range.end as u64);
    }
}

/// Lets the cells say themselves what tells them apart.
struct Hashed(Mix);

impl Hasher for Hashed {
    fn finish(&self) -> u64 {
        self.0.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for part in bytes.chunks(8) {
            let mut wide = [0; 8];
            wide[..part.len()].copy_from_slice(part);
            self.0.add(u64::from_le_bytes(wide));
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.0.add(value.into());
    }

    fn write_usize(&mut self, value: usize) {
        self.0.add(value as u64);
    }
}

/// How one cell's glyph is painted.
#[derive(Clone, Copy, PartialEq)]
struct Ink {
    color: Color,
    bold: bool,
    italic: bool,
}

impl Look<'_> {
    /// What lies over the cells, as a number.
    fn over(&self) -> u64 {
        let mut mix = Mix(0);
        if let Some(range) = &self.selected {
            mix.add(1);
            mix.range(range);
        }
        for (range, current) in &self.found {
            mix.add(2 + u64::from(*current));
            mix.range(range);
        }
        if let Some(range) = &self.link {
            mix.add(4);
            mix.range(range);
        }
        if let Some((shape, col)) = self.cursor {
            mix.add(5 + shape as u64);
            mix.add(col as u64);
        }
        mix.0
    }

    fn hash(&self, over: u64) -> u64 {
        let mut hasher = Hashed(Mix(over));
        self.cells.hash(&mut hasher);
        self.wraps.hash(&mut hasher);
        hasher.finish()
    }

    fn colors(&self, col: usize, cell: &Cell) -> (Color, Option<Color>) {
        let theme = &self.shades.theme;
        let style = cell.style;
        let mut text = style.text.map_or(theme.text, |ink| self.shades.resolve(ink));
        let mut back = style.back.map(|ink| self.shades.resolve(ink));
        if style.inverse() {
            let under = back.unwrap_or(theme.background);
            back = Some(text);
            text = under;
        }
        if style.dim() {
            text = Shades::dim(text);
        }
        if self.link.as_ref().is_some_and(|range| range.contains(&col)) {
            text = theme.link;
        }
        if self.selected.as_ref().is_some_and(|range| range.contains(&col)) {
            back = Some(theme.selection);
        }
        for (range, current) in &self.found {
            if range.contains(&col) {
                back = Some(theme.found.alpha(if *current { 0.7 } else { 0.28 }));
            }
        }
        if let Some((CursorStyle::Block, at)) = self.cursor
            && (at == col || (at + 1 == col && cell.wide == Wide::Spacer))
        {
            text = theme.background;
            back = Some(theme.cursor);
        }
        (text, back)
    }

    fn draw(&self) -> GridRow {
        let Metrics { w, h, px, style } = self.metrics;
        let mut text = String::with_capacity(self.cells.len());
        let mut spans: Vec<Span> = Vec::new();
        let mut run: Option<(usize, Ink)> = None;
        let mut fills: Vec<(u16, u16, Color)> = Vec::new();
        let mut pinned: Vec<(u16, u16, String, Ink)> = Vec::new();
        let mut shape = Shape::new();
        let mut drawn = false;

        let finish = |run: &mut Option<(usize, Ink)>, end: usize, spans: &mut Vec<Span>| {
            if let Some((start, ink)) = run.take()
                && end > start
            {
                spans.push(span(start, end, ink));
            }
        };
        for (col, cell) in self.cells.iter().enumerate() {
            let (color, back) = self.colors(col, cell);
            if let Some(back) = back {
                match fills.last_mut() {
                    Some((_, end, last)) if *end == col as u16 && *last == back => *end += 1,
                    _ => fills.push((col as u16, col as u16 + 1, back)),
                }
            }
            let hidden = cell.style.hidden() || cell.wide == Wide::Spacer;
            let ink = Ink { color, bold: cell.style.bold(), italic: cell.style.italic() };
            let wide = cell.wide == Wide::Yes;
            if hidden || cell.c <= ' ' {
                text.push(' ');
            } else if boxes::draws(cell.c) {
                let at = boxes::Cell { x: col as f32 * w, w, h, px };
                shape = boxes::draw(shape, cell.c, at, color);
                drawn = true;
                text.push(' ');
            } else if wide || !cell.more.is_empty() || cell.c > '\u{24f}' {
                // Fallback fonts have their own widths, so these keep to their column alone.
                let glyph = std::iter::once(cell.c).chain(cell.more.iter().copied()).collect();
                pinned.push((col as u16, if wide { 2 } else { 1 }, glyph, ink));
                text.push(' ');
            } else {
                if run.is_none_or(|(_, current)| current != ink) {
                    finish(&mut run, text.len(), &mut spans);
                    run = Some((text.len(), ink));
                }
                text.push(cell.c);
            }
            let style = cell.style;
            if style.underline().is_some()
                || style.struck()
                || style.overlined()
                || self.link.as_ref().is_some_and(|range| range.contains(&col))
            {
                shape = self.lines(shape, col, cell, color);
                drawn = true;
            }
        }
        finish(&mut run, text.len(), &mut spans);
        text.truncate(text.trim_end_matches(' ').len());
        spans.retain_mut(|span| {
            span.end = span.end.min(text.len() as u32);
            span.start < span.end
        });

        if let Some((cursor, col)) = self.cursor {
            let color = self.shades.theme.cursor;
            let wide = self.cells.get(col).is_some_and(|cell| cell.wide == Wide::Yes);
            let (x, width) = (col as f32 * w, if wide { 2.0 * w } else { w });
            let line = (2.0 * px).max((1.5 / px).round() * px);
            let rects: &[[f32; 4]] = match cursor {
                CursorStyle::Bar => &[[x, 0.0, line, h]],
                CursorStyle::Underline => &[[x, h - line, width, line]],
                CursorStyle::Hollow => &[
                    [x, 0.0, width, px],
                    [x, h - px, width, px],
                    [x, px, px, h - 2.0 * px],
                    [x + width - px, px, px, h - 2.0 * px],
                ],
                CursorStyle::Block => &[],
            };
            for rect in rects {
                shape = shape.rect(*rect, color);
                drawn = true;
            }
        }

        let color = self.shades.theme.text;
        let mut row = GridRow::new(text, spans, style).color(color).wraps(self.wraps);
        for (start, end, color) in fills {
            row = row.fill(start, end, color);
        }
        for (col, width, glyph, ink) in pinned {
            let mut style = if ink.italic { style.italic() } else { style };
            if ink.bold {
                style.weight = BOLD;
            }
            row = row.cell(col, width, glyph, style, ink.color);
        }
        if drawn { row.shape(shape) } else { row }
    }

    /// Underlines and strikes, drawn so they join from cell to cell.
    fn lines(&self, shape: Shape, col: usize, cell: &Cell, color: Color) -> Shape {
        let Metrics { w, h, px, .. } = self.metrics;
        let x = col as f32 * w;
        let thick = (h / 16.0 / px).round().max(1.0) * px;
        let mut shape = shape;
        if cell.style.struck() {
            let y = (h * 0.55 / px).round() * px;
            shape = shape.rect([x, y, w, thick], color);
        }
        if cell.style.overlined() {
            shape = shape.rect([x, 0.0, w, thick], color);
        }
        let under = cell.style.line.map_or(color, |ink| self.shades.resolve(ink));
        let y = h - 2.0 * thick;
        let linked = self.link.as_ref().is_some_and(|range| range.contains(&col));
        let Some(underline) = cell.style.underline().or(linked.then_some(Underline::Single)) else {
            return shape;
        };
        match underline {
            Underline::Single => shape.rect([x, y, w, thick], under),
            Underline::Double => {
                shape.rect([x, y - 2.0 * thick, w, thick], under).rect([x, y, w, thick], under)
            }
            Underline::Curly => {
                let (low, high) = (h - thick, h - 4.0 * thick);
                let path = Path::new().move_to([x, low]).cubic_to(
                    [x + w * 0.4, low],
                    [x + w * 0.1, high],
                    [x + w * 0.5, high],
                );
                let path = path.cubic_to([x + w * 0.9, high], [x + w * 0.6, low], [x + w, low]);
                shape.stroke_path(&path, thick, LineCap::Butt, under)
            }
            Underline::Dotted => {
                let step = 2.0 * thick;
                let count = (w / step).ceil() as usize;
                // Whole steps from the row's start, so dots stay even across cells.
                let first = (x / step).ceil() * step;
                (0..count)
                    .map(|n| first + n as f32 * step)
                    .filter(|at| *at < x + w)
                    .fold(shape, |shape, at| shape.rect([at, y, thick, thick], under))
            }
            Underline::Dashed => {
                let dash = (w * 0.6 / px).round() * px;
                shape.rect([x, y, dash, thick], under)
            }
        }
    }
}

const BOLD: f32 = 700.0;

fn span(start: usize, end: usize, ink: Ink) -> Span {
    let span = Span::new(start, end).color(ink.color);
    let span = if ink.bold { span.weight(BOLD) } else { span };
    if ink.italic { span.italic() } else { span }
}
