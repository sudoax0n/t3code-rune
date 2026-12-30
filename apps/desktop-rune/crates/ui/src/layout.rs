use std::ops::RangeInclusive;

use rune::{Cursor, Drag, El, Phase, Tx, col, el, row, text};
use rune_kit::{ScrollBar, ScrollBarStyle};
use t3_core::App;

use crate::button::disclosure_chevron;
use crate::{font, motion};

/// A hairline across a column.
pub fn separator(app: &App) -> El {
    el().w_full().h(1.0).fill(app.colors.hairline).role("separator")
}

/// A hairline between items of a row.
pub fn vertical_separator(app: &App, height: f32) -> El {
    el().w(1.0).h(height).fill(app.colors.border).role("separator")
}

/// Gives a scrolling element a bar that stays in view while there is more than fits, for people who
/// cannot use a wheel or a trackpad. The kit's own thumb is too faint to find at rest.
pub fn scroll_bar(app: &App, viewport: El) -> El {
    let c = &app.colors;
    let style = ScrollBarStyle::from_kit(&app.kit).inside().always_visible();
    viewport.scroll_bar_styled(style.thumb(c.text_faint).thumb_hover(c.text_muted))
}

/// A raised box with a hairline edge. Add your own padding and children.
pub fn card(app: &App) -> El {
    col().w_full().radius(12.0).fill(app.colors.surface).border(1.0, app.colors.hairline)
}

/// The quiet name above a group.
pub fn section_label(app: &App, label: &str) -> El {
    text(label).font(font::LABEL).color(app.colors.text_faint).truncate().label(label)
}

/// A titled section that opens and closes in place. You keep `open`; `accessory` sits before the
/// chevron, usually a count. Pass the content even while closed so it can animate.
pub fn collapsible(
    app: &App,
    key: &str,
    label: &str,
    open: bool,
    accessory: Option<El>,
    content: El,
    toggle: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let header = row()
        .key(format!("{key}-header"))
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .items_center()
        .radius(6.0)
        .role("button")
        .label(label)
        .expanded(open)
        .focusable(true)
        .press_on_return()
        .hover_fill(app.colors.row_hover)
        .focus_ring(1.5, -1.5, app.colors.focus)
        .on_press(toggle)
        .child(section_label(app, label).shrink())
        .child(el().grow(1.0))
        .children(accessory)
        .child(disclosure_chevron(app, open, 12.0));
    col().key(key.to_owned()).w_full().child(header).child(motion::expand(
        format!("{key}-body"),
        open,
        content,
    ))
}

/// Which way a [`SplitHandle`] is dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitAxis {
    /// Between panes side by side.
    Horizontal,
    /// Between panes above one another.
    Vertical,
}

type Resize = Box<dyn Fn(&mut App, f32, bool, &mut Tx)>;

/// The line between two panes that resizes one of them. Place it as a sibling between them.
///
/// ```ignore
/// SplitHandle::new("sidebar-edge", SplitAxis::Horizontal, width, 200.0..=480.0)
///     .reset(256.0)
///     .on_resize(|app, width, done, tx| resize(app, width, done, tx))
///     .build(app)
/// ```
#[must_use]
pub struct SplitHandle {
    key: String,
    axis: SplitAxis,
    size: f32,
    range: RangeInclusive<f32>,
    after: bool,
    reset: Option<f32>,
    gap: Option<f32>,
    resize: Option<Resize>,
}

impl SplitHandle {
    /// `size` is the resized pane's current size.
    pub fn new(
        key: impl Into<String>,
        axis: SplitAxis,
        size: f32,
        range: RangeInclusive<f32>,
    ) -> Self {
        Self {
            key: key.into(),
            axis,
            size,
            range,
            after: false,
            reset: None,
            gap: None,
            resize: None,
        }
    }

    /// The resized pane comes after the handle: a right panel or a bottom drawer.
    pub fn resizes_next(mut self) -> Self {
        self.after = true;
        self
    }

    /// The size a double click returns to.
    pub fn reset(mut self, size: f32) -> Self {
        self.reset = Some(size);
        self
    }

    /// Fills a gap this wide between two cards, with a small grip in place of the line.
    pub fn gap(mut self, width: f32) -> Self {
        self.gap = Some(width);
        self
    }

    /// Gets each size while dragging, and `true` once it is let go, which is when to save.
    pub fn on_resize(mut self, resize: impl Fn(&mut App, f32, bool, &mut Tx) + 'static) -> Self {
        self.resize = Some(Box::new(resize));
        self
    }

    pub fn build(self, app: &App) -> El {
        let c = &app.colors;
        let across = self.axis == SplitAxis::Horizontal;
        let line = el().fill(c.hairline).group_fill(c.accent);
        // The line is one point; the part that can be grabbed reaches past it on both sides.
        let (line, grab, handle, cursor) = if across {
            (
                line.w(1.0).h_full(),
                el().absolute(-4.0, 0.0).w(9.0).h_full(),
                row().w(1.0).h_full(),
                Cursor::ResizeColumn,
            )
        } else {
            (
                line.h(1.0).w_full(),
                el().absolute(0.0, -4.0).h(9.0).w_full(),
                col().h(1.0).w_full(),
                Cursor::ResizeRow,
            )
        };
        let handle = match self.gap {
            Some(width) if across => handle.w(width).center(),
            Some(width) => handle.h(width).center(),
            None => handle,
        };
        let (line, grab) = match self.gap {
            Some(width) => {
                let (long, thick) = (32.0, 3.0);
                let (w, h) = if across { (thick, long) } else { (long, thick) };
                let grip = el().size(w, h).radius(thick / 2.0).fill(c.text.alpha(0.3));
                let middle = (width - 9.0) / 2.0;
                let grab =
                    if across { grab.absolute(middle, 0.0) } else { grab.absolute(0.0, middle) };
                (grip.group_fill(c.accent), grab)
            }
            None => (line, grab),
        };
        let (size, range, after, reset, resize) =
            (self.size, self.range, self.after, self.reset, self.resize);
        let drag = move |app: &mut App, drag: &mut Drag, tx: &mut Tx| {
            let Some(resize) = &resize else { return };
            if drag.phase == Phase::Down {
                drag.data = size;
                if let Some(reset) = reset.filter(|_| drag.clicks == 2) {
                    drag.data = reset;
                    tx.animated();
                    resize(app, reset, true, tx);
                }
                return;
            }
            let travel = if across { drag.dx } else { drag.dy };
            let next = drag.data + if after { -travel } else { travel };
            tx.instant();
            resize(app, next.clamp(*range.start(), *range.end()), drag.phase == Phase::Up, tx);
        };
        handle.key(self.key.clone()).hover_group().child(line).child(
            grab.key(format!("{}-grab", self.key))
                .hit()
                .cursor(cursor)
                .role("separator")
                .preserve_focus_on_press(true)
                .on_drag(drag),
        )
    }
}
