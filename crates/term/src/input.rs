//! What a key press sends down the pty, xterm-style.
//!
//! Kept free of gpui so it can be tested: the view turns a gpui keystroke into
//! a [`Key`] and asks [`key_bytes`]. Plain text is not handled here at all: it
//! arrives through the platform's text input (WM_CHAR / insertText), which is
//! also the only road IME composition takes, so a key that only types its
//! character is left alone on key-down (see [`is_text_key`]).

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Key {
    /// gpui's key name: "a", "enter", "up", "f5", "space"...
    pub key: String,
    /// The character the key types, with shift/AltGr applied, if any.
    pub key_char: Option<String>,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Cmd on macOS, the Windows key elsewhere.
    pub platform: bool,
}

impl Key {
    pub fn named(key: &str) -> Self {
        Key { key: key.into(), ..Default::default() }
    }
    pub fn ch(c: &str) -> Self {
        Key { key: c.to_lowercase(), key_char: Some(c.into()), ..Default::default() }
    }
    pub fn ctrl(mut self) -> Self {
        self.ctrl = true;
        self
    }
    pub fn alt(mut self) -> Self {
        self.alt = true;
        self
    }
    pub fn shift(mut self) -> Self {
        self.shift = true;
        self
    }

    /// xterm's modifier parameter: 1 + shift + 2*alt + 4*ctrl. 1 means none.
    fn modifier_param(&self) -> u8 {
        1 + self.shift as u8 + 2 * self.alt as u8 + 4 * self.ctrl as u8
    }
}

/// The terminal modes a key's bytes depend on.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyModes {
    /// DECCKM: arrows send `ESC O x` rather than `ESC [ x`.
    pub app_cursor: bool,
}

/// A keystroke whose only effect is to type its character. Those are not
/// written on key-down: the same character comes again as text input.
///
/// `prefer_character_input` is gpui's word that the platform will deliver the
/// character itself (AltGr on a European layout reads as ctrl+alt).
pub fn is_text_key(k: &Key, prefer_character_input: bool) -> bool {
    let typed = k.key_char.as_ref().is_some_and(|c| !c.is_empty());
    typed && (prefer_character_input || (!k.ctrl && !k.alt && !k.platform))
}

/// The bytes a key sends. None for keys the terminal does not take, which the
/// view then lets bubble to the app's own shortcuts.
pub fn key_bytes(k: &Key, modes: KeyModes) -> Option<Vec<u8>> {
    if k.platform {
        return None;
    }
    let m = k.modifier_param();
    // Cursor keys: `CSI 1;m x` with modifiers, else SS3 in application mode.
    let cursor = |c: char| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[1;{m}{c}").into_bytes()
        } else if modes.app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    // `CSI n ~` keys, `CSI n;m ~` with modifiers.
    let tilde = |n: u8| -> Vec<u8> {
        if m > 1 { format!("\x1b[{n};{m}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    // F1..F4 are SS3 P..S, `CSI 1;m P..S` with modifiers.
    let ss3 = |c: char| -> Vec<u8> {
        if m > 1 { format!("\x1b[1;{m}{c}").into_bytes() } else { format!("\x1bO{c}").into_bytes() }
    };
    let named: Option<Vec<u8>> = match k.key.as_str() {
        "enter" => Some(if k.alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() }),
        "backspace" => Some(if k.ctrl {
            b"\x08".to_vec()
        } else if k.alt {
            b"\x1b\x7f".to_vec()
        } else {
            b"\x7f".to_vec()
        }),
        "tab" => Some(if k.shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() }),
        "escape" => Some(if k.alt { b"\x1b\x1b".to_vec() } else { b"\x1b".to_vec() }),
        "up" => Some(cursor('A')),
        "down" => Some(cursor('B')),
        "right" => Some(cursor('C')),
        "left" => Some(cursor('D')),
        "home" => Some(cursor('H')),
        "end" => Some(cursor('F')),
        "insert" => Some(tilde(2)),
        "delete" => Some(tilde(3)),
        "pageup" => Some(tilde(5)),
        "pagedown" => Some(tilde(6)),
        "f1" => Some(ss3('P')),
        "f2" => Some(ss3('Q')),
        "f3" => Some(ss3('R')),
        "f4" => Some(ss3('S')),
        "f5" => Some(tilde(15)),
        "f6" => Some(tilde(17)),
        "f7" => Some(tilde(18)),
        "f8" => Some(tilde(19)),
        "f9" => Some(tilde(20)),
        "f10" => Some(tilde(21)),
        "f11" => Some(tilde(23)),
        "f12" => Some(tilde(24)),
        "space" if k.ctrl => Some(vec![0]),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if k.ctrl && !k.alt && k.key.chars().count() == 1 {
        let c = k.key.as_bytes()[0].to_ascii_lowercase();
        return match c {
            b'a'..=b'z' => Some(vec![c - b'a' + 1]),
            b'@' | b'2' => Some(vec![0]),
            b'[' | b'3' => Some(vec![0x1b]),
            b'\\' | b'4' => Some(vec![0x1c]),
            b']' | b'5' => Some(vec![0x1d]),
            b'6' => Some(vec![0x1e]),
            b'-' | b'/' | b'7' => Some(vec![0x1f]),
            b'8' => Some(vec![0x7f]),
            _ => None,
        };
    }
    if k.ctrl && k.alt && k.key.chars().count() == 1 {
        // Ctrl+Alt+letter: ESC then the control character, as xterm sends it.
        let c = k.key.as_bytes()[0].to_ascii_lowercase();
        if c.is_ascii_lowercase() {
            return Some(vec![0x1b, c - b'a' + 1]);
        }
    }
    let text = k.key_char.clone().or_else(|| (k.key == "space").then(|| " ".to_string()))?;
    if k.alt && !k.ctrl {
        let mut v = vec![0x1b];
        v.extend(text.as_bytes());
        return Some(v);
    }
    Some(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(k: Key) -> Vec<u8> {
        key_bytes(&k, KeyModes::default()).unwrap()
    }

    #[test]
    fn plain_keys() {
        assert_eq!(b(Key::named("enter")), b"\r");
        assert_eq!(b(Key::named("backspace")), b"\x7f");
        assert_eq!(b(Key::named("tab")), b"\t");
        assert_eq!(b(Key::named("tab").shift()), b"\x1b[Z");
        assert_eq!(b(Key::named("escape")), b"\x1b");
        assert_eq!(b(Key::named("delete")), b"\x1b[3~");
        assert_eq!(b(Key::named("pageup")), b"\x1b[5~");
    }

    #[test]
    fn cursor_keys_follow_decckm_and_modifiers() {
        assert_eq!(b(Key::named("up")), b"\x1b[A");
        let app = KeyModes { app_cursor: true };
        assert_eq!(key_bytes(&Key::named("up"), app).unwrap(), b"\x1bOA");
        // Modifiers always use the CSI form, application mode or not.
        assert_eq!(key_bytes(&Key::named("left").ctrl(), app).unwrap(), b"\x1b[1;5D");
        assert_eq!(b(Key::named("right").shift()), b"\x1b[1;2C");
        assert_eq!(b(Key::named("home").alt()), b"\x1b[1;3H");
        assert_eq!(b(Key::named("delete").ctrl()), b"\x1b[3;5~");
    }

    #[test]
    fn function_keys() {
        assert_eq!(b(Key::named("f1")), b"\x1bOP");
        assert_eq!(b(Key::named("f1").shift()), b"\x1b[1;2P");
        assert_eq!(b(Key::named("f5")), b"\x1b[15~");
        assert_eq!(b(Key::named("f12").ctrl()), b"\x1b[24;5~");
    }

    #[test]
    fn control_characters() {
        assert_eq!(b(Key::ch("c").ctrl()), [3]);
        assert_eq!(b(Key::ch("A").ctrl()), [1]);
        assert_eq!(b(Key::named("space").ctrl()), [0]);
        assert_eq!(b(Key::ch("[").ctrl()), [0x1b]);
        assert_eq!(b(Key::named("backspace").ctrl()), [8]);
        assert_eq!(b(Key::ch("x").ctrl().alt()), [0x1b, 0x18]);
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(b(Key::ch("b").alt()), b"\x1bb");
        assert_eq!(b(Key::named("enter").alt()), b"\x1b\r");
        assert_eq!(b(Key::named("backspace").alt()), b"\x1b\x7f");
    }

    #[test]
    fn text_keys_are_left_to_text_input() {
        assert!(is_text_key(&Key::ch("a"), false));
        assert!(is_text_key(&Key::ch("A").shift(), false));
        assert!(!is_text_key(&Key::ch("a").ctrl(), false));
        // AltGr reads as ctrl+alt; the platform says it types a character.
        assert!(is_text_key(&Key::ch("@").ctrl().alt(), true));
        assert!(!is_text_key(&Key::named("enter"), false));
    }

    #[test]
    fn platform_key_is_never_the_terminal_s() {
        let mut k = Key::ch("v");
        k.platform = true;
        assert!(key_bytes(&k, KeyModes::default()).is_none());
    }
}
