//! Color schemes (our own palettes) and the mapping from terminal colors to egui colors.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use egui::Color32;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SchemeChoice {
    /// Dark or light, following the system theme.
    #[default]
    Auto,
    Dark,
    Light,
    /// Aubergine background, Tango colors: the look of the Ubuntu terminal.
    Aubergine,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scheme {
    pub fg: Color32,
    pub bg: Color32,
    pub cursor: Color32,
    pub ansi: [Color32; 16],
    pub dark: bool,
}

const fn c(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// "Ember": dark, warm and calm; the background matches the window so the active tab flows
/// into the terminal.
pub const DARK: Scheme = Scheme {
    fg: c(0xD8D8D8),
    bg: c(0x181818),
    cursor: c(0xEDEDED),
    ansi: [
        c(0x2A2A2A),
        c(0xE5534B),
        c(0x57AB5A),
        c(0xD4A72C),
        c(0x4A8FE0),
        c(0xB675D8),
        c(0x39B3B3),
        c(0xC4C4C4),
        c(0x6E6E6E),
        c(0xFF7A70),
        c(0x7FD27A),
        c(0xF2CC60),
        c(0x76AEF5),
        c(0xD9A2F2),
        c(0x6ADBD8),
        c(0xF5F5F5),
    ],
    dark: true,
};

/// "Paper": light counterpart.
pub const LIGHT: Scheme = Scheme {
    fg: c(0x262626),
    bg: c(0xFAFAFA),
    cursor: c(0x262626),
    ansi: [
        c(0x262626),
        c(0xC4302B),
        c(0x2D8A34),
        c(0x9A6B00),
        c(0x2463C7),
        c(0x8E44AD),
        c(0x16808A),
        c(0xB8B8B8),
        c(0x6B6B6B),
        c(0xE0483F),
        c(0x3FA648),
        c(0xB58600),
        c(0x3B7CE0),
        c(0xA75FC7),
        c(0x2296A0),
        c(0x8C8C8C),
    ],
    dark: false,
};

/// "Aubergine": the Ubuntu terminal's purple background with the Tango palette (green
/// prompt, blue directories).
pub const AUBERGINE: Scheme = Scheme {
    fg: c(0xEEEEEC),
    bg: c(0x300A24),
    cursor: c(0xEEEEEC),
    ansi: [
        c(0x2E3436),
        c(0xCC0000),
        c(0x4E9A06),
        c(0xC4A000),
        c(0x3465A4),
        c(0x75507B),
        c(0x06989A),
        c(0xD3D7CF),
        c(0x555753),
        c(0xEF2929),
        c(0x8AE234),
        c(0xFCE94F),
        c(0x729FCF),
        c(0xAD7FA8),
        c(0x34E2E2),
        c(0xEEEEEC),
    ],
    dark: true,
};

impl SchemeChoice {
    pub fn scheme(self, system_dark: bool) -> &'static Scheme {
        match self {
            SchemeChoice::Dark => &DARK,
            SchemeChoice::Light => &LIGHT,
            SchemeChoice::Aubergine => &AUBERGINE,
            SchemeChoice::Auto => {
                if system_dark {
                    &DARK
                } else {
                    &LIGHT
                }
            }
        }
    }
}

/// The scheme with the chosen background and text over it. A background of the other darkness
/// takes the ANSI colors of the dark or light scheme, so colored output stays readable.
pub fn effective(
    choice: SchemeChoice,
    system_dark: bool,
    bg: Option<[u8; 3]>,
    fg: Option<[u8; 3]>,
) -> Scheme {
    use w11ui::colortheme::{color, is_dark};
    let mut s = choice.scheme(system_dark).clone();
    if let Some(b) = bg.map(color) {
        let dark = is_dark(b);
        if dark != s.dark {
            s = if dark { DARK } else { LIGHT };
        }
        s.bg = b;
    }
    if let Some(f) = fg.map(color) {
        s.fg = f;
        s.cursor = f;
    }
    s
}

pub fn rgb(c: Color32) -> Rgb {
    Rgb {
        r: c.r(),
        g: c.g(),
        b: c.b(),
    }
}

fn from_rgb(c: Rgb) -> Color32 {
    Color32::from_rgb(c.r, c.g, c.b)
}

/// Color of palette index 0..=255 (16 named + 6×6×6 cube + 24 grays), before overrides.
pub fn indexed(s: &Scheme, i: u8) -> Color32 {
    match i {
        0..=15 => s.ansi[i as usize],
        16..=231 => {
            let i = i - 16;
            let v = |x: u8| if x == 0 { 0 } else { 55 + x * 40 };
            Color32::from_rgb(v(i / 36), v((i / 6) % 6), v(i % 6))
        }
        _ => {
            let g = 8 + (i - 232) * 10;
            Color32::from_rgb(g, g, g)
        }
    }
}

/// Color of a palette slot (0..=268 as in `Colors`), with the program's overrides (OSC 4/10/11).
pub fn slot(s: &Scheme, over: &Colors, i: usize) -> Color32 {
    if let Some(c) = over[i] {
        return from_rgb(c);
    }
    match i {
        0..=255 => indexed(s, i as u8),
        x if x == NamedColor::Foreground as usize || x == NamedColor::BrightForeground as usize => {
            s.fg
        }
        x if x == NamedColor::Background as usize => s.bg,
        x if x == NamedColor::Cursor as usize => s.cursor,
        x if x == NamedColor::DimForeground as usize => dim(s.fg),
        x if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&x) => {
            dim(s.ansi[x - NamedColor::DimBlack as usize])
        }
        _ => s.fg,
    }
}

pub fn dim(c: Color32) -> Color32 {
    Color32::from_rgb(
        (c.r() as f32 * 0.66) as u8,
        (c.g() as f32 * 0.66) as u8,
        (c.b() as f32 * 0.66) as u8,
    )
}

/// Resolve a cell color. `bold` brightens the 8 basic colors (like most terminals).
pub fn resolve(s: &Scheme, over: &Colors, c: Color, bold: bool, dimmed: bool) -> Color32 {
    let col = match c {
        Color::Spec(rgb) => from_rgb(rgb),
        Color::Indexed(i) => {
            let i = if bold && i < 8 { i + 8 } else { i };
            slot(s, over, i as usize)
        }
        Color::Named(n) => {
            let mut i = n as usize;
            if bold && i < 8 {
                i += 8;
            }
            slot(s, over, i)
        }
    };
    if dimmed { dim(col) } else { col }
}
