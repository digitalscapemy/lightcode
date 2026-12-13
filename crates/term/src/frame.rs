//! A snapshot of what to paint, built from the grid under the lock and then
//! painted without it, so the reader thread is never kept waiting on text
//! shaping.
//!
//! Colours are plain 0xRRGGBB plus alpha here; the view turns them into gpui's.

use alacritty_terminal::Term;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};

use crate::theme::{self, SELECTION_BG};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    pub rgb: u32,
    pub alpha: f32,
}

/// One stretch of cells drawn with one style, starting at `col`.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub col: usize,
    pub text: String,
    pub fg: Rgba,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorStyle {
    Bar,
    Block,
    Underline,
    Hollow,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub style: CursorStyle,
    pub color: u32,
    /// The cell is a wide character, so a block cursor covers two columns.
    pub wide: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub cols: usize,
    pub rows: usize,
    /// row, col, width in cells, colour. Only cells whose background differs
    /// from the terminal's.
    pub backgrounds: Vec<(usize, usize, usize, u32)>,
    pub lines: Vec<Vec<Segment>>,
    pub cursor: Option<Cursor>,
    pub display_offset: usize,
}

/// `focused`: the pane has keyboard focus. v1.0.3 used a 2px bar cursor that
/// disappears when the pane is not focused (cursorInactiveStyle: 'none'),
/// so only the pane being typed into shows a cursor. A program that sets its
/// own shape (DECSCUSR) gets that shape.
pub fn build<T: EventListener>(t: &Term<T>, focused: bool, blink_on: bool) -> Frame {
    let content = t.renderable_content();
    let colors = content.colors;
    let offset = content.display_offset as i32;
    let screen = t.screen_lines();
    let mut lines: Vec<Vec<Segment>> = (0..screen).map(|_| Vec::new()).collect();
    let mut backgrounds = Vec::new();
    let default_bg = theme::rgb_of(Color::Named(NamedColor::Background), colors);
    let selection = content.selection;
    let mut cursor_wide = false;
    let cursor_point = content.cursor.point;

    for indexed in content.display_iter {
        let row = indexed.point.line.0 + offset;
        if row < 0 || row as usize >= screen {
            continue;
        }
        let (row, col) = (row as usize, indexed.point.column.0);
        let cell = &indexed.cell;
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        if indexed.point == cursor_point {
            cursor_wide = cell.flags.contains(Flags::WIDE_CHAR);
        }
        let mut fg = theme::rgb_of(cell.fg, colors);
        let mut bg = theme::rgb_of(cell.bg, colors);
        if cell.flags.contains(Flags::BOLD)
            && let Color::Named(n) = cell.fg
            && (n as usize) < 8
        {
            fg = theme::rgb_of(Color::Named(theme::bright(n)), colors);
        }
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if selection.is_some_and(|s| s.contains(indexed.point)) {
            bg = theme::rgb_u32(SELECTION_BG);
        }
        let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
        if bg != default_bg {
            backgrounds.push((row, col, width, theme::u32_of(bg)));
        }
        if cell.c == ' ' || cell.c == '\0' || cell.flags.contains(Flags::HIDDEN) {
            continue;
        }
        let alpha = if cell.flags.contains(Flags::DIM) { 0.66 } else { 1.0 };
        let fg = Rgba { rgb: theme::u32_of(fg), alpha };
        let bold = cell.flags.contains(Flags::BOLD);
        let italic = cell.flags.contains(Flags::ITALIC);
        let underline = cell.flags.intersects(Flags::ALL_UNDERLINES) || cell.hyperlink().is_some();
        let strikeout = cell.flags.contains(Flags::STRIKEOUT);

        let segs = &mut lines[row];
        // Only plain ASCII runs are merged: anything else is placed cell by
        // cell, so a glyph from a fallback font with another advance can never
        // push the rest of the line off the grid.
        let extend = width == 1
            && cell.c.is_ascii()
            && cell.zerowidth().is_none()
            && segs.last().is_some_and(|s: &Segment| {
                s.text.is_ascii()
                    && s.col + s.text.len() == col
                    && s.fg == fg
                    && s.bold == bold
                    && s.italic == italic
                    && s.underline == underline
                    && s.strikeout == strikeout
            });
        if extend {
            if let Some(last) = segs.last_mut() {
                last.text.push(cell.c);
            }
        } else {
            let mut text = cell.c.to_string();
            if let Some(zw) = cell.zerowidth() {
                text.extend(zw);
            }
            segs.push(Segment { col, text, fg, bold, italic, underline, strikeout });
        }
    }

    let visible = content.mode.contains(TermMode::SHOW_CURSOR) && content.cursor.shape != CursorShape::Hidden;
    let row = content.cursor.point.line.0 + offset;
    let cursor = (visible && focused && blink_on && row >= 0 && (row as usize) < screen).then(|| {
        let style = match content.cursor.shape {
            CursorShape::Block => CursorStyle::Block,
            CursorShape::Underline => CursorStyle::Underline,
            CursorShape::HollowBlock => CursorStyle::Hollow,
            _ => CursorStyle::Bar,
        };
        Cursor {
            row: row as usize,
            col: content.cursor.point.column.0,
            style,
            color: theme::u32_of(theme::rgb_of(Color::Named(NamedColor::Cursor), colors)),
            wide: cursor_wide,
        }
    });

    Frame { cols: t.columns(), rows: screen, backgrounds, lines, cursor, display_offset: offset as usize }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::TermSession;
    use std::sync::Arc;

    fn feed(bytes: &[u8]) -> Arc<TermSession> {
        let s = TermSession::new(20, 4, Arc::new(|_: &[u8]| {}), Arc::new(|| {}));
        s.feed(bytes);
        s
    }

    #[test]
    fn ascii_runs_merge_and_styles_split() {
        let s = feed(b"ab\x1b[1mcd\x1b[0m e");
        let f = build(&s.lock(), true, true);
        let row = &f.lines[0];
        assert_eq!(row.len(), 3);
        assert_eq!((row[0].col, row[0].text.as_str(), row[0].bold), (0, "ab", false));
        assert_eq!((row[1].col, row[1].text.as_str(), row[1].bold), (2, "cd", true));
        assert_eq!((row[2].col, row[2].text.as_str()), (5, "e"));
    }

    #[test]
    fn bold_base_colours_brighten() {
        let s = feed(b"\x1b[1;31mx");
        let f = build(&s.lock(), true, true);
        assert_eq!(f.lines[0][0].fg.rgb, 0xf14c4c);
    }

    #[test]
    fn backgrounds_only_where_they_differ() {
        let s = feed(b"a\x1b[44mb\x1b[0mc");
        let f = build(&s.lock(), true, true);
        assert_eq!(f.backgrounds, vec![(0, 1, 1, 0x2472c8)]);
    }

    #[test]
    fn wide_chars_stand_alone() {
        let s = feed("a\u{4e2d}b".as_bytes());
        let f = build(&s.lock(), true, true);
        let cols: Vec<usize> = f.lines[0].iter().map(|s| s.col).collect();
        assert_eq!(cols, vec![0, 1, 3]);
    }

    #[test]
    fn cursor_is_a_bar_and_hides_when_unfocused() {
        let s = feed(b"ab");
        let f = build(&s.lock(), true, true);
        let c = f.cursor.unwrap();
        assert_eq!((c.row, c.col, c.style), (0, 2, CursorStyle::Bar));
        assert!(build(&s.lock(), false, true).cursor.is_none());
        assert!(build(&s.lock(), true, false).cursor.is_none());
        s.feed(b"\x1b[2 q");
        assert_eq!(build(&s.lock(), true, true).cursor.unwrap().style, CursorStyle::Block);
        s.feed(b"\x1b[?25l");
        assert!(build(&s.lock(), true, true).cursor.is_none());
    }

    #[test]
    fn inverse_swaps_colours() {
        let s = feed(b"\x1b[7mx");
        let f = build(&s.lock(), true, true);
        assert_eq!(f.backgrounds, vec![(0, 0, 1, theme::TERM_FG)]);
        assert_eq!(f.lines[0][0].fg.rgb, theme::TERM_BG);
    }
}
