//! The terminal's colours: the xterm.js theme from src/renderer/src/theme.ts.
//!
//! The background and text follow the design tokens in styles.css (--term-bg,
//! --fg), so a pane and the chrome around it are the same colour. Dark only;
//! a near-black background, per the user's preference.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

pub const TERM_BG: u32 = 0x0b0b0d;
pub const TERM_FG: u32 = 0xe4e4e7;
pub const SELECTION_BG: u32 = 0x264f78;
/// What DIM text falls back to when no program set a dim colour.
pub const DIM_FG: u32 = 0xa1a1aa;

/// ANSI 0..15, exactly as v1.0.3's xterm theme.
pub const ANSI: [u32; 16] = [
    0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, //
    0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
];

pub fn rgb_u32(v: u32) -> Rgb {
    Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
}

pub fn u32_of(c: Rgb) -> u32 {
    ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32
}

/// The 256-colour table: 16 theme colours, the 6x6x6 cube, then 24 greys.
pub fn indexed(i: u8) -> Rgb {
    match i {
        0..=15 => rgb_u32(ANSI[i as usize]),
        16..=231 => {
            let i = i - 16;
            let step = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Rgb { r: step(i / 36), g: step((i / 6) % 6), b: step(i % 6) }
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            Rgb { r: v, g: v, b: v }
        }
    }
}

/// A named colour from the theme alone, ignoring program overrides.
pub fn named_default(n: NamedColor) -> Rgb {
    match n {
        NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => rgb_u32(TERM_FG),
        NamedColor::DimForeground => rgb_u32(DIM_FG),
        NamedColor::Background => rgb_u32(TERM_BG),
        other => {
            let i = other as usize;
            if i < 16 {
                rgb_u32(ANSI[i])
            } else {
                // Dim variants sit right after the 256 table + fg/bg/cursor.
                let base = rgb_u32(ANSI[(i - NamedColor::DimBlack as usize) % 8]);
                Rgb { r: (base.r as u16 * 2 / 3) as u8, g: (base.g as u16 * 2 / 3) as u8, b: (base.b as u16 * 2 / 3) as u8 }
            }
        }
    }
}

/// The colour for a palette index as OSC 4/10/11/12 queries number them:
/// 0..=255 the table, 256 foreground, 257 background, 258 cursor.
pub fn palette_index(i: usize) -> Rgb {
    match i {
        0..=255 => indexed(i as u8),
        256 => rgb_u32(TERM_FG),
        257 => rgb_u32(TERM_BG),
        _ => rgb_u32(TERM_FG),
    }
}

/// A cell colour as RGB: the program's own override first (OSC 4/10/11), then the theme.
pub fn rgb_of(color: Color, colors: &Colors) -> Rgb {
    match color {
        Color::Spec(rgb) => rgb,
        Color::Indexed(i) => colors[i as usize].unwrap_or_else(|| indexed(i)),
        Color::Named(n) => colors[n].unwrap_or_else(|| named_default(n)),
    }
}

/// Bold text in one of the 8 base colours is drawn in its bright variant, as
/// xterm.js does by default.
pub fn bright(n: NamedColor) -> NamedColor {
    match n {
        NamedColor::Black => NamedColor::BrightBlack,
        NamedColor::Red => NamedColor::BrightRed,
        NamedColor::Green => NamedColor::BrightGreen,
        NamedColor::Yellow => NamedColor::BrightYellow,
        NamedColor::Blue => NamedColor::BrightBlue,
        NamedColor::Magenta => NamedColor::BrightMagenta,
        NamedColor::Cyan => NamedColor::BrightCyan,
        NamedColor::White => NamedColor::BrightWhite,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_and_greys_match_xterm() {
        assert_eq!(u32_of(indexed(16)), 0x000000);
        assert_eq!(u32_of(indexed(21)), 0x0000ff);
        assert_eq!(u32_of(indexed(196)), 0xff0000);
        assert_eq!(u32_of(indexed(231)), 0xffffff);
        assert_eq!(u32_of(indexed(232)), 0x080808);
        assert_eq!(u32_of(indexed(255)), 0xeeeeee);
        assert_eq!(u32_of(indexed(9)), 0xf14c4c);
    }

    #[test]
    fn named_follow_the_tokens() {
        assert_eq!(u32_of(named_default(NamedColor::Background)), TERM_BG);
        assert_eq!(u32_of(named_default(NamedColor::Foreground)), TERM_FG);
        assert_eq!(u32_of(named_default(NamedColor::BrightBlue)), 0x3b8eea);
        assert_eq!(u32_of(palette_index(257)), TERM_BG);
    }

    #[test]
    fn overrides_win() {
        let mut colors = Colors::default();
        colors[NamedColor::Background] = Some(rgb_u32(0x123456));
        assert_eq!(u32_of(rgb_of(Color::Named(NamedColor::Background), &colors)), 0x123456);
        assert_eq!(u32_of(rgb_of(Color::Spec(rgb_u32(0xabcdef)), &colors)), 0xabcdef);
        assert_eq!(bright(NamedColor::Red), NamedColor::BrightRed);
    }
}
