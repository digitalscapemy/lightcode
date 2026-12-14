//! One pane: a 26px header (title, badges, buttons) over a terminal.
//!
//! The pane owns its terminal view but not its process: the workspace spawns
//! the shell through core's PtyManager and feeds its output to the session.

use std::sync::Arc;

use core_lc::types::PaneStatus;
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, MouseButton, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use model::types::Orientation;
use term::{TermSession, TermViewEvent, TerminalView};

use crate::chat_view::{ChatView, ChatViewEvent};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

#[derive(Clone, Debug, PartialEq)]
pub enum PaneEvent {
    Focused,
    CloseRequested,
    Split { orientation: Orientation, before: bool },
    ToggleMaximize,
    /// None clears the custom name and resumes shell titles.
    Renamed(Option<String>),
    /// Something to type that the app has to produce (clipboard, dropped files).
    Paste,
    FilesDropped(Vec<std::path::PathBuf>),
    OpenLink(String),
    ManualInput,
    /// The ⋮ button, with where the menu should open.
    MenuRequested(gpui::Point<gpui::Pixels>),
    /// Type this line into the pane's terminal and press Enter.
    RunInTerminal(String),
    /// Chat was opened, closed, or moved to another conversation.
    ChatChanged,
}

pub struct PaneView {
    pub id: String,
    /// Drawn with the accent outline; set by the workspace.
    pub focused: bool,
    pub term: Entity<TerminalView>,
    auto_title: String,
    custom_name: Option<String>,
    pub cwd: String,
    git_branch: Option<String>,
    status: Option<(PaneStatus, Option<String>, bool)>,
    usage: Option<String>,
    agent: Option<String>,
    driven: u32,
    exited: Option<u32>,
    started: bool,
    renaming: Option<Entity<TextInput>>,
    /// Chat mode: kept while the terminal is shown, so switching back finds
    /// the conversation where it was.
    chat: Option<Entity<ChatView>>,
    chat_visible: bool,
    chat_status: Option<&'static str>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<PaneEvent> for PaneView {}

/// PowerShell's default window titles are long paths: shorten the noise.
pub fn tidy_title(raw: &str) -> String {
    let t = raw.trim();
    let t = if t.len() >= 14 && t[..14].eq_ignore_ascii_case("administrator:") { t[14..].trim_start() } else { t };
    let lower = t.to_ascii_lowercase();
    let trimmed = lower.strip_suffix(".exe").unwrap_or(&lower);
    if trimmed.ends_with("powershell") || trimmed.ends_with("pwsh") {
        return "PowerShell".into();
    }
    t.to_string()
}

impl PaneView {
    pub fn new(
        id: String,
        cwd: String,
        session: Arc<TermSession>,
        wakes: futures::channel::mpsc::UnboundedReceiver<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let term = cx.new(|cx| TerminalView::new(session, wakes, window, cx));
        let sub = cx.subscribe(&term, |pane, _, e: &TermViewEvent, cx| match e {
            TermViewEvent::Title(t) => {
                let tidy = tidy_title(t);
                if !tidy.is_empty() {
                    pane.auto_title = tidy;
                    cx.notify();
                }
            }
            TermViewEvent::ResetTitle => {}
            TermViewEvent::Focused => cx.emit(PaneEvent::Focused),
            TermViewEvent::ManualInput => {
                pane.started = true;
                cx.emit(PaneEvent::ManualInput)
            }
            TermViewEvent::PasteRequested => cx.emit(PaneEvent::Paste),
            TermViewEvent::FilesDropped(p) => cx.emit(PaneEvent::FilesDropped(p.clone())),
            TermViewEvent::OpenLink(u) => cx.emit(PaneEvent::OpenLink(u.clone())),
            TermViewEvent::Bell => {}
        });
        PaneView {
            id,
            focused: false,
            term,
            auto_title: "Terminal".into(),
            custom_name: None,
            cwd,
            git_branch: None,
            status: None,
            usage: None,
            agent: None,
            driven: 0,
            exited: None,
            started: false,
            renaming: None,
            chat: None,
            chat_visible: false,
            chat_status: None,
            _subs: vec![sub],
        }
    }

    pub fn chat(&self) -> Option<&Entity<ChatView>> {
        self.chat.as_ref()
    }

    pub fn chat_visible(&self) -> bool {
        self.chat_visible
    }

    /// Show chat, opening one (Claude by default) the first time, or carrying
    /// on `resume` when given.
    pub fn open_chat(
        &mut self,
        agent: core_lc::chat::ChatAgent,
        resume: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat.is_none() || resume.is_some() {
            let cwd = std::path::PathBuf::from(&self.cwd);
            let view = cx.new(|cx| ChatView::new(agent, cwd, Vec::new(), resume, window, cx));
            let sub = cx.subscribe_in(&view, window, |pane, _, e: &ChatViewEvent, window, cx| match e {
                ChatViewEvent::ContinueInTerminal(cmd) => {
                    pane.chat_visible = false;
                    pane.chat_status = None;
                    let h = pane.term.read(cx).focus_handle(cx);
                    window.focus(&h, cx);
                    cx.emit(PaneEvent::RunInTerminal(cmd.clone()));
                    cx.emit(PaneEvent::ChatChanged);
                    cx.notify();
                }
                ChatViewEvent::Busy(s) => {
                    pane.chat_status = *s;
                    cx.emit(PaneEvent::ChatChanged);
                    cx.notify();
                }
                ChatViewEvent::Focused => cx.emit(PaneEvent::Focused),
            });
            self._subs.push(sub);
            self.chat = Some(view);
        }
        self.chat_visible = true;
        if let Some(c) = &self.chat {
            let h = c.read(cx).focus_handle(cx);
            window.focus(&h, cx);
        }
        cx.emit(PaneEvent::ChatChanged);
        cx.notify();
    }

    /// The chat a restart brings back: built, not focused, agent not started.
    pub fn restore_chat(&mut self, chat: &model::types::PaneChat, window: &mut Window, cx: &mut Context<Self>) {
        let agent = if chat.agent == "codex" { core_lc::chat::ChatAgent::Codex } else { core_lc::chat::ChatAgent::Claude };
        let focus = window.focused(cx);
        self.open_chat(agent, chat.session.clone(), window, cx);
        self.chat_visible = chat.visible;
        if let Some(f) = focus {
            window.focus(&f, cx);
        }
    }

    /// What to save of this pane's chat.
    pub fn chat_state(&self, cx: &App) -> Option<model::types::PaneChat> {
        let c = self.chat.as_ref()?.read(cx);
        let agent = match c.agent() {
            core_lc::chat::ChatAgent::Claude => "claude",
            core_lc::chat::ChatAgent::Codex => "codex",
        };
        Some(model::types::PaneChat { agent: agent.into(), session: c.session_id().map(str::to_string), visible: self.chat_visible })
    }

    pub fn show_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat_visible = false;
        let h = self.term.read(cx).focus_handle(cx);
        window.focus(&h, cx);
        cx.emit(PaneEvent::ChatChanged);
        cx.notify();
    }

    pub fn toggle_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_visible {
            self.show_terminal(window, cx);
        } else {
            self.open_chat(core_lc::chat::ChatAgent::Claude, None, window, cx);
        }
    }

    pub fn title(&self) -> String {
        self.custom_name.clone().unwrap_or_else(|| self.auto_title.clone())
    }

    pub fn custom_name(&self) -> Option<&str> {
        self.custom_name.as_deref()
    }

    pub fn set_custom_name(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        self.custom_name = name.filter(|n| !n.trim().is_empty());
        cx.notify();
    }

    pub fn set_git_branch(&mut self, branch: Option<String>, cx: &mut Context<Self>) {
        if self.git_branch != branch {
            self.git_branch = branch;
            cx.notify();
        }
    }

    /// Activity pill: the dot colour carries the state, the text stays terse.
    /// `estimated` marks a status guessed from the terminal going quiet (≈),
    /// so it is never read as the agent's own word.
    pub fn set_status(&mut self, status: Option<PaneStatus>, last_tool: Option<String>, estimated: bool, cx: &mut Context<Self>) {
        self.status = status.filter(|s| *s != PaneStatus::Idle).map(|s| (s, last_tool, estimated));
        cx.notify();
    }

    pub fn set_usage(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        self.usage = text;
        cx.notify();
    }

    pub fn set_agent(&mut self, agent: Option<String>, cx: &mut Context<Self>) {
        self.agent = agent;
        cx.notify();
    }

    pub fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }

    /// Something other than a person typed here (`lc send`).
    pub fn mark_driven(&mut self, cx: &mut Context<Self>) {
        self.driven += 1;
        cx.notify();
    }

    pub fn is_exited(&self) -> bool {
        self.exited.is_some()
    }

    pub fn show_exit(&mut self, code: u32, cx: &mut Context<Self>) {
        if self.exited.is_some() {
            return;
        }
        self.exited = Some(code);
        self.term.update(cx, |t, cx| t.set_exited(cx));
        cx.notify();
    }

    pub fn note_output(&mut self, cx: &mut Context<Self>) {
        if !self.started {
            self.started = true;
            cx.notify();
        }
    }

    /// Focus whichever of terminal and chat is showing.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        let h = Focusable::focus_handle(self, cx);
        window.focus(&h, cx);
    }

    pub fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut i = TextInput::new("Pane name", cx);
            i.set_text(&self.title(), cx);
            i
        });
        let sub = cx.subscribe_in(&input, window, |pane, _, e: &InputEvent, window, cx| match e {
            InputEvent::Submit(text) => {
                let name = text.trim().to_string();
                pane.renaming = None;
                let value = (!name.is_empty()).then_some(name);
                pane.custom_name = value.clone();
                cx.emit(PaneEvent::Renamed(value));
                pane.focus(window, cx);
                cx.notify();
            }
            InputEvent::Cancel => {
                pane.renaming = None;
                pane.focus(window, cx);
                cx.notify();
            }
            InputEvent::Changed(_) => {}
        });
        self._subs.push(sub);
        let h = input.read(cx).focus_handle(cx);
        window.focus(&h, cx);
        self.renaming = Some(input);
        cx.notify();
    }

    pub fn header_button(id: &'static str, icon: &'static str, tip: &'static str) -> gpui::Stateful<gpui::Div> {
        let _ = tip;
        div()
            .id(id)
            .group(id)
            .flex()
            .items_center()
            .justify_center()
            .w(px(20.))
            .h(px(20.))
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .text_color(theme::fg_muted())
            .hover(|s| s.bg(theme::bg_hover()).text_color(theme::fg()))
            .child(crate::icons::icon_in(icon, 14., theme::fg_muted(), id, theme::fg()))
    }

}

impl Render for PaneView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focused;
        let title: SharedString = self.title().into();
        let mut header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(theme::PANE_HEADER_H)
            .pl(px(10.))
            .pr(px(4.))
            .bg(theme::bg_panel())
            .border_b_1()
            .border_color(theme::border())
            .text_size(theme::FS_SM)
            .text_color(theme::fg_muted());

        if let Some(input) = self.renaming.clone() {
            header = header.child(div().flex_1().min_w_0().child(input));
        } else {
            header = header.child(
                div()
                    .id("pane-title")
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(title)
                    .on_click(cx.listener(|p, e: &ClickEvent, w, cx| {
                        if e.click_count() >= 2 {
                            p.begin_rename(w, cx);
                        }
                    })),
            );
        }
        if let Some(agent) = self.agent.as_ref().filter(|a| a.as_str() != "claude") {
            header = header.child(
                div().px(px(5.)).rounded(theme::RADIUS_SM).bg(theme::bg_raised()).text_size(theme::FS_XS).child(agent.clone()),
            );
        }
        if let Some((status, tool, estimated)) = &self.status {
            let text = match status {
                PaneStatus::WaitingApproval => "needs approval".to_string(),
                PaneStatus::WaitingInput => "waiting".to_string(),
                _ => tool.as_deref().unwrap_or("").to_lowercase(),
            };
            let text = if *estimated { format!("\u{2248} {}", if text.is_empty() { "working" } else { &text }) } else { text };
            let color = theme::status(*status).unwrap_or(theme::fg_subtle());
            header = header.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(color))
                    .child(text),
            );
        }
        if let Some(u) = &self.usage {
            header = header.child(div().text_size(theme::FS_XS).child(u.clone()));
        }
        if self.driven > 0 {
            let t = if self.driven > 1 { format!("lc {}", self.driven) } else { "lc".into() };
            header = header.child(div().px(px(4.)).rounded(theme::RADIUS_SM).bg(theme::bg_raised()).text_size(theme::FS_XS).child(t));
        }
        if let Some(b) = &self.git_branch {
            header = header.child(
                div()
                    .px(px(6.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .border_1()
                    .border_color(theme::border_strong())
                    .text_size(theme::FS_XS)
                    .child(b.clone()),
            );
        }
        if self.chat_visible
            && let Some(s) = self.chat_status {
                let color = if s == "needs approval" { theme::warning() } else { theme::accent() };
                header = header.child(
                    div().flex().items_center().gap(px(5.)).child(div().w(px(7.)).h(px(7.)).rounded_full().bg(color)).child(s),
                );
            }
        let (toggle_icon, toggle_id) = if self.chat_visible { ("terminal", "pane-to-term") } else { ("chat", "pane-to-chat") };
        header = header
            .child(
                Self::header_button(toggle_id, toggle_icon, "Chat or terminal")
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|p, _, w, cx| p.toggle_chat(w, cx))),
            )
            .child(
                Self::header_button("pane-menu", "more", "Pane menu")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, e: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            cx.emit(PaneEvent::MenuRequested(e.position));
                        }),
                    ),
            )
            .child(
                Self::header_button("pane-close", "close", "Close pane")
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::CloseRequested))),
            );

        let chat = self.chat.clone().filter(|_| self.chat_visible);
        let mut body = div().relative().flex_1().min_h_0();
        body = match chat {
            // Only the visible view is drawn; the terminal's state lives in
            // its entity and its shell keeps running.
            Some(c) => body.child(c),
            None => body.child(self.term.clone()),
        };
        if !self.started && self.exited.is_none() && !self.chat_visible {
            body = body.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme::fg_subtle())
                    .text_size(theme::FS_SM)
                    .child("Starting terminal\u{2026}"),
            );
        }
        if let Some(code) = self.exited {
            body = body.child(
                div()
                    .id("exit-overlay")
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .bg(gpui::Hsla { a: 0.85, ..theme::bg() })
                    .text_color(theme::fg())
                    .child(format!("Process exited (code {code})"))
                    .child(div().text_size(theme::FS_SM).text_color(theme::fg_muted()).child("Press any key or click to close this pane"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::CloseRequested))),
            );
        }

        let mut root = div()
            .id(SharedString::from(format!("pane-{}", self.id)))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme::term_bg())
            .child(header)
            .child(body)
            .on_mouse_down(MouseButton::Left, cx.listener(|p, _, w, cx| {
                if p.renaming.is_none() {
                    p.focus(w, cx);
                }
                cx.emit(PaneEvent::Focused);
            }));
        if focused {
            // The focused pane's 1px accent outline, drawn over everything.
            root = root.child(div().absolute().inset_0().border_1().border_color(theme::accent()));
        }
        root
    }
}

impl Focusable for PaneView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.chat.as_ref().filter(|_| self.chat_visible) {
            Some(c) => c.read(cx).focus_handle(cx),
            None => self.term.read(cx).focus_handle(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tidy_title;

    #[test]
    fn powershell_titles_are_shortened() {
        assert_eq!(tidy_title(r"Administrator: C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe"), "PowerShell");
        assert_eq!(tidy_title("C:\\Program Files\\PowerShell\\7\\pwsh.exe"), "PowerShell");
        assert_eq!(tidy_title("  vim notes.md "), "vim notes.md");
    }
}
