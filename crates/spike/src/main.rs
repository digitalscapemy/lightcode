//! Stage-0 spike: can gpui + alacritty_terminal + portable-pty carry a Light Code pane?
//!
//! One window, one PowerShell pane, drawn on a canvas in the app's own colours.
//! Throwaway by design: what survives goes to crates/term once the spike passes.

use std::io::{Read, Write};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::thread;

use alacritty_terminal::event::{Event as TermEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};
use alacritty_terminal::Term;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    App, Bounds, Context, ElementInputHandler, EntityInputHandler, FocusHandle, Focusable, Font, Hsla, KeyDownEvent, Keystroke, Pixels,
    ScrollEvent, SharedString, Task, TextRun, UTF16Selection, Window, WindowBounds, WindowOptions, canvas,
    div, fill, font, point, prelude::*, px, rgb, size,
};
use gpui_platform::application;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

const TERM_BG: u32 = 0x0b0b0d;
const TERM_FG: u32 = 0xe4e4e7;
const SELECTION_BG: u32 = 0x264f78;
const FONT_SIZE: f32 = 14.0;
const LINE_HEIGHT: f32 = 1.2;

/// xterm.js theme from src/renderer/src/theme.ts, ANSI 0..15.
const ANSI: [u32; 16] = [
    0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, //
    0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
];

#[cfg(windows)]
const FONT_FAMILY: &str = "Cascadia Mono";
#[cfg(not(windows))]
const FONT_FAMILY: &str = "Menlo";

type Writer = Arc<Mutex<Box<dyn Write + Send>>>;

/// Answers the terminal's own replies (cursor position reports and the like)
/// back down the pty. ConPTY asks for the cursor position at start-up and
/// waits for the answer, so this is not optional on Windows.
#[derive(Clone)]
struct Listener {
    writer: Writer,
}

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        if let TermEvent::PtyWrite(text) = event
            && let Ok(mut w) = self.writer.lock()
        {
            let _ = w.write_all(text.as_bytes());
            let _ = w.flush();
        }
    }
}

struct TerminalView {
    term: Arc<Mutex<Term<Listener>>>,
    writer: Writer,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    grid: Arc<Mutex<(usize, usize)>>,
    focus: FocusHandle,
    marked: Option<String>,
    cursor_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    _redraw: Task<()>,
}

impl TerminalView {
    fn new(cx: &mut Context<Self>) -> Self {
        let (cols, rows) = (100usize, 30usize);
        let pair = native_pty_system()
            .openpty(PtySize { rows: rows as u16, cols: cols as u16, pixel_width: 0, pixel_height: 0 })
            .expect("openpty");

        let mut cmd = CommandBuilder::new(default_shell());
        cmd.arg("-NoLogo");
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            cmd.cwd(home);
        }
        let _child = pair.slave.spawn_command(cmd).expect("spawn shell");
        drop(pair.slave);

        let writer: Writer = Arc::new(Mutex::new(pair.master.take_writer().expect("writer")));
        let mut reader = pair.master.try_clone_reader().expect("reader");
        let listener = Listener { writer: writer.clone() };
        let config = Config { scrolling_history: 10_000, ..Config::default() };
        let term = Arc::new(Mutex::new(Term::new(config, &TermSize::new(cols, rows), listener)));

        // Parse on the reader thread so the UI thread only ever paints; it is
        // told "something changed" and coalesces a burst into one frame.
        let (tx, mut rx) = mpsc::unbounded::<()>();
        let parse_term = term.clone();
        thread::spawn(move || {
            let mut parser: Processor = Processor::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut t) = parse_term.lock() {
                            parser.advance(&mut *t, &buf[..n]);
                        }
                        if tx.unbounded_send(()).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let redraw = cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                while rx.try_recv().is_ok() {}
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });

        Self {
            term,
            writer,
            master: Arc::new(Mutex::new(pair.master)),
            grid: Arc::new(Mutex::new((cols, rows))),
            focus: cx.focus_handle(),
            marked: None,
            cursor_bounds: Arc::new(Mutex::new(None)),
            _redraw: redraw,
        }
    }

    fn write(&self, bytes: &[u8]) {
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if ks.modifiers.control && ks.modifiers.shift && ks.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                // Copied text must never reach the shell as control sequences:
                // an ESC inside it could close bracketed paste early (`\x1b[201~`)
                // and turn the rest into typed commands. Keep tab and line breaks,
                // drop every other C0/C1 control.
                let text: String = text
                    .chars()
                    .filter(|c| matches!(c, '\t' | '\n' | '\r') || !c.is_control())
                    .collect();
                let bracketed = self.term.lock().map(|t| t.mode().contains(TermMode::BRACKETED_PASTE)).unwrap_or(false);
                if bracketed {
                    self.write(b"\x1b[200~");
                    self.write(text.as_bytes());
                    self.write(b"\x1b[201~");
                } else {
                    self.write(text.replace("\r\n", "\r").replace('\n', "\r").as_bytes());
                }
            }
            return;
        }
        // Plain text (with or without shift, AltGr included) is left to the
        // platform: it arrives as WM_CHAR / insertText through the input
        // handler below, which is also the only road IME composition takes.
        if is_text_key(ks, ev.prefer_character_input) {
            return;
        }
        let app_cursor = self.term.lock().map(|t| t.mode().contains(TermMode::APP_CURSOR)).unwrap_or(false);
        if let Some(bytes) = key_bytes(ks, app_cursor) {
            if let Ok(mut t) = self.term.lock() {
                t.scroll_display(Scroll::Bottom);
            }
            self.write(&bytes);
            cx.stop_propagation();
        }
    }

    fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        if let Ok(mut t) = self.term.lock() {
            t.scroll_display(Scroll::Bottom);
        }
        self.write(text.as_bytes());
        cx.notify();
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let line_h = px(FONT_SIZE * LINE_HEIGHT);
        let dy = ev.delta.pixel_delta(line_h).y;
        let lines = (f32::from(dy) / f32::from(line_h)).round() as i32;
        if lines != 0
            && let Ok(mut t) = self.term.lock()
        {
            t.scroll_display(Scroll::Delta(lines));
            cx.notify();
        }
    }
}

/// The terminal is not an editable document: there is no text to hand back to
/// the platform, only a place to type into. Committed text goes to the pty;
/// composition (IME) is held as `marked` until it commits.
impl EntityInputHandler for TerminalView {
    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let at = self.marked.as_ref().map_or(0, |m| m.encode_utf16().count());
        Some(UTF16Selection { range: at..at, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        self.type_text(text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        new_text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!new_text.is_empty()).then(|| new_text.to_string());
        cx.notify();
    }

    fn bounds_for_range(&mut self, _: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        // Where the IME candidate window should sit: the cursor cell.
        *self.cursor_bounds.lock().ok()?
    }

    fn character_index_for_point(&mut self, _: gpui::Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// One stretch of cells drawn with one style, starting at `col`.
struct Segment {
    col: usize,
    text: String,
    fg: Hsla,
    bold: bool,
    italic: bool,
    underline: bool,
}

struct Frame {
    cell_w: Pixels,
    line_h: Pixels,
    backgrounds: Vec<(usize, usize, usize, Hsla)>, // row, col, width in cells, colour
    rows: Vec<Vec<Segment>>,
    cursor: Option<(usize, usize, CursorShape, Hsla)>,
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        let term = self.term.clone();
        let master = self.master.clone();
        let grid = self.grid.clone();
        let focused = self.focus.is_focused(window);
        let entity = cx.entity();
        let focus = self.focus.clone();
        let cursor_bounds = self.cursor_bounds.clone();
        let marked = self.marked.clone();

        div()
            .size_full()
            .bg(rgb(TERM_BG))
            .p(px(6.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(
                canvas(
                    move |bounds, window, _cx| {
                        let base = font(FONT_FAMILY);
                        let font_size = px(FONT_SIZE);
                        let ts = window.text_system();
                        let font_id = ts.resolve_font(&base);
                        let cell_w = ts.advance(font_id, font_size, 'M').map(|s| s.width).unwrap_or(px(8.));
                        let line_h = px((FONT_SIZE * LINE_HEIGHT).round());

                        let cols = ((f32::from(bounds.size.width) / f32::from(cell_w)).floor() as usize).max(2);
                        let rows = ((f32::from(bounds.size.height) / f32::from(line_h)).floor() as usize).max(1);
                        let mut t = term.lock().unwrap();
                        {
                            let mut g = grid.lock().unwrap();
                            if *g != (cols, rows) {
                                *g = (cols, rows);
                                t.resize(TermSize::new(cols, rows));
                                let _ = master.lock().unwrap().resize(PtySize {
                                    rows: rows as u16,
                                    cols: cols as u16,
                                    pixel_width: 0,
                                    pixel_height: 0,
                                });
                            }
                        }
                        build_frame(&t, cell_w, line_h, focused)
                    },
                    move |bounds, frame, window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
                        let origin = bounds.origin;
                        for &(row, col, width, color) in &frame.backgrounds {
                            let b = Bounds::new(
                                point(origin.x + frame.cell_w * col as f32, origin.y + frame.line_h * row as f32),
                                size(frame.cell_w * width as f32, frame.line_h),
                            );
                            window.paint_quad(fill(b, color));
                        }
                        let font_size = px(FONT_SIZE);
                        for (row, segments) in frame.rows.iter().enumerate() {
                            for seg in segments {
                                let mut f: Font = font(FONT_FAMILY);
                                if seg.bold {
                                    f = f.bold();
                                }
                                if seg.italic {
                                    f = f.italic();
                                }
                                let run = TextRun {
                                    len: seg.text.len(),
                                    font: f,
                                    color: seg.fg,
                                    background_color: None,
                                    underline: seg.underline.then(|| gpui::UnderlineStyle {
                                        color: Some(seg.fg),
                                        thickness: px(1.),
                                        wavy: false,
                                    }),
                                    strikethrough: None,
                                };
                                let text: SharedString = seg.text.clone().into();
                                let line = window.text_system().shape_line(text, font_size, &[run], None);
                                let at = point(
                                    origin.x + frame.cell_w * seg.col as f32,
                                    origin.y + frame.line_h * row as f32,
                                );
                                let _ = line.paint(at, frame.line_h, gpui::TextAlign::Left, None, window, cx);
                            }
                        }
                        if let Some((row, col, shape, color)) = frame.cursor {
                            let x = origin.x + frame.cell_w * col as f32;
                            let y = origin.y + frame.line_h * row as f32;
                            if let Ok(mut cb) = cursor_bounds.lock() {
                                *cb = Some(Bounds::new(point(x, y), size(frame.cell_w, frame.line_h)));
                            }
                            // IME composition, drawn underlined at the cursor until it commits.
                            if let Some(m) = marked.as_ref() {
                                let fg: Hsla = rgb(TERM_FG).into();
                                let run = TextRun {
                                    len: m.len(),
                                    font: font(FONT_FAMILY),
                                    color: fg,
                                    background_color: Some(rgb(TERM_BG).into()),
                                    underline: Some(gpui::UnderlineStyle { color: Some(fg), thickness: px(1.), wavy: false }),
                                    strikethrough: None,
                                };
                                let line = window.text_system().shape_line(m.clone().into(), px(FONT_SIZE), &[run], None);
                                let _ = line.paint(point(x, y), frame.line_h, gpui::TextAlign::Left, None, window, cx);
                                return;
                            }
                            let b = match shape {
                                CursorShape::Beam => Bounds::new(point(x, y), size(px(2.), frame.line_h)),
                                CursorShape::Underline => {
                                    Bounds::new(point(x, y + frame.line_h - px(2.)), size(frame.cell_w, px(2.)))
                                }
                                _ => Bounds::new(point(x, y), size(frame.cell_w, frame.line_h)),
                            };
                            if matches!(shape, CursorShape::HollowBlock) {
                                window.paint_quad(gpui::outline(b, color, gpui::BorderStyle::Solid));
                            } else {
                                window.paint_quad(fill(b, color.opacity(0.7)));
                            }
                        }
                    },
                )
                .size_full(),
            )
    }
}

fn build_frame(t: &Term<Listener>, cell_w: Pixels, line_h: Pixels, focused: bool) -> Frame {
    let content = t.renderable_content();
    let colors = content.colors;
    let offset = content.display_offset as i32;
    let screen = t.screen_lines();
    let mut rows: Vec<Vec<Segment>> = (0..screen).map(|_| Vec::new()).collect();
    let mut backgrounds = Vec::new();
    let default_bg = rgb_of(Color::Named(NamedColor::Background), colors);
    let selection = content.selection;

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
        let mut fg = rgb_of(cell.fg, colors);
        let mut bg = rgb_of(cell.bg, colors);
        if cell.flags.contains(Flags::BOLD)
            && let Color::Named(n) = cell.fg
            && (n as usize) < 8
        {
            fg = rgb_of(Color::Named(bright(n)), colors);
        }
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        let selected = selection.is_some_and(|s| s.contains(indexed.point));
        if selected {
            bg = Rgb { r: (SELECTION_BG >> 16) as u8, g: (SELECTION_BG >> 8) as u8, b: SELECTION_BG as u8 };
        }
        let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
        if bg != default_bg {
            backgrounds.push((row, col, width, hsla(bg, 1.0)));
        }
        if cell.c == ' ' || cell.flags.contains(Flags::HIDDEN) {
            continue;
        }
        let alpha = if cell.flags.contains(Flags::DIM) { 0.66 } else { 1.0 };
        let fg = hsla(fg, alpha);
        let bold = cell.flags.contains(Flags::BOLD);
        let italic = cell.flags.contains(Flags::ITALIC);
        let underline = cell.flags.intersects(Flags::ALL_UNDERLINES);

        let segs = &mut rows[row];
        let extend = width == 1
            && segs.last().is_some_and(|s: &Segment| {
                s.col + s.text.chars().count() == col
                    && s.fg == fg
                    && s.bold == bold
                    && s.italic == italic
                    && s.underline == underline
                    && s.text.is_ascii()
            })
            && cell.c.is_ascii();
        if extend {
            segs.last_mut().unwrap().text.push(cell.c);
        } else {
            let mut text = cell.c.to_string();
            if let Some(zw) = cell.zerowidth() {
                text.extend(zw);
            }
            segs.push(Segment { col, text, fg, bold, italic, underline });
        }
    }

    let cursor = (!content.mode.contains(TermMode::SHOW_CURSOR) || content.cursor.shape == CursorShape::Hidden)
        .then_some(())
        .map_or_else(
            || {
                let row = content.cursor.point.line.0 + offset;
                (row >= 0 && (row as usize) < screen).then(|| {
                    let shape = if focused { content.cursor.shape } else { CursorShape::HollowBlock };
                    (row as usize, content.cursor.point.column.0, shape, hsla(rgb_of(Color::Named(NamedColor::Cursor), colors), 1.0))
                })
            },
            |_| None,
        );

    Frame { cell_w, line_h, backgrounds, rows, cursor }
}

fn bright(n: NamedColor) -> NamedColor {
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

fn rgb_u32(v: u32) -> Rgb {
    Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
}

/// A cell colour as RGB: the program's own override first (OSC 4/10/11), then the theme.
fn rgb_of(color: Color, colors: &Colors) -> Rgb {
    match color {
        Color::Spec(rgb) => rgb,
        Color::Indexed(i) => colors[i as usize].unwrap_or_else(|| indexed(i)),
        Color::Named(n) => colors[n].unwrap_or_else(|| match n {
            NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => rgb_u32(TERM_FG),
            NamedColor::DimForeground => rgb_u32(0xa1a1aa),
            NamedColor::Background => rgb_u32(TERM_BG),
            other => {
                let i = other as usize;
                if i < 16 {
                    rgb_u32(ANSI[i])
                } else {
                    // Dim variants sit right after the 256 table + fg/bg/cursor.
                    let base = rgb_u32(ANSI[(i - NamedColor::DimBlack as usize) % 8]);
                    Rgb { r: base.r * 2 / 3, g: base.g * 2 / 3, b: base.b * 2 / 3 }
                }
            }
        }),
    }
}

fn indexed(i: u8) -> Rgb {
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

fn hsla(c: Rgb, alpha: f32) -> Hsla {
    let mut h: Hsla = rgb(((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32).into();
    h.a = alpha;
    h
}

/// A keystroke whose only effect is to type its character. Those are not
/// written on key-down: the same character comes again as text input.
fn is_text_key(ks: &Keystroke, prefer_character_input: bool) -> bool {
    let m = &ks.modifiers;
    let typed = ks.key_char.as_ref().is_some_and(|c| !c.is_empty());
    typed && (prefer_character_input || (!m.control && !m.alt && !m.platform))
}

/// The bytes a key sends, xterm-style. None for keys the terminal does not take.
fn key_bytes(ks: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let m = &ks.modifiers;
    let csi = |s: &str| -> Vec<u8> {
        if app_cursor && !m.control && !m.alt && !m.shift {
            format!("\x1bO{s}").into_bytes()
        } else {
            format!("\x1b[{s}").into_bytes()
        }
    };
    let named: Option<Vec<u8>> = match ks.key.as_str() {
        "enter" => Some(if m.alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() }),
        "backspace" => Some(if m.control { b"\x08".to_vec() } else if m.alt { b"\x1b\x7f".to_vec() } else { b"\x7f".to_vec() }),
        "tab" => Some(if m.shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() }),
        "escape" => Some(b"\x1b".to_vec()),
        "up" => Some(csi("A")),
        "down" => Some(csi("B")),
        "right" => Some(if m.control { b"\x1b[1;5C".to_vec() } else { csi("C") }),
        "left" => Some(if m.control { b"\x1b[1;5D".to_vec() } else { csi("D") }),
        "home" => Some(csi("H")),
        "end" => Some(csi("F")),
        "pageup" => Some(b"\x1b[5~".to_vec()),
        "pagedown" => Some(b"\x1b[6~".to_vec()),
        "delete" => Some(b"\x1b[3~".to_vec()),
        "insert" => Some(b"\x1b[2~".to_vec()),
        "space" if m.control => Some(vec![0]),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if m.control && !m.alt && ks.key.len() == 1 {
        let c = ks.key.as_bytes()[0].to_ascii_lowercase();
        return match c {
            b'a'..=b'z' => Some(vec![c - b'a' + 1]),
            b'[' => Some(vec![0x1b]),
            b'\\' => Some(vec![0x1c]),
            b']' => Some(vec![0x1d]),
            _ => None,
        };
    }
    let text = ks.key_char.clone().or_else(|| (ks.key == "space").then(|| " ".to_string()))?;
    if m.alt && !m.control {
        let mut v = vec![0x1b];
        v.extend(text.as_bytes());
        return Some(v);
    }
    Some(text.into_bytes())
}

fn default_shell() -> String {
    if cfg!(windows) {
        let has_pwsh = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).any(|d| d.join("pwsh.exe").is_file()))
            .unwrap_or(false);
        if has_pwsh { "pwsh.exe".into() } else { "powershell.exe".into() }
    } else {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into())
    }
}

fn main() {
    application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1100.), px(700.)), cx);
        cx.open_window(
            WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() },
            |_, cx| cx.new(TerminalView::new),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
