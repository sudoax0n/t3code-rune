//! The mouse in a terminal: selecting, scrolling, opening links, and reporting to programs that
//! ask for it. Shift keeps the mouse from the program.

use std::time::Duration;

use rune::{Drag, Key as Press, Mods, Phase, PointerButton, PointerEvent, Tx, WheelEvent};
use t3_core::App;
use t3_ghostty::{Grain, KeyAction, MouseAction, MouseButton, Scroll};

use crate::keys::Stroke;
use crate::session::{self, Key};
use crate::{actions, hover, state, writer};

/// Holding a selection past the edge scrolls this often.
const EDGE_SCROLL: Duration = Duration::from_millis(30);
/// Rows a flick may send to a program as key presses or reports at once.
const MAX_WHEEL_ROWS: i32 = 40;
/// `Drag::data` while a press is selecting.
const SELECTING: f32 = 1.0;

fn button(button: PointerButton) -> Option<MouseButton> {
    Some(match button {
        PointerButton::Primary => MouseButton::Left,
        PointerButton::Middle => MouseButton::Middle,
        PointerButton::Secondary => MouseButton::Right,
        PointerButton::Back => MouseButton::Back,
        PointerButton::Forward => MouseButton::Forward,
        _ => return None,
    })
}

/// Tells the program, if it wants to hear of this. `button` is the one that did it or is held.
fn report(
    app: &mut App,
    key: &Key,
    action: MouseAction,
    button: Option<MouseButton>,
    (x, y): (f32, f32),
    mods: Mods,
    times: usize,
) {
    let Some(session) = session::get(app, key) else { return };
    let (data, binary) = {
        let mut engine = session.shared.engine.lock();
        let place = session.pane.mouse_place(x, y, &engine);
        let mods = t3_ghostty::Mods {
            shift: mods.shift,
            ctrl: mods.ctrl,
            alt: mods.alt,
            ..Default::default()
        };
        let held = action != MouseAction::Release && button.is_some();
        engine.mouse_input(action, button, place, mods, held)
    };
    writer::write(app, key, &data.repeat(times), binary);
}

pub fn drag(app: &mut App, tx: &mut Tx, key: &Key, drag: &mut Drag) {
    let Some(session) = session::get(app, key) else { return };
    match drag.phase {
        Phase::Down => press(app, tx, key, drag),
        Phase::Move => {
            if let Some(button) = session.pane.held {
                let at = (drag.x, drag.y);
                report(app, key, MouseAction::Move, Some(button), at, tx.mods(), 1);
            } else if drag.data == SELECTING {
                extend(app, tx, key, drag);
            }
        }
        Phase::Up => release(app, tx, key, drag),
    }
}

fn press(app: &mut App, tx: &mut Tx, key: &Key, drag: &mut Drag) {
    let (pressed, mods) = (tx.button(), tx.mods());
    let place = state::place_of(app, key);
    if state::layout(app, &place).active.as_deref() != Some(&*key.id) {
        state::change(app, &place, |layout| layout.activate(&key.id));
    }
    tx.focus(key.element(), false);
    if pressed == PointerButton::Primary && mods.cmd {
        hover::update(app, key, Some((drag.x, drag.y)));
    }
    let Some(session) = session::get_mut(app, key) else { return };
    let pane = &mut session.pane;
    pane.rang = false;
    if pressed == PointerButton::Primary && mods.cmd && pane.link.is_some() {
        pane.pressed = pane.link.as_ref().map(|(_, target)| target.clone());
        return;
    }
    if session.shared.engine.lock().mouse() && !mods.shift {
        if let Some(button) = button(pressed) {
            pane.held = Some(button);
            report(app, key, MouseAction::Press, Some(button), (drag.x, drag.y), mods, 1);
        }
        return;
    }
    match pressed {
        PointerButton::Primary => {}
        PointerButton::Middle => {
            let key = key.clone();
            tx.read_primary_selection(move |app: &mut App, text, _: &mut Tx| {
                actions::paste_text(app, &key, text.as_deref().unwrap_or_default());
            });
            return;
        }
        _ => return,
    }
    let grain = match (drag.clicks.saturating_sub(1)) % 3 {
        1 => Grain::Word,
        2 => Grain::Line,
        _ => Grain::Cell,
    };
    let mut engine = session.shared.engine.lock();
    let at = session.pane.pointer(drag.x, drag.y, &engine);
    // Shift takes the selection there is to the pointer.
    let extends = mods.shift && drag.clicks == 1 && engine.has_selection();
    if !(extends && engine.drag(at, mods.alt)) {
        engine.press(at, grain);
    }
    drag.data = SELECTING;
}

fn extend(app: &mut App, tx: &mut Tx, key: &Key, drag: &Drag) {
    let Some(session) = session::get(app, key) else { return };
    let outside = session.pane.rows_outside(drag.y);
    let mut engine = session.shared.engine.lock();
    if outside != 0 {
        if tx.drag_repeat() {
            engine.scroll(Scroll::By(outside.clamp(-6, 6) as isize));
        }
        tx.drag_repeat_after(EDGE_SCROLL);
    }
    let at = session.pane.pointer(drag.x, drag.y, &engine);
    engine.drag(at, tx.mods().alt);
}

fn release(app: &mut App, tx: &mut Tx, key: &Key, drag: &Drag) {
    let Some(session) = session::get_mut(app, key) else { return };
    let pane = &mut session.pane;
    if let Some(target) = pane.pressed.take() {
        let still = pane.link.as_ref().is_some_and(|(_, now)| *now == target);
        let travelled = drag.dx.hypot(drag.dy);
        if !drag.cancelled() && still && travelled < 5.0 {
            hover::open(app, tx, key, target);
        }
        return;
    }
    if let Some(button) = pane.held.take() {
        let at = (drag.x, drag.y);
        return report(app, key, MouseAction::Release, Some(button), at, tx.mods(), 1);
    }
    if drag.data == SELECTING && session.shared.engine.lock().has_selection() {
        let key = key.clone();
        tx.offer_primary_selection(move |app: &App| {
            let text = session::get(app, &key).and_then(|s| s.shared.engine.lock().selected_text());
            text.unwrap_or_default()
        });
    }
}

pub fn moved(app: &mut App, tx: &mut Tx, key: &Key, event: PointerEvent) {
    let Some(session) = session::get(app, key).filter(|_| !event.pressing) else { return };
    let at = (event.x, event.y);
    let (cell, hears) = {
        let engine = session.shared.engine.lock();
        (session.pane.cell_at(at.0, at.1, engine.size()), engine.hover())
    };
    let before = session
        .pane
        .over
        .map(|(x, y)| session.pane.cell_at(x, y, session.shared.engine.lock().size()));
    if before != Some(cell) || session.pane.link.is_none() {
        hover::update(app, key, Some(at));
    }
    if hears && !tx.mods().shift {
        report(app, key, MouseAction::Move, None, at, tx.mods(), 1);
    }
}

/// Whole rows to scroll now, up being positive. The rest is kept for the next event.
fn rows(kept: &mut f32, points: f32, row: f32) -> i32 {
    // Turning around should not first undo what was left over.
    if *kept * points < 0.0 {
        *kept = 0.0;
    }
    *kept += points / row.max(1.0);
    let whole = kept.trunc();
    *kept -= whole;
    whole as i32
}

pub fn wheel(app: &mut App, key: &Key, event: &WheelEvent) -> bool {
    let Some(session) = session::get_mut(app, key) else { return false };
    let points = event.unrouted_dy.unwrap_or(event.dy);
    if points == 0.0 {
        return false;
    }
    let row = session.pane.cell[1];
    let rows = rows(&mut session.pane.wheel, points, row);
    let mut engine = session.shared.engine.lock();
    let program = engine.mouse() && !event.mods.shift;
    if !program && !engine.wheel_presses_keys() {
        engine.scroll(Scroll::By(-rows as isize));
        drop(engine);
        if rows != 0 {
            let over = session.pane.over;
            hover::update(app, key, over);
        }
        return true;
    }
    let count = rows.clamp(-MAX_WHEEL_ROWS, MAX_WHEEL_ROWS).unsigned_abs() as usize;
    if program {
        drop(engine);
        let button = if rows > 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
        let at = (event.x, event.y);
        report(app, key, MouseAction::Press, Some(button), at, event.mods, count);
        return true;
    }
    let arrow = if rows > 0 { Press::Up } else { Press::Down };
    let stroke = Stroke {
        key: &arrow,
        mods: Mods::NONE,
        base: None,
        physical: None,
        action: KeyAction::Press,
        mac: false,
        num_lock: false,
    };
    let data = stroke.send(|press| engine.key(press)).unwrap_or_default();
    drop(engine);
    writer::write(app, key, &data.repeat(count), false);
    true
}

#[cfg(test)]
mod tests {
    use super::rows;

    #[test]
    fn small_scrolls_add_up_and_turning_around_starts_over() {
        let mut kept = 0.0;
        assert_eq!([rows(&mut kept, 9.0, 20.0), rows(&mut kept, 9.0, 20.0)], [0, 0]);
        assert_eq!(rows(&mut kept, 9.0, 20.0), 1);
        assert_eq!(rows(&mut kept, -20.0, 20.0), -1);
    }
}
