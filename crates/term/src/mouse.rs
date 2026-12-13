//! Mouse reporting: what a click, drag or wheel sends to a program that asked
//! for the mouse (vim, htop, a TUI agent's scrollable view).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Press,
    Release,
    /// Motion with the button held (mode 1002) or with none (1003, `button` ignored).
    Motion,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

/// The reporting modes the program turned on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseModes {
    /// 1000: presses and releases.
    pub click: bool,
    /// 1002: plus motion while a button is held.
    pub drag: bool,
    /// 1003: plus all motion.
    pub motion: bool,
    /// 1006: `CSI < b;x;y M/m`.
    pub sgr: bool,
    /// 1005: coordinates past 95 as UTF-8.
    pub utf8: bool,
}

impl MouseModes {
    pub fn any(&self) -> bool {
        self.click || self.drag || self.motion
    }
}

/// The report for one mouse event at cell (`col`, `row`), both 0-based, or
/// None when the program's modes do not ask for this kind of event.
pub fn report(button: Option<Button>, action: Action, col: usize, row: usize, mods: Mods, modes: MouseModes) -> Option<Vec<u8>> {
    if !modes.any() {
        return None;
    }
    if action == Action::Motion {
        let wanted = modes.motion || (modes.drag && button.is_some());
        if !wanted {
            return None;
        }
    }
    let mut code: u32 = match button {
        Some(Button::Left) => 0,
        Some(Button::Middle) => 1,
        Some(Button::Right) => 2,
        Some(Button::WheelUp) => 64,
        Some(Button::WheelDown) => 65,
        // Motion with no button held.
        None => 3,
    };
    if matches!(button, Some(Button::WheelUp | Button::WheelDown)) && action == Action::Release {
        // Wheels have no release.
        return None;
    }
    if !modes.sgr && action == Action::Release {
        // The legacy encodings cannot say which button went up.
        code = 3;
    }
    if action == Action::Motion {
        code += 32;
    }
    if mods.shift {
        code += 4;
    }
    if mods.alt {
        code += 8;
    }
    if mods.ctrl {
        code += 16;
    }
    let (x, y) = (col as u32 + 1, row as u32 + 1);
    if modes.sgr {
        let end = if action == Action::Release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes());
    }
    let mut out = b"\x1b[M".to_vec();
    out.push((32 + code) as u8);
    for v in [x, y] {
        let v = v + 32;
        if modes.utf8 {
            let c = char::from_u32(v.min(2047))?;
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        } else {
            // Past column 223 the classic encoding has no byte left to say it.
            if v > 255 {
                return None;
            }
            out.push(v as u8);
        }
    }
    Some(out)
}

/// Wheel lines in the alternate screen with no mouse reporting: xterm.js (and
/// every terminal) sends arrow keys, so a pager or a TUI scrolls rather than
/// the empty scrollback.
pub fn alternate_scroll(lines: i32, app_cursor: bool) -> Vec<u8> {
    let key: &[u8] = match (lines > 0, app_cursor) {
        (true, true) => b"\x1bOA",
        (true, false) => b"\x1b[A",
        (false, true) => b"\x1bOB",
        (false, false) => b"\x1b[B",
    };
    key.repeat(lines.unsigned_abs() as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SGR: MouseModes = MouseModes { click: true, drag: false, motion: false, sgr: true, utf8: false };
    const X10: MouseModes = MouseModes { click: true, drag: false, motion: false, sgr: false, utf8: false };

    #[test]
    fn sgr_press_and_release() {
        assert_eq!(report(Some(Button::Left), Action::Press, 0, 0, Mods::default(), SGR).unwrap(), b"\x1b[<0;1;1M");
        assert_eq!(report(Some(Button::Right), Action::Release, 9, 4, Mods::default(), SGR).unwrap(), b"\x1b[<2;10;5m");
        let ctrl = Mods { ctrl: true, ..Default::default() };
        assert_eq!(report(Some(Button::WheelUp), Action::Press, 2, 3, ctrl, SGR).unwrap(), b"\x1b[<80;3;4M");
    }

    #[test]
    fn legacy_encoding() {
        assert_eq!(report(Some(Button::Left), Action::Press, 0, 0, Mods::default(), X10).unwrap(), b"\x1b[M !!");
        assert_eq!(report(Some(Button::Left), Action::Release, 0, 0, Mods::default(), X10).unwrap(), b"\x1b[M#!!");
        assert!(report(Some(Button::Left), Action::Press, 240, 0, Mods::default(), X10).is_none());
        let utf8 = MouseModes { utf8: true, ..X10 };
        let r = report(Some(Button::Left), Action::Press, 240, 0, Mods::default(), utf8).unwrap();
        assert_eq!(&r[..4], b"\x1b[M ");
        assert_eq!(String::from_utf8_lossy(&r[4..]).chars().next().unwrap() as u32, 273);
    }

    #[test]
    fn motion_only_when_asked() {
        assert!(report(Some(Button::Left), Action::Motion, 1, 1, Mods::default(), SGR).is_none());
        let drag = MouseModes { drag: true, ..SGR };
        assert_eq!(report(Some(Button::Left), Action::Motion, 1, 1, Mods::default(), drag).unwrap(), b"\x1b[<32;2;2M");
        assert!(report(None, Action::Motion, 1, 1, Mods::default(), drag).is_none());
        let all = MouseModes { motion: true, ..SGR };
        assert_eq!(report(None, Action::Motion, 1, 1, Mods::default(), all).unwrap(), b"\x1b[<35;2;2M");
    }

    #[test]
    fn nothing_without_a_mode() {
        assert!(report(Some(Button::Left), Action::Press, 0, 0, Mods::default(), MouseModes::default()).is_none());
    }

    #[test]
    fn alternate_scroll_sends_arrows() {
        assert_eq!(alternate_scroll(2, false), b"\x1b[A\x1b[A");
        assert_eq!(alternate_scroll(-1, true), b"\x1bOB");
    }
}
