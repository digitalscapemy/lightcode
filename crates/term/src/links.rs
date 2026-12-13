//! Clickable links: OSC 8 hyperlinks the program printed (Claude Code prints
//! its links this way) and plain-text http(s) URLs. Both open only with
//! Ctrl+click (Cmd+click on macOS), like every terminal, so a plain click
//! still just selects text; and both go through one scheme allow-list.

use alacritty_terminal::index::{Column, Point};
use model::external_url::{find_urls, is_safe_external_url};

use crate::session::TermSession;

/// A link under a grid point: its URL and the columns it spans on that line
/// (inclusive), for underlining it while hovered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub url: String,
    pub start: Column,
    pub end: Column,
}

pub fn link_at(session: &TermSession, point: Point) -> Option<Link> {
    if let Some(uri) = session.hyperlink_at(point) {
        return is_safe_external_url(&uri).then_some(Link { url: uri, start: point.column, end: point.column });
    }
    let (text, cols) = session.line_text(point.line);
    for found in find_urls(&text) {
        let first = text[..found.start].chars().count();
        let last = first + found.url.chars().count() - 1;
        let (Some(&start), Some(&end)) = (cols.get(first), cols.get(last)) else { continue };
        if (start..=end).contains(&point.column.0) {
            return Some(Link { url: found.url, start: Column(start), end: Column(end) });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::index::Line;
    use std::sync::Arc;

    fn session(bytes: &[u8]) -> Arc<TermSession> {
        let s = TermSession::new(60, 3, Arc::new(|_: &[u8]| {}), Arc::new(|| {}));
        s.feed(bytes);
        s
    }

    #[test]
    fn plain_url_under_the_pointer() {
        let s = session(b"see https://example.com/a. ok");
        let l = link_at(&s, Point::new(Line(0), Column(10))).unwrap();
        assert_eq!(l, Link { url: "https://example.com/a".into(), start: Column(4), end: Column(24) });
        assert!(link_at(&s, Point::new(Line(0), Column(26))).is_none());
    }

    #[test]
    fn url_after_a_wide_character_keeps_its_columns() {
        let s = session("\u{4e2d} https://x.io".as_bytes());
        let l = link_at(&s, Point::new(Line(0), Column(3))).unwrap();
        assert_eq!((l.start, l.end), (Column(3), Column(14)));
    }

    #[test]
    fn unsafe_osc8_schemes_are_not_links() {
        let s = session(b"\x1b]8;;file:///etc/passwd\x1b\\click\x1b]8;;\x1b\\");
        assert!(link_at(&s, Point::new(Line(0), Column(1))).is_none());
        let s = session(b"\x1b]8;;https://ok.dev\x1b\\click\x1b]8;;\x1b\\");
        assert_eq!(link_at(&s, Point::new(Line(0), Column(1))).unwrap().url, "https://ok.dev");
    }
}
