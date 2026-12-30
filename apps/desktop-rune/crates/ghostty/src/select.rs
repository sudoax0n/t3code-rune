//! Reading the buffer beyond the picture: selections, searches, whole lines and links.
//!
//! Rows are counted from the oldest one kept, as in [`Scrollbar`](crate::Scrollbar).

use std::ops::Range;
use std::ptr::{null, null_mut};

use crate::picture::{Cell, cell};
use crate::{Terminal, YES, bytes, check, collect, found, string, sys};

/// How much one step of a selection takes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grain {
    Cell,
    Word,
    Line,
}

/// The pointer over the visible cells.
#[derive(Clone, Copy, Debug)]
pub struct Pointer {
    pub column: u16,
    pub row: u16,
    /// Its place from the first cell's corner, and the size of a cell and of them all, in device
    /// pixels.
    pub x: f64,
    pub y: f64,
    pub cell_width: u32,
    pub height: u32,
}

/// Cells from `start` to `end`, both included, as `(row, column)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    pub start: (usize, usize),
    pub end: (usize, usize),
    pub current: bool,
}

pub(crate) struct Handles {
    gesture: sys::GhosttySelectionGesture,
    press: sys::GhosttySelectionGestureEvent,
    drag: sys::GhosttySelectionGestureEvent,
    search: sys::GhosttySearch,
}

impl Handles {
    /// # Safety
    /// `terminal` must be live.
    pub unsafe fn new(terminal: sys::GhosttyTerminal) -> Self {
        let mut this =
            Self { gesture: null_mut(), press: null_mut(), drag: null_mut(), search: null_mut() };
        let press = sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_PRESS;
        let drag = sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_DRAG;
        unsafe {
            check(sys::ghostty_selection_gesture_new(null(), &mut this.gesture));
            check(sys::ghostty_selection_gesture_event_new(null(), &mut this.press, press));
            check(sys::ghostty_selection_gesture_event_new(null(), &mut this.drag, drag));
            check(sys::ghostty_search_new(null(), &mut this.search, terminal));
        }
        this
    }

    /// # Safety
    /// `terminal` must be live, and nothing may use the handles afterwards.
    pub unsafe fn free(&mut self, terminal: sys::GhosttyTerminal) {
        unsafe {
            sys::ghostty_search_free(self.search);
            sys::ghostty_selection_gesture_event_free(self.press);
            sys::ghostty_selection_gesture_event_free(self.drag);
            sys::ghostty_selection_gesture_free(self.gesture, terminal);
        }
    }

    /// `T` must be the type the data documents.
    fn searched<T>(&self, data: sys::GhosttySearchData, mut value: T) -> Option<T> {
        // SAFETY: the library writes one `T` during the call.
        found(unsafe { sys::ghostty_search_get(self.search, data, (&raw mut value).cast()) })?;
        Some(value)
    }
}

/// `T` must be the type the option documents.
fn describe<T>(
    event: sys::GhosttySelectionGestureEvent,
    option: sys::GhosttySelectionGestureEventOption,
    value: &T,
) {
    // SAFETY: the library copies the value during the call.
    check(unsafe {
        sys::ghostty_selection_gesture_event_set(event, option, (&raw const *value).cast())
    });
}

const NOTHING: sys::GhosttyGridRef = sys::GhosttyGridRef { node: null_mut(), x: 0, y: 0 };
const NO_SELECTION: sys::GhosttySelection =
    sys::GhosttySelection { start: NOTHING, end: NOTHING, rectangle: false };

// The references these take and give die with the next change to the terminal. None leaves this file.
impl Terminal {
    fn reference(
        &self,
        tag: sys::GhosttyPointTag,
        row: usize,
        column: usize,
    ) -> Option<sys::GhosttyGridRef> {
        let coordinate = sys::GhosttyPointCoordinate { x: column as u16, y: row as u32 };
        let point = sys::GhosttyPoint { tag, value: sys::GhosttyPointValue { coordinate } };
        let mut reference = NOTHING;
        // SAFETY: `reference` outlives the call.
        found(unsafe { sys::ghostty_terminal_grid_ref(self.raw, point, &mut reference) })?;
        Some(reference)
    }

    fn place(&self, reference: &sys::GhosttyGridRef) -> Option<(usize, usize)> {
        let mut at = sys::GhosttyPointCoordinate { x: 0, y: 0 };
        let tag = sys::GHOSTTY_POINT_TAG_SCREEN;
        // SAFETY: the reference is fresh, and `at` outlives the call.
        found(unsafe {
            sys::ghostty_terminal_point_from_grid_ref(self.raw, reference, tag, &mut at)
        })?;
        Some((at.y as usize, usize::from(at.x)))
    }

    fn selection(&self) -> Option<sys::GhosttySelection> {
        let selection = self.get(sys::GHOSTTY_TERMINAL_DATA_SELECTION, NO_SELECTION)?;
        let mut ordered = NO_SELECTION;
        let forward = sys::GHOSTTY_SELECTION_ORDER_FORWARD;
        // SAFETY: the selection is fresh, and `ordered` outlives the call.
        found(unsafe {
            sys::ghostty_terminal_selection_ordered(self.raw, &selection, forward, &mut ordered)
        })?;
        Some(ordered)
    }

    fn install(&mut self, selection: Option<sys::GhosttySelection>) {
        let option = sys::GHOSTTY_TERMINAL_OPT_SELECTION;
        let value = selection.as_ref().map_or(null(), |selection| &raw const *selection);
        // SAFETY: the selection is fresh, or null to clear it. The library copies it.
        check(unsafe { sys::ghostty_terminal_set(self.raw, option, value.cast()) });
    }

    /// Runs one step of a mouse selection and shows what it selects.
    fn gesture(&mut self, event: sys::GhosttySelectionGestureEvent) -> bool {
        let mut selection = NO_SELECTION;
        let gesture = self.select.gesture;
        // SAFETY: the handles are live, and `selection` outlives the call.
        let result = unsafe {
            sys::ghostty_selection_gesture_event(gesture, self.raw, event, &mut selection)
        };
        let selects = found(result).is_some();
        self.install(selects.then_some(selection));
        selects
    }

    /// Starts a selection. A word or line is selected at once.
    pub fn press(&mut self, at: Pointer, grain: Grain) {
        let viewport = sys::GHOSTTY_POINT_TAG_VIEWPORT;
        let (row, column) = (usize::from(at.row), usize::from(at.column));
        let Some(reference) = self.reference(viewport, row, column) else { return };
        let behavior = match grain {
            Grain::Cell => sys::GHOSTTY_SELECTION_GESTURE_BEHAVIOR_CELL,
            Grain::Word => sys::GHOSTTY_SELECTION_GESTURE_BEHAVIOR_WORD,
            Grain::Line => sys::GHOSTTY_SELECTION_GESTURE_BEHAVIOR_LINE,
        };
        // The caller counts clicks, so every press is a first one here.
        let behaviors = sys::GhosttySelectionGestureBehaviors {
            single_click: behavior,
            double_click: behavior,
            triple_click: behavior,
        };
        let event = self.select.press;
        describe(event, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &reference);
        describe(event, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_BEHAVIORS, &behaviors);
        let position = sys::GhosttySurfacePosition { x: at.x, y: at.y };
        describe(event, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &position);
        self.gesture(event);
    }

    /// Takes the selection from where it was started to here. Says whether anything is selected.
    pub fn drag(&mut self, to: Pointer, block: bool) -> bool {
        let viewport = sys::GHOSTTY_POINT_TAG_VIEWPORT;
        let (row, column) = (usize::from(to.row), usize::from(to.column));
        let Some(reference) = self.reference(viewport, row, column) else { return false };
        let geometry = sys::GhosttySelectionGestureGeometry {
            columns: u32::from(self.columns()),
            cell_width: to.cell_width.max(1),
            padding_left: 0,
            screen_height: to.height.max(1),
        };
        let event = self.select.drag;
        describe(event, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &reference);
        describe(event, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_GEOMETRY, &geometry);
        describe(event, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_RECTANGLE, &block);
        let position = sys::GhosttySurfacePosition { x: to.x, y: to.y };
        describe(event, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &position);
        self.gesture(event)
    }

    pub fn select_all(&mut self) {
        let mut all = NO_SELECTION;
        // SAFETY: `all` outlives the call.
        let result = unsafe { sys::ghostty_terminal_select_all(self.raw, &mut all) };
        self.install(found(result).map(|()| all));
    }

    pub fn clear_selection(&mut self) {
        self.install(None);
    }

    pub fn has_selection(&self) -> bool {
        self.get(sys::GHOSTTY_TERMINAL_DATA_SELECTION, NO_SELECTION).is_some()
    }

    /// The rows the selection covers.
    pub fn selected_rows(&self) -> Option<Range<usize>> {
        let selection = self.selection()?;
        Some(self.place(&selection.start)?.0..self.place(&selection.end)?.0 + 1)
    }

    /// The selected text as people expect it copied: wrapped lines joined, and no trailing spaces.
    pub fn selected_text(&self) -> Option<String> {
        self.text(self.selection()?)
    }

    /// The last rows of the selected text, however long the rest is.
    pub fn selected_end(&self, rows: usize) -> Option<String> {
        let mut selection = self.selection()?;
        let (first, column) = self.place(&selection.start)?;
        let start = (self.place(&selection.end)?.0 + 1).saturating_sub(rows);
        if first < start {
            let column = if selection.rectangle { column } else { 0 };
            selection.start = self.reference(sys::GHOSTTY_POINT_TAG_SCREEN, start, column)?;
        }
        self.text(selection)
    }

    /// Everything, for tests.
    pub fn all_text(&self) -> String {
        let mut all = NO_SELECTION;
        // SAFETY: `all` outlives the call.
        let result = unsafe { sys::ghostty_terminal_select_all(self.raw, &mut all) };
        found(result).and_then(|()| self.text(all)).unwrap_or_default()
    }

    fn text(&self, selection: sys::GhosttySelection) -> Option<String> {
        let mut formatter = null_mut();
        let (mut data, mut len) = (null_mut(), 0);
        let plain = sys::GHOSTTY_FORMATTER_FORMAT_PLAIN;
        // SAFETY: the selection is fresh, each option gets the type it documents, and the text is
        // copied before it is freed the way it was made.
        unsafe {
            check(sys::ghostty_formatter_terminal_new(null(), &mut formatter, self.raw));
            let set = |option, value| check(sys::ghostty_formatter_set(formatter, option, value));
            set(sys::GHOSTTY_FORMATTER_OPT_EMIT, (&raw const plain).cast());
            set(sys::GHOSTTY_FORMATTER_OPT_UNWRAP, (&raw const YES).cast());
            set(sys::GHOSTTY_FORMATTER_OPT_TRIM, (&raw const YES).cast());
            set(sys::GHOSTTY_FORMATTER_OPT_SELECTION, (&raw const selection).cast());
            let result =
                sys::ghostty_formatter_format_alloc(formatter, null(), &mut data, &mut len);
            sys::ghostty_formatter_free(formatter);
            found(result)?;
            let text = bytes(sys::GhosttyString { ptr: data, len });
            let text = String::from_utf8_lossy(text).into_owned();
            sys::ghostty_free(null(), data, len);
            Some(text)
        }
    }

    /// Finds text, whatever its case, in the screen and history. The same text again takes in what
    /// was printed since, and empty text ends the search.
    pub fn find(&mut self, text: &str) {
        let text = string(text.as_bytes());
        let option = sys::GHOSTTY_SEARCH_OPT_NEEDLE;
        // SAFETY: the library copies the text during the call.
        check(unsafe {
            sys::ghostty_search_set(self.select.search, option, (&raw const text).cast())
        });
        // SAFETY: the handle and its terminal are live.
        check(unsafe { sys::ghostty_search_run(self.select.search) });
    }

    /// Goes to the next match towards the oldest line, or towards the newest, and shows it.
    pub fn find_next(&mut self, older: bool) {
        let search = self.select.search;
        // SAFETY: the handle and its terminal are live. No match is not a failure.
        let _ = unsafe {
            if older {
                sys::ghostty_search_select_next(search)
            } else {
                sys::ghostty_search_select_prev(search)
            }
        };
    }

    /// How many matches there are, and which one is current, counted from the oldest.
    pub fn found(&self) -> (usize, Option<usize>) {
        let total = self.select.searched(sys::GHOSTTY_SEARCH_DATA_TOTAL_MATCHES, 0_usize);
        let total = total.unwrap_or(0);
        let index = self.select.searched(sys::GHOSTTY_SEARCH_DATA_SELECTED_INDEX, 0_usize);
        (total, index.and_then(|index| (total).checked_sub(index + 1)))
    }

    /// The matches on screen.
    pub fn matches(&mut self) -> Vec<Match> {
        // The library lists them for the view as of the last feed.
        // SAFETY: the handle and its terminal are live.
        check(unsafe { sys::ghostty_search_feed(self.select.search) });
        let data = sys::GHOSTTY_SEARCH_DATA_VIEWPORT_MATCHES;
        let mut list: Vec<sys::GhosttySelection> = vec![NO_SELECTION; 256];
        let mut buffer = sys::GhosttySelectionBuffer { ptr: list.as_mut_ptr(), cap: 256, len: 0 };
        for _ in 0..2 {
            // SAFETY: the buffer describes `list`.
            let result = unsafe {
                sys::ghostty_search_get(self.select.search, data, (&raw mut buffer).cast())
            };
            if result != sys::GHOSTTY_OUT_OF_SPACE {
                break;
            }
            list.resize(buffer.len, NO_SELECTION);
            buffer =
                sys::GhosttySelectionBuffer { ptr: list.as_mut_ptr(), cap: list.len(), len: 0 };
        }
        list.truncate(buffer.len);
        let span = |selection: &sys::GhosttySelection| {
            Some((self.place(&selection.start)?, self.place(&selection.end)?))
        };
        let current = sys::GHOSTTY_SEARCH_DATA_SELECTED_MATCH;
        let current = self.select.searched(current, NO_SELECTION).as_ref().and_then(span);
        let found = list.iter().filter_map(span);
        found
            .map(|(start, end)| Match { start, end, current: current == Some((start, end)) })
            .collect()
    }

    /// One row's characters, without their looks, and whether the line goes on in the next row.
    pub fn row(&self, row: usize) -> Option<(Vec<Cell>, bool)> {
        let screen = sys::GHOSTTY_POINT_TAG_SCREEN;
        let first = self.reference(screen, row, 0)?;
        let (mut raw, mut wraps) = (0, false);
        let columns = usize::from(self.columns());
        // SAFETY: the references are fresh, and the data is of the documented type.
        unsafe {
            check(sys::ghostty_grid_ref_row(&first, &mut raw));
            let wrap = sys::GHOSTTY_ROW_DATA_WRAP;
            check(sys::ghostty_row_get(raw, wrap, (&raw mut wraps).cast()));
            let cells = (0..columns).filter_map(|column| {
                let reference = self.reference(screen, row, column)?;
                let mut raw = 0;
                check(sys::ghostty_grid_ref_cell(&reference, &mut raw));
                Some(cell(raw))
            });
            Some((cells.collect(), wraps))
        }
    }

    /// The address a program marked a cell with (OSC 8).
    pub fn link(&self, row: usize, column: usize) -> Option<String> {
        let reference = self.reference(sys::GHOSTTY_POINT_TAG_SCREEN, row, column)?;
        // SAFETY: the reference is fresh, and the library stays within the room it is given.
        let address = collect(|out, room, len| unsafe {
            sys::ghostty_grid_ref_hyperlink_uri(&reference, out, room, len)
        });
        String::from_utf8(address).ok().filter(|address| !address.is_empty())
    }
}
