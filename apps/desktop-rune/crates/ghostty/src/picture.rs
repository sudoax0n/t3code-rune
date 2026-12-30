//! What to draw: a copy of the visible rows that only takes in what changed.

use std::mem::{size_of, zeroed};
use std::ops::Range;
use std::ptr::{null, null_mut};

use crate::{Rgb, Terminal, check, found, sys};

pub(crate) struct Handles {
    pub state: sys::GhosttyRenderState,
    rows: sys::GhosttyRenderStateRowIterator,
    cells: sys::GhosttyRenderStateRowCells,
}

impl Handles {
    pub fn new() -> Self {
        let (mut state, mut rows, mut cells) = (null_mut(), null_mut(), null_mut());
        // SAFETY: the pointers are valid for the calls.
        unsafe {
            check(sys::ghostty_render_state_new(null(), &mut state));
            check(sys::ghostty_render_state_row_iterator_new(null(), &mut rows));
            check(sys::ghostty_render_state_row_cells_new(null(), &mut cells));
        }
        Self { state, rows, cells }
    }

    /// # Safety
    /// Nothing may use the handles afterwards.
    pub unsafe fn free(&mut self) {
        unsafe {
            sys::ghostty_render_state_row_cells_free(self.cells);
            sys::ghostty_render_state_row_iterator_free(self.rows);
            sys::ghostty_render_state_free(self.state);
        }
    }

    /// `T` must be the type the data documents.
    fn get<T>(&self, data: sys::GhosttyRenderStateData, mut value: T) -> Option<T> {
        // SAFETY: the library writes one `T` during the call.
        found(unsafe { sys::ghostty_render_state_get(self.state, data, (&raw mut value).cast()) })?;
        Some(value)
    }
}

/// A row keeps its id as it moves, and no two rows ever share one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RowId([u64; 2]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ink {
    Palette(u8),
    Rgb(Rgb),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub text: Option<Ink>,
    pub back: Option<Ink>,
    pub line: Option<Ink>,
    flags: u16,
}

/// `GHOSTTY_STYLE_FLAG_*`, whose definitions in C are not ones bindgen reads.
const BOLD: u16 = 1;
const ITALIC: u16 = 1 << 1;
const FAINT: u16 = 1 << 2;
const INVERSE: u16 = 1 << 4;
const INVISIBLE: u16 = 1 << 5;
const STRIKETHROUGH: u16 = 1 << 6;
const OVERLINE: u16 = 1 << 7;
/// The lowest of three bits.
const UNDERLINE: u32 = 8;

impl Style {
    fn has(self, flag: u16) -> bool {
        self.flags & flag != 0
    }

    pub fn bold(self) -> bool {
        self.has(BOLD)
    }

    pub fn italic(self) -> bool {
        self.has(ITALIC)
    }

    pub fn dim(self) -> bool {
        self.has(FAINT)
    }

    pub fn inverse(self) -> bool {
        self.has(INVERSE)
    }

    pub fn hidden(self) -> bool {
        self.has(INVISIBLE)
    }

    pub fn struck(self) -> bool {
        self.has(STRIKETHROUGH)
    }

    pub fn overlined(self) -> bool {
        self.has(OVERLINE)
    }

    pub fn underline(self) -> Option<Underline> {
        Some(match u32::from(self.flags) >> UNDERLINE & 7 {
            sys::GHOSTTY_SGR_UNDERLINE_SINGLE => Underline::Single,
            sys::GHOSTTY_SGR_UNDERLINE_DOUBLE => Underline::Double,
            sys::GHOSTTY_SGR_UNDERLINE_CURLY => Underline::Curly,
            sys::GHOSTTY_SGR_UNDERLINE_DOTTED => Underline::Dotted,
            sys::GHOSTTY_SGR_UNDERLINE_DASHED => Underline::Dashed,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Underline {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Wide {
    #[default]
    No,
    /// Also covers the next column.
    Yes,
    /// The second column of the character before it, or one left empty at the end of a row because
    /// a wide character did not fit.
    Spacer,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cell {
    /// NUL in an empty cell.
    pub c: char,
    /// What follows it in the same character: accents, or the other parts of an emoji.
    pub more: Vec<char>,
    pub wide: Wide,
    pub style: Style,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Colors {
    pub text: Rgb,
    pub background: Rgb,
    pub cursor: Option<Rgb>,
    pub palette: [Rgb; 256],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CursorStyle {
    Bar,
    Block,
    Underline,
    Hollow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub column: u16,
    pub row: u16,
    pub style: CursorStyle,
    pub blinking: bool,
}

impl Terminal {
    /// The screen as it is now, or as it was when a program began to hold it.
    pub fn picture(&mut self) -> Picture<'_> {
        if self.held().is_none() {
            // SAFETY: both handles are live.
            check(unsafe { sys::ghostty_render_state_update(self.picture.state, self.raw) });
        }
        Picture { handles: &mut self.picture }
    }
}

pub struct Picture<'a> {
    handles: &'a mut Handles,
}

impl Picture<'_> {
    pub fn columns(&self) -> u16 {
        self.handles.get(sys::GHOSTTY_RENDER_STATE_DATA_COLS, 0).unwrap_or(0)
    }

    pub fn colors(&self) -> Colors {
        // SAFETY: all zeroes is valid for its numbers and flags.
        let mut colors: sys::GhosttyRenderStateColors = unsafe { zeroed() };
        colors.size = size_of::<sys::GhosttyRenderStateColors>();
        let colors = self.handles.get(sys::GHOSTTY_RENDER_STATE_DATA_COLORS, colors);
        let colors = colors.expect("a render state has colours");
        Colors {
            text: colors.foreground.into(),
            background: colors.background.into(),
            cursor: colors.cursor_has_value.then(|| colors.cursor.into()),
            palette: colors.palette.map(Rgb::from),
        }
    }

    /// `None` while the program hides it or it is scrolled out of view.
    pub fn cursor(&self) -> Option<Cursor> {
        // SAFETY: as in `colors`.
        let mut cursor: sys::GhosttyRenderStateCursor = unsafe { zeroed() };
        cursor.size = size_of::<sys::GhosttyRenderStateCursor>();
        let cursor = self.handles.get(sys::GHOSTTY_RENDER_STATE_DATA_CURSOR, cursor)?;
        (cursor.visible && cursor.viewport_has_value).then(|| Cursor {
            column: cursor.viewport_x.saturating_sub(u16::from(cursor.wide_tail)),
            row: cursor.viewport_y,
            style: match cursor.visual_style {
                sys::GHOSTTY_CURSOR_STYLE_BAR => CursorStyle::Bar,
                sys::GHOSTTY_CURSOR_STYLE_UNDERLINE => CursorStyle::Underline,
                sys::GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => CursorStyle::Hollow,
                _ => CursorStyle::Block,
            },
            blinking: cursor.blinking,
        })
    }

    /// Every visible row, from the top. Afterwards they count as drawn.
    pub fn rows(self, mut each: impl FnMut(usize, RowView)) {
        let Handles { state, mut rows, cells } = *self.handles;
        let iterator = sys::GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR;
        // SAFETY: the handles are live, and nothing updates the state while they are read.
        unsafe {
            check(sys::ghostty_render_state_get(state, iterator, (&raw mut rows).cast()));
            let mut at = 0;
            while sys::ghostty_render_state_row_iterator_next(rows) {
                each(at, RowView { row: rows, cells, _life: std::marker::PhantomData });
                at += 1;
            }
            check(sys::ghostty_render_state_clean(state));
        }
    }
}

pub struct RowView<'a> {
    row: sys::GhosttyRenderStateRowIterator,
    cells: sys::GhosttyRenderStateRowCells,
    _life: std::marker::PhantomData<&'a ()>,
}

impl RowView<'_> {
    fn get<T>(&self, data: sys::GhosttyRenderStateRowData, mut value: T) -> Option<T> {
        // SAFETY: the library writes one `T` during the call.
        found(unsafe {
            sys::ghostty_render_state_row_get(self.row, data, (&raw mut value).cast())
        })?;
        Some(value)
    }

    pub fn id(&self) -> RowId {
        let none = sys::GhosttyRenderStateRowId { bits: [0; 2] };
        RowId(self.get(sys::GHOSTTY_RENDER_STATE_ROW_DATA_ID, none).unwrap_or(none).bits)
    }

    /// Whether it may have changed since the last picture.
    pub fn changed(&self) -> bool {
        self.get(sys::GHOSTTY_RENDER_STATE_ROW_DATA_DIRTY, true).unwrap_or(true)
    }

    /// The selected columns.
    pub fn selected(&self) -> Option<Range<usize>> {
        let size = size_of::<sys::GhosttyRenderStateRowSelection>();
        let none = sys::GhosttyRenderStateRowSelection { size, start_x: 0, end_x: 0 };
        let range = self.get(sys::GHOSTTY_RENDER_STATE_ROW_DATA_SELECTION, none)?;
        Some(usize::from(range.start_x)..usize::from(range.end_x) + 1)
    }

    /// Whether the line goes on in the next row.
    pub fn wraps(&self) -> bool {
        let Some(raw) = self.get(sys::GHOSTTY_RENDER_STATE_ROW_DATA_RAW, 0) else { return false };
        let mut wraps = false;
        // SAFETY: the data is a `bool`.
        let read = unsafe {
            sys::ghostty_row_get(raw, sys::GHOSTTY_ROW_DATA_WRAP, (&raw mut wraps).cast())
        };
        found(read).is_some() && wraps
    }

    /// Replaces what is in `out`, whose memory is used again.
    pub fn read(&self, out: &mut Vec<Cell>) {
        out.clear();
        let mut cells = self.cells;
        let data = sys::GHOSTTY_RENDER_STATE_ROW_DATA_CELLS;
        // SAFETY: the handles are live and the types are those the data documents.
        unsafe {
            check(sys::ghostty_render_state_row_get(self.row, data, (&raw mut cells).cast()));
            while sys::ghostty_render_state_row_cells_next(cells) {
                out.push(read_cell(cells));
            }
        }
    }
}

/// # Safety
/// `cells` must be on a cell.
unsafe fn read_cell(cells: sys::GhosttyRenderStateRowCells) -> Cell {
    let mut raw: sys::GhosttyCell = 0;
    let data = sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW;
    check(unsafe { sys::ghostty_render_state_row_cells_get(cells, data, (&raw mut raw).cast()) });
    let mut cell = unsafe { cell(raw) };
    if unsafe { cell_data(raw, sys::GHOSTTY_CELL_DATA_HAS_STYLING, false) } {
        let mut style: sys::GhosttyStyle = unsafe { zeroed() };
        let data = sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE;
        let out = (&raw mut style).cast();
        check(unsafe { sys::ghostty_render_state_row_cells_get(cells, data, out) });
        let back = cell.style.back;
        cell.style = Style {
            text: ink(style.fg_color),
            back: ink(style.bg_color).or(back),
            line: ink(style.underline_color),
            flags: style.flags,
        };
    }
    let tag = unsafe { cell_data(raw, sys::GHOSTTY_CELL_DATA_CONTENT_TAG, 0) };
    if tag == sys::GHOSTTY_CELL_CONTENT_CODEPOINT_GRAPHEME {
        let mut all = [0_u32; 32];
        let mut buffer =
            sys::GhosttyCodepointBuffer { ptr: all.as_mut_ptr(), cap: all.len(), len: 0 };
        let data = sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF;
        // One longer than the buffer is not a character anyone reads. Its start will do.
        let out = (&raw mut buffer).cast();
        let _ = unsafe { sys::ghostty_render_state_row_cells_get(cells, data, out) };
        let len = buffer.len.min(all.len());
        cell.more = all[..len].iter().skip(1).filter_map(|c| char::from_u32(*c)).collect();
    }
    cell
}

/// # Safety
/// `T` must be the type the data documents.
unsafe fn cell_data<T>(raw: sys::GhosttyCell, data: sys::GhosttyCellData, mut value: T) -> T {
    check(unsafe { sys::ghostty_cell_get(raw, data, (&raw mut value).cast()) });
    value
}

/// What a cell holds by itself: its character, its width, and a background if it has no text.
///
/// # Safety
/// `raw` must come from the library.
pub(crate) unsafe fn cell(raw: sys::GhosttyCell) -> Cell {
    unsafe {
        let back = match cell_data(raw, sys::GHOSTTY_CELL_DATA_CONTENT_TAG, 0) {
            sys::GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE => {
                Some(Ink::Palette(cell_data(raw, sys::GHOSTTY_CELL_DATA_COLOR_PALETTE, 0)))
            }
            sys::GHOSTTY_CELL_CONTENT_BG_COLOR_RGB => {
                let none = Rgb::default().into();
                let rgb: sys::GhosttyColorRgb =
                    cell_data(raw, sys::GHOSTTY_CELL_DATA_COLOR_RGB, none);
                Some(Ink::Rgb(rgb.into()))
            }
            _ => None,
        };
        let wide = match cell_data(raw, sys::GHOSTTY_CELL_DATA_WIDE, 0) {
            sys::GHOSTTY_CELL_WIDE_NARROW => Wide::No,
            sys::GHOSTTY_CELL_WIDE_WIDE => Wide::Yes,
            _ => Wide::Spacer,
        };
        let c = char::from_u32(cell_data(raw, sys::GHOSTTY_CELL_DATA_CODEPOINT, 0));
        let style = Style { back, ..Style::default() };
        Cell { c: c.unwrap_or_default(), more: Vec::new(), wide, style }
    }
}

fn ink(color: sys::GhosttyStyleColor) -> Option<Ink> {
    // SAFETY: the tag says which field is set, and both are plain bytes.
    match u32::from(color.tag) {
        sys::GHOSTTY_STYLE_COLOR_PALETTE => Some(Ink::Palette(unsafe { color.value.palette })),
        sys::GHOSTTY_STYLE_COLOR_RGB => Some(Ink::Rgb(unsafe { color.value.rgb }.into())),
        _ => None,
    }
}
