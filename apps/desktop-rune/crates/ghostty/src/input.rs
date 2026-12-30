//! What a person does, as the bytes the running program expects.

use std::mem::size_of;
use std::ptr::{null, null_mut};

use crate::{Terminal, YES, check, collect, string, sys};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// The Windows, Super or Command key.
    pub logo: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
}

impl Mods {
    fn bits(self) -> sys::GhosttyMods {
        let bit = |on, bit: u32| if on { bit as sys::GhosttyMods } else { 0 };
        bit(self.shift, sys::GHOSTTY_MODS_SHIFT)
            | bit(self.ctrl, sys::GHOSTTY_MODS_CTRL)
            | bit(self.alt, sys::GHOSTTY_MODS_ALT)
            | bit(self.logo, sys::GHOSTTY_MODS_SUPER)
            | bit(self.caps_lock, sys::GHOSTTY_MODS_CAPS_LOCK)
            | bit(self.num_lock, sys::GHOSTTY_MODS_NUM_LOCK)
    }
}

/// A key by its W3C name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key(sys::GhosttyKey);

macro_rules! keys {
    ($($name:ident = $key:ident),* $(,)?) => {
        impl Key {
            $(pub const $name: Self = Self(sys::$key);)*
        }
    };
}

keys! {
    UNKNOWN = GHOSTTY_KEY_UNIDENTIFIED,
    BACKQUOTE = GHOSTTY_KEY_BACKQUOTE,
    BACKSLASH = GHOSTTY_KEY_BACKSLASH,
    BRACKET_LEFT = GHOSTTY_KEY_BRACKET_LEFT,
    BRACKET_RIGHT = GHOSTTY_KEY_BRACKET_RIGHT,
    COMMA = GHOSTTY_KEY_COMMA,
    EQUAL = GHOSTTY_KEY_EQUAL,
    MINUS = GHOSTTY_KEY_MINUS,
    PERIOD = GHOSTTY_KEY_PERIOD,
    QUOTE = GHOSTTY_KEY_QUOTE,
    SEMICOLON = GHOSTTY_KEY_SEMICOLON,
    SLASH = GHOSTTY_KEY_SLASH,
    SPACE = GHOSTTY_KEY_SPACE,
    ENTER = GHOSTTY_KEY_ENTER,
    TAB = GHOSTTY_KEY_TAB,
    BACKSPACE = GHOSTTY_KEY_BACKSPACE,
    ESCAPE = GHOSTTY_KEY_ESCAPE,
    DELETE = GHOSTTY_KEY_DELETE,
    INSERT = GHOSTTY_KEY_INSERT,
    HOME = GHOSTTY_KEY_HOME,
    END = GHOSTTY_KEY_END,
    PAGE_UP = GHOSTTY_KEY_PAGE_UP,
    PAGE_DOWN = GHOSTTY_KEY_PAGE_DOWN,
    UP = GHOSTTY_KEY_ARROW_UP,
    DOWN = GHOSTTY_KEY_ARROW_DOWN,
    LEFT = GHOSTTY_KEY_ARROW_LEFT,
    RIGHT = GHOSTTY_KEY_ARROW_RIGHT,
    CAPS_LOCK = GHOSTTY_KEY_CAPS_LOCK,
    NUM_LOCK = GHOSTTY_KEY_NUM_LOCK,
    SCROLL_LOCK = GHOSTTY_KEY_SCROLL_LOCK,
    PRINT_SCREEN = GHOSTTY_KEY_PRINT_SCREEN,
    PAUSE = GHOSTTY_KEY_PAUSE,
    CONTEXT_MENU = GHOSTTY_KEY_CONTEXT_MENU,
    NUMPAD_ADD = GHOSTTY_KEY_NUMPAD_ADD,
    NUMPAD_COMMA = GHOSTTY_KEY_NUMPAD_COMMA,
    NUMPAD_DECIMAL = GHOSTTY_KEY_NUMPAD_DECIMAL,
    NUMPAD_DIVIDE = GHOSTTY_KEY_NUMPAD_DIVIDE,
    NUMPAD_ENTER = GHOSTTY_KEY_NUMPAD_ENTER,
    NUMPAD_EQUAL = GHOSTTY_KEY_NUMPAD_EQUAL,
    NUMPAD_MULTIPLY = GHOSTTY_KEY_NUMPAD_MULTIPLY,
    NUMPAD_SUBTRACT = GHOSTTY_KEY_NUMPAD_SUBTRACT,
}

impl Key {
    /// The key that types this on a US layout with nothing held.
    pub fn typing(c: char) -> Self {
        match c {
            'a'..='z' => Self(sys::GHOSTTY_KEY_A + (c as u32 - 'a' as u32)),
            '0'..='9' => Self(sys::GHOSTTY_KEY_DIGIT_0 + (c as u32 - '0' as u32)),
            '`' => Self::BACKQUOTE,
            '\\' => Self::BACKSLASH,
            '[' => Self::BRACKET_LEFT,
            ']' => Self::BRACKET_RIGHT,
            ',' => Self::COMMA,
            '=' => Self::EQUAL,
            '-' => Self::MINUS,
            '.' => Self::PERIOD,
            '\'' => Self::QUOTE,
            ';' => Self::SEMICOLON,
            '/' => Self::SLASH,
            ' ' => Self::SPACE,
            _ => Self::UNKNOWN,
        }
    }

    pub fn function(number: u8) -> Self {
        match number {
            1..=25 => Self(sys::GHOSTTY_KEY_F1 + u32::from(number) - 1),
            _ => Self::UNKNOWN,
        }
    }

    pub fn numpad(digit: u8) -> Self {
        Self(sys::GHOSTTY_KEY_NUMPAD_0 + u32::from(digit.min(9)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Copy, Debug)]
pub struct KeyPress<'a> {
    pub action: KeyAction,
    pub key: Key,
    pub mods: Mods,
    /// Those already spent on choosing `text`, such as Shift for a capital.
    pub consumed: Mods,
    /// What it types, before Control or Alt change it.
    pub text: &'a str,
    /// The character it types with nothing held.
    pub base: Option<char>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Move,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    Back,
    Forward,
}

/// The pointer from the first cell's corner, and the size of a cell, in device pixels.
#[derive(Clone, Copy, Debug)]
pub struct MousePlace {
    pub x: f32,
    pub y: f32,
    pub cell: (u32, u32),
}

pub(crate) struct Handles {
    keys: sys::GhosttyKeyEncoder,
    key: sys::GhosttyKeyEvent,
    mouse: sys::GhosttyMouseEncoder,
    pointer: sys::GhosttyMouseEvent,
}

impl Handles {
    pub fn new() -> Self {
        let mut this =
            Self { keys: null_mut(), key: null_mut(), mouse: null_mut(), pointer: null_mut() };
        // SAFETY: the pointers are valid for the calls.
        unsafe {
            check(sys::ghostty_key_encoder_new(null(), &mut this.keys));
            check(sys::ghostty_key_event_new(null(), &mut this.key));
            check(sys::ghostty_mouse_encoder_new(null(), &mut this.mouse));
            check(sys::ghostty_mouse_event_new(null(), &mut this.pointer));
        }
        this
    }

    /// # Safety
    /// Nothing may use the handles afterwards.
    pub unsafe fn free(&mut self) {
        unsafe {
            sys::ghostty_key_event_free(self.key);
            sys::ghostty_key_encoder_free(self.keys);
            sys::ghostty_mouse_event_free(self.pointer);
            sys::ghostty_mouse_encoder_free(self.mouse);
        }
    }
}

/// Ghostty tells Control+I from Tab, and Shift+Enter from Enter, even to programs that never asked.
/// A shell without those bindings prints what it does not know: `5u`.
fn extended(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x1b[27;") || (bytes.starts_with(b"\x1b[") && bytes.ends_with(b"u"))
}

/// The same key as every terminal has always sent it.
fn classic(press: &KeyPress) -> Vec<u8> {
    let mut bytes = if press.mods.alt { vec![0x1b] } else { Vec::new() };
    match (press.key, press.base) {
        (Key::ENTER, _) | (_, Some('m')) => bytes.push(b'\r'),
        (Key::TAB, _) | (_, Some('i')) => bytes.push(b'\t'),
        (Key::ESCAPE, _) | (_, Some('[')) => bytes.push(0x1b),
        _ => bytes.extend_from_slice(press.text.as_bytes()),
    }
    bytes
}

impl Terminal {
    /// Empty for a key that sends nothing.
    pub fn key(&mut self, press: &KeyPress) -> Vec<u8> {
        let (encoder, event) = (self.input.keys, self.input.key);
        let action = match press.action {
            KeyAction::Press => sys::GHOSTTY_KEY_ACTION_PRESS,
            KeyAction::Repeat => sys::GHOSTTY_KEY_ACTION_REPEAT,
            KeyAction::Release => sys::GHOSTTY_KEY_ACTION_RELEASE,
        };
        // SAFETY: the handles are live. The event only borrows the text, which it loses again before
        // this returns.
        unsafe {
            check(sys::ghostty_key_encoder_set_from_terminal(encoder, self.raw));
            check(sys::ghostty_key_event_set_action(event, action));
            check(sys::ghostty_key_event_set_key(event, press.key.0));
            check(sys::ghostty_key_event_set_mods(event, press.mods.bits()));
            check(sys::ghostty_key_event_set_consumed_mods(event, press.consumed.bits()));
            check(sys::ghostty_key_event_set_utf8(event, string(press.text.as_bytes())));
            let base = press.base.map_or(0, u32::from);
            check(sys::ghostty_key_event_set_unshifted_codepoint(event, base));
            let bytes = collect(|out, room, len| {
                sys::ghostty_key_encoder_encode(encoder, event, out, room, len)
            });
            check(sys::ghostty_key_event_set_utf8(event, string(&[])));
            if self.asked_for_keys() || !extended(&bytes) { bytes } else { classic(press) }
        }
    }

    /// Whether a program said it knows keys by more than their control characters.
    fn asked_for_keys(&self) -> bool {
        let other = sys::GHOSTTY_TERMINAL_DATA_MODIFY_OTHER_KEYS_STATE_2;
        self.kitty_keyboard() || self.get(other, false) == Some(true)
    }

    /// `held` is whether a button is down. Empty when the program does not want to hear of it.
    pub fn mouse_input(
        &mut self,
        action: MouseAction,
        button: Option<MouseButton>,
        place: MousePlace,
        mods: Mods,
        held: bool,
    ) -> Vec<u8> {
        let (encoder, event) = (self.input.mouse, self.input.pointer);
        let action = match action {
            MouseAction::Press => sys::GHOSTTY_MOUSE_ACTION_PRESS,
            MouseAction::Release => sys::GHOSTTY_MOUSE_ACTION_RELEASE,
            MouseAction::Move => sys::GHOSTTY_MOUSE_ACTION_MOTION,
        };
        let (width, height) = (place.cell.0.max(1), place.cell.1.max(1));
        let size = sys::GhosttyMouseEncoderSize {
            size: size_of::<sys::GhosttyMouseEncoderSize>(),
            screen_width: u32::from(self.columns()) * width,
            screen_height: u32::from(self.rows()) * height,
            cell_width: width,
            cell_height: height,
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        };
        // SAFETY: the handles are live and each option gets the type it documents.
        unsafe {
            let set = |option, value| check(sys::ghostty_mouse_encoder_set(encoder, option, value));
            check(sys::ghostty_mouse_encoder_set_from_terminal(encoder, self.raw));
            set(sys::GHOSTTY_MOUSE_ENCODER_OPT_SIZE, (&raw const size).cast());
            set(sys::GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, (&raw const held).cast());
            set(sys::GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL, (&raw const YES).cast());
            check(sys::ghostty_mouse_event_set_action(event, action));
            check(match button {
                Some(button) => sys::ghostty_mouse_event_set_button(event, button.code()),
                None => sys::ghostty_mouse_event_clear_button(event),
            });
            check(sys::ghostty_mouse_event_set_mods(event, mods.bits()));
            let position = sys::GhosttyMousePosition { x: place.x, y: place.y };
            check(sys::ghostty_mouse_event_set_position(event, position));
            collect(|out, room, len| {
                sys::ghostty_mouse_encoder_encode(encoder, event, out, room, len)
            })
        }
    }
}

impl MouseButton {
    /// The wheel is buttons four and five, as in X11.
    fn code(self) -> sys::GhosttyMouseButton {
        match self {
            Self::Left => sys::GHOSTTY_MOUSE_BUTTON_LEFT,
            Self::Middle => sys::GHOSTTY_MOUSE_BUTTON_MIDDLE,
            Self::Right => sys::GHOSTTY_MOUSE_BUTTON_RIGHT,
            Self::WheelUp => sys::GHOSTTY_MOUSE_BUTTON_FOUR,
            Self::WheelDown => sys::GHOSTTY_MOUSE_BUTTON_FIVE,
            Self::Back => sys::GHOSTTY_MOUSE_BUTTON_EIGHT,
            Self::Forward => sys::GHOSTTY_MOUSE_BUTTON_NINE,
        }
    }
}

/// Text as a paste. Control characters become spaces, so it cannot end the paste or press keys.
pub fn paste(text: &str, bracketed: bool) -> String {
    let mut text = text.replace("\r\n", "\n").into_bytes();
    let (data, size) = (text.as_mut_ptr().cast(), text.len());
    // SAFETY: the library changes `text` in place, within its length.
    let bytes = collect(|out, room, len| unsafe {
        sys::ghostty_paste_encode(data, size, bracketed, out.cast(), room, len)
    });
    String::from_utf8_lossy(&bytes).into_owned()
}
