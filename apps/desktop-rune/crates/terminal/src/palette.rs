//! The colours programs ask for.

use rune::Color;
use t3_ghostty::{Colors, Ink, Rgb};

/// Black, red, green, yellow, blue, magenta, cyan and white, then the bright ones. In the app's own
/// hues, and all readable on its background.
const DARK: [u32; 16] = [
    0x1f1f24, 0xf87171, 0x4ade80, 0xfbbf24, 0x7c96ff, 0xd08cf5, 0x4fd1d9, 0xd4d4d8, 0x71717a,
    0xfca5a5, 0x86efac, 0xfcd34d, 0xaebdff, 0xe4b8fb, 0x8ae6ec, 0xf4f4f5,
];
const LIGHT: [u32; 16] = [
    0x27272a, 0xc62828, 0x15803d, 0x946200, 0x2f55d4, 0x9333c8, 0x0e7490, 0x6b6b75, 0x52525b,
    0xdc2626, 0x16a34a, 0xb27700, 0x4c6ef5, 0xa855f7, 0x0891b2, 0x8b8b95,
];

const DIM: f32 = 0.5;

/// The theme's own colours, for cells that name none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub text: Color,
    pub background: Color,
    pub cursor: Color,
    pub selection: Color,
    pub found: Color,
    pub link: Color,
    pub dark: bool,
}

fn from_hex(hex: u32) -> Rgb {
    let [_, r, g, b] = hex.to_be_bytes();
    Rgb { r, g, b }
}

fn to_rgb(color: Color) -> Rgb {
    let [r, g, b, _] = color.premul_srgb(1.0).map(|channel| (channel * 255.0).round() as u8);
    Rgb { r, g, b }
}

fn color(Rgb { r, g, b }: Rgb) -> Color {
    Color::srgb_u8(r, g, b)
}

fn indexed(index: usize, base: &[u32; 16]) -> u32 {
    let level = |step: usize| if step == 0 { 0 } else { 55 + step as u32 * 40 };
    match index {
        0..16 => base[index],
        16..232 => {
            let cube = index - 16;
            level(cube / 36) << 16 | level(cube / 6 % 6) << 8 | level(cube % 6)
        }
        grey => (8 + (grey as u32 - 232) * 10) * 0x010101,
    }
}

impl Theme {
    pub fn colors(&self) -> Colors {
        let base = if self.dark { &DARK } else { &LIGHT };
        Colors {
            text: to_rgb(self.text),
            background: to_rgb(self.background),
            cursor: Some(to_rgb(self.cursor)),
            palette: std::array::from_fn(|index| from_hex(indexed(index, base))),
        }
    }

    /// This theme with what a program changed about it.
    pub fn with(&self, now: &Colors) -> Shades {
        let own = self.colors();
        let or = |now: Rgb, own: Rgb, kept: Color| if now == own { kept } else { color(now) };
        let cursor = now.cursor.zip(own.cursor);
        let theme = Self {
            text: or(now.text, own.text, self.text),
            background: or(now.background, own.background, self.background),
            cursor: cursor.map_or(self.cursor, |(now, own)| or(now, own, self.cursor)),
            ..*self
        };
        Shades { theme, palette: now.palette }
    }
}

/// The colours of one picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Shades {
    pub theme: Theme,
    palette: [Rgb; 256],
}

impl Shades {
    pub fn resolve(&self, ink: Ink) -> Color {
        match ink {
            Ink::Rgb(rgb) => color(rgb),
            Ink::Palette(index) => color(self.palette[usize::from(index)]),
        }
    }

    pub fn dim(color: Color) -> Color {
        color.alpha(DIM)
    }
}
