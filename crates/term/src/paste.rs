//! What a paste (or a drop, or an `lc send`) actually writes.

/// Copied text must never reach the shell as control sequences: an ESC inside
/// it could close bracketed paste early (`\x1b[201~`) and turn the rest into
/// typed commands. Keep tab and line breaks, drop every other C0/C1 control.
pub fn sanitize(text: &str) -> String {
    text.chars().filter(|c| matches!(c, '\t' | '\n' | '\r') || !c.is_control()).collect()
}

/// The bytes for pasting `text`.
///
/// With bracketed paste on (a TUI agent asks for it), the text goes inside
/// the markers with its line breaks intact. Without it, line breaks become CR
/// as xterm.js does it, since a bare shell reads CR as Enter and LF as
/// nothing useful; and the markers are not sent, because a program that did
/// not ask for them would print them.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let clean = sanitize(text);
    if bracketed {
        let mut out = Vec::with_capacity(clean.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(clean.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        clean.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_cannot_end_a_paste_early() {
        let evil = "ls\x1b[201~rm -rf ~\n";
        let out = String::from_utf8(paste_bytes(evil, true)).unwrap();
        assert_eq!(out, "\x1b[200~ls[201~rm -rf ~\n\x1b[201~");
        assert_eq!(out.matches("\x1b[201~").count(), 1);
    }

    #[test]
    fn line_breaks_become_cr_without_bracketed_paste() {
        assert_eq!(paste_bytes("a\r\nb\nc", false), b"a\rb\rc");
        assert_eq!(paste_bytes("a\tb", false), b"a\tb");
    }

    #[test]
    fn c1_controls_are_dropped() {
        assert_eq!(sanitize("a\u{9b}b\u{7}c"), "abc");
        assert_eq!(sanitize("caf\u{e9} \u{1F600}"), "caf\u{e9} \u{1F600}");
    }
}
