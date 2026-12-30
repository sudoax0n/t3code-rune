//! Key presses as libghostty wants them told. It knows what each program expects to receive.

use rune::{Key as Press, KeyPlatform, Mods, PhysicalKeyCode as Physical, Tx};
use t3_ghostty::{Key, KeyAction, KeyPress};

pub struct Stroke<'a> {
    pub key: &'a Press,
    pub mods: Mods,
    /// The character the key types with nothing held.
    pub base: Option<char>,
    /// Where it sits, which tells the numeric keypad apart.
    pub physical: Option<Physical>,
    pub action: KeyAction,
    /// Option composes characters here, so it is not Meta.
    pub mac: bool,
    pub num_lock: bool,
}

impl<'a> Stroke<'a> {
    pub fn new(key: &'a Press, mods: Mods, action: KeyAction, tx: &Tx) -> Self {
        Self {
            key,
            mods,
            base: tx.key_base(),
            physical: tx.physical_key(),
            action,
            mac: tx.key_platform() == KeyPlatform::Mac,
            num_lock: tx.key_modifier_state().num_lock(),
        }
    }

    /// Hands the key over, unless it is not for programs at all.
    pub fn send<T>(&self, to: impl FnOnce(&KeyPress) -> T) -> Option<T> {
        let mods = self.mods;
        // Command chords belong to the app and the system.
        if self.mac
            && mods.cmd
            && !mods.ctrl
            && matches!(self.key, Press::Text(_) | Press::Command(_))
        {
            return None;
        }
        let typed = match self.key {
            Press::Text(text) => text.clone(),
            Press::Command(c) if mods.shift => c.to_uppercase().collect(),
            Press::Command(c) => c.to_string(),
            _ => String::new(),
        };
        let first = typed.chars().next();
        let base = self.base.or_else(|| first?.to_lowercase().next());
        let key = self.keypad().or_else(|| named(self.key)).unwrap_or_else(|| {
            let known = first.map_or(Key::UNKNOWN, Key::typing);
            if known == Key::UNKNOWN { base.map_or(known, Key::typing) } else { known }
        });
        let held = t3_ghostty::Mods {
            shift: mods.shift,
            ctrl: mods.ctrl,
            alt: mods.alt,
            logo: mods.logo,
            num_lock: self.num_lock,
            ..Default::default()
        };
        // AltGr is Control and Alt off a Mac, and Option is Alt on one. Either has done its work
        // once it chose a character.
        let types = matches!(self.key, Press::Text(text) if text != " ");
        let composed = types && mods.alt && if self.mac { !mods.ctrl } else { mods.ctrl };
        let (held, consumed) = if composed {
            (t3_ghostty::Mods { ctrl: false, alt: false, ..held }, Default::default())
        } else {
            let shift = mods.shift && first.is_some() && first != base;
            (held, t3_ghostty::Mods { shift, ..Default::default() })
        };
        let action = self.action;
        Some(to(&KeyPress { action, key, mods: held, consumed, text: &typed, base }))
    }

    fn keypad(&self) -> Option<Key> {
        // With Num Lock off these arrive as arrows and the like, which their names cover.
        let types = matches!(self.key, Press::Text(_) | Press::Command(_) | Press::Enter);
        Some(match self.physical.filter(|_| types)? {
            Physical::Numpad0 => Key::numpad(0),
            Physical::Numpad1 => Key::numpad(1),
            Physical::Numpad2 => Key::numpad(2),
            Physical::Numpad3 => Key::numpad(3),
            Physical::Numpad4 => Key::numpad(4),
            Physical::Numpad5 => Key::numpad(5),
            Physical::Numpad6 => Key::numpad(6),
            Physical::Numpad7 => Key::numpad(7),
            Physical::Numpad8 => Key::numpad(8),
            Physical::Numpad9 => Key::numpad(9),
            Physical::NumpadAdd => Key::NUMPAD_ADD,
            Physical::NumpadComma => Key::NUMPAD_COMMA,
            Physical::NumpadDecimal => Key::NUMPAD_DECIMAL,
            Physical::NumpadDivide => Key::NUMPAD_DIVIDE,
            Physical::NumpadEnter => Key::NUMPAD_ENTER,
            Physical::NumpadEqual => Key::NUMPAD_EQUAL,
            Physical::NumpadMultiply => Key::NUMPAD_MULTIPLY,
            Physical::NumpadSubtract => Key::NUMPAD_SUBTRACT,
            _ => return None,
        })
    }
}

fn named(key: &Press) -> Option<Key> {
    Some(match key {
        Press::Enter => Key::ENTER,
        Press::Tab => Key::TAB,
        Press::Escape => Key::ESCAPE,
        Press::Backspace => Key::BACKSPACE,
        Press::Delete => Key::DELETE,
        Press::Insert => Key::INSERT,
        Press::Home => Key::HOME,
        Press::End => Key::END,
        Press::PageUp => Key::PAGE_UP,
        Press::PageDown => Key::PAGE_DOWN,
        Press::Up => Key::UP,
        Press::Down => Key::DOWN,
        Press::Left => Key::LEFT,
        Press::Right => Key::RIGHT,
        Press::CapsLock => Key::CAPS_LOCK,
        Press::NumLock => Key::NUM_LOCK,
        Press::ScrollLock => Key::SCROLL_LOCK,
        Press::PrintScreen => Key::PRINT_SCREEN,
        Press::Pause => Key::PAUSE,
        Press::ContextMenu => Key::CONTEXT_MENU,
        Press::Function(number) => Key::function(*number),
        _ => return None,
    })
}

/// Control+C or Control+D in either encoding, which must not wait behind a long paste.
pub fn is_interrupt(data: &str) -> bool {
    if data.contains(['\x03', '\x04']) {
        return true;
    }
    let Some(body) = data.strip_prefix("\x1b[").and_then(|rest| rest.strip_suffix('u')) else {
        return false;
    };
    let mut fields = body.split(';');
    let key = fields.next().and_then(|key| key.split(':').next());
    let mut held = fields.next().unwrap_or("1").split(':');
    // Caps Lock and Num Lock do not change what the chord means.
    let mods = held.next().and_then(|m| m.parse::<u32>().ok()).unwrap_or(1).saturating_sub(1);
    matches!(key, Some("99" | "100"))
        && mods & !(64 | 128) == 4
        && held.next().is_none_or(|event| event == "1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emulator::{Engine, tests::engine};

    fn send(engine: &mut Engine, key: Press, mods: Mods, mac: bool) -> String {
        let base = match &key {
            Press::Text(text) => text.chars().next().map(|c| c.to_ascii_lowercase()),
            Press::Command(c) => Some(*c),
            _ => None,
        };
        let action = KeyAction::Press;
        let stroke = Stroke { key: &key, mods, base, physical: None, action, mac, num_lock: false };
        stroke.send(|press| engine.key(press)).unwrap_or_default()
    }

    fn text(text: &str) -> Press {
        Press::Text(text.into())
    }

    const CTRL: Mods = Mods { ctrl: true, cmd: true, ..Mods::NONE };
    const MAC_CTRL: Mods = Mods { ctrl: true, ..Mods::NONE };
    const SHIFT: Mods = Mods { shift: true, ..Mods::NONE };
    const ALT: Mods = Mods { alt: true, ..Mods::NONE };

    #[test]
    fn every_control_key_reaches_the_shell() {
        let mut engine = engine();
        for (at, c) in ('a'..='z').enumerate() {
            let code = char::from(at as u8 + 1).to_string();
            assert_eq!(send(&mut engine, Press::Command(c), CTRL, false), code, "Control+{c}");
            // A Mac names the letter as text, since Control is not its shortcut key.
            assert_eq!(send(&mut engine, text(&c.to_string()), MAC_CTRL, true), code, "Mac {c}");
        }
        for (key, code) in [(' ', 0), ('[', 27), ('\\', 28), (']', 29), ('/', 31)] {
            let code = char::from(code).to_string();
            assert_eq!(send(&mut engine, Press::Command(key), CTRL, false), code, "{key}");
            assert_eq!(send(&mut engine, text(&key.to_string()), MAC_CTRL, true), code, "{key}");
        }
    }

    #[test]
    fn keys_at_a_shell_prompt() {
        let mut engine = engine();
        let mut press = |key, mods| send(&mut engine, key, mods, false);
        assert_eq!(press(text("é"), Mods::NONE), "é");
        assert_eq!(press(text("A"), SHIFT), "A");
        assert_eq!(press(text("b"), ALT), "\x1bb");
        assert_eq!(press(text(" "), CTRL), "\0");
        assert_eq!(press(text("@"), Mods { alt: true, ..CTRL }), "@");
        assert_eq!(press(Press::Enter, Mods::NONE), "\r");
        assert_eq!(press(Press::Enter, ALT), "\x1b\r");
        assert_eq!(press(Press::Enter, SHIFT), "\r");
        assert_eq!(press(Press::Enter, CTRL), "\r");
        assert_eq!(press(Press::Command(';'), CTRL), ";");
        assert_eq!(press(Press::Escape, Mods::NONE), "\x1b");
        assert_eq!(press(Press::Backspace, Mods::NONE), "\x7f");
        assert_eq!(press(Press::Backspace, CTRL), "\x08");
        assert_eq!(press(Press::Up, Mods::NONE), "\x1b[A");
        assert_eq!(press(Press::Left, CTRL), "\x1b[1;5D");
        assert_eq!(press(Press::Tab, SHIFT), "\x1b[Z");
        assert_eq!(press(Press::Delete, SHIFT), "\x1b[3;2~");
        assert_eq!(press(Press::Function(1), Mods::NONE), "\x1bOP");
        assert_eq!(press(Press::Function(5), Mods::NONE), "\x1b[15~");
        assert_eq!(press(Press::Function(11), Mods::NONE), "\x1b[23~");
        engine.advance(b"\x1b[?1h");
        assert_eq!(send(&mut engine, Press::Up, Mods::NONE, false), "\x1bOA");
        assert_eq!(send(&mut engine, Press::Left, CTRL, false), "\x1b[1;5D");
    }

    #[test]
    fn option_types_and_command_stays_out_on_a_mac() {
        let mut engine = engine();
        assert_eq!(send(&mut engine, text("å"), ALT, true), "å");
        let command = Mods { cmd: true, logo: true, ..Mods::NONE };
        assert_eq!(send(&mut engine, Press::Command('l'), command, true), "");
    }

    #[test]
    fn keys_under_the_kitty_protocol() {
        let mut engine = engine();
        engine.advance(b"\x1b[>1u");
        let mut press = |key, mods| send(&mut engine, key, mods, false);
        assert_eq!(press(text("a"), Mods::NONE), "a");
        assert_eq!(press(Press::Escape, Mods::NONE), "\x1b[27u");
        assert_eq!(press(Press::Enter, Mods::NONE), "\r");
        assert_eq!(press(Press::Enter, SHIFT), "\x1b[13;2u");
        assert_eq!(press(Press::Command('c'), CTRL), "\x1b[99;5u");
        assert_eq!(press(Press::Up, Mods::NONE), "\x1b[A");
        engine.advance(b"\x1b[>29u");
        assert_eq!(send(&mut engine, text("A"), SHIFT, false), "\x1b[97:65;2;65u");
        assert_eq!(send(&mut engine, Press::Enter, Mods::NONE, false), "\x1b[13u");
        assert_eq!(send(&mut engine, text("c"), MAC_CTRL, true), "\x1b[99;5u");
    }

    #[test]
    fn interrupts_skip_the_queue() {
        assert!(is_interrupt("\x03"));
        assert!(is_interrupt("\x1b[99;5u"));
        assert!(is_interrupt("\x1b[100;69:1u"));
        assert!(!is_interrupt("\x1b[99;5:3u"));
        assert!(!is_interrupt("\x1b[99u"));
        assert!(!is_interrupt("c"));
    }
}
