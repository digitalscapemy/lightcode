//! Design tokens from v1.0.3's styles.css. Flat, solid colours only: no
//! gradients, glows or blur. One accent (blue); every other colour means
//! something (status, danger). Anything that needs a colour, size or radius
//! takes it from here.

use core_lc::types::PaneStatus;
use gpui::{Hsla, Pixels, Rgba, px, rgb, rgba};

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn ca(hex_rgba: u32) -> Hsla {
    let r: Rgba = rgba(hex_rgba);
    r.into()
}

// Surfaces, darkest to lightest.
pub fn bg() -> Hsla { c(0x0b0b0d) }
pub fn bg_panel() -> Hsla { c(0x111114) }
pub fn bg_raised() -> Hsla { c(0x17171b) }
pub fn bg_hover() -> Hsla { c(0x1c1c21) }
pub fn bg_active() -> Hsla { c(0x232329) }
pub fn term_bg() -> Hsla { c(0x0b0b0d) }

// Text.
pub fn fg() -> Hsla { c(0xe4e4e7) }
pub fn fg_muted() -> Hsla { c(0xa1a1aa) }
pub fn fg_subtle() -> Hsla { c(0x71717a) }

// Lines.
pub fn border() -> Hsla { c(0x232328) }
pub fn border_strong() -> Hsla { c(0x2f2f36) }

// The one accent, and what sits on it.
pub fn accent() -> Hsla { c(0x4c9aff) }
pub fn accent_hover() -> Hsla { c(0x6aaeff) }
pub fn accent_soft() -> Hsla { ca(0x4c9aff24) }
pub fn on_accent() -> Hsla { c(0xffffff) }

// Meaning.
pub fn success() -> Hsla { c(0x3fb950) }
pub fn warning() -> Hsla { c(0xd29922) }
pub fn warning_strong() -> Hsla { c(0x9e6a03) }
pub fn danger() -> Hsla { c(0xf85149) }
pub fn danger_text() -> Hsla { c(0xff6b6b) }
pub fn win_close() -> Hsla { c(0xe81123) }
pub fn backdrop() -> Hsla { ca(0x00000080) }
pub fn shadow() -> Hsla { ca(0x00000059) }

/// The status dot's colour: working green, waiting amber, approval red.
pub fn status(s: PaneStatus) -> Option<Hsla> {
    match s {
        PaneStatus::Working => Some(success()),
        PaneStatus::WaitingInput => Some(warning()),
        PaneStatus::WaitingApproval => Some(danger()),
        PaneStatus::Idle => None,
    }
}

// Shape.
pub const RADIUS_SM: Pixels = px(4.);
pub const RADIUS_MD: Pixels = px(6.);
pub const RADIUS_LG: Pixels = px(10.);

// Type scale.
pub const FS_XS: Pixels = px(11.);
pub const FS_SM: Pixels = px(12.);
pub const FS_MD: Pixels = px(13.);
pub const FS_LG: Pixels = px(15.);
pub const FS_XL: Pixels = px(18.);

#[cfg(windows)]
pub const FONT_UI: &str = "Segoe UI";
#[cfg(target_os = "macos")]
pub const FONT_UI: &str = ".SystemUIFont";
#[cfg(not(any(windows, target_os = "macos")))]
pub const FONT_UI: &str = "Inter";

// Spacing.
pub const SPACE_1: Pixels = px(4.);
pub const SPACE_2: Pixels = px(8.);
pub const SPACE_3: Pixels = px(12.);
pub const SPACE_4: Pixels = px(16.);
pub const SPACE_5: Pixels = px(24.);
pub const SPACE_6: Pixels = px(32.);

// Chrome sizes.
pub const TABBAR_H: Pixels = px(36.);
pub const PANE_HEADER_H: Pixels = px(26.);
pub const GUTTER: Pixels = px(2.);
pub const BUTTON_H: Pixels = px(28.);
