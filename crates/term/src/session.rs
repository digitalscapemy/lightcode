//! One terminal's state, without UI: the VT parser, the grid and scrollback,
//! the selection, and the bytes it owes the pty.
//!
//! Shared between threads. The pty reader feeds output in on its own thread,
//! so the UI thread only ever paints; it is told "something changed" through
//! the wake callback and coalesces a burst of output into one frame.

use std::sync::{Arc, Mutex, MutexGuard};

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle, Processor};

use crate::mouse::MouseModes;
use crate::paste;
use crate::theme;

/// Where the terminal's own replies and the user's input go: the pane's pty.
pub type Sink = Arc<dyn Fn(&[u8]) + Send + Sync>;
/// Called (on any thread) when there is something new to paint.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Scrollback rows, as v1.0.3's xterm.js was set up.
pub const SCROLLBACK: usize = 5000;

/// Things the program in the terminal asked for that the view acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Title(String),
    ResetTitle,
    Bell,
}

#[derive(Clone)]
pub struct SessionListener {
    sink: Sink,
    events: Arc<Mutex<Vec<SessionEvent>>>,
    size: Arc<Mutex<WindowSize>>,
}

impl SessionListener {
    fn push(&self, e: SessionEvent) {
        if let Ok(mut v) = self.events.lock() {
            v.push(e);
        }
    }
}

/// Answers the terminal's own replies (cursor position reports, colour
/// queries, size queries) back down the pty. ConPTY asks for the cursor
/// position at start-up and waits for the answer, so this is not optional on
/// Windows; agents ask for the background colour (OSC 11) to pick their own
/// palette.
impl EventListener for SessionListener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => (self.sink)(text.as_bytes()),
            Event::ColorRequest(index, format) => {
                let reply = format(theme::palette_index(index));
                (self.sink)(reply.as_bytes());
            }
            Event::TextAreaSizeRequest(format) => {
                let size = self.size.lock().map(|s| *s).ok();
                if let Some(size) = size {
                    (self.sink)(format(size).as_bytes());
                }
            }
            Event::Title(t) => self.push(SessionEvent::Title(t)),
            Event::ResetTitle => self.push(SessionEvent::ResetTitle),
            Event::Bell => self.push(SessionEvent::Bell),
            // OSC 52 is ignored both ways, as in v1.0.3 (xterm.js without its
            // clipboard addon). Reading would let any program, or any file
            // `cat` prints, take what was copied; writing would let it swap
            // the clipboard for a command the person then pastes themselves.
            _ => {}
        }
    }
}

/// The modes that change what input means.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub alt_screen: bool,
    pub alternate_scroll: bool,
    pub focus_reports: bool,
    pub mouse: MouseModes,
}

pub struct TermSession {
    term: Mutex<Term<SessionListener>>,
    parser: Mutex<Processor>,
    sink: Sink,
    wake: Wake,
    events: Arc<Mutex<Vec<SessionEvent>>>,
    size: Arc<Mutex<WindowSize>>,
}

impl TermSession {
    pub fn new(cols: usize, rows: usize, sink: Sink, wake: Wake) -> Arc<Self> {
        let events = Arc::new(Mutex::new(Vec::new()));
        let size = Arc::new(Mutex::new(WindowSize {
            num_lines: rows as u16,
            num_cols: cols as u16,
            cell_width: 8,
            cell_height: 16,
        }));
        let listener = SessionListener { sink: sink.clone(), events: events.clone(), size: size.clone() };
        // v1.0.3's cursor: a blinking 2px bar. A program can still ask for
        // another shape (DECSCUSR) and gets it.
        let config = Config {
            scrolling_history: SCROLLBACK,
            default_cursor_style: CursorStyle { shape: CursorShape::Beam, blinking: true },
            ..Config::default()
        };
        let term = Term::new(config, &TermSize::new(cols.max(2), rows.max(1)), listener);
        Arc::new(TermSession {
            term: Mutex::new(term),
            parser: Mutex::new(Processor::new()),
            sink,
            wake,
            events,
            size,
        })
    }

    /// Program output. Safe from any thread.
    pub fn feed(&self, bytes: &[u8]) {
        {
            let (Ok(mut parser), Ok(mut term)) = (self.parser.lock(), self.term.lock()) else { return };
            parser.advance(&mut *term, bytes);
        }
        (self.wake)();
    }

    pub fn lock(&self) -> MutexGuard<'_, Term<SessionListener>> {
        self.term.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn take_events(&self) -> Vec<SessionEvent> {
        self.events.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
    }

    /// Bytes the user typed: the view jumps back to the live screen, as every
    /// terminal does, so what is typed is seen.
    pub fn input(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.lock().scroll_display(Scroll::Bottom);
        (self.sink)(bytes);
    }

    /// Bytes that bypass the view (a reply the app owes, `lc send`).
    pub fn write_raw(&self, bytes: &[u8]) {
        (self.sink)(bytes);
    }

    pub fn paste(&self, text: &str) {
        let bracketed = self.modes().bracketed_paste;
        self.input(&paste::paste_bytes(text, bracketed));
    }

    pub fn modes(&self) -> Modes {
        let t = self.lock();
        let m = *t.mode();
        Modes {
            app_cursor: m.contains(TermMode::APP_CURSOR),
            bracketed_paste: m.contains(TermMode::BRACKETED_PASTE),
            alt_screen: m.contains(TermMode::ALT_SCREEN),
            alternate_scroll: m.contains(TermMode::ALTERNATE_SCROLL),
            focus_reports: m.contains(TermMode::FOCUS_IN_OUT),
            mouse: MouseModes {
                click: m.contains(TermMode::MOUSE_REPORT_CLICK),
                drag: m.contains(TermMode::MOUSE_DRAG),
                motion: m.contains(TermMode::MOUSE_MOTION),
                sgr: m.contains(TermMode::SGR_MOUSE),
                utf8: m.contains(TermMode::UTF8_MOUSE),
            },
        }
    }

    pub fn size(&self) -> (usize, usize) {
        let t = self.lock();
        (t.columns(), t.screen_lines())
    }

    /// Returns true when the grid size actually changed (and the pty must be told).
    pub fn resize(&self, cols: usize, rows: usize, cell_w: u16, cell_h: u16) -> bool {
        let (cols, rows) = (cols.max(2), rows.max(1));
        if let Ok(mut s) = self.size.lock() {
            *s = WindowSize { num_lines: rows as u16, num_cols: cols as u16, cell_width: cell_w, cell_height: cell_h };
        }
        let mut t = self.lock();
        if t.columns() == cols && t.screen_lines() == rows {
            return false;
        }
        t.resize(TermSize::new(cols, rows));
        true
    }

    /// The program asked to hear when the pane gains or loses focus.
    pub fn focus_changed(&self, focused: bool) {
        if self.modes().focus_reports {
            (self.sink)(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    pub fn scroll(&self, lines: i32) {
        if lines != 0 {
            self.lock().scroll_display(Scroll::Delta(lines));
        }
    }

    pub fn scroll_to_bottom(&self) {
        self.lock().scroll_display(Scroll::Bottom);
    }

    pub fn display_offset(&self) -> usize {
        self.lock().grid().display_offset()
    }

    /// The grid point under a viewport cell.
    pub fn point_at(&self, col: usize, row: usize) -> Point {
        let t = self.lock();
        let offset = t.grid().display_offset() as i32;
        let col = col.min(t.columns().saturating_sub(1));
        let row = row.min(t.screen_lines().saturating_sub(1));
        Point::new(Line(row as i32 - offset), Column(col))
    }

    pub fn start_selection(&self, point: Point, side: Side, ty: SelectionType) {
        self.lock().selection = Some(Selection::new(ty, point, side));
    }

    pub fn update_selection(&self, point: Point, side: Side) {
        if let Some(sel) = self.lock().selection.as_mut() {
            sel.update(point, side);
        }
    }

    pub fn clear_selection(&self) {
        self.lock().selection = None;
    }

    pub fn has_selection(&self) -> bool {
        self.lock().selection.as_ref().is_some_and(|s| !s.is_empty())
    }

    /// The selected text, or None when nothing is selected. A selection over
    /// blank cells only is dropped as if there were none: drag-selecting empty
    /// rows used to paint a big highlight and copy nothing.
    pub fn selection_text(&self) -> Option<String> {
        let text = self.lock().selection_to_string()?;
        if text.trim().is_empty() { None } else { Some(text) }
    }

    /// Selections with no visible text are cleared as soon as they settle.
    pub fn drop_blank_selection(&self) {
        let blank = {
            let t = self.lock();
            t.selection.is_some() && t.selection_to_string().is_none_or(|s| s.trim().is_empty())
        };
        if blank {
            self.clear_selection();
        }
    }

    /// The last line (grid coordinates) holding visible text, if any. Used to
    /// keep a selection from starting in the blank area under the prompt.
    pub fn last_content_line(&self) -> Option<Line> {
        let t = self.lock();
        let grid = t.grid();
        let top = grid.topmost_line().0;
        let bottom = grid.bottommost_line().0;
        (top..=bottom).rev().map(Line).find(|&line| {
            let row = &grid[line];
            (0..grid.columns()).any(|c| {
                let cell = &row[Column(c)];
                cell.c != ' ' && cell.c != '\0' && !cell.flags.contains(Flags::HIDDEN)
            })
        })
    }

    /// One grid line as text, with the column each char sits in (wide
    /// characters take two columns, so char index and column differ).
    pub fn line_text(&self, line: Line) -> (String, Vec<usize>) {
        let t = self.lock();
        let grid = t.grid();
        if line < grid.topmost_line() || line > grid.bottommost_line() {
            return (String::new(), Vec::new());
        }
        let row = &grid[line];
        let mut text = String::new();
        let mut cols = Vec::new();
        for c in 0..grid.columns() {
            let cell = &row[Column(c)];
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            text.push(if cell.c == '\0' { ' ' } else { cell.c });
            cols.push(c);
        }
        (text, cols)
    }

    /// The OSC 8 hyperlink at a grid point, if the program printed one there.
    pub fn hyperlink_at(&self, point: Point) -> Option<String> {
        let t = self.lock();
        let grid = t.grid();
        if point.line < grid.topmost_line() || point.line > grid.bottommost_line() || point.column.0 >= grid.columns() {
            return None;
        }
        grid[point].hyperlink().map(|h| h.uri().to_string())
    }

    /// Everything on the visible screen, one line per row, trailing blanks
    /// trimmed. What `lc read` returns and what the quiet-status heuristics
    /// look at.
    pub fn screen_text(&self) -> String {
        let t = self.lock();
        let grid = t.grid();
        let mut out = Vec::new();
        for r in 0..grid.screen_lines() {
            let row = &grid[Line(r as i32)];
            let mut s = String::new();
            for c in 0..grid.columns() {
                let cell = &row[Column(c)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                s.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
            out.push(s.trim_end().to_string());
        }
        while out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
        out.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> (Arc<TermSession>, Arc<Mutex<Vec<u8>>>) {
        let written = Arc::new(Mutex::new(Vec::new()));
        let w = written.clone();
        let sink: Sink = Arc::new(move |b: &[u8]| w.lock().unwrap().extend_from_slice(b));
        (TermSession::new(20, 5, sink, Arc::new(|| {})), written)
    }

    #[test]
    fn prints_text_and_reads_it_back() {
        let (s, _) = session();
        s.feed(b"hello\r\nworld");
        assert_eq!(s.screen_text(), "hello\nworld");
        assert_eq!(s.last_content_line(), Some(Line(1)));
    }

    #[test]
    fn answers_cursor_position_and_colour_queries() {
        let (s, w) = session();
        // ConPTY's start-up question: where is the cursor?
        s.feed(b"ab\x1b[6n");
        assert_eq!(&*w.lock().unwrap(), b"\x1b[1;3R");
        w.lock().unwrap().clear();
        s.feed(b"\x1b]11;?\x07");
        let reply = String::from_utf8(w.lock().unwrap().clone()).unwrap();
        assert!(reply.starts_with("\x1b]11;rgb:0b0b/0b0b/0d0d"), "{reply:?}");
    }

    #[test]
    fn title_and_bell_become_events() {
        let (s, _) = session();
        s.feed(b"\x1b]0;my title\x07\x07");
        assert_eq!(s.take_events(), vec![SessionEvent::Title("my title".into()), SessionEvent::Bell]);
        assert!(s.take_events().is_empty());
    }

    #[test]
    fn osc52_cannot_touch_the_clipboard() {
        let (s, w) = session();
        s.feed(b"\x1b]52;c;ZXZpbA==\x07\x1b]52;c;?\x07");
        assert!(s.take_events().is_empty());
        assert!(w.lock().unwrap().is_empty());
    }

    #[test]
    fn paste_respects_bracketed_mode() {
        let (s, w) = session();
        s.paste("a\nb");
        assert_eq!(&*w.lock().unwrap(), b"a\rb");
        w.lock().unwrap().clear();
        s.feed(b"\x1b[?2004h");
        assert!(s.modes().bracketed_paste);
        s.paste("a\nb");
        assert_eq!(&*w.lock().unwrap(), b"\x1b[200~a\nb\x1b[201~");
    }

    #[test]
    fn selection_copies_text_and_blank_selections_are_dropped() {
        let (s, _) = session();
        s.feed(b"one two\r\nthree");
        s.start_selection(Point::new(Line(0), Column(0)), Side::Left, SelectionType::Simple);
        s.update_selection(Point::new(Line(0), Column(2)), Side::Right);
        assert_eq!(s.selection_text().as_deref(), Some("one"));
        s.start_selection(Point::new(Line(3), Column(0)), Side::Left, SelectionType::Simple);
        s.update_selection(Point::new(Line(4), Column(5)), Side::Right);
        assert_eq!(s.selection_text(), None);
        s.drop_blank_selection();
        assert!(!s.has_selection());
    }

    #[test]
    fn modes_follow_the_program() {
        let (s, w) = session();
        s.feed(b"\x1b[?1h\x1b[?1000h\x1b[?1006h\x1b[?1004h");
        let m = s.modes();
        assert!(m.app_cursor && m.mouse.click && m.mouse.sgr && m.focus_reports);
        s.focus_changed(true);
        assert_eq!(&*w.lock().unwrap(), b"\x1b[I");
    }

    #[test]
    fn resize_reports_change_once() {
        let (s, _) = session();
        assert!(s.resize(30, 10, 8, 16));
        assert!(!s.resize(30, 10, 8, 16));
        assert_eq!(s.size(), (30, 10));
    }

    #[test]
    fn wide_chars_map_to_columns() {
        let (s, _) = session();
        s.feed("a\u{4e2d}b".as_bytes());
        let (text, cols) = s.line_text(Line(0));
        assert!(text.starts_with("a\u{4e2d}b"));
        assert_eq!(&cols[..3], &[0, 1, 3]);
    }

    #[test]
    fn osc8_links_are_found() {
        let (s, _) = session();
        s.feed(b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\ plain");
        assert_eq!(s.hyperlink_at(Point::new(Line(0), Column(1))).as_deref(), Some("https://example.com"));
        assert_eq!(s.hyperlink_at(Point::new(Line(0), Column(6))), None);
    }
}
