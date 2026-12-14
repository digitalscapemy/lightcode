//! Chat mode in a pane: an agent's turns drawn as a conversation, with a card
//! for every tool call, approval buttons, and a composer.
//!
//! The agent runs through core::chat (stream-json for Claude Code, app-server
//! for Codex), never through the pane's terminal. The terminal keeps running
//! underneath, and "Continue in terminal" carries the conversation there.

use std::path::PathBuf;
use std::sync::Arc;

use core_lc::chat::session::{ChatOptions, ChatSession};
use core_lc::chat::{ChatAgent, ChatEvent, Decision, PermissionMode, ToolKind};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, HighlightStyle, Hsla,
    IntoElement, ScrollHandle, SharedString, StyledText, Subscription, Window, div, prelude::*, px,
};
use model::markdown::{self, Block, Span};
use serde_json::Value;

use crate::icons::{icon_c, icon_in};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

/// What the chat asks of its pane.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatViewEvent {
    /// Run this in the pane's terminal and show the terminal.
    ContinueInTerminal(String),
    /// The agent's status for the pane header: None when idle.
    Busy(Option<&'static str>),
    Focused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolState {
    Running,
    Ok,
    Failed,
}

#[derive(Clone, Debug)]
enum Item {
    User(String),
    Assistant { id: String, text: String },
    Thinking(String),
    Tool { id: String, kind: ToolKind, name: String, title: String, input: Value, output: String, state: ToolState, open: bool },
    Approval { request: String, kind: ToolKind, tool: String, title: String, input: Value, answer: Option<&'static str> },
    Notice { error: bool, text: String },
}

pub struct ChatView {
    agent: ChatAgent,
    cwd: PathBuf,
    mode: PermissionMode,
    env: Vec<(String, String)>,
    session: Option<ChatSession>,
    session_id: Option<String>,
    model: Option<String>,
    items: Vec<Item>,
    busy: bool,
    input: Entity<TextInput>,
    scroll: ScrollHandle,
    /// Follow new content only while the reader is at the bottom.
    follow: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ChatViewEvent> for ChatView {}

/// Lines of an edit to show as a diff: ('-' | '+' | ' ', text).
pub fn edit_lines(kind: ToolKind, name: &str, input: &Value) -> Vec<(char, String)> {
    if kind != ToolKind::Edit {
        return Vec::new();
    }
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mut out = Vec::new();
    let pair = |old: &str, new: &str, out: &mut Vec<(char, String)>| {
        out.extend(old.lines().map(|l| ('-', l.to_string())));
        out.extend(new.lines().map(|l| ('+', l.to_string())));
    };
    match name {
        "Write" => out.extend(s(input, "content").lines().map(|l| ('+', l.to_string()))),
        "MultiEdit" => {
            for e in input.get("edits").and_then(Value::as_array).into_iter().flatten() {
                pair(&s(e, "old_string"), &s(e, "new_string"), &mut out);
            }
        }
        "Edit" => pair(&s(input, "old_string"), &s(input, "new_string"), &mut out),
        _ => {
            // Codex: unified diffs per file.
            for c in input.get("changes").and_then(Value::as_array).into_iter().flatten() {
                out.push((' ', s(c, "path")));
                for l in s(c, "diff").lines() {
                    if l.starts_with("+++") || l.starts_with("---") {
                        continue;
                    }
                    match l.chars().next() {
                        Some('+') => out.push(('+', l[1..].to_string())),
                        Some('-') => out.push(('-', l[1..].to_string())),
                        Some('@') => out.push((' ', l.to_string())),
                        _ => out.push((' ', l.strip_prefix(' ').unwrap_or(l).to_string())),
                    }
                }
            }
        }
    }
    out
}

fn kind_icon(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Command => "terminal",
        ToolKind::Edit => "rename",
        ToolKind::Read => "file",
        ToolKind::Search => "search",
        ToolKind::Web => "globe",
        ToolKind::Task => "task",
        ToolKind::Other => "sparkle",
    }
}

impl ChatView {
    pub fn new(agent: ChatAgent, cwd: PathBuf, env: Vec<(String, String)>, resume: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new(format!("Message {}\u{2026}", agent.label()), cx));
        let sub = cx.subscribe_in(&input, window, |v, _, e: &InputEvent, window, cx| {
            if let InputEvent::Submit(text) = e {
                let text = text.trim().to_string();
                if !text.is_empty() {
                    v.input.update(cx, |i, cx| i.reset(window, cx));
                    v.submit(text, window, cx);
                }
            }
        });
        let resuming = resume.as_deref().is_some_and(core_lc::chat::valid_session_id);
        let mut v = ChatView {
            agent,
            cwd,
            mode: PermissionMode::Ask,
            env,
            session: None,
            // A saved id that is not a plain session id is dropped, not used.
            session_id: resume.filter(|id| core_lc::chat::valid_session_id(id)),
            model: None,
            items: Vec::new(),
            busy: false,
            input,
            scroll: ScrollHandle::new(),
            follow: true,
            _subs: vec![sub],
        };
        // The agent starts with the first message, not before: a restart
        // with many chat panes would otherwise start every agent at once.
        if resuming {
            v.items.push(Item::Notice {
                error: false,
                text: format!("Carrying on the earlier {} conversation. Its messages are in {}'s own history.", agent.label(), agent.label()),
            });
        }
        let _ = window;
        v
    }

    pub fn agent(&self) -> ChatAgent {
        self.agent
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub fn mode(&self) -> PermissionMode {
        self.mode
    }

    pub fn set_agent(&mut self, agent: ChatAgent, cx: &mut Context<Self>) {
        if self.agent != agent && self.session.is_none() && self.items.is_empty() {
            self.agent = agent;
            self.session_id = None;
            let label = format!("Message {}\u{2026}", agent.label());
            self.input.update(cx, |i, _| i.set_placeholder(label));
            cx.notify();
        }
    }

    fn ensure_session(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.session.is_some() {
            return true;
        }
        let (tx, mut rx) = mpsc::unbounded::<ChatEvent>();
        let opts = ChatOptions {
            agent: self.agent,
            cwd: self.cwd.clone(),
            mode: self.mode,
            resume: self.session_id.clone(),
            model: None,
            env: self.env.clone(),
        };
        match ChatSession::start(opts, Arc::new(move |e| { let _ = tx.unbounded_send(e); })) {
            Ok(s) => self.session = Some(s),
            Err(e) => {
                self.items.push(Item::Notice { error: true, text: format!("Could not start {}: {e}", self.agent.label()) });
                cx.notify();
                return false;
            }
        }
        cx.spawn_in(window, async move |this, cx| {
            while let Some(e) = rx.next().await {
                let mut batch = vec![e];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                if this.update(cx, |v, cx| batch.into_iter().for_each(|e| v.apply(e, cx))).is_err() {
                    break;
                }
            }
        })
        .detach();
        true
    }

    fn submit(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        match text.as_str() {
            "/clear" | "/new" => {
                self.reset(cx);
                return;
            }
            "/terminal" => {
                self.continue_in_terminal(cx);
                return;
            }
            _ => {}
        }
        if !self.ensure_session(window, cx) {
            return;
        }
        self.items.push(Item::User(text.clone()));
        self.set_busy(true, cx);
        self.follow = true;
        if let Some(s) = &self.session {
            s.send(&text);
        }
        cx.notify();
    }

    /// A fresh conversation: the old one stays resumable from the agent's history.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.session = None;
        self.session_id = None;
        self.items.clear();
        self.set_busy(false, cx);
        cx.notify();
    }

    pub fn stop_turn(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &self.session {
            s.interrupt();
        }
        cx.notify();
    }

    pub fn continue_in_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(cmd) = self.session_id.as_deref().and_then(|id| self.agent.resume_command(id)) else {
            self.items.push(Item::Notice { error: false, text: "Send a message first: there is no conversation to carry over yet.".into() });
            cx.notify();
            return;
        };
        // Ending the chat's own process first: two writers on one session
        // would interleave.
        self.session = None;
        self.set_busy(false, cx);
        cx.emit(ChatViewEvent::ContinueInTerminal(cmd));
    }

    fn set_mode(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        self.mode = mode;
        if let Some(s) = &self.session {
            s.set_mode(mode);
        }
        cx.notify();
    }

    fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.emit(ChatViewEvent::Busy(busy.then_some("working")));
        }
    }

    fn decide(&mut self, request: &str, d: Decision, cx: &mut Context<Self>) {
        if let Some(s) = &self.session {
            s.decide(request, d);
        }
        let word = match d {
            Decision::Allow => "Allowed",
            Decision::AllowSession => "Allowed for this session",
            Decision::Deny => "Denied",
            Decision::DenyAndStop => "Denied and stopped",
        };
        for it in self.items.iter_mut().rev() {
            if let Item::Approval { request: r, answer, .. } = it
                && r == request && answer.is_none() {
                    *answer = Some(word);
                    break;
                }
        }
        if !self.items.iter().any(|i| matches!(i, Item::Approval { answer: None, .. })) && self.busy {
            cx.emit(ChatViewEvent::Busy(Some("working")));
        }
        cx.notify();
    }

    fn apply(&mut self, e: ChatEvent, cx: &mut Context<Self>) {
        match e {
            ChatEvent::Started { session_id, model } => {
                self.session_id = core_lc::chat::valid_session_id(&session_id).then_some(session_id);
                self.model = model;
            }
            ChatEvent::TextDelta { id, text } => {
                match self.items.iter_mut().rev().find(|i| matches!(i, Item::Assistant { id: x, .. } if *x == id)) {
                    Some(Item::Assistant { text: t, .. }) => t.push_str(&text),
                    _ => self.items.push(Item::Assistant { id, text }),
                }
            }
            ChatEvent::Text { id, text } => {
                match self.items.iter_mut().rev().find(|i| matches!(i, Item::Assistant { id: x, .. } if *x == id)) {
                    Some(Item::Assistant { text: t, .. }) => *t = text,
                    _ => self.items.push(Item::Assistant { id, text }),
                }
            }
            ChatEvent::Thinking { text, .. } => self.items.push(Item::Thinking(text)),
            ChatEvent::ToolStarted { id, name, kind, title, input } => {
                // An edit opens on its diff; everything else stays a line.
                let open = kind == ToolKind::Edit;
                self.items.push(Item::Tool { id, kind, name, title, input, output: String::new(), state: ToolState::Running, open });
            }
            ChatEvent::ToolOutput { id, text } => {
                if let Some(Item::Tool { output, .. }) = self.items.iter_mut().rev().find(|i| matches!(i, Item::Tool { id: x, .. } if *x == id)) {
                    output.push_str(&text);
                }
            }
            ChatEvent::ToolFinished { id, ok, output } => {
                if let Some(Item::Tool { output: o, state, .. }) =
                    self.items.iter_mut().rev().find(|i| matches!(i, Item::Tool { id: x, .. } if *x == id))
                {
                    if !output.is_empty() {
                        *o = output;
                    }
                    *state = if ok { ToolState::Ok } else { ToolState::Failed };
                }
            }
            ChatEvent::ApprovalNeeded { request, tool, kind, title, input } => {
                self.items.push(Item::Approval { request, kind, tool, title, input, answer: None });
                cx.emit(ChatViewEvent::Busy(Some("needs approval")));
            }
            ChatEvent::ApprovalResolved { request } => {
                for it in self.items.iter_mut() {
                    if let Item::Approval { request: r, answer, .. } = it
                        && *r == request && answer.is_none() {
                            *answer = Some("Answered");
                        }
                }
            }
            ChatEvent::TurnFinished { ok, error, .. } => {
                // A tool still "running" when the turn ends was cut short.
                for it in self.items.iter_mut() {
                    if let Item::Tool { state, .. } = it
                        && *state == ToolState::Running {
                            *state = ToolState::Failed;
                        }
                }
                if !ok {
                    let text = error.unwrap_or_else(|| "The turn ended early.".into());
                    let text = if text.contains("interrupt") { "Stopped.".to_string() } else { text };
                    self.items.push(Item::Notice { error: true, text });
                }
                self.set_busy(false, cx);
            }
            ChatEvent::Error(text) => {
                if !text.trim().is_empty() {
                    self.items.push(Item::Notice { error: true, text });
                }
            }
            ChatEvent::Exited { code } => {
                self.session = None;
                self.set_busy(false, cx);
                if code.is_some_and(|c| c != 0) {
                    self.items.push(Item::Notice { error: true, text: format!("{} exited (code {}).", self.agent.label(), code.unwrap_or(-1)) });
                }
            }
        }
        if self.follow {
            self.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    fn render_markdown(text: &str) -> gpui::Div {
        let mut col = div().flex().flex_col().gap(px(6.));
        for b in markdown::blocks(text) {
            col = col.child(match b {
                Block::Heading { level, text } => div()
                    .pt(px(4.))
                    .text_size(if level <= 2 { theme::FS_LG } else { theme::FS_MD })
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::fg())
                    .child(inline(&text)),
                Block::Paragraph(t) => div().child(inline(&t)),
                Block::Item { marker, indent, text } => div()
                    .flex()
                    .gap(px(6.))
                    .pl(px(f32::from(indent) * 14.))
                    .child(div().flex_none().text_color(theme::fg_subtle()).child(marker))
                    .child(div().flex_1().min_w_0().child(inline(&text))),
                Block::Code { text, .. } => div()
                    .p(px(8.))
                    .rounded(theme::RADIUS_MD)
                    .bg(theme::bg_raised())
                    .border_1()
                    .border_color(theme::border())
                    .font_family(term::view::FONT_FAMILY)
                    .text_size(theme::FS_SM)
                    .child(text),
                Block::Quote(t) => div().pl(px(10.)).border_l_2().border_color(theme::border_strong()).text_color(theme::fg_muted()).child(inline(&t)),
                Block::Rule => div().h(px(1.)).bg(theme::border()),
            });
        }
        col
    }

    fn render_tool(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Item::Tool { kind, name, title, input, output, state, open, .. } = item else { return div().into_any_element() };
        let (dot, label): (Hsla, &str) = match state {
            ToolState::Running => (theme::accent(), "running"),
            ToolState::Ok => (theme::success(), ""),
            ToolState::Failed => (theme::danger(), "failed"),
        };
        let group: SharedString = format!("tool-{ix}").into();
        let head = div()
            .id(SharedString::from(format!("tool-head-{ix}")))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .h(px(28.))
            .cursor_pointer()
            .hover(|s| s.bg(theme::bg_hover()))
            .child(icon_c(kind_icon(*kind), 14., theme::fg_muted()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(if *kind == ToolKind::Command { term::view::FONT_FAMILY } else { theme::FONT_UI })
                    .text_color(theme::fg())
                    .child(title.clone()),
            )
            .child(div().text_size(theme::FS_XS).text_color(theme::fg_subtle()).child(label))
            .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(dot))
            .on_click(cx.listener(move |v, _, _, cx| {
                if let Some(Item::Tool { open, .. }) = v.items.get_mut(ix) {
                    *open = !*open;
                    cx.notify();
                }
            }));
        let mut card = div()
            .group(group)
            .flex()
            .flex_col()
            .rounded(theme::RADIUS_MD)
            .border_1()
            .border_color(theme::border())
            .bg(theme::bg_panel())
            .overflow_hidden()
            .text_size(theme::FS_SM)
            .child(head);
        if *open {
            let diff = edit_lines(*kind, name, input);
            let mut body = div()
                .id(SharedString::from(format!("tool-body-{ix}")))
                .max_h(px(320.))
                .overflow_y_scroll()
                .border_t_1()
                .border_color(theme::border())
                .font_family(term::view::FONT_FAMILY)
                .text_size(theme::FS_XS);
            if !diff.is_empty() {
                for (sign, line) in diff.into_iter().take(400) {
                    let (bg, fg) = match sign {
                        '+' => (gpui::Hsla { a: 0.14, ..theme::success() }, theme::fg()),
                        '-' => (gpui::Hsla { a: 0.14, ..theme::danger() }, theme::fg()),
                        _ => (gpui::transparent_black(), theme::fg_subtle()),
                    };
                    body = body.child(div().px(px(10.)).bg(bg).text_color(fg).child(format!("{sign} {line}")));
                }
            } else if !output.is_empty() {
                body = body.child(div().p(px(10.)).text_color(theme::fg_muted()).child(output.clone()));
            } else {
                body = body.child(div().p(px(10.)).text_color(theme::fg_subtle()).child(if *state == ToolState::Running { "Running\u{2026}" } else { "No output." }));
            }
            card = card.child(body);
        }
        card.into_any_element()
    }

    fn render_approval(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Item::Approval { request, kind, tool, title, input, answer } = item else { return div().into_any_element() };
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(theme::RADIUS_MD)
            .border_1()
            .border_color(if answer.is_none() { theme::warning() } else { theme::border() })
            .bg(theme::bg_panel())
            .text_size(theme::FS_SM)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon_c("warning", 14., theme::warning()))
                    .child(div().text_color(theme::fg()).child(format!("{} wants to use {}", self.agent.label(), tool))),
            )
            .child(
                div()
                    .p(px(8.))
                    .rounded(theme::RADIUS_SM)
                    .bg(theme::bg_raised())
                    .font_family(term::view::FONT_FAMILY)
                    .text_size(theme::FS_XS)
                    .text_color(theme::fg())
                    .child(title.clone()),
            );
        let diff = edit_lines(*kind, tool, input);
        if !diff.is_empty() {
            let mut d = div().id(SharedString::from(format!("appr-diff-{ix}"))).max_h(px(200.)).overflow_y_scroll().font_family(term::view::FONT_FAMILY).text_size(theme::FS_XS);
            for (sign, line) in diff.into_iter().take(200) {
                let bg = match sign {
                    '+' => gpui::Hsla { a: 0.14, ..theme::success() },
                    '-' => gpui::Hsla { a: 0.14, ..theme::danger() },
                    _ => gpui::transparent_black(),
                };
                d = d.child(div().px(px(6.)).bg(bg).child(format!("{sign} {line}")));
            }
            card = card.child(d);
        }
        match answer {
            Some(a) => card.child(div().text_color(theme::fg_subtle()).child(*a)).into_any_element(),
            None => {
                let btn = |id: String, label: &'static str, primary: bool| {
                    div()
                        .id(SharedString::from(id))
                        .px(px(10.))
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .rounded(theme::RADIUS_MD)
                        .cursor_pointer()
                        .when(primary, |d| d.bg(theme::accent()).text_color(theme::on_accent()).hover(|s| s.bg(theme::accent_hover())))
                        .when(!primary, |d| d.border_1().border_color(theme::border_strong()).text_color(theme::fg()).hover(|s| s.bg(theme::bg_hover())))
                        .child(label)
                };
                let (r1, r2, r3) = (request.clone(), request.clone(), request.clone());
                card.child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(btn(format!("allow-{ix}"), "Allow", true).on_click(cx.listener(move |v, _, _, cx| v.decide(&r1, Decision::Allow, cx))))
                        .child(btn(format!("always-{ix}"), "Allow for session", false).on_click(cx.listener(move |v, _, _, cx| v.decide(&r2, Decision::AllowSession, cx))))
                        .child(btn(format!("deny-{ix}"), "Deny", false).on_click(cx.listener(move |v, _, _, cx| v.decide(&r3, Decision::Deny, cx)))),
                )
                .into_any_element()
            }
        }
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> gpui::Div {
        let pick = |agent: ChatAgent, current: ChatAgent| {
            div()
                .id(SharedString::from(format!("agent-{}", agent.label())))
                .px(px(14.))
                .h(px(30.))
                .flex()
                .items_center()
                .rounded(theme::RADIUS_MD)
                .cursor_pointer()
                .border_1()
                .when(agent == current, |d| d.border_color(theme::accent()).bg(theme::accent_soft()).text_color(theme::fg()))
                .when(agent != current, |d| d.border_color(theme::border_strong()).text_color(theme::fg_muted()).hover(|s| s.bg(theme::bg_hover())))
                .child(agent.label())
        };
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.))
            .pt(px(48.))
            .text_color(theme::fg_muted())
            .child(icon_c("chat", 28., theme::fg_subtle()))
            .child(div().text_size(theme::FS_LG).text_color(theme::fg()).child("Chat with an agent"))
            .child(div().text_size(theme::FS_SM).child("It works in this pane's folder and asks before it changes anything."))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(pick(ChatAgent::Claude, self.agent).on_click(cx.listener(|v, _, _, cx| v.set_agent(ChatAgent::Claude, cx))))
                    .child(pick(ChatAgent::Codex, self.agent).on_click(cx.listener(|v, _, _, cx| v.set_agent(ChatAgent::Codex, cx)))),
            )
            .child(div().text_size(theme::FS_XS).text_color(theme::fg_subtle()).child("/clear starts over, /terminal carries the conversation to the terminal"))
    }
}

/// Inline Markdown: `code` and **bold** over plain text.
fn inline(text: &str) -> StyledText {
    let mut s = String::new();
    let mut hl = Vec::new();
    for span in markdown::spans(text) {
        let start = s.len();
        match span {
            Span::Text(t) => s.push_str(&t),
            Span::Code(t) => {
                s.push_str(&t);
                hl.push((start..s.len(), HighlightStyle { color: Some(theme::accent_hover()), background_color: Some(theme::bg_raised()), ..Default::default() }));
            }
            Span::Bold(t) => {
                s.push_str(&t);
                hl.push((start..s.len(), HighlightStyle { font_weight: Some(FontWeight::BOLD), color: Some(theme::fg()), ..Default::default() }));
            }
        }
    }
    StyledText::new(s).with_highlights(hl)
}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().flex().flex_col().gap(px(10.)).p(px(14.)).max_w(px(860.)).w_full().mx_auto();
        if self.items.is_empty() {
            list = list.child(self.render_empty(cx));
        }
        for ix in 0..self.items.len() {
            let item = self.items[ix].clone();
            let el: gpui::AnyElement = match &item {
                Item::User(t) => div()
                    .flex()
                    .justify_end()
                    .child(div().max_w(px(560.)).px(px(12.)).py(px(8.)).rounded(theme::RADIUS_LG).bg(theme::bg_active()).text_color(theme::fg()).child(t.clone()))
                    .into_any_element(),
                Item::Assistant { text, .. } => {
                    let copy = text.clone();
                    let gid: SharedString = format!("msg-{ix}").into();
                    div()
                        .id(SharedString::from(format!("assist-{ix}")))
                        .group(gid.clone())
                        .relative()
                        .text_color(theme::fg())
                        .text_size(theme::FS_MD)
                        .child(Self::render_markdown(text))
                        .child(
                            div()
                                .id(SharedString::from(format!("copy-{ix}")))
                                .absolute()
                                .top(px(-4.))
                                .right(px(0.))
                                .p(px(3.))
                                .rounded(theme::RADIUS_SM)
                                .cursor_pointer()
                                .invisible()
                                .group_hover(gid.clone(), |s| s.visible())
                                .hover(|s| s.bg(theme::bg_hover()))
                                .child(icon_in("copy", 13., theme::fg_subtle(), "copy", theme::fg()))
                                .on_click(move |_, _, cx: &mut App| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                        )
                        .into_any_element()
                }
                Item::Thinking(t) => div().text_size(theme::FS_SM).text_color(theme::fg_subtle()).italic().child(t.clone()).into_any_element(),
                Item::Tool { .. } => self.render_tool(ix, &item, cx),
                Item::Approval { .. } => self.render_approval(ix, &item, cx),
                Item::Notice { error, text } => div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(theme::FS_SM)
                    .text_color(if *error { theme::danger_text() } else { theme::fg_muted() })
                    .child(icon_c(if *error { "error" } else { "info" }, 13., if *error { theme::danger_text() } else { theme::fg_muted() }))
                    .child(text.clone())
                    .into_any_element(),
            };
            list = list.child(el);
        }
        if self.busy {
            list = list.child(div().text_size(theme::FS_SM).text_color(theme::fg_subtle()).child("Working\u{2026}"));
        }

        let mode = self.mode;
        let next_mode = PermissionMode::ALL[(PermissionMode::ALL.iter().position(|m| *m == mode).unwrap_or(0) + 1) % PermissionMode::ALL.len()];
        let chip = |id: &'static str| {
            div()
                .id(id)
                .group(id)
                .flex()
                .items_center()
                .gap(px(5.))
                .px(px(8.))
                .h(px(24.))
                .rounded(theme::RADIUS_MD)
                .cursor_pointer()
                .text_size(theme::FS_XS)
                .text_color(theme::fg_muted())
                .hover(|s| s.bg(theme::bg_hover()).text_color(theme::fg()))
        };
        let mut bar = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(chip("chat-agent").child(self.agent.label()).when_some(self.model.clone(), |d, m| d.child(div().text_color(theme::fg_subtle()).child(m))))
            .child(
                chip("chat-mode")
                    .child(icon_in("key", 12., theme::fg_muted(), "chat-mode", theme::fg()))
                    .child(mode.label())
                    .on_click(cx.listener(move |v, _, _, cx| v.set_mode(next_mode, cx))),
            )
            .child(div().flex_1());
        bar = bar.child(
            chip("chat-to-term")
                .child(icon_in("terminal", 12., theme::fg_muted(), "chat-to-term", theme::fg()))
                .child("Continue in terminal")
                .on_click(cx.listener(|v, _, _, cx| v.continue_in_terminal(cx))),
        );

        let send = if self.busy {
            div()
                .id("chat-stop")
                .group("chat-stop")
                .flex()
                .items_center()
                .justify_center()
                .w(px(30.))
                .h(px(30.))
                .rounded(theme::RADIUS_MD)
                .cursor_pointer()
                .bg(theme::bg_active())
                .hover(|s| s.bg(theme::bg_hover()))
                .child(icon_in("stop", 14., theme::fg(), "chat-stop", theme::danger_text()))
                .on_click(cx.listener(|v, _, _, cx| v.stop_turn(cx)))
        } else {
            div()
                .id("chat-send")
                .flex()
                .items_center()
                .justify_center()
                .w(px(30.))
                .h(px(30.))
                .rounded(theme::RADIUS_MD)
                .cursor_pointer()
                .bg(theme::accent())
                .hover(|s| s.bg(theme::accent_hover()))
                .child(icon_c("send", 14., theme::on_accent()))
                .on_click(cx.listener(|v, _, window, cx| {
                    let text = v.input.read(cx).text().trim().to_string();
                    if !text.is_empty() {
                        v.input.update(cx, |i, cx| i.reset(window, cx));
                        v.submit(text, window, cx);
                    }
                }))
        };

        let composer = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(12.))
            .pt(px(8.))
            .pb(px(10.))
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::bg_panel())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(self.input.clone()))
                    .child(send),
            )
            .child(bar);

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg())
            .font_family(theme::FONT_UI)
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(ChatViewEvent::Focused)))
            .child(
                div()
                    .id("chat-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_scroll(cx.listener(|v, _, _, cx| {
                        // Reading back up stops the follow; reaching the end resumes it.
                        let max = v.scroll.max_offset().y;
                        let at = -v.scroll.offset().y;
                        v.follow = max - at < px(40.);
                        cx.notify();
                    }))
                    .child(list),
            )
            .child(composer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_edit_shows_old_and_new_lines() {
        let l = edit_lines(ToolKind::Edit, "Edit", &json!({"old_string":"a\nb","new_string":"c"}));
        assert_eq!(l, vec![('-', "a".into()), ('-', "b".into()), ('+', "c".into())]);
    }

    #[test]
    fn codex_diffs_drop_their_file_headers() {
        let l = edit_lines(ToolKind::Edit, "edit", &json!({"changes":[{"path":"x.rs","diff":"--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@\n-old\n+new\n same"}]}));
        assert_eq!(l, vec![(' ', "x.rs".into()), (' ', "@@ -1 +1 @@".into()), ('-', "old".into()), ('+', "new".into()), (' ', "same".into())]);
    }

    #[test]
    fn only_edits_have_diffs() {
        assert!(edit_lines(ToolKind::Command, "Bash", &json!({"command":"ls"})).is_empty());
    }
}
