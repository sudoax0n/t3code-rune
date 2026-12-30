//! The keyboard and input methods in a terminal.

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::term::TermMode;
use rune::{Ime, Key as Press, KeyEvent, KeyPlatform, Mods, Tx};
use t3_core::App;

use crate::keys::{Kind, Stroke, encode};
use crate::session::{self, Key};
use crate::state::Terminals;
use crate::{actions, find, writer};

/// Command on a Mac, Control elsewhere, whatever else is held.
fn primary(mods: Mods, mac: bool) -> bool {
    if mac { mods.cmd && !mods.ctrl } else { mods.ctrl && !mods.logo }
}

/// Shortcuts the terminal keeps for itself, as other terminals on the platform do.
fn shortcut(
    app: &mut App,
    tx: &mut Tx,
    key: &Key,
    event: &KeyEvent,
    platform: KeyPlatform,
) -> bool {
    let Mods { shift, alt, ctrl, .. } = event.mods;
    let mac = platform == KeyPlatform::Mac;
    let plain = primary(event.mods, mac) && !alt;
    let own = plain && (mac || shift);
    match &event.key {
        Press::Command('c') if own => {
            actions::copy(app, tx, key);
        }
        // Copying lets go of the selection, so the next press interrupts the program.
        Press::Command('c') if plain => {
            let copied = actions::copy(app, tx, key);
            if copied && let Some(session) = session::get(app, key) {
                session.shared.engine.lock().term.selection = None;
            }
            return copied;
        }
        Press::Command('v') if own => actions::paste(tx, key),
        // Linux terminals leave Control+V to the shell.
        Press::Command('v') if plain && platform == KeyPlatform::Windows => {
            actions::paste(tx, key);
        }
        Press::Command('a') if own => actions::select_all(app, key),
        Press::Command('f') if own => actions::find_in(app, tx, key),
        Press::Insert if ctrl && !shift && !alt => {
            return actions::copy(app, tx, key);
        }
        Press::Insert if shift && !ctrl && !alt => actions::paste(tx, key),
        _ => return false,
    }
    true
}

/// Moving through the history. A full screen program gets these keys itself.
fn scrolling(event: &KeyEvent, mac: bool) -> Option<Scroll> {
    let mods = event.mods;
    let page = mods == Mods { shift: true, ..Mods::NONE };
    let jump = mods.shift && !mods.alt && primary(mods, mac);
    Some(match event.key {
        Press::PageUp if page => Scroll::PageUp,
        Press::PageDown if page => Scroll::PageDown,
        Press::Home if jump => Scroll::Top,
        Press::End if jump => Scroll::Bottom,
        _ => return None,
    })
}

/// Editing keys a Mac or a text field has that shells know under other names.
fn editing(event: &KeyEvent, mac: bool, alt_screen: bool) -> Option<&'static str> {
    let Mods { shift, cmd, alt, ctrl, .. } = event.mods;
    if mac && cmd && !shift && !alt && !ctrl {
        return Some(match event.key {
            Press::Left => "\x01",
            Press::Right => "\x05",
            Press::Backspace => "\x15",
            Press::Command('k') => "\x0c",
            _ => return None,
        });
    }
    if alt && !shift && !ctrl && !cmd && !alt_screen {
        return Some(match event.key {
            Press::Left => "\x1bb",
            Press::Right => "\x1bf",
            _ => return None,
        });
    }
    None
}

fn typed(app: &mut App, key: &Key, data: &str) {
    if let Some(session) = session::get(app, key) {
        let mut engine = session.shared.engine.lock();
        engine.term.selection = None;
        engine.scroll(Scroll::Bottom);
    }
    writer::write(app, key, data, false);
}

// Modified shortcuts are handled by app key capture. Only plain F6 and
// Shift+F6 still need to reach Rune, leaving e.g. Alt+F6 for the shell.
fn workspace_key(event: &KeyEvent) -> bool {
    event.key == Press::Function(6) && matches!(event.mods, Mods::NONE | Mods::SHIFT)
}

pub fn key(app: &mut App, tx: &mut Tx, key: &Key, event: &KeyEvent) -> bool {
    if workspace_key(event) {
        return false;
    }
    let Some(session) = session::get(app, key) else { return false };
    let platform = tx.key_platform();
    let mac = platform == KeyPlatform::Mac;
    let mode = session.shared.engine.lock().mode();
    if shortcut(app, tx, key, event, platform) {
        return true;
    }
    let alt_screen = mode.contains(TermMode::ALT_SCREEN);
    if let Some(scroll) = scrolling(event, mac).filter(|_| !alt_screen) {
        if let Some(session) = session::get(app, key) {
            session.shared.engine.lock().scroll(scroll);
        }
        return true;
    }
    let kind = if tx.key_repeat() { Kind::Repeat } else { Kind::Press };
    let stroke = Stroke { key: &event.key, mods: event.mods, base: tx.key_base(), kind, mac };
    let data = match editing(event, mac, alt_screen) {
        Some(data) => Some(data.to_owned()),
        None => encode(&stroke, mode),
    };
    let Some(data) = data else { return false };
    typed(app, key, &data);
    true
}

pub fn key_up(app: &mut App, tx: &mut Tx, key: &Key, event: &KeyEvent) -> bool {
    if workspace_key(event) {
        return false;
    }
    let Some(session) = session::get(app, key) else { return false };
    let mode = session.shared.engine.lock().mode();
    let mac = tx.key_platform() == KeyPlatform::Mac;
    let base = tx.key_base();
    let stroke = Stroke { key: &event.key, mods: event.mods, base, kind: Kind::Release, mac };
    let Some(data) = encode(&stroke, mode) else { return false };
    writer::write(app, key, &data, false);
    true
}

pub fn focus(app: &mut App, key: &Key, focused: bool) {
    if focused && session::get(app, key).is_none() {
        session::mount(app, key);
    }
    let Some(session) = session::get_mut(app, key) else { return };
    session.pane.focused = focused;
    session.pane.composing.clear();
    if focused {
        session.pane.rang = false;
    }
    if session.shared.engine.lock().mode().contains(TermMode::FOCUS_IN_OUT) {
        writer::write(app, key, if focused { "\x1b[I" } else { "\x1b[O" }, false);
    }
}

pub fn find_key(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    match &event.key {
        Press::Escape => find::close(app, tx),
        Press::Enter => find::step(app, event.mods.shift),
        Press::Up => find::step(app, true),
        Press::Down => find::step(app, false),
        _ => return false,
    }
    true
}

/// Text from an input method, for the terminal that has the keyboard.
pub fn on_ime(app: &mut App, ime: &Ime, _: &mut Tx) -> bool {
    let mut sessions = app.get_mut::<Terminals>().sessions.iter_mut();
    let Some((key, session)) = sessions.find(|(_, session)| session.pane.focused) else {
        return false;
    };
    match ime {
        Ime::Preedit(text, ..) => session.pane.composing.clone_from(text),
        Ime::Commit(text) => {
            session.pane.composing.clear();
            let key = key.clone();
            typed(app, &key, text);
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use t3_core::ThreadRef;

    use super::*;
    use crate::session::Session;

    const CTRL: Mods = Mods { ctrl: true, cmd: true, ..Mods::NONE };
    const CTRL_SHIFT: Mods = Mods { shift: true, ..CTRL };
    const CMD: Mods = Mods { cmd: true, logo: true, ..Mods::NONE };
    const SHIFT: Mods = Mods { shift: true, ..Mods::NONE };

    fn terminal() -> (App, Key) {
        let mut app = App::default();
        let key = Key::new(&ThreadRef { environment: "e".into(), thread: "t".into() }, "term-1");
        let session = Session::new(session::theme(&app));
        session.shared.engine.lock().advance(b"hello");
        let mut terminals = Terminals::default();
        terminals.sessions.insert(key.clone(), session);
        app.insert(terminals);
        (app, key)
    }

    #[test]
    fn control_c_copies_a_selection_and_then_interrupts() {
        let copy = |mods, platform, select: bool| {
            let (mut app, key) = terminal();
            if select {
                actions::select_all(&mut app, &key);
            }
            let event = KeyEvent { key: Press::Command('c'), mods };
            let kept = shortcut(&mut app, &mut Tx::default(), &key, &event, platform);
            let selected = session::get(&app, &key).unwrap().shared.engine.lock().has_selection();
            (kept, selected)
        };
        for platform in [KeyPlatform::Windows, KeyPlatform::Linux] {
            assert_eq!(copy(CTRL, platform, true), (true, false));
            assert_eq!(copy(CTRL, platform, false), (false, false));
            assert_eq!(copy(CTRL_SHIFT, platform, true), (true, true));
            assert_eq!(copy(CTRL_SHIFT, platform, false), (true, false));
        }
        assert_eq!(copy(CMD, KeyPlatform::Mac, true), (true, true));
        let mac_control = Mods { ctrl: true, ..Mods::NONE };
        assert_eq!(copy(mac_control, KeyPlatform::Mac, true), (false, true));
    }

    #[test]
    fn control_v_pastes_on_windows_only() {
        let pastes = |mods, platform| {
            let (mut app, key) = terminal();
            let event = KeyEvent { key: Press::Command('v'), mods };
            shortcut(&mut app, &mut Tx::default(), &key, &event, platform)
        };
        assert!(pastes(CTRL, KeyPlatform::Windows));
        assert!(!pastes(CTRL, KeyPlatform::Linux));
        assert!(pastes(CTRL_SHIFT, KeyPlatform::Linux));
        assert!(!pastes(Mods { alt: true, ..CTRL }, KeyPlatform::Windows));
    }

    #[test]
    fn home_and_end_jump_with_shift_and_the_main_modifier() {
        let scroll = |key, mods, mac| scrolling(&KeyEvent { key, mods }, mac);
        let cmd_shift = Mods { shift: true, ..CMD };
        assert!(matches!(scroll(Press::Home, CTRL_SHIFT, false), Some(Scroll::Top)));
        assert!(matches!(scroll(Press::End, cmd_shift, true), Some(Scroll::Bottom)));
        assert!(matches!(scroll(Press::PageUp, SHIFT, false), Some(Scroll::PageUp)));
        // The program gets these.
        assert!(scroll(Press::Home, SHIFT, false).is_none());
        assert!(scroll(Press::PageUp, CTRL_SHIFT, false).is_none());
    }
}
