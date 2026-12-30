//! The horizontal strip shared by thread panels and the pull requests page.

use rune::{Anim, Drag, DragAutoScroll, El, Phase, Spring, SpringPair, Transition, Tx, el, row};
use t3_core::{App, motion};

pub const GAP: f32 = 2.0;
const DRAG_START: f32 = 6.0;

pub fn strip(key: &str, label: String, tabs: impl IntoIterator<Item = El>) -> El {
    row()
        .key(key.to_owned())
        .shrink()
        .min_w(0.0)
        .h(32.0)
        .scroll_x()
        .scroll_x_wheel(true)
        .scroll_edge_fade(20.0)
        .scroll_drag_auto_scroll(DragAutoScroll::new(48.0, 900.0).on_pointer_drag(true))
        .role("tablist")
        .label(label)
        .child(row().gap(GAP).h_full().items_center().children(tabs))
}

pub fn tab(app: &App, key: String, label: String, active: bool) -> El {
    row()
        .key(key)
        .h(28.0)
        .max_w(168.0)
        .pl(8.0)
        .pr(if active { 4.0 } else { 10.0 })
        .gap(6.0)
        .items_center()
        .radius(8.0)
        .hover_group()
        .role("tab")
        .a11y_selected(active)
        .label(label)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, -1.5, app.colors.focus)
        .click_slop(DRAG_START)
}

pub fn contents(
    tab: El,
    active: bool,
    mark: El,
    close_button: El,
    title: El,
    dot: Option<El>,
) -> El {
    let lead = el().key("lead").size(14.0, 14.0).shrink_by(0.0);
    let (lead, end) = if active {
        (lead.child(mark), Some(close_button))
    } else {
        (
            lead.child(mark.group_opacity(1.0, 0.0))
                .child(close_button.absolute(-3.0, -3.0).group_opacity(0.0, 1.0)),
            None,
        )
    };
    tab.child(lead).child(title).children(dot).children(end)
}

pub struct Dragging {
    pub id: String,
    from: usize,
    pub to: usize,
    dx: f32,
    /// Where the strip was scrolled to when the drag began.
    scroll: f32,
}

pub fn position(tab: El, held: Option<&Dragging>, id: &str, index: usize, widths: &[f32]) -> El {
    // A closed tab goes at once, or the next one would slide over its fading title.
    let tab = tab
        .frame_motion(motion::CONTROL)
        .transition(Transition::opacity().springs(SpringPair::new(motion::CONTROL, Spring::NONE)));
    match held {
        Some(held) if held.id == id => {
            tab.offset(held.dx, 0.0).offset_motion(Anim::INSTANT).paint_order(1)
        }
        Some(held) if held.from < widths.len() => tab
            .offset(shift(widths, GAP, held.from, held.to, index), 0.0)
            .offset_motion(motion::CONTROL),
        _ => tab.offset(0.0, 0.0).offset_motion(motion::CONTROL),
    }
}

/// Returns the move once, on release. A click or cancelled drag leaves the order alone.
pub fn drag(
    dragging: &mut Option<Dragging>,
    pointer: &Drag,
    tx: &mut Tx,
    scroll: f32,
    id: &str,
    index: usize,
    widths: &[f32],
) -> Option<Dragging> {
    match pointer.phase {
        Phase::Down => tx.live_only(),
        Phase::Move => {
            if dragging.is_none() && pointer.dx.abs() < DRAG_START {
                tx.live_only();
                return None;
            }
            let held = dragging.get_or_insert_with(|| Dragging {
                id: id.to_owned(),
                from: index,
                to: index,
                dx: 0.0,
                scroll,
            });
            if held.from < widths.len() {
                held.dx = pointer.dx + scroll - held.scroll;
                held.to = landing(widths, GAP, held.from, held.dx);
            }
            tx.animated();
        }
        Phase::Up => {
            let Some(held) = dragging.take() else {
                tx.live_only();
                return None;
            };
            tx.animated();
            if !pointer.cancelled() && held.to != held.from {
                return Some(held);
            }
        }
    }
    None
}

/// The place in the row the tab at `from` takes after moving `dx`: past each neighbour whose
/// middle its leading edge has crossed.
fn landing(widths: &[f32], gap: f32, from: usize, dx: f32) -> usize {
    let left = |index: usize| widths[..index].iter().map(|width| width + gap).sum::<f32>();
    let middle = |index: usize| left(index) + widths[index] / 2.0;
    let start = left(from) + dx;
    let end = start + widths[from];
    let after = (from + 1..widths.len()).filter(|&index| end > middle(index)).count();
    let before = (0..from).filter(|&index| start < middle(index)).count();
    from + after - before
}

/// How far the tab at `index` steps aside while the one at `from` hovers over `to`.
fn shift(widths: &[f32], gap: f32, from: usize, to: usize, index: usize) -> f32 {
    let room = widths[from] + gap;
    if from < index && index <= to {
        -room
    } else if to <= index && index < from {
        room
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTHS: [f32; 4] = [60.0, 100.0, 40.0, 80.0];

    #[test]
    fn a_tab_lands_past_each_neighbour_it_half_covers() {
        let land = |from, dx| landing(&WIDTHS, 2.0, from, dx);
        assert_eq!(land(0, 0.0), 0);
        assert_eq!(land(0, 51.0), 0);
        assert_eq!(land(0, 53.0), 1);
        assert_eq!(land(0, 1000.0), 3);
        assert_eq!(land(3, -21.0), 3);
        assert_eq!(land(3, -23.0), 2);
        assert_eq!(land(2, -1000.0), 0);
    }

    #[test]
    fn only_the_tabs_between_step_aside() {
        let shifts = |from, to| [0, 1, 2, 3].map(|index| shift(&WIDTHS, 2.0, from, to, index));
        assert_eq!(shifts(0, 2), [0.0, -62.0, -62.0, 0.0]);
        assert_eq!(shifts(3, 1), [0.0, 82.0, 82.0, 0.0]);
        assert_eq!(shifts(1, 1), [0.0; 4]);
    }
}
