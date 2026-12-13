//! The Orchestra panel, and the crew actions it and the strip call (was
//! orchPanel.ts and the crew half of app.ts).
//!
//! The panel is every crew in the window in one place beside the panes. A
//! lead's strip shows its own workers inside its own pane, which is where a
//! person conducting looks; this is the view from above: every orchestra in
//! every tab, the same worker cards, what has just happened across all of
//! them, the reports they have filed, and the few things only a person may
//! allow a crew: letting its lead answer permission prompts, refusing rather
//! than warning when it reaches past its own panes, holding it still.
//!
//! Docked at the right like the git tree and for the same reason: it is read
//! while you work. It is drawn as an overlay that positions itself at the
//! right and dims nothing; opening it hands the keyboard straight back to the
//! pane. Closed until asked for, and a window with no crew in it shows only a
//! way to start one.
//!
//! Public entry points:
//!  - `toggle_orch_panel(ws, window, cx)`: the OrchPanel shortcut, the
//!    toolbar button and the palette command. Persists `orch_panel_open`.
//!  - `restore_orch_panel(ws, window, cx)`: once after the workspace is built,
//!    to bring the panel back if it was open when the app quit.
//!  - `set_open_squad_hook(cx, f)`: what the empty panel's "Start an
//!    orchestra" button opens (the squad dialog). Unset, it conducts from the
//!    focused pane instead.
//!  - `impl Workspace`: conduct, add_worker, open_worker, link_to_orchestra,
//!    crew_menu / crew_action, set_crew_paused, set_crew_setting,
//!    set_lead_may_approve, approve_focused_crew, go_to_asking, reveal_pane,
//!    crew_event, settle_crews, sync_report_watches, note_squad_reports.
//!
//! The workspace owns no crew event log yet, so the log lives in the gpui
//! global `CrewEvents` defined here; `lc events` should read the same one.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use core_lc::agents::{AGENTS, LaunchOptions, agent};
use core_lc::pty::now_ms;
use core_lc::squad_reports::{SquadEvents, SquadReportFile, SquadReportUpdate, SquadReports};
use core_lc::types::PaneStatus;
use futures::StreamExt;
use gpui::{
    AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Global, KeyDownEvent,
    MouseButton, SharedString, Subscription, Task, WeakEntity, Window, div, prelude::*, px,
};
use model::crew::{
    CrewEventKind, crew_hue, crew_members, crew_status, handle_error, next_handle, normalise_crews, worker_slot,
};
use model::crew_events::{CrewEventInput, CrewEventLog, event_text};
use model::pane_nav;
use model::split_tree;
use model::store::{self, CrewSettingKey};
use model::types::{Orientation, PaneNode, PaneNodeCrew};

use crate::components::{self, ButtonKind, ModalParts};
use crate::crew_strip::{StripWorker, SteerAction, SteerVia, WorkerCard, hue_color, strip_worker, sync_cards};
use crate::mission_control::{fmt_elapsed, meta_text};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::toast::Tone;
use crate::workspace::{Workspace, focus_view};

/// How many events the timeline shows. The rest are a scroll of `lc events` away.
const TIMELINE_LENGTH: usize = 20;
const PANEL_W: f32 = 280.0;

// ---------- the crew event log ----------

/// The crew event stream behind `lc events` and the panel's timeline. A
/// global because the workspace has no field for it yet.
#[derive(Default)]
pub struct CrewEvents(pub CrewEventLog);

impl Global for CrewEvents {}

/// What an event says beyond who and what kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventExtra {
    pub state: Option<String>,
    pub by: Option<String>,
    pub detail: Option<String>,
}

/// The newest `n` crew events, oldest first. Empty before the first.
pub fn recent_crew_events(cx: &App, n: usize) -> Vec<model::crew::CrewEvent> {
    cx.try_global::<CrewEvents>().map(|g| g.0.recent(n)).unwrap_or_default()
}

/// What the empty panel's "Start an orchestra" opens.
type WindowFn = Rc<dyn Fn(&mut Window, &mut App)>;
struct OpenSquadHook(WindowFn);
impl Global for OpenSquadHook {}

pub fn set_open_squad_hook(cx: &mut App, f: impl Fn(&mut Window, &mut App) + 'static) {
    cx.set_global(OpenSquadHook(Rc::new(f)));
}

// ---------- small dialogs ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogAnswer {
    Yes,
    Pick(usize),
    Text(String),
}

type Validate = Box<dyn Fn(&str) -> Option<String>>;

pub type DialogDone = Box<dyn FnOnce(DialogAnswer, &mut Window, &mut App)>;

pub struct ChoiceOption {
    pub label: String,
    pub note: Option<String>,
}

enum DialogKind {
    Confirm { label: String },
    Choice { options: Vec<ChoiceOption> },
    Prompt { input: Entity<TextInput>, label: String, validate: Validate },
}

/// A confirm, a choice or a one-line prompt, as v1.0.3's confirmDialog,
/// choiceDialog and promptDialog. `done` runs only on an answer; dismissing
/// is saying no and runs nothing.
pub struct CrewDialog {
    ws: WeakEntity<Workspace>,
    focus: FocusHandle,
    message: String,
    kind: DialogKind,
    error: Option<String>,
    done: Option<DialogDone>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for CrewDialog {}

impl Focusable for CrewDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.kind {
            DialogKind::Prompt { input, .. } => input.read(cx).focus_handle(cx),
            _ => self.focus.clone(),
        }
    }
}

impl CrewDialog {
    fn finish(&mut self, answer: Option<DialogAnswer>, window: &mut Window, cx: &mut Context<Self>) {
        let done = self.done.take();
        cx.emit(DismissEvent);
        if let (Some(a), Some(f)) = (answer, done) {
            f(a, window, cx);
        }
        reopen_panel_later(self.ws.clone(), window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = match &self.kind {
            DialogKind::Confirm { .. } => DialogAnswer::Yes,
            DialogKind::Choice { .. } => DialogAnswer::Pick(0),
            DialogKind::Prompt { input, validate, .. } => {
                let text = input.read(cx).text().trim().to_string();
                if let Some(e) = validate(&text) {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
                DialogAnswer::Text(text)
            }
        };
        self.finish(Some(answer), window, cx);
    }
}

impl Render for CrewDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div().flex().flex_col().gap(theme::SPACE_3).child(div().text_color(theme::fg()).child(self.message.clone()));
        let mut primary: Option<String> = None;
        match &self.kind {
            DialogKind::Confirm { label } => primary = Some(label.clone()),
            DialogKind::Prompt { input, label, .. } => {
                primary = Some(label.clone());
                body = body.child(
                    div()
                        .h(theme::BUTTON_H)
                        .px(theme::SPACE_2)
                        .flex()
                        .items_center()
                        .border_1()
                        .border_color(theme::border_strong())
                        .rounded(theme::RADIUS_MD)
                        .bg(theme::bg())
                        .child(input.clone()),
                );
                if let Some(e) = &self.error {
                    body = body.child(div().text_size(theme::FS_SM).text_color(theme::danger_text()).child(e.clone()));
                }
            }
            DialogKind::Choice { options } => {
                let mut list = div().flex().flex_col().gap(theme::SPACE_1);
                for (i, o) in options.iter().enumerate() {
                    let mut row = div()
                        .id(("choice", i))
                        .flex()
                        .flex_col()
                        .px(theme::SPACE_3)
                        .py(theme::SPACE_2)
                        .border_1()
                        .border_color(if i == 0 { theme::accent() } else { theme::border_strong() })
                        .rounded(theme::RADIUS_MD)
                        .bg(theme::bg_raised())
                        .hover(|s| s.bg(theme::bg_hover()))
                        .child(div().text_color(if o.note.is_some() { theme::fg_muted() } else { theme::fg() }).child(o.label.clone()))
                        .on_click(cx.listener(move |d, _, window, cx| d.finish(Some(DialogAnswer::Pick(i)), window, cx)));
                    if let Some(n) = &o.note {
                        row = row.child(div().text_size(theme::FS_SM).text_color(theme::fg_subtle()).child(n.clone()));
                    }
                    list = list.child(row);
                }
                body = body.child(list);
            }
        }
        let mut footer = div()
            .flex()
            .gap(theme::SPACE_2)
            .child(components::button("dlg-cancel", "Cancel", ButtonKind::Default).on_click(cx.listener(|d, _, w, cx| d.finish(None, w, cx))));
        if let Some(label) = primary {
            footer = footer.child(components::button("dlg-ok", label, ButtonKind::Primary).on_click(cx.listener(|d, _, w, cx| d.submit(w, cx))));
        }
        let me = cx.entity().downgrade();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|d, e: &KeyDownEvent, w, cx| match e.keystroke.key.as_str() {
                "escape" => d.finish(None, w, cx),
                "enter" if !matches!(d.kind, DialogKind::Choice { .. }) => d.submit(w, cx),
                _ => {}
            }))
            .child(components::modal(
                "crew-dialog",
                ModalParts { title: None, subtitle: None, body: body.into_any_element(), footer: Some(footer.into_any_element()), width: px(440.) },
                move |w, cx| {
                    let _ = me.update(cx, |d, cx| d.finish(None, w, cx));
                },
            ))
    }
}

fn open_dialog(ws: &mut Workspace, message: String, kind: DialogKind, done: DialogDone, window: &mut Window, cx: &mut Context<Workspace>) {
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| {
        let mut subs = Vec::new();
        if let DialogKind::Prompt { input, .. } = &kind {
            subs.push(cx.subscribe_in(input, window, |d: &mut CrewDialog, _, e: &InputEvent, window, cx| match e {
                InputEvent::Submit(_) => d.submit(window, cx),
                InputEvent::Cancel => d.finish(None, window, cx),
                InputEvent::Changed(_) => {
                    if d.error.take().is_some() {
                        cx.notify();
                    }
                }
            }));
        }
        CrewDialog { ws: weak, focus: cx.focus_handle(), message, kind, error: None, done: Some(done), _subs: subs }
    });
    ws.open_overlay(view, window, cx);
}

/// Ask yes or no. `done` runs only on yes (with DialogAnswer::Yes), outside
/// any workspace update, so it may update the workspace itself.
pub fn open_confirm(
    ws: &mut Workspace,
    message: String,
    label: &str,
    done: impl FnOnce(DialogAnswer, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_dialog(ws, message, DialogKind::Confirm { label: label.to_string() }, Box::new(done), window, cx);
}

pub fn open_choice(
    ws: &mut Workspace,
    message: String,
    options: Vec<ChoiceOption>,
    done: impl FnOnce(DialogAnswer, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_dialog(ws, message, DialogKind::Choice { options }, Box::new(done), window, cx);
}

#[allow(clippy::too_many_arguments)]
pub fn open_prompt(
    ws: &mut Workspace,
    message: String,
    initial: String,
    label: &str,
    validate: impl Fn(&str) -> Option<String> + 'static,
    done: impl FnOnce(DialogAnswer, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let input = cx.new(|cx| {
        let mut i = TextInput::new("handle", cx);
        i.set_text(&initial, cx);
        i
    });
    let kind = DialogKind::Prompt { input, label: label.to_string(), validate: Box::new(validate) };
    open_dialog(ws, message, kind, Box::new(done), window, cx);
}

/// A dialog opened over the panel replaced it; once the dialog is gone and
/// nothing else took its place, the panel comes back if it is meant to be open.
fn reopen_panel_later(ws: WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| {
        let _ = ws.update(cx, |w, cx| {
            // Docked now: nothing to reopen, but the keyboard goes back.
            if w.overlay.is_none() {
                w.refocus(window, cx);
            }
        });
    });
}

// ---------- crew actions ----------

/// The pane menu's crew rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrewAction {
    AddWorker,
    Agent,
    Unlink,
    Conduct,
    Link,
}

/// Asked once a session before a shortcut answers somebody's permission prompt.
static APPROVE_KEY_CONFIRMED: AtomicBool = AtomicBool::new(false);

/// One spelling for a folder, so a report pushed for one crew's spelling of
/// its squad folder finds the panes that spell it another way.
pub fn path_key(p: &str) -> String {
    let slashed = p.replace('\\', "/");
    let slashed = slashed.trim_end_matches('/');
    if cfg!(target_os = "linux") { slashed.to_string() } else { slashed.to_lowercase() }
}

/// The handle stem a report file names: `developer.md` is `developer`.
pub fn report_stem(name: &str) -> &str {
    name.strip_suffix(".md").unwrap_or(name)
}

impl Workspace {
    /// Every pane node in every tab, in reading order.
    pub(crate) fn all_nodes(&self) -> Vec<PaneNode> {
        self.store.state.tabs.iter().flat_map(|t| split_tree::pane_nodes(&t.layout).into_iter().cloned()).collect()
    }

    pub(crate) fn node_of(&self, pane_id: &str) -> Option<PaneNode> {
        let tab = self.store.tab_of_pane(pane_id)?;
        split_tree::pane_nodes(&tab.layout).into_iter().find(|n| n.id == pane_id).cloned()
    }

    pub(crate) fn with_node_mut(&mut self, pane_id: &str, f: impl FnOnce(&mut PaneNode)) {
        if let Some(tab) = self.store.tab_of_pane_mut(pane_id)
            && let Some(n) = split_tree::pane_nodes_mut(&mut tab.layout).into_iter().find(|n| n.id == pane_id)
        {
            f(n);
        }
    }

    fn crew_handles(&self, crew_id: &str) -> Vec<String> {
        let nodes = self.all_nodes();
        crew_members(&nodes, crew_id).iter().filter_map(|n| n.crew.as_ref().map(|c| c.handle.clone())).collect()
    }

    fn crew_lead_of(&self, crew_id: &str) -> Option<PaneNode> {
        let nodes = self.all_nodes();
        crew_members(&nodes, crew_id).into_iter().find(|n| n.crew.as_ref().is_some_and(|c| c.lead)).cloned()
    }

    /// Record something that happened to a crew member, for `lc events` and
    /// the panel's timeline. A pane in no crew records nothing.
    pub fn crew_event(&self, pane_id: &str, kind: CrewEventKind, extra: EventExtra, cx: &mut App) {
        let Some(crew) = self.node_of(pane_id).and_then(|n| n.crew) else { return };
        let input = CrewEventInput {
            crew: crew.id,
            pane: pane_id.to_string(),
            handle: crew.handle,
            kind,
            state: extra.state,
            by: extra.by,
            detail: extra.detail,
        };
        cx.default_global::<CrewEvents>().0.push(input, now_ms());
    }

    /// Bring every pane's crew chip into line with its node, after something
    /// may have changed who is in which crew.
    pub fn render_crews(&mut self, cx: &mut Context<Self>) {
        for node in self.all_nodes() {
            if let Some(p) = self.panes.get(&node.id) {
                let crew = node.crew.clone();
                p.update(cx, |p, cx| p.set_crew(crew, cx));
            }
            // A pane that has left its crew (unlinked, or its lead stopped
            // conducting) is a plain pane again and keeps nothing of it:
            // relinked later, its new card must not open on the old crew's
            // last message or report.
            if node.crew.is_none() {
                self.store.forget_crew_signals(&node.id);
            }
        }
        self.sync_report_watches(cx);
        cx.notify();
    }

    /// Repair the crews after panes went away, and redraw them. A lead closed
    /// under its workers leaves them a crew without a conductor, which is
    /// allowed; a crew reduced to one worker is just a pane, and is unlinked.
    /// Cheap, and a no-op in a window with no crews. Call after closing a
    /// pane or a tab.
    pub fn settle_crews(&mut self, cx: &mut Context<Self>) {
        let mut nodes = self.all_nodes();
        if normalise_crews(&mut nodes) > 0 {
            let fixed: HashMap<String, PaneNode> = nodes.into_iter().map(|n| (n.id.clone(), n)).collect();
            for tab in &mut self.store.state.tabs {
                for n in split_tree::pane_nodes_mut(&mut tab.layout) {
                    if let Some(f) = fixed.get(&n.id) {
                        *n = f.clone();
                    }
                }
            }
        }
        self.render_crews(cx);
    }

    /// Make a pane in no crew the lead of a new one: "Conduct from Here", and
    /// `lc spawn` from a pane that was conducting nothing. Returns the crew,
    /// or None when the pane is gone or already in one.
    pub fn conduct(&mut self, pane_id: &str, cx: &mut Context<Self>) -> Option<PaneNodeCrew> {
        let node = self.node_of(pane_id)?;
        if node.crew.is_some() {
            return None;
        }
        let base = node.role.as_ref().map(|r| r.id.clone()).unwrap_or_else(|| "lead".into());
        let crew = PaneNodeCrew {
            id: store::new_id("c"),
            handle: next_handle(&base, std::iter::empty::<&str>(), true),
            lead: true,
            strip_collapsed: false,
        };
        let c2 = crew.clone();
        self.with_node_mut(pane_id, |n| n.crew = Some(c2));
        self.settle_crews(cx);
        self.persist();
        self.node_of(pane_id).and_then(|n| n.crew)
    }

    /// Split beside `target` with a node already carrying its crew and agent,
    /// so the shell is spawned with them (its environment names the crew).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn split_with_node(
        &mut self,
        target: &str,
        orientation: Orientation,
        cwd: &str,
        mut node: PaneNode,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let new_id = store::new_id("p");
        node.id = new_id.clone();
        if !cwd.is_empty() {
            node.cwd = Some(cwd.to_string());
        }
        let tab = self.store.tab_of_pane_mut(target)?;
        if !split_tree::split_pane(&mut tab.layout, target, orientation, &new_id, false) {
            return None;
        }
        let tab_id = tab.id.clone();
        for n in split_tree::pane_nodes_mut(&mut tab.layout) {
            if n.id == new_id {
                *n = node.clone();
            }
        }
        self.maximized.remove(&tab_id);
        let pane = self.build_pane(&node, cwd, window, cx);
        self.spawn_pane(&new_id);
        self.ptys.watch_agent(&new_id, node.agent.as_deref());
        if focus {
            focus_view(&pane, window, cx);
            self.note_focus(&new_id, cx);
        }
        self.persist();
        cx.notify();
        Some(new_id)
    }

    /// Open a worker for a crew in `near`'s tab, beside the crew's other panes
    /// there (see crew::worker_slot), and return its pane id.
    ///
    /// `near` is the pane asking: the lead for "Add Worker…", the caller for
    /// `lc spawn`. `focus: false` leaves the keyboard where it is, which is
    /// what a pane opened on an agent's behalf must do. `command` waits in
    /// store.pending_command for the shell's first prompt.
    #[allow(clippy::too_many_arguments)]
    pub fn open_worker(
        &mut self,
        near: &str,
        crew_id: &str,
        handle: &str,
        cwd: &str,
        command: Option<String>,
        agent_id: Option<String>,
        orientation: Option<Orientation>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let tab = self.store.tab_of_pane(near)?.clone();
        let here: HashSet<String> = split_tree::pane_ids(&tab.layout).into_iter().collect();
        let nodes = self.all_nodes();
        let members: Vec<&PaneNode> = crew_members(&nodes, crew_id).into_iter().filter(|n| here.contains(&n.id)).collect();
        let workers: Vec<String> = members.iter().filter(|n| n.crew.as_ref().is_some_and(|c| !c.lead)).map(|n| n.id.clone()).collect();
        let lead = members.iter().find(|n| n.crew.as_ref().is_some_and(|c| c.lead)).map(|n| n.id.clone()).unwrap_or_else(|| near.to_string());
        let rects: Vec<model::crew::CrewRect> = pane_nav::pane_rects(&tab.layout)
            .into_iter()
            .map(|r| model::crew::CrewRect { id: r.id, x: r.x, y: r.y, w: r.w, h: r.h })
            .collect();
        let slot = worker_slot(&rects, &lead, &workers);
        let taken = self.crew_handles(crew_id);
        let mut node = PaneNode::new("");
        node.crew = Some(PaneNodeCrew { id: crew_id.to_string(), handle: next_handle(handle, &taken, false), lead: false, strip_collapsed: false });
        node.agent = agent_id;
        let id = self.split_with_node(&slot.target, orientation.unwrap_or(slot.orientation), cwd, node, focus, window, cx)?;
        if let Some(c) = command.filter(|c| !c.is_empty()) {
            self.store.pending_command.insert(id.clone(), c);
            self.store.expecting_agent.insert(id.clone());
        }
        self.settle_crews(cx);
        self.persist();
        Some(id)
    }

    /// Ask a lead's new worker for a handle and an agent, then open it beside its crew.
    pub fn add_worker(&mut self, lead_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(crew) = self.node_of(lead_id).and_then(|n| n.crew).filter(|c| c.lead) else { return };
        let taken = self.crew_handles(&crew.id);
        let initial = next_handle("worker", &taken, false);
        let me = cx.entity().downgrade();
        let lead = lead_id.to_string();
        open_prompt(
            self,
            "New worker, the lead addresses it as @<handle>".into(),
            initial,
            "Add worker",
            move |v| handle_error(v, &taken, false),
            move |answer, window, cx| {
                let DialogAnswer::Text(handle) = answer else { return };
                let _ = me.update(cx, |w, cx| w.add_worker_agent(&lead, &crew.id, handle, window, cx));
            },
            window,
            cx,
        );
    }

    fn add_worker_agent(&mut self, lead_id: &str, crew_id: &str, handle: String, window: &mut Window, cx: &mut Context<Self>) {
        // The dialog awaited: the lead may have been closed or stopped leading since.
        if !self.node_of(lead_id).and_then(|n| n.crew).is_some_and(|c| c.lead && c.id == crew_id) {
            self.refocus(window, cx);
            return;
        }
        let options = agent_choices();
        let me = cx.entity().downgrade();
        let (lead, crew) = (lead_id.to_string(), crew_id.to_string());
        open_choice(
            self,
            format!("What should @{handle} run?"),
            options,
            move |answer, window, cx| {
                let DialogAnswer::Pick(i) = answer else { return };
                let Some(a) = AGENTS.get(i) else { return };
                let _ = me.update(cx, |w, cx| {
                    let Some(lead_node) = w.node_of(&lead).filter(|n| n.crew.as_ref().is_some_and(|c| c.lead && c.id == crew)) else {
                        return;
                    };
                    // In the lead's folder rather than the split target's: the
                    // largest worker may well be sitting in a worktree of its
                    // own, and that is not the new one's.
                    let cwd = lead_node.cwd.clone().or_else(|| w.store.tab_of_pane(&lead).map(|t| t.project_path.clone())).unwrap_or_default();
                    let command = (a.launch)(None, &LaunchOptions { plan: false, windows: cfg!(windows), role_prompt: None });
                    // A shell types nothing, exactly as a worker opened before
                    // agents could be picked did.
                    let command = (!command.is_empty()).then_some(command);
                    w.open_worker(&lead, &crew, &handle, &cwd, command, Some(a.id.to_string()), None, true, window, cx);
                });
            },
            window,
            cx,
        );
    }

    /// Put a pane in no crew into an existing orchestra, under a handle.
    pub fn link_to_orchestra(&mut self, pane_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let leads: Vec<PaneNode> = self.all_nodes().into_iter().filter(|n| n.id != pane_id && n.crew.as_ref().is_some_and(|c| c.lead)).collect();
        if leads.is_empty() {
            return;
        }
        if leads.len() == 1 {
            let crew_id = leads[0].crew.as_ref().map(|c| c.id.clone()).unwrap_or_default();
            self.link_ask_handle(pane_id, &crew_id, window, cx);
            return;
        }
        let options = leads
            .iter()
            .map(|n| {
                let title = self.panes.get(&n.id).map(|p| p.read(cx).title()).unwrap_or_else(|| n.id.clone());
                let label = match self.store.tab_of_pane(&n.id) {
                    Some(t) => format!("{title} \u{00b7} {}", t.name),
                    None => title,
                };
                ChoiceOption { label, note: None }
            })
            .collect();
        let crews: Vec<String> = leads.iter().filter_map(|n| n.crew.as_ref().map(|c| c.id.clone())).collect();
        let me = cx.entity().downgrade();
        let pane = pane_id.to_string();
        open_choice(
            self,
            "Link this pane to which orchestra?".into(),
            options,
            move |answer, window, cx| {
                let DialogAnswer::Pick(i) = answer else { return };
                let Some(crew_id) = crews.get(i).cloned() else { return };
                let _ = me.update(cx, |w, cx| w.link_ask_handle(&pane, &crew_id, window, cx));
            },
            window,
            cx,
        );
    }

    fn link_ask_handle(&mut self, pane_id: &str, crew_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let taken = self.crew_handles(crew_id);
        let base = self.node_of(pane_id).and_then(|n| n.role).map(|r| r.id).unwrap_or_else(|| "worker".into());
        let initial = next_handle(&base, &taken, false);
        let me = cx.entity().downgrade();
        let (pane, crew) = (pane_id.to_string(), crew_id.to_string());
        open_prompt(
            self,
            "Its lead will address this pane as @<handle>".into(),
            initial,
            "Link",
            move |v| handle_error(v, &taken, false),
            move |answer, window, cx| {
                let DialogAnswer::Text(handle) = answer else { return };
                let _ = me.update(cx, |w, cx| {
                    // Both ends re-read after the dialog: either pane may have gone meanwhile.
                    let free = w.node_of(&pane).is_some_and(|n| n.crew.is_none());
                    if free && w.crew_lead_of(&crew).is_some() {
                        let taken = w.crew_handles(&crew);
                        let c = PaneNodeCrew { id: crew.clone(), handle: next_handle(&handle, &taken, false), lead: false, strip_collapsed: false };
                        w.with_node_mut(&pane, |n| n.crew = Some(c));
                        w.settle_crews(cx);
                        w.persist();
                    }
                    if let Some(p) = w.panes.get(&pane).cloned() {
                        focus_view(&p, window, cx);
                    }
                });
            },
            window,
            cx,
        );
    }

    /// The pane menu's crew rows. Only what applies to this pane is offered.
    pub fn crew_menu(&self, pane_id: &str) -> Vec<(&'static str, CrewAction)> {
        match self.node_of(pane_id).and_then(|n| n.crew) {
            Some(c) if c.lead => vec![
                ("Add Worker\u{2026}", CrewAction::AddWorker),
                ("Agent \u{25b8}", CrewAction::Agent),
                ("Stop Conducting", CrewAction::Unlink),
            ],
            Some(_) => vec![("Agent \u{25b8}", CrewAction::Agent), ("Unlink from Orchestra", CrewAction::Unlink)],
            None => {
                let mut rows = vec![("Conduct from Here", CrewAction::Conduct)];
                // Offered only when there is an orchestra to join: a row that
                // can only lead to "there is nothing to link to" is noise in a
                // menu this short.
                if self.all_nodes().iter().any(|n| n.crew.as_ref().is_some_and(|c| c.lead)) {
                    rows.push(("Link to Orchestra\u{2026}", CrewAction::Link));
                }
                rows
            }
        }
    }

    pub fn crew_action(&mut self, pane_id: &str, action: CrewAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.node_of(pane_id) else { return };
        match action {
            CrewAction::AddWorker => return self.add_worker(pane_id, window, cx),
            CrewAction::Agent => return self.switch_agent(pane_id, window, cx),
            CrewAction::Link => return self.link_to_orchestra(pane_id, window, cx),
            CrewAction::Conduct => {
                self.conduct(pane_id, cx);
                return;
            }
            CrewAction::Unlink => {}
        }
        let Some(crew) = node.crew else { return };
        if crew.lead {
            // The lead going takes the whole crew with it: a lead is what
            // makes the others an orchestra rather than panes that happen to
            // share a colour. Only the links go; every shell keeps running
            // exactly as it was.
            let ids: Vec<String> = crew_members(&self.all_nodes(), &crew.id).iter().map(|n| n.id.clone()).collect();
            for id in ids {
                self.with_node_mut(&id, |n| n.crew = None);
            }
            self.store.remove_crew_settings(&crew.id);
        } else {
            self.with_node_mut(pane_id, |n| n.crew = None);
        }
        self.settle_crews(cx);
        self.persist();
    }

    /// "Agent ▸": start another agent in a crew member's pane, and remember it
    /// as the pane's agent: for the chip, the card, the keys that interrupt
    /// it, and core's ≈ status. Typed at the shell like any command, so when
    /// something already seems to be running there, the person is asked first
    /// rather than refused: they can see the pane, and the app is only guessing.
    pub fn switch_agent(&mut self, pane_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let pane = pane_id.to_string();
        open_choice(
            self,
            "Which agent should this pane run?".into(),
            agent_choices(),
            move |answer, window, cx| {
                let DialogAnswer::Pick(i) = answer else { return };
                let Some(a) = AGENTS.get(i) else { return };
                let _ = me.update(cx, |w, cx| {
                    let alive = w.panes.get(&pane).is_some_and(|p| !p.read(cx).is_exited());
                    if !alive || w.node_of(&pane).and_then(|n| n.crew).is_none() {
                        return;
                    }
                    let command = (a.launch)(None, &LaunchOptions { plan: false, windows: cfg!(windows), role_prompt: None });
                    let busy = w.store.pane_status.get(&pane).is_some_and(|s| s.status != PaneStatus::Idle);
                    // Typing the command into a running agent would send it as a message.
                    if busy && !command.is_empty() {
                        let me2 = me.clone();
                        let (pane2, id) = (pane.clone(), a.id);
                        let message = format!(
                            "Something seems to be running in this pane already, so the command would be typed into it. Exit it first, or type the {} command anyway?",
                            a.label
                        );
                        open_confirm(w, message, "Type it anyway", move |_, window, cx| {
                            let _ = me2.update(cx, |w, cx| w.apply_agent(&pane2, id, window, cx));
                        }, window, cx);
                        return;
                    }
                    w.apply_agent(&pane, a.id, window, cx);
                });
            },
            window,
            cx,
        );
    }

    fn apply_agent(&mut self, pane_id: &str, agent_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = agent(agent_id) else { return };
        let Some(p) = self.panes.get(pane_id).cloned() else { return };
        if self.node_of(pane_id).and_then(|n| n.crew).is_none() {
            return;
        }
        self.with_node_mut(pane_id, |n| n.agent = Some(agent_id.to_string()));
        p.update(cx, |p, cx| p.set_agent(Some(agent_id.to_string()), cx));
        self.ptys.watch_agent(pane_id, Some(agent_id));
        let command = (a.launch)(None, &LaunchOptions { plan: false, windows: cfg!(windows), role_prompt: None });
        if !command.is_empty() {
            self.ptys.write(pane_id, format!("{command}\r").as_bytes());
        }
        self.render_crews(cx);
        self.persist();
        focus_view(&p, window, cx);
    }

    /// Pause a crew, or resume it: the person at the screen taking the baton
    /// back from the lead. While paused, `lc` refuses every command that would
    /// act on the crew (lc_policy::pause_gate); the buttons on the cards keep
    /// working.
    pub fn set_crew_paused(&mut self, crew_id: &str, paused: bool, cx: &mut Context<Self>) {
        self.store.write_crew_setting(crew_id, CrewSettingKey::Paused, paused);
        if let Some(lead) = self.crew_lead_of(crew_id) {
            let kind = if paused { CrewEventKind::Paused } else { CrewEventKind::Resumed };
            self.crew_event(&lead.id, kind, EventExtra { by: Some("you".into()), ..Default::default() }, cx);
        }
        self.render_crews(cx);
        self.persist();
    }

    /// Turn one of a crew's permissions on or off, from the Orchestra panel.
    /// Both start off; see lc_policy::approve_gate and crew::can_drive.
    pub fn set_crew_setting(&mut self, crew_id: &str, key: CrewSettingKey, on: bool, cx: &mut Context<Self>) {
        if key == CrewSettingKey::Paused {
            return self.set_crew_paused(crew_id, on, cx);
        }
        self.store.write_crew_setting(crew_id, key, on);
        self.render_crews(cx);
        self.persist();
    }

    /// "Lead may approve": asked about before it goes on, because it lets an
    /// agent say yes to tool calls.
    pub fn set_lead_may_approve(&mut self, crew_id: &str, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !on {
            return self.set_crew_setting(crew_id, CrewSettingKey::LeadMayApprove, false, cx);
        }
        let lead = self
            .crew_lead_of(crew_id)
            .and_then(|n| self.panes.get(&n.id).map(|p| p.read(cx).title()))
            .unwrap_or_else(|| "the lead".into());
        let message = format!(
            "Let {lead} answer its workers' permission prompts? It will be able to say yes to any tool a worker in this orchestra asks to run, edits, commands, all of it. You can untick this at any time."
        );
        let me = cx.entity().downgrade();
        let crew = crew_id.to_string();
        open_confirm(self, message, "Allow", move |_, _, cx| {
            let _ = me.update(cx, |w, cx| w.set_crew_setting(&crew, CrewSettingKey::LeadMayApprove, true, cx));
        }, window, cx);
    }

    /// Bring a pane into view from somewhere that may be a maximized tab: a
    /// worker card, the approval badge, a timeline row. A maximized view is
    /// carried along with the focus.
    pub fn reveal_pane(&mut self, pane_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.store.tab_of_pane(pane_id).map(|t| t.id.clone()) else { return };
        if self.maximized.contains_key(&tab) {
            self.maximized.insert(tab.clone(), pane_id.to_string());
        }
        self.last_focused.insert(tab, pane_id.to_string());
        self.focus_pane(pane_id, window, cx);
        cx.notify();
    }

    /// The approval badge on a lead was clicked: go to the first of its
    /// workers stuck on a permission prompt, in reading order.
    pub fn go_to_asking(&mut self, lead_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(crew) = self.node_of(lead_id).and_then(|n| n.crew) else { return };
        let asking = crew_members(&self.all_nodes(), &crew.id)
            .iter()
            .find(|n| n.id != lead_id && self.store.pane_status.get(&n.id).is_some_and(|s| s.status == PaneStatus::WaitingApproval))
            .map(|n| n.id.clone());
        if let Some(id) = asking {
            self.reveal_pane(&id, window, cx);
        }
    }

    /// Mod+Shift+Y (CrewApprove): say yes to the permission prompt the focused
    /// crew is stuck on: the focused pane's own first, then its crew-mates in
    /// reading order. Outside a crew, or with nobody asking, it does nothing,
    /// quietly, as PaneAttention does with nothing to jump to.
    ///
    /// The first use in a session asks first and names what is being
    /// approved: a key that says yes to a tool call is not one to learn by accident.
    pub fn approve_focused_crew(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focused) = self.focused_pane.clone() else { return };
        let Some(crew) = self.node_of(&focused).and_then(|n| n.crew) else { return };
        let nodes = self.all_nodes();
        let mut candidates: Vec<StripWorker> = Vec::new();
        if let Some(w) = self.node_of(&focused).as_ref().and_then(strip_worker) {
            candidates.push(w);
        }
        candidates.extend(crew_members(&nodes, &crew.id).into_iter().filter(|n| n.id != focused).filter_map(strip_worker));
        candidates.retain(|w| self.panes.contains_key(&w.pane));
        let Some(target) =
            candidates.into_iter().find(|w| self.store.pane_status.get(&w.pane).is_some_and(|s| s.status == PaneStatus::WaitingApproval))
        else {
            return;
        };
        if APPROVE_KEY_CONFIRMED.load(Ordering::Relaxed) {
            self.approve_now(&target.pane, cx);
            return;
        }
        let tool = self.store.pane_status.get(&target.pane).and_then(|s| s.last_tool.clone());
        let message = format!(
            "Approve @{}'s permission prompt{}? The shortcut answers yes to the first worker in this orchestra that is asking. It will not ask again this session.",
            target.handle,
            tool.map(|t| format!(" ({t})")).unwrap_or_default()
        );
        let me = cx.entity().downgrade();
        open_confirm(self, message, "Approve", move |_, _, cx| {
            APPROVE_KEY_CONFIRMED.store(true, Ordering::Relaxed);
            let _ = me.update(cx, |w, cx| w.approve_now(&target.pane, cx));
        }, window, cx);
    }

    fn approve_now(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        if let Err(e) = self.steer(pane_id, SteerAction::Approve, SteerVia::Human, cx) {
            self.toast(Tone::Error, "Could not approve", Some(e), cx);
        }
    }

    // ---------- reports ----------

    /// Watch the reports of every squad folder a crew member reports into,
    /// and stop watching the ones none does any more. A window with no crew
    /// watches nothing and starts nothing. Called by render_crews; call it
    /// once after a restore too.
    pub fn sync_report_watches(&mut self, cx: &mut Context<Self>) {
        let mut want: HashMap<String, String> = HashMap::new();
        for n in self.all_nodes() {
            if let (Some(_), Some(role)) = (&n.crew, &n.role) {
                want.insert(path_key(&role.squad_dir), role.squad_dir.clone());
            }
        }
        if want.is_empty() && !cx.has_global::<SquadWatch>() {
            return;
        }
        if !cx.has_global::<SquadWatch>() {
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<SquadReportUpdate>();
            let watcher = SquadReports::start(Arc::new(ReportSink(tx)));
            cx.set_global(SquadWatch { watcher, watched: HashMap::new(), lists: HashMap::new() });
            let task = cx.spawn(async move |this, cx| {
                while let Some(update) = rx.next().await {
                    if this.update(cx, |w, cx| w.note_squad_reports(update, cx)).is_err() {
                        break;
                    }
                }
            });
            self._tasks.push(task);
        }
        let g = cx.global_mut::<SquadWatch>();
        let gone: Vec<(String, String)> = g.watched.iter().filter(|(k, _)| !want.contains_key(*k)).map(|(k, d)| (k.clone(), d.clone())).collect();
        for (k, dir) in gone {
            g.watched.remove(&k);
            g.lists.remove(&k);
            g.watcher.unwatch(Path::new(&dir));
        }
        let fresh: Vec<(String, String)> = want.into_iter().filter(|(k, _)| !g.watched.contains_key(k)).collect();
        for (k, d) in &fresh {
            g.watched.insert(k.clone(), d.clone());
        }
        let watcher = g.watcher.clone();
        for (k, dir) in fresh {
            let watcher = watcher.clone();
            // The first look lists a folder: off the UI thread.
            let task = cx.spawn(async move |_, cx| {
                let d = dir.clone();
                let list = cx.background_executor().spawn(async move { watcher.watch(Path::new(&d)) }).await;
                cx.update(|cx| {
                    let Some(g) = cx.try_global::<SquadWatch>() else { return };
                    // Let go of while the first look was running.
                    if g.watched.get(&k) != Some(&dir) {
                        return;
                    }
                    let list = list.unwrap_or_default();
                    cx.global_mut::<SquadWatch>().lists.insert(k, list);
                });
            });
            task.detach();
        }
    }

    /// The crew members a report in this folder is from: by role id, or by handle.
    fn report_authors(&self, key: &str, name: &str) -> Vec<String> {
        let stem = report_stem(name);
        self.all_nodes()
            .into_iter()
            .filter(|n| {
                let (Some(crew), Some(role)) = (&n.crew, &n.role) else { return false };
                path_key(&role.squad_dir) == key && (role.id == stem || crew.handle == stem)
            })
            .map(|n| n.id)
            .collect()
    }

    /// A report landed or was rewritten: light its author's card, and tell
    /// the lead through `lc events`, the thing it is waiting on, more often
    /// than not. Wire core's SquadReports events here if the app owns its own watcher.
    pub fn note_squad_reports(&mut self, update: SquadReportUpdate, cx: &mut Context<Self>) {
        let key = path_key(&update.squad_dir.to_string_lossy());
        let Some(g) = cx.try_global::<SquadWatch>() else { return };
        if !g.watched.contains_key(&key) {
            return;
        }
        cx.global_mut::<SquadWatch>().lists.insert(key.clone(), update.reports.clone());
        for name in &update.changed {
            for id in self.report_authors(&key, name) {
                self.store.report_landed.insert(id.clone());
                self.crew_event(&id, CrewEventKind::Reported, EventExtra { detail: Some(name.clone()), ..Default::default() }, cx);
            }
        }
        cx.notify();
    }

    /// Show a report as it was written: preformatted text, not rendered.
    /// Opening it is looking at it, so its author's report dot goes out.
    pub fn open_report(&mut self, squad_dir: &str, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        for id in self.report_authors(&path_key(squad_dir), name) {
            self.store.report_landed.remove(&id);
        }
        cx.notify();
        let Some(watcher) = cx.try_global::<SquadWatch>().map(|g| g.watcher.clone()) else { return };
        let (dir, file) = (squad_dir.to_string(), name.to_string());
        let task = cx.spawn_in(window, async move |this, cx| {
            let (d, f) = (dir.clone(), file.clone());
            let got = cx.background_executor().spawn(async move { watcher.read(Path::new(&d), &f) }).await;
            let _ = this.update_in(cx, |w, window, cx| {
                let weak = cx.entity().downgrade();
                let view = cx.new(|cx| ReportView {
                    ws: weak,
                    focus: cx.focus_handle(),
                    name: file,
                    dir,
                    text: got.as_ref().map(|g| g.text.clone()),
                    truncated: got.is_some_and(|g| g.truncated),
                });
                w.open_overlay(view, window, cx);
            });
        });
        task.detach();
    }
}

fn agent_choices() -> Vec<ChoiceOption> {
    model::agent_picker::agent_options(&HashMap::new()).into_iter().map(|o| ChoiceOption { label: o.label, note: o.note }).collect()
}

/// The report watch: core's watcher, the folders watched and what each holds.
struct SquadWatch {
    watcher: Arc<SquadReports>,
    /// pathKey -> the folder as a pane spells it.
    watched: HashMap<String, String>,
    lists: HashMap<String, Vec<SquadReportFile>>,
}

impl Global for SquadWatch {}

struct ReportSink(futures::channel::mpsc::UnboundedSender<SquadReportUpdate>);

impl SquadEvents for ReportSink {
    fn report(&self, update: SquadReportUpdate) {
        let _ = self.0.unbounded_send(update);
    }
}

// ---------- the report viewer ----------

pub struct ReportView {
    ws: WeakEntity<Workspace>,
    focus: FocusHandle,
    name: String,
    dir: String,
    text: Option<String>,
    truncated: bool,
}

impl EventEmitter<DismissEvent> for ReportView {}

impl Focusable for ReportView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ReportView {
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        reopen_panel_later(self.ws.clone(), window, cx);
    }
}

impl Render for ReportView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self.text.clone().unwrap_or_else(|| "This report could not be read, it may have been moved or deleted since.".into());
        let mut body = div().flex().flex_col().gap(theme::SPACE_2).child(
            div()
                .p(theme::SPACE_3)
                .bg(theme::bg())
                .border_1()
                .border_color(theme::border())
                .rounded(theme::RADIUS_MD)
                .font_family("Consolas")
                .text_size(theme::FS_SM)
                .text_color(theme::fg())
                .child(text),
        );
        if self.truncated {
            body = body.child(
                div().text_size(theme::FS_SM).text_color(theme::fg_muted()).child("Only the first 256 KB is shown. The whole file is in the squad folder."),
            );
        }
        let me = cx.entity().downgrade();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    v.close(w, cx);
                }
            }))
            .child(components::modal(
                "report-view",
                ModalParts {
                    title: Some(self.name.clone().into()),
                    subtitle: Some(self.dir.clone().into()),
                    body: body.into_any_element(),
                    footer: Some(
                        components::button("report-close", "Close", ButtonKind::Primary)
                            .on_click(cx.listener(|v, _, w, cx| v.close(w, cx)))
                            .into_any_element(),
                    ),
                    width: px(760.),
                },
                move |w, cx| {
                    let _ = me.update(cx, |v, cx| v.close(w, cx));
                },
            ))
    }
}

// ---------- the panel ----------

/// One crew as the panel lists it.
#[derive(Clone, Debug)]
pub struct PanelCrew {
    pub id: String,
    pub hue: u32,
    pub lead: Option<PaneNode>,
    pub tab_name: String,
    pub workers: Vec<StripWorker>,
    /// Squad folders its members report into. Usually one; none for a crew made by hand.
    pub squad_dirs: Vec<String>,
}

/// Every crew in the window, in the order their first member appears.
pub fn panel_crews(ws: &Workspace) -> Vec<PanelCrew> {
    let mut out: Vec<PanelCrew> = Vec::new();
    for tab in &ws.store.state.tabs {
        for node in split_tree::pane_nodes(&tab.layout) {
            let Some(crew) = &node.crew else { continue };
            if !ws.panes.contains_key(&node.id) {
                continue;
            }
            let i = match out.iter().position(|c| c.id == crew.id) {
                Some(i) => i,
                None => {
                    out.push(PanelCrew {
                        id: crew.id.clone(),
                        hue: crew_hue(&crew.id),
                        lead: None,
                        tab_name: tab.name.clone(),
                        workers: Vec::new(),
                        squad_dirs: Vec::new(),
                    });
                    out.len() - 1
                }
            };
            let entry = &mut out[i];
            if crew.lead {
                entry.lead = Some(node.clone());
                entry.tab_name = tab.name.clone();
            } else if let Some(w) = strip_worker(node) {
                entry.workers.push(w);
            }
            if let Some(role) = &node.role
                && !entry.squad_dirs.iter().any(|d| path_key(d) == path_key(&role.squad_dir))
            {
                entry.squad_dirs.push(role.squad_dir.clone());
            }
        }
    }
    out
}

/// What the lead line reads, from the facts about the lead.
pub struct LeadFacts {
    pub workers: usize,
    pub has_lead: bool,
    pub paused: bool,
    pub exited: bool,
    pub restored: bool,
    /// meta_text for the lead's status and usage.
    pub meta: String,
    /// How long since the lead's last activity, when known.
    pub elapsed: Option<String>,
}

/// One line on the lead: what it is doing, or why it is not.
pub fn lead_text(f: &LeadFacts) -> String {
    let workers = format!("{} worker{}", f.workers, if f.workers == 1 { "" } else { "s" });
    if !f.has_lead {
        return format!("{workers} \u{00b7} no lead");
    }
    let mut parts = vec![workers];
    if f.paused {
        parts.push("paused".into());
    }
    if f.exited {
        parts.push("lead exited".into());
    } else if f.restored {
        parts.push("restored, agent not running".into());
    } else {
        if !f.meta.is_empty() {
            parts.push(format!("lead {}", f.meta));
        }
        if let Some(e) = &f.elapsed {
            parts.push(e.clone());
        }
    }
    parts.join(" \u{00b7} ")
}

pub struct OrchPanel {
    ws: WeakEntity<Workspace>,
    focus: FocusHandle,
    /// Cards by worker pane, reused across renders so a half-typed message survives.
    cards: HashMap<String, Entity<WorkerCard>>,
    _subs: Vec<Subscription>,
    _tick: Task<()>,
}

impl EventEmitter<DismissEvent> for OrchPanel {}

impl Focusable for OrchPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl OrchPanel {
    pub fn new(ws: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let subs = vec![
            cx.observe(&ws, |_, _, cx| cx.notify()),
            cx.observe_global::<CrewEvents>(|_, cx| cx.notify()),
        ];
        // The elapsed times tick only while the panel is open: it exists only then.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        OrchPanel { ws: ws.downgrade(), focus: cx.focus_handle(), cards: HashMap::new(), _subs: subs, _tick: tick }
    }

    fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ws) = self.ws.upgrade() {
            ws.update(cx, |w, cx| {
                w.store.state.orch_panel_open = false;
                w.persist();
                w.refocus(window, cx);
                cx.notify();
            });
        }
    }

    fn render_crew(&self, ws: &Workspace, crew: &PanelCrew, reports: &[(String, SquadReportFile)], cx: &App) -> AnyElement {
        let hue = crew.hue;
        let ids: Vec<String> = crew.lead.iter().map(|n| n.id.clone()).chain(crew.workers.iter().map(|w| w.pane.clone())).collect();
        let worst = crew_status(ids.iter().map(|id| ws.store.pane_status.get(id).map(|s| s.status)));
        let lead_title = crew.lead.as_ref().and_then(|n| ws.panes.get(&n.id)).map(|p| p.read(cx).title());
        let name = format!("\u{266a} {}", lead_title.unwrap_or_else(|| "orchestra".into()));
        let settings = ws.store.crew_settings(&crew.id).cloned().unwrap_or_default();
        let facts = match &crew.lead {
            None => LeadFacts { workers: crew.workers.len(), has_lead: false, paused: false, exited: false, restored: false, meta: String::new(), elapsed: None },
            Some(lead) => {
                let status = ws.store.pane_status.get(&lead.id);
                LeadFacts {
                    workers: crew.workers.len(),
                    has_lead: true,
                    paused: settings.paused == Some(true),
                    exited: ws.panes.get(&lead.id).is_some_and(|p| p.read(cx).is_exited()),
                    restored: status.is_none() && ws.store.restored_quiet.contains(&lead.id),
                    meta: meta_text(status.map(|s| s.status), ws.store.pane_usage.get(&lead.id)),
                    elapsed: status.filter(|s| s.last_activity > 0).map(|s| fmt_elapsed(now_ms().saturating_sub(s.last_activity))),
                }
            }
        };

        let ws_weak = self.ws.clone();
        let mut head = div()
            .id(SharedString::from(format!("orch-head-{}", crew.id)))
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .whitespace_nowrap()
            .child(dot(Some(worst).filter(|s| *s != PaneStatus::Idle)))
            .child(div().min_w_0().overflow_hidden().text_ellipsis().text_size(theme::FS_SM).text_color(hue_color(hue, 0.7, 0.72)).child(name))
            .child(div().flex_1())
            .child(div().flex_none().max_w(relative_w(0.4)).overflow_hidden().text_ellipsis().child(crew.tab_name.clone()));
        if let Some(lead) = &crew.lead {
            let id = lead.id.clone();
            let w2 = ws_weak.clone();
            head = head.cursor_pointer().on_click(move |_, window, cx| {
                if let Some(ws) = w2.upgrade() {
                    ws.update(cx, |w, cx| w.reveal_pane(&id, window, cx));
                }
            });
        }

        let checkbox = |id: &'static str, label: &'static str, on: bool, hue: u32| {
            div()
                .id(SharedString::from(format!("{id}-{}", crew.id)))
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(12.))
                        .h(px(12.))
                        .rounded(px(2.))
                        .border_1()
                        .border_color(if on { hue_color(hue, 0.6, 0.55) } else { theme::border_strong() })
                        .when(on, |d| d.bg(hue_color(hue, 0.6, 0.55)).text_color(theme::on_accent()).text_size(px(9.)).child("\u{2713}")),
                )
                .child(label)
        };
        let (c1, c2, c3) = (crew.id.clone(), crew.id.clone(), crew.id.clone());
        let (w1, w2, w3) = (ws_weak.clone(), ws_weak.clone(), ws_weak.clone());
        let approve_on = settings.lead_may_approve == Some(true);
        let strict_on = settings.strict == Some(true);
        let paused_on = settings.paused == Some(true);
        let settings_row = div()
            .flex()
            .flex_wrap()
            .gap_x(px(10.))
            .gap_y(px(2.))
            .mb(px(6.))
            .child(checkbox("orch-approve", "Lead may approve", approve_on, hue).on_click(move |_, window, cx| {
                if let Some(ws) = w1.upgrade() {
                    ws.update(cx, |w, cx| w.set_lead_may_approve(&c1, !approve_on, window, cx));
                }
            }))
            .child(checkbox("orch-strict", "Strict", strict_on, hue).on_click(move |_, _, cx| {
                if let Some(ws) = w2.upgrade() {
                    ws.update(cx, |w, cx| w.set_crew_setting(&c2, CrewSettingKey::Strict, !strict_on, cx));
                }
            }))
            .child(checkbox("orch-paused", "Paused", paused_on, hue).on_click(move |_, _, cx| {
                if let Some(ws) = w3.upgrade() {
                    ws.update(cx, |w, cx| w.set_crew_paused(&c3, !paused_on, cx));
                }
            }));

        let mut list = div().flex().flex_col().gap(px(4.));
        for w in &crew.workers {
            if let Some(card) = self.cards.get(&w.pane) {
                list = list.child(card.clone());
            }
        }
        if crew.workers.is_empty() {
            list = list.child(div().py(px(2.)).child("No workers yet."));
        }

        let mut content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .pt(px(6.))
            .pb(px(8.))
            .px(px(8.))
            .child(head)
            .child(div().mt(px(2.)).mb(px(4.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(lead_text(&facts)))
            .child(settings_row)
            .child(list);

        if !reports.is_empty() {
            let mut rows = div().mt(px(6.)).flex().flex_col().gap(px(1.));
            let now = now_ms() as f64;
            for (i, (dir, file)) in reports.iter().enumerate() {
                let landed = ws.report_authors(&path_key(dir), &file.name).iter().any(|id| ws.store.report_landed.contains(id));
                let (d, n, w4) = (dir.clone(), file.name.clone(), ws_weak.clone());
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!("orch-report-{}-{i}", crew.id)))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(4.))
                        .py(px(2.))
                        .rounded(theme::RADIUS_SM)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::bg_raised()).text_color(theme::fg()))
                        .child(div().flex_none().w(px(6.)).h(px(6.)).rounded_full().when(landed, |d| d.bg(theme::accent())))
                        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme::fg()).child(file.name.clone()))
                        .child(div().flex_1())
                        .child(div().flex_none().child(format!("{} ago", fmt_elapsed((now - file.mtime).max(0.0) as u64))))
                        .on_click(move |_, window, cx| {
                            if let Some(ws) = w4.upgrade() {
                                ws.update(cx, |w, cx| w.open_report(&d, &n, window, cx));
                            }
                        }),
                );
            }
            content = content.child(rows);
        }

        div()
            .flex()
            .border_b_1()
            .border_color(theme::border())
            .child(div().flex_none().w(px(3.)).bg(hue_color(hue, 0.6, 0.5)))
            .child(content)
            .into_any_element()
    }

    fn render_empty(&self) -> AnyElement {
        let ws_weak = self.ws.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(10.))
            .py(px(12.))
            .child(
                "No orchestra is playing. An orchestra is one pane conducting others: it hands out the work, and you see every worker from here.",
            )
            .child(
                div()
                    .id("orch-start")
                    .flex_none()
                    .w_auto()
                    .self_start()
                    .px(px(12.))
                    .py(px(4.))
                    .border_1()
                    .border_color(theme::accent())
                    .rounded(theme::RADIUS_SM)
                    .text_size(theme::FS_SM)
                    .text_color(theme::accent())
                    .hover(|s| s.text_color(theme::fg()))
                    .cursor_pointer()
                    .child("Start an orchestra")
                    .on_click(move |_, window, cx| {
                        if let Some(hook) = cx.try_global::<OpenSquadHook>().map(|h| h.0.clone()) {
                            hook(window, cx);
                            return;
                        }
                        // No squad dialog wired: conduct from the focused pane,
                        // which is the other way an orchestra starts.
                        if let Some(ws) = ws_weak.upgrade() {
                            ws.update(cx, |w, cx| {
                                if let Some(p) = w.focused_pane.clone() {
                                    w.conduct(&p, cx);
                                }
                            });
                        }
                    }),
            )
            .child("Or pick \u{201c}Conduct from Here\u{201d} in any pane\u{2019}s menu.")
            .into_any_element()
    }

    fn render_timeline(&self, ws: &Workspace, cx: &App) -> Option<AnyElement> {
        let events = recent_crew_events(cx, TIMELINE_LENGTH);
        if events.is_empty() {
            return None;
        }
        let mut el = div().flex().flex_col().child(
            div().px(px(10.)).pt(px(8.)).pb(px(4.)).text_size(theme::FS_XS).font_weight(gpui::FontWeight::SEMIBOLD).text_color(theme::fg_subtle()).child("RECENT"),
        );
        let now = now_ms();
        // Newest first: the question is "what just happened".
        for e in events.iter().rev() {
            let hue = crew_hue(&e.crew);
            let clickable = ws.panes.contains_key(&e.pane);
            let (pane, w) = (e.pane.clone(), self.ws.clone());
            let mut row = div()
                .id(("orch-event", e.seq))
                .flex()
                .gap(px(6.))
                .whitespace_nowrap()
                .child(div().flex_none().w(px(3.)).bg(hue_color(hue, 0.6, 0.5)))
                .child(div().flex_none().py(px(2.)).child(format!("{} ago", fmt_elapsed(now.saturating_sub(e.at)))))
                .child(div().flex_none().py(px(2.)).text_color(hue_color(hue, 0.7, 0.72)).child(format!("@{}", e.handle)))
                .child(div().min_w_0().py(px(2.)).pr(px(10.)).overflow_hidden().text_ellipsis().child(event_text(e.kind, e.state.as_deref(), e.by.as_deref(), e.detail.as_deref())));
            if clickable {
                row = row.cursor_pointer().hover(|s| s.bg(theme::bg_raised())).on_click(move |_, window, cx| {
                    if let Some(ws) = w.upgrade() {
                        ws.update(cx, |w, cx| w.reveal_pane(&pane, window, cx));
                    }
                });
            }
            el = el.child(row);
        }
        Some(el.into_any_element())
    }
}

fn relative_w(f: f32) -> gpui::DefiniteLength {
    gpui::relative(f)
}

fn dot(status: Option<PaneStatus>) -> gpui::Div {
    let d = div().flex_none().w(px(7.)).h(px(7.)).rounded_full();
    match status.and_then(theme::status) {
        Some(c) => d.bg(c),
        None => d.border_1().border_color(theme::fg_subtle()),
    }
}

impl Render for OrchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ws_entity) = self.ws.upgrade() else { return div().into_any_element() };
        let crews = panel_crews(ws_entity.read(cx));
        let workers: Vec<StripWorker> = crews.iter().flat_map(|c| c.workers.clone()).collect();
        sync_cards(&mut self.cards, &workers, &self.ws, window, cx);
        let lists: HashMap<String, Vec<SquadReportFile>> = cx.try_global::<SquadWatch>().map(|g| g.lists.clone()).unwrap_or_default();

        let ws = ws_entity.read(cx);
        let mut body = div().id("orch-body").flex().flex_col().flex_1().min_h_0().overflow_y_scroll();
        if crews.is_empty() {
            body = body.child(self.render_empty());
        }
        for crew in &crews {
            let reports: Vec<(String, SquadReportFile)> = crew
                .squad_dirs
                .iter()
                .flat_map(|d| lists.get(&path_key(d)).into_iter().flatten().map(move |f| (d.clone(), f.clone())))
                .collect();
            body = body.child(self.render_crew(ws, crew, &reports, cx));
        }
        if let Some(t) = self.render_timeline(ws, cx) {
            body = body.child(t);
        }

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .h(theme::PANE_HEADER_H)
            .pl(px(10.))
            .pr(px(4.))
            .border_b_1()
            .border_color(theme::border())
            .child(div().flex_1().text_size(theme::FS_SM).text_color(theme::fg()).font_weight(gpui::FontWeight::SEMIBOLD).child("Orchestra"))
            .child(
                div()
                    .id("orch-close")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(20.))
                    .h(px(20.))
                    .rounded(theme::RADIUS_SM)
                    .text_color(theme::fg_muted())
                    .hover(|s| s.bg(theme::bg_hover()).text_color(theme::fg()))
                    .child("\u{00d7}")
                    .on_click(cx.listener(|p, _, w, cx| p.hide(w, cx))),
            );

        div()
            .id("orch-panel")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_panel())
            .border_l_1()
            .border_color(theme::border())
            .overflow_hidden()
            .text_size(theme::FS_XS)
            .text_color(theme::fg_muted())
            .occlude()
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, cx.listener(|p, _, w, cx| w.focus(&p.focus, cx)))
            .on_key_down(cx.listener(|p, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    p.hide(w, cx);
                }
            }))
            .child(header)
            .child(body)
            .into_any_element()
    }
}

/// The panel's one view, kept for the life of the app.
#[derive(Default)]
struct OrchGlobal {
    view: Option<Entity<OrchPanel>>,
}

impl Global for OrchGlobal {}

/// The panel view, for Workspace::render to dock as a column while
/// `orch_panel_open` is set.
pub fn orch_panel_view(_ws: &mut Workspace, cx: &mut Context<Workspace>) -> Entity<OrchPanel> {
    if let Some(v) = cx.try_global::<OrchGlobal>().and_then(|g| g.view.clone()) {
        return v;
    }
    let me = cx.entity();
    let view = cx.new(|cx| OrchPanel::new(me, cx));
    cx.default_global::<OrchGlobal>().view = Some(view.clone());
    view
}

pub const ORCH_PANEL_W: f32 = PANEL_W;

/// Show or hide the Orchestra panel, and remember which. It is a column
/// beside the panes: read while you work, so the keyboard stays with the pane.
pub fn toggle_orch_panel(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    ws.store.state.orch_panel_open = !ws.store.state.orch_panel_open;
    if ws.store.state.orch_panel_open {
        orch_panel_view(ws, cx);
        ws.sync_report_watches(cx);
    }
    ws.persist();
    ws.refocus(window, cx);
    cx.notify();
}

/// Bring the panel back after a restart if it was open, and start watching
/// the restored crews' reports.
pub fn restore_orch_panel(ws: &mut Workspace, _window: &mut Window, cx: &mut Context<Workspace>) {
    ws.sync_report_watches(cx);
    if ws.store.state.orch_panel_open {
        orch_panel_view(ws, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_compare_by_one_spelling() {
        if cfg!(target_os = "linux") {
            assert_eq!(path_key("/a/B/"), "/a/B");
        } else {
            assert_eq!(path_key("C:\\Repo-worktrees\\X-squad\\"), "c:/repo-worktrees/x-squad");
            assert_eq!(path_key("c:/repo-worktrees/x-squad"), path_key("C:\\Repo-worktrees\\X-squad"));
        }
    }

    #[test]
    fn a_report_names_its_author() {
        assert_eq!(report_stem("developer.md"), "developer");
        assert_eq!(report_stem("notes"), "notes");
    }

    fn facts() -> LeadFacts {
        LeadFacts { workers: 2, has_lead: true, paused: false, exited: false, restored: false, meta: String::new(), elapsed: None }
    }

    #[test]
    fn the_lead_line_says_what_it_is_doing_or_why_not() {
        assert_eq!(lead_text(&LeadFacts { has_lead: false, workers: 1, ..facts() }), "1 worker \u{00b7} no lead");
        assert_eq!(lead_text(&facts()), "2 workers");
        assert_eq!(
            lead_text(&LeadFacts { paused: true, meta: "working".into(), elapsed: Some("4m".into()), ..facts() }),
            "2 workers \u{00b7} paused \u{00b7} lead working \u{00b7} 4m"
        );
        assert_eq!(lead_text(&LeadFacts { exited: true, meta: "working".into(), ..facts() }), "2 workers \u{00b7} lead exited");
        assert_eq!(lead_text(&LeadFacts { restored: true, ..facts() }), "2 workers \u{00b7} restored, agent not running");
    }
}
