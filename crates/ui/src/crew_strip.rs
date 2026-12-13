//! The worker strip: an orchestra lead's view of the panes it drives, docked
//! inside the lead pane itself between its header and its terminal (was
//! crewStrip.ts and crewOverlay.ts).
//!
//! One card per worker (what it is doing, the last thing on its screen, what
//! was last typed into it) and the few things a person conducting needs to do
//! without leaving the lead: answer a permission prompt, stop a turn, send a
//! line. Every one of those goes through `Workspace::steer`, the path `lc`
//! itself takes, so a button can never do what the gate would refuse an agent
//! or skip what the gate would say.
//!
//! Only a lead gets a strip, so a window with no orchestra never builds one,
//! never starts a timer, and never reads a line of anybody's screen.
//!
//! Public entry points (the integrator mounts these, pane.rs and workspace.rs
//! are not this file's):
//!  - `CrewStrip::new(lead_pane_id, ws.downgrade(), cx)`: a view, one per lead
//!    pane, drawn between the lead's 26px header and its terminal. It draws
//!    nothing (an empty div) for a pane that is not leading, so it can be kept
//!    for every pane or made only for leads (`Workspace::is_crew_lead`).
//!  - `crew_links_overlay(ws, tab_bounds, cx)`: the dashed lines from the
//!    focused crew's lead to its workers and the outlines of its workers,
//!    drawn over the active tab's content. None when there is nothing to draw.
//!  - `Workspace::steer(pane, action, via, cx)`: one path for `lc` and the buttons.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use core_lc::agents::{RolePromptVia, agent};
use core_lc::pty::now_ms;
use core_lc::types::{PaneStatus, StatusSource, StatusUpdate};
use gpui::{
    AnyElement, App, Bounds, Context, Entity, Hsla, MouseButton, PathBuilder, Pixels, SharedString, Subscription,
    Task, WeakEntity, Window, canvas, div, hsla, point, prelude::*, px,
};
use model::crew::{CrewEventKind, LinkMember, crew_hue, crew_members, crew_status, link_segments};
use model::crew_events::first_words;
use model::lc_policy::{self, Answer, SendGateInput};
use model::pane_nav;
use model::split_tree;
use model::store::LastSent;
use model::types::PaneNode;
use term::TermSession;

use crate::mission_control::fmt_elapsed;
use crate::orch_panel::{DialogAnswer, EventExtra, open_confirm};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::Workspace;

/// How often a card's last line is re-read. An agent mid-turn redraws its
/// spinner many times a second; the card needs a line, not an animation, and
/// reading the screen per chunk would spend the UI on something nobody can
/// read that fast anyway.
const LINE_THROTTLE_MS: u64 = 750;

/// How long a card says why something could not be done.
const NOTE_MS: u64 = 5000;

/// A crew member as a card shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StripWorker {
    pub pane: String,
    pub handle: String,
    /// Squad role id, if the worker holds one.
    pub role: Option<String>,
    /// The agent named for the pane, if any. Shown only when it is not claude.
    pub agent: Option<String>,
}

/// The card's view of a crew node; None for a pane in no crew.
pub fn strip_worker(node: &PaneNode) -> Option<StripWorker> {
    let crew = node.crew.as_ref()?;
    Some(StripWorker {
        pane: node.id.clone(),
        handle: crew.handle.clone(),
        role: node.role.as_ref().map(|r| r.id.clone()),
        agent: node.agent.clone(),
    })
}

/// A crew's colour as gpui wants it: `hsl(hue s% l%)` from the stylesheet.
pub fn hue_color(hue: u32, s: f32, l: f32) -> Hsla {
    hsla(hue as f32 / 360.0, s, l, 1.0)
}

pub fn status_text(s: PaneStatus) -> &'static str {
    match s {
        PaneStatus::Working => "working",
        PaneStatus::WaitingInput => "waiting",
        PaneStatus::WaitingApproval => "needs approval",
        PaneStatus::Idle => "idle",
    }
}

/// The strip header's summary: "paused · 3 workers · 1 needs approval · 2 working".
pub fn strip_summary(paused: bool, statuses: &[Option<PaneStatus>]) -> String {
    let count = |s: PaneStatus| statuses.iter().filter(|x| **x == Some(s)).count();
    let n = statuses.len();
    let mut parts = vec![format!("{n} worker{}", if n == 1 { "" } else { "s" })];
    if paused {
        parts.insert(0, "paused".into());
    }
    let asking = count(PaneStatus::WaitingApproval);
    if asking > 0 {
        parts.push(format!("{asking} needs approval"));
    }
    if count(PaneStatus::Working) > 0 {
        parts.push(format!("{} working", count(PaneStatus::Working)));
    }
    if count(PaneStatus::WaitingInput) > 0 {
        parts.push(format!("{} waiting", count(PaneStatus::WaitingInput)));
    }
    parts.join(" \u{00b7} ")
}

/// What a card's state reads: exited, restored, no agent, or the status (a
/// working agent's tool when there is one), with ≈ when only estimated.
pub fn card_state_text(exited: bool, restored: bool, status: Option<&StatusUpdate>) -> String {
    if exited {
        return "exited".into();
    }
    if restored {
        return "restored, agent not running".into();
    }
    let Some(st) = status else { return "no agent".into() };
    let estimated = st.source == Some(StatusSource::Heuristic);
    let word = match (&st.status, &st.last_tool) {
        (PaneStatus::Working, Some(tool)) => tool.to_lowercase(),
        (s, _) => status_text(*s).to_string(),
    };
    if estimated { format!("\u{2248} {word}") } else { word }
}

/// The visible screen of a session as plain lines, for the card's last line.
pub fn screen_lines(session: &TermSession) -> Vec<String> {
    let frame = {
        let t = session.lock();
        term::frame::build(&*t, false, false)
    };
    frame
        .lines
        .iter()
        .map(|segs| {
            let mut line = String::new();
            let mut col = 0usize;
            for s in segs {
                while col < s.col {
                    line.push(' ');
                    col += 1;
                }
                line.push_str(&s.text);
                col += s.text.chars().count();
            }
            line
        })
        .collect()
}

// ---------- steering ----------

/// What a card, a shortcut or `lc` asks to do to a pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteerAction {
    Send { text: String, enter: bool, force: bool },
    Approve,
    Deny,
    Interrupt,
}

/// Who is steering: a person at a card or a shortcut, or `lc` (an agent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteerVia {
    Human,
    /// `from` is the calling pane, which the self-send rule needs; `off_scope`
    /// is can_drive's warning when the caller was outside the pane's crew.
    Lc { from: Option<String>, off_scope: Option<String> },
}

impl Workspace {
    /// Who a card says sent a message: a person, a handle, or a bare pane id.
    fn sender_label(&self, via: &SteerVia) -> String {
        match via {
            SteerVia::Human => "you".into(),
            SteerVia::Lc { from: None, .. } => "lc".into(),
            SteerVia::Lc { from: Some(f), .. } => match self.node_of(f).and_then(|n| n.crew) {
                Some(c) => format!("@{}", c.handle),
                None => f.clone(),
            },
        }
    }

    fn mark_steered(&mut self, pane_id: &str, via: &SteerVia, cx: &mut Context<Self>) {
        if matches!(via, SteerVia::Lc { .. })
            && let Some(p) = self.panes.get(pane_id)
        {
            p.update(cx, |p, cx| p.mark_driven(cx));
        }
    }

    /// Steering a pane from outside it: one path for the agent CLI and the
    /// buttons. `lc send` from a lead and the send box on a worker card do the
    /// same thing to the same pane and must not grow two answers to "is this
    /// safe". What is allowed is decided in lc_policy; this only acts on it.
    ///
    /// Ok carries the gate's warning, if it had one.
    pub fn steer(&mut self, pane_id: &str, action: SteerAction, via: SteerVia, cx: &mut Context<Self>) -> Result<Option<String>, String> {
        let Some(pane) = self.panes.get(pane_id).cloned() else {
            return Err(format!("No such pane: {pane_id}. Try: lc ls"));
        };
        if pane.read(cx).is_exited() {
            return Err(format!("{pane_id} has exited; there is nothing to type into."));
        }
        let status = self.store.pane_status.get(pane_id).cloned();
        let agent_id = self.node_of(pane_id).and_then(|n| n.agent);
        let by = self.sender_label(&via);
        match action {
            SteerAction::Send { text, enter, force } => {
                let from = match &via {
                    SteerVia::Lc { from, .. } => from.clone(),
                    SteerVia::Human => None,
                };
                let gate = lc_policy::send_gate(&SendGateInput {
                    target: pane_id,
                    from: from.as_deref(),
                    status: status.as_ref().map(|s| s.status),
                    force,
                    source: status.as_ref().and_then(|s| s.source),
                    text: Some(&text),
                    by_agent: matches!(via, SteerVia::Lc { .. }),
                });
                if let Some(e) = gate.error() {
                    return Err(e.to_string());
                }
                // Exactly the path a keystroke takes. The terminal cannot tell
                // the difference, which is the point, and why a pane `lc`
                // drove is marked.
                self.type_into(pane_id, &text, enter, cx);
                // For the worker card. Only a crew member has one, so a plain
                // pane leaves no trace here.
                if self.node_of(pane_id).is_some_and(|n| n.crew.is_some()) {
                    self.store.last_sent.insert(pane_id.to_string(), LastSent { text: text.clone(), at: now_ms(), by: by.clone() });
                }
                self.mark_steered(pane_id, &via, cx);
                let detail = first_words(&text, model::crew_events::FIRST_WORDS_MAX);
                self.crew_event(pane_id, CrewEventKind::Sent, EventExtra { by: Some(by), detail: Some(detail), state: None }, cx);
                cx.notify();
                Ok(gate.warning().map(str::to_string))
            }
            SteerAction::Interrupt => {
                self.ptys.write(pane_id, lc_policy::interrupt_keystroke(agent_id.as_deref()).as_bytes());
                self.mark_steered(pane_id, &via, cx);
                self.crew_event(pane_id, CrewEventKind::Interrupted, EventExtra { by: Some(by), ..Default::default() }, cx);
                cx.notify();
                Ok(None)
            }
            SteerAction::Approve | SteerAction::Deny => {
                // Read the status now, at the moment of writing, rather than
                // trusting whatever drew the button: see approval_keystroke.
                let answer = if action == SteerAction::Approve { Answer::Yes } else { Answer::No };
                let key = lc_policy::approval_keystroke(
                    pane_id,
                    agent_id.as_deref(),
                    status.as_ref().map(|s| s.status),
                    status.as_ref().and_then(|s| s.source),
                    answer,
                )?;
                self.ptys.write(pane_id, key.as_bytes());
                self.mark_steered(pane_id, &via, cx);
                let kind = if answer == Answer::Yes { CrewEventKind::Approved } else { CrewEventKind::Denied };
                let tool = status.and_then(|s| s.last_tool);
                self.crew_event(pane_id, kind, EventExtra { by: Some(by), detail: tool, state: None }, cx);
                cx.notify();
                Ok(None)
            }
        }
    }

    /// Writes made in order, each after its own delay, stopping if the pane goes.
    fn type_into(&mut self, pane_id: &str, text: &str, enter: bool, cx: &mut Context<Self>) {
        let bracketed = self.bridge.session(pane_id).is_some_and(|s| s.modes().bracketed_paste);
        let keys = lc_policy::send_keystrokes(text, enter, bracketed);
        let id = pane_id.to_string();
        let task = cx.spawn(async move |this, cx| {
            for k in keys {
                if k.delay_ms > 0 {
                    cx.background_executor().timer(Duration::from_millis(k.delay_ms)).await;
                }
                let alive = this
                    .update(cx, |w, _| {
                        if !w.panes.contains_key(&id) {
                            return false;
                        }
                        w.ptys.write(&id, k.data.as_bytes());
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        });
        task.detach();
    }

    /// Whether this pane leads an orchestra (and so gets a strip).
    pub fn is_crew_lead(&self, pane_id: &str) -> bool {
        self.node_of(pane_id).and_then(|n| n.crew).is_some_and(|c| c.lead)
    }

    /// The lead's workers, in reading order, in any tab, that have a pane.
    pub(crate) fn lead_workers(&self, lead_id: &str) -> Vec<StripWorker> {
        let Some(crew) = self.node_of(lead_id).and_then(|n| n.crew) else { return Vec::new() };
        let nodes = self.all_nodes();
        crew_members(&nodes, &crew.id)
            .into_iter()
            .filter(|n| n.crew.as_ref().is_some_and(|c| !c.lead) && self.panes.contains_key(&n.id))
            .filter_map(strip_worker)
            .collect()
    }
}

// ---------- the card ----------

/// One worker's card: what the strip shows, and the Orchestra panel too. The
/// same card, the same buttons, the same steer() path. Kept by its owner
/// across renders so a half-typed message survives somebody joining the crew.
pub struct WorkerCard {
    pub pane: String,
    ws: WeakEntity<Workspace>,
    input: Entity<TextInput>,
    note: Option<(String, u64)>,
    line: Option<String>,
    line_read_at: u64,
    _subs: Vec<Subscription>,
}

impl WorkerCard {
    pub fn new(pane: String, handle: &str, ws: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = format!("Message @{handle}\u{2026}");
        let input = cx.new(|cx| TextInput::new(placeholder, cx));
        let sub = cx.subscribe_in(&input, window, |card, _, e: &InputEvent, window, cx| match e {
            InputEvent::Submit(text) => card.send(text.clone(), window, cx),
            InputEvent::Cancel => {
                if let Some(ws) = card.ws.upgrade() {
                    ws.update(cx, |w, cx| w.refocus(window, cx));
                }
            }
            InputEvent::Changed(_) => {}
        });
        WorkerCard { pane, ws, input, note: None, line: None, line_read_at: 0, _subs: vec![sub] }
    }

    /// Show why something could not be done, for a few seconds.
    pub fn note(&mut self, text: String, cx: &mut Context<Self>) {
        let at = now_ms();
        self.note = Some((text, at));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(NOTE_MS)).await;
            let _ = this.update(cx, |c, cx| {
                if c.note.as_ref().is_some_and(|(_, t)| *t == at) {
                    c.note = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn act(&mut self, action: SteerAction, cx: &mut Context<Self>) -> bool {
        let Some(ws) = self.ws.upgrade() else { return false };
        let pane = self.pane.clone();
        match ws.update(cx, |w, cx| w.steer(&pane, action, SteerVia::Human, cx)) {
            Ok(_) => true,
            Err(e) => {
                self.note(e, cx);
                false
            }
        }
    }

    fn send(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if text.trim().is_empty() {
            return;
        }
        let Some(ws) = self.ws.upgrade() else { return };
        let (asking, handle) = {
            let w = ws.read(cx);
            let asking = w.store.pane_status.get(&self.pane).is_some_and(|s| s.status == PaneStatus::WaitingApproval);
            let handle = w.node_of(&self.pane).and_then(|n| n.crew).map(|c| c.handle).unwrap_or_default();
            (asking, handle)
        };
        // The gate refuses this for an agent outright. A person gets asked
        // instead: answering the prompt by typing may be exactly what they mean.
        if asking {
            let me = cx.entity().downgrade();
            let message = format!(
                "@{handle} is showing a permission prompt, so this text would answer it rather than reach the agent. Send it anyway?"
            );
            ws.update(cx, |w, cx| {
                open_confirm(w, message, "Send anyway", move |answer, _window, cx| {
                    if answer != DialogAnswer::Yes {
                        return;
                    }
                    let _ = me.update(cx, |card, cx| {
                        if card.act(SteerAction::Send { text, enter: true, force: true }, cx) {
                            card.input.update(cx, |i, cx| i.set_text("", cx));
                        }
                    });
                }, window, cx)
            });
            return;
        }
        if self.act(SteerAction::Send { text, enter: true, force: false }, cx) {
            self.input.update(cx, |i, cx| i.set_text("", cx));
        }
    }

    fn interrupt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.upgrade() else { return };
        let handle = ws.read(cx).node_of(&self.pane).and_then(|n| n.crew).map(|c| c.handle).unwrap_or_default();
        let me = cx.entity().downgrade();
        let message = format!("Interrupt @{handle}? It stops the turn it is in the middle of; the session itself keeps running.");
        ws.update(cx, |w, cx| {
            open_confirm(w, message, "Interrupt", move |answer, _window, cx| {
                if answer == DialogAnswer::Yes {
                    let _ = me.update(cx, |card, cx| card.act(SteerAction::Interrupt, cx));
                }
            }, window, cx)
        });
    }

    /// Re-read the worker's last line, at most every LINE_THROTTLE_MS. Only a
    /// card being drawn asks, so a folded strip reads nothing.
    fn refresh_line(&mut self, session: Option<Arc<TermSession>>) {
        let now = now_ms();
        if now.saturating_sub(self.line_read_at) < LINE_THROTTLE_MS {
            return;
        }
        self.line_read_at = now;
        if let Some(s) = session
            && let Some(line) = lc_policy::last_meaningful_line(&screen_lines(&s))
        {
            self.line = Some(line);
        }
    }
}

/// Everything a card draws, read from the workspace in one go.
struct CardData {
    worker: StripWorker,
    hue: u32,
    status: Option<StatusUpdate>,
    exited: bool,
    restored: bool,
    report: bool,
    sent: Option<LastSent>,
    elapsed_at: u64,
    session: Option<Arc<TermSession>>,
}

fn small_btn(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .h(px(18.))
        .px(px(6.))
        .border_1()
        .border_color(theme::border())
        .rounded(theme::RADIUS_SM)
        .text_size(theme::FS_XS)
        .text_color(theme::fg_muted())
        .hover(|s| s.text_color(theme::fg()).border_color(theme::fg_muted()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(label.into())
}

fn status_dot(status: Option<PaneStatus>) -> gpui::Div {
    let d = div().flex_none().w(px(7.)).h(px(7.)).rounded_full();
    match status.and_then(theme::status) {
        Some(c) => d.bg(c),
        None => d.border_1().border_color(theme::fg_subtle()),
    }
}

impl Render for WorkerCard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ws) = self.ws.upgrade() else { return div().into_any_element() };
        let data = {
            let w = ws.read(cx);
            let Some(node) = w.node_of(&self.pane) else { return div().into_any_element() };
            let Some(worker) = strip_worker(&node) else { return div().into_any_element() };
            let hue = node.crew.as_ref().map(|c| crew_hue(&c.id)).unwrap_or(210);
            let status = w.store.pane_status.get(&self.pane).cloned();
            let exited = w.panes.get(&self.pane).is_none_or(|p| p.read(cx).is_exited());
            let restored = !exited && status.is_none() && w.store.restored_quiet.contains(&self.pane);
            // Whichever is later: a hook status, or the pane printing
            // something. A worker with no hooks (a plain shell, or claude
            // before its first event) still shows how long since it last did
            // anything.
            let elapsed_at = status.as_ref().map_or(0, |s| s.last_activity).max(w.store.last_output_at.get(&self.pane).copied().unwrap_or(0));
            CardData {
                worker,
                hue,
                report: w.store.report_landed.contains(&self.pane),
                sent: w.store.last_sent.get(&self.pane).cloned(),
                session: w.bridge.session(&self.pane),
                status,
                exited,
                restored,
                elapsed_at,
            }
        };
        self.refresh_line(data.session.clone());
        let line = self.line.clone().or_else(|| ws.read(cx).store.pane_last_line.get(&self.pane).cloned());

        let s = data.status.as_ref().map(|s| s.status);
        let estimated = data.status.as_ref().is_some_and(|s| s.source == Some(StatusSource::Heuristic));
        let asking = s == Some(PaneStatus::WaitingApproval) && !data.exited && !estimated;
        let state = card_state_text(data.exited, data.restored, data.status.as_ref());
        let elapsed = if data.elapsed_at > 0 { fmt_elapsed(now_ms().saturating_sub(data.elapsed_at)) } else { String::new() };

        let mut top = div()
            .flex()
            .items_center()
            .gap(px(5.))
            .min_w_0()
            .whitespace_nowrap()
            .child(status_dot(s.filter(|s| *s != PaneStatus::Idle)))
            .child(div().text_color(theme::fg()).child(format!("@{}", data.worker.handle)));
        if let Some(a) = data.worker.agent.as_ref().filter(|a| a.as_str() != "claude") {
            top = top.child(div().px(px(4.)).rounded(theme::RADIUS_SM).bg(theme::bg_raised()).child(a.clone()));
        }
        top = top.child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .when(data.restored, |d| d.italic())
                .when(s == Some(PaneStatus::WaitingApproval), |d| d.text_color(theme::danger()))
                .child(state),
        );
        top = top.child(div().flex_1());
        if !elapsed.is_empty() {
            top = top.child(div().flex_none().text_color(theme::fg_subtle()).child(elapsed));
        }
        if data.report {
            top = top.child(div().flex_none().w(px(6.)).h(px(6.)).rounded_full().bg(theme::accent()));
        }

        let mut body = div().flex().flex_col().gap(px(2.)).flex_1().min_w_0().py(px(4.)).px(px(6.)).child(top);
        if let Some(l) = line {
            body = body.child(div().text_color(theme::fg()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(l));
        }
        if let Some(sent) = &data.sent {
            let flat = sent.text.split_whitespace().collect::<Vec<_>>().join(" ");
            body = body.child(
                div().text_color(theme::fg_subtle()).overflow_hidden().whitespace_nowrap().text_ellipsis().child(format!("{} \u{2192} {flat}", sent.by)),
            );
        }
        // An agent with no wrapper was told its role once, in its first message.
        let role_once = data.worker.role.is_some()
            && data.worker.agent.as_deref().and_then(agent).is_some_and(|a| a.role_prompt_via == RolePromptVia::FirstMessage && !a.bin.is_empty());
        if role_once {
            body = body.child(div().text_color(theme::fg_subtle()).italic().child("role given in its first message, /clear forgets it"));
        }
        if let Some((note, _)) = &self.note {
            body = body.child(div().text_color(theme::warning()).child(note.clone()));
        }

        let mut actions = div().flex().items_center().gap(px(4.)).min_w_0();
        if asking {
            actions = actions
                .child(
                    small_btn("card-approve", "Approve")
                        .text_color(theme::danger_text())
                        .border_color(theme::danger())
                        .on_click(cx.listener(|c, _, _, cx| {
                            cx.stop_propagation();
                            c.act(SteerAction::Approve, cx);
                        })),
                )
                .child(small_btn("card-deny", "Deny").on_click(cx.listener(|c, _, _, cx| {
                    cx.stop_propagation();
                    c.act(SteerAction::Deny, cx);
                })));
        }
        if s == Some(PaneStatus::Working) && !data.exited {
            actions = actions.child(small_btn("card-stop", "Stop").on_click(cx.listener(|c, _, window, cx| {
                cx.stop_propagation();
                c.interrupt(window, cx);
            })));
        }
        if !data.exited {
            actions = actions.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(20.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.input.clone()),
            );
        }
        body = body.child(actions);

        let pane = self.pane.clone();
        let ws_weak = self.ws.clone();
        div()
            .id(SharedString::from(format!("card-{}", self.pane)))
            .flex()
            .flex_none()
            .min_w_0()
            .border_1()
            .border_color(if s == Some(PaneStatus::WaitingApproval) { theme::danger() } else { theme::border() })
            .rounded(theme::RADIUS_SM)
            .bg(theme::term_bg())
            .overflow_hidden()
            .text_size(theme::FS_XS)
            .text_color(theme::fg_muted())
            .when(data.exited, |d| d.opacity(0.6))
            .hover(|st| st.border_color(theme::fg_muted()))
            // The crew's colour down the left edge, as the card's stripe.
            .child(div().flex_none().w(px(3.)).bg(hue_color(data.hue, 0.6, 0.5)))
            .child(body)
            .on_click(move |_, window, cx| {
                let Some(ws) = ws_weak.upgrade() else { return };
                ws.update(cx, |w, cx| {
                    w.store.report_landed.remove(&pane);
                    w.reveal_pane(&pane, window, cx);
                });
            })
            .into_any_element()
    }
}

/// Bring a map of cards into line with the workers: new cards made, gone ones dropped.
pub(crate) fn sync_cards(
    cards: &mut HashMap<String, Entity<WorkerCard>>,
    workers: &[StripWorker],
    ws: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    cards.retain(|id, _| workers.iter().any(|w| &w.pane == id));
    for w in workers {
        if !cards.contains_key(&w.pane) {
            let (pane, handle, ws) = (w.pane.clone(), w.handle.clone(), ws.clone());
            let card = cx.new(|cx| WorkerCard::new(pane, &handle, ws, window, cx));
            cards.insert(w.pane.clone(), card);
        }
    }
}

// ---------- the strip ----------

/// The strip in a lead pane. Draws nothing for a pane that is not leading.
pub struct CrewStrip {
    lead: String,
    ws: WeakEntity<Workspace>,
    cards: HashMap<String, Entity<WorkerCard>>,
    _tick: Task<()>,
}

impl CrewStrip {
    pub fn new(lead: String, ws: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        // The elapsed times tick only while the strip is open and leading.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this
                    .update(cx, |s, cx| {
                        if s.showing_cards(cx) {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        CrewStrip { lead, ws, cards: HashMap::new(), _tick: tick }
    }

    pub fn lead(&self) -> &str {
        &self.lead
    }

    fn showing_cards(&self, cx: &App) -> bool {
        let Some(ws) = self.ws.upgrade() else { return false };
        let w = ws.read(cx);
        w.node_of(&self.lead).and_then(|n| n.crew).is_some_and(|c| c.lead && !c.strip_collapsed)
            && w.store.tab_of_pane(&self.lead).map(|t| t.id.clone()) == w.store.state.active_tab_id
    }
}

impl Render for CrewStrip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ws) = self.ws.upgrade() else { return div().into_any_element() };
        let (crew, workers, statuses, paused) = {
            let w = ws.read(cx);
            let Some(crew) = w.node_of(&self.lead).and_then(|n| n.crew).filter(|c| c.lead) else {
                self.cards.clear();
                return div().into_any_element();
            };
            let workers = w.lead_workers(&self.lead);
            let statuses: Vec<Option<PaneStatus>> = workers.iter().map(|x| w.store.pane_status.get(&x.pane).map(|s| s.status)).collect();
            let paused = w.store.crew_paused(&crew.id);
            (crew, workers, statuses, paused)
        };
        let hue = crew_hue(&crew.id);
        let worst = crew_status(statuses.iter().copied());
        let asking: Vec<&StripWorker> =
            workers.iter().zip(&statuses).filter(|(_, s)| **s == Some(PaneStatus::WaitingApproval)).map(|(w, _)| w).collect();
        let collapsed = crew.strip_collapsed;

        let lead = self.lead.clone();
        let crew_id = crew.id.clone();
        let ws_weak = self.ws.clone();
        let mut head = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(22.))
            .pl(px(10.))
            .pr(px(4.))
            .whitespace_nowrap()
            .child(status_dot(Some(worst).filter(|s| *s != PaneStatus::Idle)))
            .child(div().text_color(hue_color(hue, 0.7, 0.72)).child("\u{266a} Orchestra"))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .when(paused, |d| d.text_color(theme::warning()))
                    .child(strip_summary(paused, &statuses)),
            );
        // The approval badge v1.0.3 drew on the lead's header: workers stuck on
        // a permission prompt. Here, on the strip's own line; a click goes to
        // the first of them.
        if !asking.is_empty() {
            let (l, w2) = (lead.clone(), ws_weak.clone());
            let handles = asking.iter().map(|w| format!("@{}", w.handle)).collect::<Vec<_>>().join(", ");
            head = head.child(
                div()
                    .id("strip-alert")
                    .flex_none()
                    .px(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme::danger())
                    .text_color(theme::danger())
                    .child(format!("{} asking: {handles}", asking.len()))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        if let Some(ws) = w2.upgrade() {
                            ws.update(cx, |w, cx| w.go_to_asking(&l, window, cx));
                        }
                    }),
            );
        }
        head = head.child(div().flex_1());
        // Pausing is for the moment the lead is heading somewhere it should
        // not: its commands to the crew stop going through, the workers carry
        // on with whatever they were already doing, and the cards still answer
        // to a person.
        let (c2, w2) = (crew_id.clone(), ws_weak.clone());
        head = head.child(
            small_btn("strip-pause", if paused { "\u{25b6} resume" } else { "\u{275a}\u{275a} pause" })
                .when(paused, |d| d.text_color(theme::warning()))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    if let Some(ws) = w2.upgrade() {
                        ws.update(cx, |w, cx| w.set_crew_paused(&c2, !paused, cx));
                    }
                }),
        );
        let (l2, w3) = (lead.clone(), ws_weak.clone());
        head = head.child(small_btn("strip-add", "+ worker").on_click(move |_, window, cx| {
            cx.stop_propagation();
            if let Some(ws) = w3.upgrade() {
                ws.update(cx, |w, cx| w.add_worker(&l2, window, cx));
            }
        }));
        let (l3, w4) = (lead.clone(), ws_weak.clone());
        head = head.child(
            small_btn("strip-toggle", if collapsed { "\u{25b8}" } else { "\u{25be}" }).border_color(gpui::transparent_black()).on_click(
                move |_, _, cx| {
                    cx.stop_propagation();
                    if let Some(ws) = w4.upgrade() {
                        ws.update(cx, |w, cx| w.set_strip_collapsed(&l3, !collapsed, cx));
                    }
                },
            ),
        );

        let mut root = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .bg(theme::bg_panel())
            .border_b_1()
            .border_color(theme::border())
            .text_size(theme::FS_XS)
            .text_color(theme::fg_muted())
            .child(head);
        if collapsed {
            self.cards.clear();
            return root.into_any_element();
        }
        sync_cards(&mut self.cards, &workers, &self.ws, window, cx);
        // One row of cards, scrolled sideways rather than wrapped: the strip
        // must not take more of the lead's terminal as the crew grows.
        let mut row = div().id("strip-cards").flex().gap(px(6.)).px(px(8.)).pb(px(6.)).overflow_x_scroll();
        if workers.is_empty() {
            row = row.child(div().pt(px(2.)).child("No workers yet. \u{201c}+ worker\u{201d} opens one beside this pane."));
        }
        for w in &workers {
            if let Some(card) = self.cards.get(&w.pane) {
                row = row.child(div().flex_none().w(px(220.)).child(card.clone()));
            }
        }
        root = root.child(row);
        root.into_any_element()
    }
}

impl Workspace {
    /// Fold or unfold a lead's strip; remembered on its crew node.
    pub fn set_strip_collapsed(&mut self, lead_id: &str, collapsed: bool, cx: &mut Context<Self>) {
        self.with_node_mut(lead_id, |n| {
            if let Some(c) = n.crew.as_mut().filter(|c| c.lead) {
                c.strip_collapsed = collapsed;
            }
        });
        self.persist();
        cx.notify();
    }
}

// ---------- the link lines ----------

/// The dashed lines from the focused pane's crew lead to its workers, and a
/// dashed outline round each worker, drawn over the active tab.
///
/// Only for the crew of the pane that has the focus, so it is plain which
/// panes belong with the one you are in; nothing while a pane in no crew has
/// the focus, so a window that never uses crews never draws anything. None
/// while a pane is maximized: the panes the lines would join are not on
/// screen. Takes no mouse events.
///
/// `tab_bounds`: the tab content area in window coordinates, to place the
/// drawing there when mounted at the window root. None: it fills its parent
/// (mount it as the last child of a `relative()` tab content div).
pub fn crew_links_overlay(ws: &Workspace, tab_bounds: Option<Bounds<Pixels>>, _cx: &App) -> Option<AnyElement> {
    let tab = ws.store.active_tab()?;
    if ws.maximized.contains_key(&tab.id) {
        return None;
    }
    let focused = ws.focused_pane.as_deref()?;
    let crew = split_tree::pane_nodes(&tab.layout).into_iter().find(|n| n.id == focused)?.crew.clone()?;
    let nodes = ws.all_nodes();
    let members: Vec<LinkMember> = crew_members(&nodes, &crew.id)
        .into_iter()
        .map(|n| LinkMember { pane: n.id.clone(), lead: n.crew.as_ref().is_some_and(|c| c.lead) })
        .collect();
    if members.len() < 2 {
        return None;
    }
    let rects: Vec<model::crew::CrewRect> = pane_nav::pane_rects(&tab.layout)
        .into_iter()
        .map(|r| model::crew::CrewRect { id: r.id, x: r.x, y: r.y, w: r.w, h: r.h })
        .collect();
    let segments = link_segments(&rects, &members);
    let worker_rects: Vec<model::crew::CrewRect> =
        rects.iter().filter(|r| members.iter().any(|m| !m.lead && m.pane == r.id)).cloned().collect();
    if segments.is_empty() && worker_rects.is_empty() {
        return None;
    }
    let working: Vec<bool> =
        segments.iter().map(|s| ws.store.pane_status.get(&s.pane).is_some_and(|u| u.status == PaneStatus::Working)).collect();
    let hue = crew_hue(&crew.id);
    let el = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let at = |fx: f64, fy: f64| {
                point(bounds.origin.x + bounds.size.width * fx as f32, bounds.origin.y + bounds.size.height * fy as f32)
            };
            for (s, busy) in segments.iter().zip(&working) {
                let mut b = PathBuilder::stroke(px(1.)).dash_array(&[px(4.), px(6.)]);
                b.move_to(at(s.x1, s.y1));
                b.line_to(at(s.x2, s.y2));
                if let Ok(path) = b.build() {
                    // A worker mid-turn: its line is drawn stronger.
                    let alpha = if *busy { 0.7 } else { 0.45 };
                    window.paint_path(path, hsla(hue as f32 / 360.0, 0.65, 0.6, alpha));
                }
            }
            for r in &worker_rects {
                let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.w, r.y + r.h);
                let inset = px(1.);
                let mut b = PathBuilder::stroke(px(1.)).dash_array(&[px(4.), px(4.)]);
                let p0 = at(x0, y0) + point(inset, inset);
                let p1 = at(x1, y0) + point(-inset, inset);
                let p2 = at(x1, y1) + point(-inset, -inset);
                let p3 = at(x0, y1) + point(inset, -inset);
                b.move_to(p0);
                b.line_to(p1);
                b.line_to(p2);
                b.line_to(p3);
                b.line_to(p0);
                if let Ok(path) = b.build() {
                    window.paint_path(path, hsla(hue as f32 / 360.0, 0.6, 0.55, 1.0));
                }
            }
        },
    );
    let el = match tab_bounds {
        Some(b) => el.absolute().left(b.origin.x).top(b.origin.y).w(b.size.width).h(b.size.height),
        None => el.absolute().inset_0(),
    };
    Some(el.into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(status: PaneStatus, tool: Option<&str>, heuristic: bool) -> StatusUpdate {
        StatusUpdate {
            pane_id: "p".into(),
            status,
            last_tool: tool.map(String::from),
            last_activity: 0,
            source: heuristic.then_some(StatusSource::Heuristic),
        }
    }

    #[test]
    fn the_summary_counts_what_matters() {
        assert_eq!(strip_summary(false, &[]), "0 workers");
        assert_eq!(strip_summary(false, &[None]), "1 worker");
        let s = [Some(PaneStatus::WaitingApproval), Some(PaneStatus::Working), Some(PaneStatus::Working), Some(PaneStatus::WaitingInput)];
        assert_eq!(strip_summary(true, &s), "paused \u{00b7} 4 workers \u{00b7} 1 needs approval \u{00b7} 2 working \u{00b7} 1 waiting");
    }

    #[test]
    fn the_card_state_says_why_there_is_no_status() {
        assert_eq!(card_state_text(true, true, None), "exited");
        assert_eq!(card_state_text(false, true, None), "restored, agent not running");
        assert_eq!(card_state_text(false, false, None), "no agent");
        assert_eq!(card_state_text(false, false, Some(&st(PaneStatus::Working, Some("Bash"), false))), "bash");
        assert_eq!(card_state_text(false, false, Some(&st(PaneStatus::Working, None, true))), "\u{2248} working");
        assert_eq!(card_state_text(false, false, Some(&st(PaneStatus::WaitingApproval, Some("Edit"), false))), "needs approval");
    }

    #[test]
    fn a_worker_is_only_a_crew_member() {
        let mut n = PaneNode::new("p1");
        assert_eq!(strip_worker(&n), None);
        n.crew = Some(model::types::PaneNodeCrew { id: "c".into(), handle: "dev".into(), lead: false, strip_collapsed: false });
        n.agent = Some("codex".into());
        let w = strip_worker(&n).unwrap();
        assert_eq!((w.pane.as_str(), w.handle.as_str(), w.agent.as_deref()), ("p1", "dev", Some("codex")));
    }
}
