//! The terminal as a gpui view: measures the grid, paints a [`Frame`], and
//! turns keys, text input, the mouse and drops into bytes for the session.
//!
//! The view owns no process. Output is fed into the [`TermSession`] by
//! whoever reads the pty (on its own thread); input leaves through the
//! session's sink; a size change goes to `on_resize`. What the app has to
//! decide (paste, drops, links, the title) comes out as [`TermViewEvent`]s.

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alacritty_terminal::index::Side;
use alacritty_terminal::selection::SelectionType;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler, EventEmitter,
    ExternalPaths, FocusHandle, Focusable, Font, Hsla, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent, SharedString, Subscription, Task, TextRun,
    UTF16Selection, Window, canvas, div, fill, font, point, prelude::*, px, rgb, size,
};

use crate::frame::{self, CursorStyle as Shape, Frame};
use crate::input::{self, Key, KeyModes};
use crate::links::{self, Link};
use crate::mouse::{self, Action, Button, Mods};
use crate::session::{SessionEvent, TermSession, Wake};
use crate::theme::{TERM_BG, TERM_FG};

#[cfg(windows)]
pub const FONT_FAMILY: &str = "Cascadia Mono";
#[cfg(target_os = "macos")]
pub const FONT_FAMILY: &str = "Menlo";
#[cfg(not(any(windows, target_os = "macos")))]
pub const FONT_FAMILY: &str = "DejaVu Sans Mono";

pub const DEFAULT_FONT_SIZE: f32 = 13.0;
const LINE_HEIGHT: f32 = 1.2;
const PADDING: f32 = 6.0;
/// xterm.js's blink period.
const BLINK: Duration = Duration::from_millis(530);

/// What the view asks the app to do.
#[derive(Clone, Debug, PartialEq)]
pub enum TermViewEvent {
    /// A person typed here (resets the babysitter's counter).
    ManualInput,
    Focused,
    Title(String),
    ResetTitle,
    Bell,
    /// Ctrl/Cmd+V: the app reads the clipboard (images and files included)
    /// and calls [`TerminalView::paste`].
    PasteRequested,
    /// Files dropped on the pane; the app quotes them (model::paths) and pastes.
    FilesDropped(Vec<PathBuf>),
    /// Ctrl/Cmd+click on a link that passed the scheme check.
    OpenLink(String),
}

/// Is this keystroke one of the app's own shortcuts? Those must reach the app
/// rather than the shell (model::keys::is_app_shortcut).
pub type ShortcutFilter = Rc<dyn Fn(&Keystroke) -> bool>;
/// The grid changed size: tell the pty (cols, rows).
pub type ResizeFn = Arc<dyn Fn(u16, u16) + Send + Sync>;

#[derive(Clone, Copy, Default)]
struct Metrics {
    origin: Point<Pixels>,
    cell_w: Pixels,
    line_h: Pixels,
    cols: usize,
    rows: usize,
}

pub struct TerminalView {
    session: Arc<TermSession>,
    focus: FocusHandle,
    font_size: f32,
    marked: Option<String>,
    metrics: Arc<Mutex<Metrics>>,
    on_resize: Option<ResizeFn>,
    shortcut_filter: Option<ShortcutFilter>,
    /// Left button held, and whether it went to the program (mouse mode) or
    /// is making a selection.
    dragging: Option<bool>,
    scroll_px: f32,
    hover_link: Option<Link>,
    blink_on: bool,
    blink_epoch: usize,
    exited: bool,
    _redraw: Task<()>,
    _blink: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<TermViewEvent> for TerminalView {}

/// A wake callback plus the stream it feeds, for [`TerminalView::new`].
pub fn wake_channel() -> (Wake, mpsc::UnboundedReceiver<()>) {
    let (tx, rx) = mpsc::unbounded::<()>();
    (Arc::new(move || drop(tx.unbounded_send(()))), rx)
}

impl TerminalView {
    /// `wakes` is the receiving end of the session's wake callback
    /// ([`wake_channel`]): a burst of output becomes one repaint.
    pub fn new(
        session: Arc<TermSession>,
        mut wakes: mpsc::UnboundedReceiver<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let redraw = cx.spawn(async move |this, cx| {
            while wakes.next().await.is_some() {
                while wakes.try_recv().is_ok() {}
                if this.update(cx, |v, cx| v.after_output(cx)).is_err() {
                    break;
                }
            }
        });
        let focus = cx.focus_handle();
        let subs = vec![
            cx.on_focus(&focus, window, |v, _, cx| {
                v.session.focus_changed(true);
                v.restart_blink(cx);
                cx.emit(TermViewEvent::Focused);
                cx.notify();
            }),
            cx.on_blur(&focus, window, |v, _, cx| {
                v.session.focus_changed(false);
                v._blink = None;
                cx.notify();
            }),
        ];
        TerminalView {
            session,
            focus,
            font_size: DEFAULT_FONT_SIZE,
            marked: None,
            metrics: Arc::new(Mutex::new(Metrics::default())),
            on_resize: None,
            shortcut_filter: None,
            dragging: None,
            scroll_px: 0.0,
            hover_link: None,
            blink_on: true,
            blink_epoch: 0,
            exited: false,
            _redraw: redraw,
            _blink: None,
            _subs: subs,
        }
    }

    pub fn session(&self) -> &Arc<TermSession> {
        &self.session
    }

    pub fn on_resize(&mut self, f: ResizeFn) {
        self.on_resize = Some(f);
    }

    pub fn set_shortcut_filter(&mut self, f: ShortcutFilter) {
        self.shortcut_filter = Some(f);
    }

    /// Resize the text. The pane keeps its pixel size, so a new font size
    /// means a new cols/rows count, and the next paint tells the pty.
    pub fn set_font_size(&mut self, px: f32, cx: &mut Context<Self>) {
        if (self.font_size - px).abs() > f32::EPSILON {
            self.font_size = px;
            cx.notify();
        }
    }

    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    /// The process is gone: input stops, the cursor goes.
    pub fn set_exited(&mut self, cx: &mut Context<Self>) {
        self.exited = true;
        self._blink = None;
        cx.notify();
    }

    pub fn paste(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.exited || text.is_empty() {
            return;
        }
        window.focus(&self.focus, cx);
        self.session.paste(text);
        cx.emit(TermViewEvent::ManualInput);
        cx.notify();
    }

    /// The plain-text clipboard, for an app that has nothing richer.
    pub fn paste_text_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.paste(&text, window, cx);
        }
    }

    fn after_output(&mut self, cx: &mut Context<Self>) {
        for e in self.session.take_events() {
            match e {
                SessionEvent::Title(t) => cx.emit(TermViewEvent::Title(t)),
                SessionEvent::ResetTitle => cx.emit(TermViewEvent::ResetTitle),
                SessionEvent::Bell => cx.emit(TermViewEvent::Bell),
            }
        }
        cx.notify();
    }

    /// Keep the cursor solid while typing, blinking once idle.
    fn restart_blink(&mut self, cx: &mut Context<Self>) {
        self.blink_on = true;
        self.blink_epoch += 1;
        let epoch = self.blink_epoch;
        self._blink = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK).await;
                let alive = this
                    .update(cx, |v, cx| {
                        if v.blink_epoch != epoch {
                            return false;
                        }
                        v.blink_on = !v.blink_on;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        }));
    }

    fn typed(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if self.exited || bytes.is_empty() {
            return;
        }
        self.session.input(bytes);
        self.restart_blink(cx);
        cx.emit(TermViewEvent::ManualInput);
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        if self.shortcut_filter.as_ref().is_some_and(|f| f(ks)) {
            return;
        }
        if self.exited {
            return;
        }
        let m = &ks.modifiers;
        // Cmd on macOS, Ctrl elsewhere: the modifier for both clipboard keys.
        let clip = if cfg!(target_os = "macos") { m.platform && !m.control } else { m.control && !m.platform };
        if clip && !m.alt && ks.key == "c" {
            // Copy only when there IS a selection: with none, Ctrl+C has to
            // stay SIGINT, which on Windows is the only way to interrupt an
            // agent. Clearing the selection afterwards means the very next
            // Ctrl+C interrupts again, the bargain Windows Terminal strikes.
            if let Some(text) = self.session.selection_text() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.session.clear_selection();
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        if clip && !m.alt && ks.key == "v" {
            // Through the app, so clipboard images (a screenshot) and copied
            // files paste as paths an agent can attach.
            cx.emit(TermViewEvent::PasteRequested);
            cx.stop_propagation();
            return;
        }
        // Plain text (with or without shift, AltGr included) is left to the
        // platform: it arrives as WM_CHAR / insertText through the input
        // handler below, which is also the only road IME composition takes.
        let key = key_of(ks);
        if input::is_text_key(&key, ev.prefer_character_input) {
            return;
        }
        let modes = KeyModes { app_cursor: self.session.modes().app_cursor };
        if let Some(bytes) = input::key_bytes(&key, modes) {
            self.session.clear_selection();
            self.typed(&bytes, cx);
            cx.stop_propagation();
        }
    }

    fn cell_at(&self, pos: Point<Pixels>) -> (usize, usize, Side) {
        let m = self.metrics.lock().map(|m| *m).unwrap_or_default();
        if m.cell_w <= px(0.) || m.line_h <= px(0.) {
            return (0, 0, Side::Left);
        }
        let x = f32::from(pos.x - m.origin.x).max(0.0);
        let y = f32::from(pos.y - m.origin.y).max(0.0);
        let cw = f32::from(m.cell_w);
        let col = ((x / cw) as usize).min(m.cols.saturating_sub(1));
        let row = ((y / f32::from(m.line_h)) as usize).min(m.rows.saturating_sub(1));
        let side = if x - col as f32 * cw > cw / 2.0 { Side::Right } else { Side::Left };
        (col, row, side)
    }

    fn mods(m: &gpui::Modifiers) -> Mods {
        Mods { shift: m.shift, alt: m.alt, ctrl: m.control }
    }

    fn link_modifier(m: &gpui::Modifiers) -> bool {
        if cfg!(target_os = "macos") { m.platform } else { m.control }
    }

    /// Mouse events go to the program when it asked for them, unless Shift
    /// is held: Shift is the universal "let me select anyway".
    fn reports_mouse(&self, m: &gpui::Modifiers) -> bool {
        !m.shift && self.session.modes().mouse.any()
    }

    fn on_mouse_down(&mut self, button: MouseButton, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.exited {
            return;
        }
        let (col, row, side) = self.cell_at(ev.position);
        if button == MouseButton::Left && Self::link_modifier(&ev.modifiers) {
            let point = self.session.point_at(col, row);
            if let Some(link) = links::link_at(&self.session, point) {
                cx.emit(TermViewEvent::OpenLink(link.url));
                return;
            }
        }
        if self.reports_mouse(&ev.modifiers) {
            let b = match button {
                MouseButton::Left => Button::Left,
                MouseButton::Middle => Button::Middle,
                MouseButton::Right => Button::Right,
                _ => return,
            };
            let modes = self.session.modes().mouse;
            if let Some(bytes) = mouse::report(Some(b), Action::Press, col, row, Self::mods(&ev.modifiers), modes) {
                self.session.write_raw(&bytes);
            }
            if button == MouseButton::Left {
                self.dragging = Some(true);
            }
            return;
        }
        if button != MouseButton::Left {
            return;
        }
        let point = self.session.point_at(col, row);
        // A selection may not start in the blank area under the last line of
        // output: dragging there only ever painted a big empty highlight.
        if ev.click_count == 1 && self.session.last_content_line().is_none_or(|last| point.line > last) {
            self.session.clear_selection();
            cx.notify();
            return;
        }
        let ty = match ev.click_count {
            2 => SelectionType::Semantic,
            n if n >= 3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.session.start_selection(point, side, ty);
        self.dragging = Some(false);
        cx.notify();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let (col, row, side) = self.cell_at(ev.position);
        let point = self.session.point_at(col, row);
        let link = Self::link_modifier(&ev.modifiers).then(|| links::link_at(&self.session, point)).flatten();
        if link != self.hover_link {
            self.hover_link = link;
            cx.notify();
        }
        match self.dragging {
            Some(true) => {
                let modes = self.session.modes().mouse;
                let held = ev.pressed_button.map(|_| Button::Left);
                if let Some(bytes) = mouse::report(held, Action::Motion, col, row, Self::mods(&ev.modifiers), modes) {
                    self.session.write_raw(&bytes);
                }
            }
            Some(false) if ev.pressed_button == Some(MouseButton::Left) => {
                self.session.update_selection(point, side);
                cx.notify();
            }
            _ => {
                if self.dragging.is_none() && self.session.modes().mouse.motion {
                    let modes = self.session.modes().mouse;
                    if let Some(bytes) = mouse::report(None, Action::Motion, col, row, Self::mods(&ev.modifiers), modes) {
                        self.session.write_raw(&bytes);
                    }
                }
            }
        }
    }

    fn on_mouse_up(&mut self, button: MouseButton, ev: &MouseUpEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let (col, row, _) = self.cell_at(ev.position);
        match self.dragging.take() {
            Some(true) => {
                let b = match button {
                    MouseButton::Left => Button::Left,
                    MouseButton::Middle => Button::Middle,
                    MouseButton::Right => Button::Right,
                    _ => return,
                };
                let modes = self.session.modes().mouse;
                if let Some(bytes) = mouse::report(Some(b), Action::Release, col, row, Self::mods(&ev.modifiers), modes) {
                    self.session.write_raw(&bytes);
                }
            }
            Some(false) => {
                self.session.drop_blank_selection();
                cx.notify();
            }
            None => {
                if self.reports_mouse(&ev.modifiers) && button != MouseButton::Left {
                    let b = if button == MouseButton::Right { Button::Right } else { Button::Middle };
                    let modes = self.session.modes().mouse;
                    if let Some(bytes) = mouse::report(Some(b), Action::Release, col, row, Self::mods(&ev.modifiers), modes) {
                        self.session.write_raw(&bytes);
                    }
                }
            }
        }
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, _w: &mut Window, cx: &mut Context<Self>) {
        let line_h = self.metrics.lock().map(|m| m.line_h).unwrap_or(px(16.));
        let line_h = if line_h <= px(0.) { px(16.) } else { line_h };
        self.scroll_px += f32::from(ev.delta.pixel_delta(line_h).y);
        let lines = (self.scroll_px / f32::from(line_h)).trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_px -= lines as f32 * f32::from(line_h);
        let modes = self.session.modes();
        if self.reports_mouse(&ev.modifiers) {
            let (col, row, _) = self.cell_at(ev.position);
            let b = if lines > 0 { Button::WheelUp } else { Button::WheelDown };
            for _ in 0..lines.unsigned_abs() {
                if let Some(bytes) = mouse::report(Some(b), Action::Press, col, row, Self::mods(&ev.modifiers), modes.mouse) {
                    self.session.write_raw(&bytes);
                }
            }
        } else if modes.alt_screen && modes.alternate_scroll {
            self.session.write_raw(&mouse::alternate_scroll(lines, modes.app_cursor));
        } else {
            self.session.scroll(lines);
            cx.notify();
        }
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if self.exited {
            return;
        }
        // Focus follows the drop, so whatever is typed next continues here.
        window.focus(&self.focus, cx);
        cx.emit(TermViewEvent::FilesDropped(paths.paths().to_vec()));
    }
}

/// gpui's keystroke as the input module's plain [`Key`].
pub fn key_of(ks: &Keystroke) -> Key {
    Key {
        key: ks.key.clone(),
        key_char: ks.key_char.clone(),
        ctrl: ks.modifiers.control,
        alt: ks.modifiers.alt,
        shift: ks.modifiers.shift,
        platform: ks.modifiers.platform,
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
        self.session.clear_selection();
        self.typed(text.as_bytes(), cx);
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
        let m = self.metrics.lock().ok().map(|m| *m)?;
        let t = self.session.lock();
        let c = t.grid().cursor.point;
        let offset = t.grid().display_offset() as i32;
        let row = (c.line.0 + offset).max(0) as f32;
        Some(Bounds::new(
            point(m.origin.x + m.cell_w * c.column.0 as f32, m.origin.y + m.line_h * row),
            size(m.cell_w, m.line_h),
        ))
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn hsla(rgb_u: u32, alpha: f32) -> Hsla {
    let mut h: Hsla = rgb(rgb_u).into();
    h.a = alpha;
    h
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let session = self.session.clone();
        let metrics = self.metrics.clone();
        let on_resize = self.on_resize.clone();
        let entity = cx.entity();
        let focus = self.focus.clone();
        let marked = self.marked.clone();
        let font_size = self.font_size;
        let blink_on = self.blink_on && !self.exited;
        // Ctrl/Cmd over a link: the pointer says it can be opened.
        let cursor = if self.hover_link.is_some() { CursorStyle::PointingHand } else { CursorStyle::IBeam };

        div()
            .size_full()
            .bg(rgb(TERM_BG))
            .p(px(PADDING))
            .cursor(cursor)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(|v, e, w, cx| v.on_mouse_down(MouseButton::Left, e, w, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|v, e, w, cx| v.on_mouse_down(MouseButton::Right, e, w, cx)))
            .on_mouse_down(MouseButton::Middle, cx.listener(|v, e, w, cx| v.on_mouse_down(MouseButton::Middle, e, w, cx)))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, e, w, cx| v.on_mouse_up(MouseButton::Left, e, w, cx)))
            .on_mouse_up(MouseButton::Right, cx.listener(|v, e, w, cx| v.on_mouse_up(MouseButton::Right, e, w, cx)))
            .on_mouse_up(MouseButton::Middle, cx.listener(|v, e, w, cx| v.on_mouse_up(MouseButton::Middle, e, w, cx)))
            .on_drop(cx.listener(Self::on_drop_paths))
            .child(
                canvas(
                    move |bounds, window, _cx| {
                        let base = font(FONT_FAMILY);
                        let fs = px(font_size);
                        let ts = window.text_system();
                        let font_id = ts.resolve_font(&base);
                        let cell_w = ts.advance(font_id, fs, 'M').map(|s| s.width).unwrap_or(px(font_size * 0.6));
                        let line_h = px((font_size * LINE_HEIGHT).round());
                        let cols = ((f32::from(bounds.size.width) / f32::from(cell_w)).floor() as usize).max(2);
                        let rows = ((f32::from(bounds.size.height) / f32::from(line_h)).floor() as usize).max(1);
                        // Skip hidden or collapsed panes: a 0x0 pane would
                        // resize the shell to 2 columns and garble its output.
                        if f32::from(bounds.size.width) >= 20.0 && f32::from(bounds.size.height) >= 20.0 {
                            let changed = session.resize(cols, rows, f32::from(cell_w) as u16, f32::from(line_h) as u16);
                            if changed && let Some(f) = on_resize.as_ref() {
                                f(cols as u16, rows as u16);
                            }
                        }
                        if let Ok(mut m) = metrics.lock() {
                            *m = Metrics { origin: bounds.origin, cell_w, line_h, cols, rows };
                        }
                        let frame = frame::build(&session.lock(), focused, blink_on);
                        (frame, cell_w, line_h)
                    },
                    move |bounds, (frame, cell_w, line_h), window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
                        paint_frame(&frame, bounds.origin, cell_w, line_h, font_size, marked.as_deref(), window, cx);
                    },
                )
                .size_full(),
            )
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_frame(
    frame: &Frame,
    origin: Point<Pixels>,
    cell_w: Pixels,
    line_h: Pixels,
    font_size: f32,
    marked: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) {
    for &(row, col, width, color) in &frame.backgrounds {
        let b = Bounds::new(
            point(origin.x + cell_w * col as f32, origin.y + line_h * row as f32),
            size(cell_w * width as f32, line_h),
        );
        window.paint_quad(fill(b, hsla(color, 1.0)));
    }
    let fs = px(font_size);
    for (row, segments) in frame.lines.iter().enumerate() {
        for seg in segments {
            let mut f: Font = font(FONT_FAMILY);
            // Cascadia Mono is a variable font, and gpui 0.3's DirectWrite
            // path draws its synthesized bold instance with the wrong glyphs
            // (`HEAD -> main` came out as accented garbage). Bold still reads
            // as bold through the bright colour it gets (frame::build).
            if seg.bold && !cfg!(windows) {
                f = f.bold();
            }
            if seg.italic {
                f = f.italic();
            }
            let fg = hsla(seg.fg.rgb, seg.fg.alpha);
            let run = TextRun {
                len: seg.text.len(),
                font: f,
                color: fg,
                background_color: None,
                underline: seg.underline.then_some(gpui::UnderlineStyle { color: Some(fg), thickness: px(1.), wavy: false }),
                strikethrough: seg
                    .strikeout
                    .then_some(gpui::StrikethroughStyle { color: Some(fg), thickness: px(1.) }),
            };
            let text: SharedString = seg.text.clone().into();
            let line = window.text_system().shape_line(text, fs, &[run], None);
            let at = point(origin.x + cell_w * seg.col as f32, origin.y + line_h * row as f32);
            let _ = line.paint(at, line_h, gpui::TextAlign::Left, None, window, cx);
        }
    }
    if let Some(c) = frame.cursor.as_ref() {
        let x = origin.x + cell_w * c.col as f32;
        let y = origin.y + line_h * c.row as f32;
        // IME composition, drawn underlined at the cursor until it commits.
        if let Some(m) = marked {
            let fg: Hsla = rgb(TERM_FG).into();
            let run = TextRun {
                len: m.len(),
                font: font(FONT_FAMILY),
                color: fg,
                background_color: Some(rgb(TERM_BG).into()),
                underline: Some(gpui::UnderlineStyle { color: Some(fg), thickness: px(1.), wavy: false }),
                strikethrough: None,
            };
            let line = window.text_system().shape_line(m.to_string().into(), fs, &[run], None);
            let _ = line.paint(point(x, y), line_h, gpui::TextAlign::Left, None, window, cx);
            return;
        }
        let w = if c.wide { cell_w * 2. } else { cell_w };
        let color = hsla(c.color, 1.0);
        match c.style {
            Shape::Bar => window.paint_quad(fill(Bounds::new(point(x, y), size(px(2.), line_h)), color)),
            Shape::Underline => window.paint_quad(fill(Bounds::new(point(x, y + line_h - px(2.)), size(w, px(2.))), color)),
            Shape::Block => window.paint_quad(fill(Bounds::new(point(x, y), size(w, line_h)), color.opacity(0.7))),
            Shape::Hollow => {
                window.paint_quad(gpui::outline(Bounds::new(point(x, y), size(w, line_h)), color, gpui::BorderStyle::Solid))
            }
        }
    }
}
