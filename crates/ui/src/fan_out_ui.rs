//! The Fan-out dialog and what it does: one task, several agents, each on a
//! branch of its own in a worktree of its own (was fanOutUi.ts).
//!
//! Entry point: [`open_fan_out`], for the tab bar's fan-out button, the
//! FanOut shortcut and the palette's command.
//!
//! The agents are started the way v1.0.3 started them: each pane's launch
//! line is queued in `Store::pending_command` and typed when that pane's shell
//! draws its first prompt. The workspace flushes it with
//! [`Workspace::flush_pending_command`] from its first cwd report of the pane.
//!
//! Also home to the pieces the squad dialog shares: the worktree loop, the
//! "which repository" question and the dialog's form controls.

use std::path::{Path, PathBuf};

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, SharedString,
    Subscription, WeakEntity, Window, div, prelude::*, px,
};
use model::fan_out::{AGENT_COUNTS, FanOutRequest, agent_command, branch_names_for, layout_id_for, task_name_error};
use model::layouts::{build_layout, preset};
use model::split_tree;
use model::store::{self, Store};
use model::types::TabState;

use crate::components::{ButtonKind, ModalParts, button, modal};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::toast::Tone;
use crate::workspace::Workspace;

// ---------- Shared with the squad ----------

/// The focused pane's directory, which is where the branches come from: the
/// active tab's focused pane, else its first, else the tab's project folder.
/// None only when no tab is open.
pub fn current_repo_cwd(store: &Store, focused: Option<&str>) -> Option<String> {
    let tab = store.active_tab()?;
    let nodes = split_tree::pane_nodes(&tab.layout);
    let node = nodes.iter().find(|n| Some(n.id.as_str()) == focused).or_else(|| nodes.first());
    Some(node.and_then(|n| n.cwd.clone()).unwrap_or_else(|| tab.project_path.clone()))
}

/// Create several worktrees, or none at all. Blocking: call it off the UI
/// thread.
///
/// One at a time on purpose: `git worktree add` writes the index, and two of
/// them at once race for its lock. Shared with the squad, which has exactly the
/// same requirement: two copies of this loop would be two chances to forget
/// why it is serial.
///
/// All-or-nothing on purpose too. The ones already made are seconds old and
/// have never been written to, so forcing them away is safe here in a way it
/// never is for a worktree the user has been working in, and half a fan-out
/// left behind is worse than either outcome.
///
/// The error is the sentence to show. The caller decides where: a toast for a
/// person, the socket for `lc spawn`, whose answer goes back to an agent
/// rather than up on the screen of a person who did not ask for it.
pub fn create_worktrees_serially(cwd: &Path, names: &[String]) -> Result<Vec<PathBuf>, String> {
    use core_lc::git::{WorktreeAddResult, add_worktree, remove_worktree};
    let mut created: Vec<PathBuf> = Vec::new();
    for name in names {
        match add_worktree(cwd, name) {
            WorktreeAddResult::Ok { path, .. } => created.push(path),
            WorktreeAddResult::Err { error, .. } => {
                for path in &created {
                    remove_worktree(cwd, path, true);
                }
                return Err(format!("Could not create {name}: {error}"));
            }
        }
    }
    Ok(created)
}

impl Workspace {
    /// Type a pane's queued command, once. The workspace calls this when the
    /// pane's shell reports its cwd: a prompt has been drawn, so the shell is
    /// ready to be typed into, which is when a queued command can safely go
    /// in. See `Store::pending_command`.
    pub fn flush_pending_command(&mut self, pane_id: &str) {
        if let Some(cmd) = self.store.take_pending_command(pane_id) {
            self.ptys.write(pane_id, format!("{cmd}\r").as_bytes());
        }
    }

    /// Queue an agent's launch line for a pane that is about to be opened, and
    /// record that an agent is coming, so an `lc wait` issued straight after
    /// holds the line instead of refusing a pane with nothing in it yet.
    pub(crate) fn queue_agent(&mut self, pane_id: &str, command: String) {
        self.store.pending_command.insert(pane_id.to_string(), command);
        self.store.expecting_agent.insert(pane_id.to_string());
    }
}

// ---------- Running a fan-out ----------

/// Where a fan-out landed: each pane and the branch it works on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FanOutPane {
    pub pane: String,
    pub branch: String,
}

/// Told where a fan-out's panes went, or None when nothing opened.
pub type FanOutDone = Box<dyn FnOnce(Option<Vec<FanOutPane>>, &mut Window, &mut Context<Workspace>)>;

/// Create the worktrees (off the UI thread), then a tab of panes sitting in
/// them, each about to start its agent. `done` hears where the panes went, or
/// None when nothing was opened (the toast has already said why).
pub fn run_fan_out(
    cwd: String,
    req: FanOutRequest,
    done: Option<FanOutDone>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let names = branch_names_for(&req.task, req.count);
    let task = cx.spawn_in(window, async move |this, cx| {
        let (dir, list) = (PathBuf::from(&cwd), names.clone());
        let created = cx.background_executor().spawn(async move { create_worktrees_serially(&dir, &list) }).await;
        let _ = this.update_in(cx, |ws, window, cx| {
            let result = match created {
                Ok(paths) => open_fan_out_tab(ws, &cwd, &req, &names, &paths, window, cx),
                Err(message) => {
                    ws.toast(Tone::Error, message, None, cx);
                    None
                }
            };
            if let Some(f) = done {
                f(result, window, cx);
            }
        });
    });
    task.detach();
}

fn open_fan_out_tab(
    ws: &mut Workspace,
    cwd: &str,
    req: &FanOutRequest,
    names: &[String],
    created: &[PathBuf],
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Vec<FanOutPane>> {
    let preset = layout_id_for(req.count).and_then(preset)?;
    let mut layout = build_layout(&preset.spec, &mut || store::new_id("p"));
    // pane_nodes reads left to right, top to bottom, which is the order the
    // branches are numbered in: agent 3 is where you would point at agent 3.
    let command = agent_command(&req.prompt, cfg!(windows), req.plan);
    let mut panes = Vec::new();
    for (i, node) in split_tree::pane_nodes_mut(&mut layout).into_iter().enumerate() {
        node.cwd = created.get(i).map(|p| p.to_string_lossy().into_owned());
        panes.push(FanOutPane { pane: node.id.clone(), branch: names.get(i).cloned().unwrap_or_else(|| req.task.clone()) });
    }
    for p in &panes {
        // Runs when the pane's shell draws its first prompt.
        ws.queue_agent(&p.pane, command.clone());
    }
    let project_path = created.first().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| cwd.to_string());
    ws.open_tab(TabState { id: store::new_id("t"), name: req.task.clone(), project_path, layout }, window, cx);
    Some(panes)
}

// ---------- The dialog's pure parts ----------

/// What the dialog shows for what has been typed so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FanOutForm {
    /// Why the task name will not do, or empty.
    pub hint: String,
    /// What pressing the button does to the filesystem.
    pub cost: String,
    pub accept_label: String,
    pub can_submit: bool,
}

pub fn fan_out_form(task: &str, prompt: &str, count: usize, plan: bool) -> FanOutForm {
    let typed = task.trim();
    let issue = if typed.is_empty() { None } else { task_name_error(typed) };
    // Naming what is about to happen: four branches is not a small side effect
    // to discover afterwards.
    let stem = if typed.is_empty() { "task" } else { typed };
    let names = branch_names_for(stem, count);
    let first = names.first().cloned().unwrap_or_default();
    let last = names.last().cloned().unwrap_or_default();
    let cost = format!(
        "{count} worktrees beside the repo: {first} \u{2026} {last}{}",
        if plan { " \u{00b7} planning only, no files changed" } else { "" }
    );
    FanOutForm {
        hint: issue.unwrap_or("").to_string(),
        cost,
        accept_label: format!("Fan out to {count}"),
        can_submit: !typed.is_empty() && !prompt.trim().is_empty() && issue.is_none(),
    }
}

// ---------- Form controls shared with the squad dialog ----------

/// A section title (`.fanout-label`).
pub(crate) fn field_label(text: impl Into<SharedString>) -> gpui::Div {
    div().mt(theme::SPACE_3).text_color(theme::fg_muted()).text_size(theme::FS_SM).font_weight(gpui::FontWeight::SEMIBOLD).child(text.into())
}

/// A text field in its box (`.prompt-input`), lit while focused.
pub(crate) fn field_box(input: &Entity<TextInput>, window: &Window, cx: &App) -> gpui::Div {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    div()
        .mt(theme::SPACE_2)
        .h(px(30.))
        .px(theme::SPACE_2)
        .flex()
        .items_center()
        .bg(theme::bg())
        .border_1()
        .border_color(if focused { theme::accent() } else { theme::border_strong() })
        .rounded(theme::RADIUS_MD)
        .child(input.clone())
}

/// A segmented control's frame (`.fanout-counts`): one choice lit.
pub(crate) fn segmented() -> gpui::Div {
    div()
        .mt(theme::SPACE_2)
        .flex()
        .flex_none()
        .self_start()
        .gap(px(2.))
        .p(px(2.))
        .border_1()
        .border_color(theme::border())
        .rounded(theme::RADIUS_MD)
        .bg(theme::bg())
}

/// One segment (`.fanout-count`).
pub(crate) fn segment(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, active: bool, wide: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(px(if wide { 78. } else { 40. }))
        .when(wide, |d| d.px(px(10.)))
        .h(px(26.))
        .rounded(theme::RADIUS_SM)
        .text_size(theme::FS_MD)
        .when(active, |d| d.bg(theme::bg_active()).text_color(theme::fg()))
        .when(!active, |d| d.text_color(theme::fg_muted()).hover(|s| s.text_color(theme::fg())))
        .child(label.into())
}

/// The consequence line (`.fanout-cost`): muted, a thing to notice rather than
/// a warning to argue with.
pub(crate) fn cost_line(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .mt(theme::SPACE_4)
        .px(theme::SPACE_3)
        .py(theme::SPACE_2)
        .rounded(theme::RADIUS_MD)
        .bg(theme::bg())
        .text_size(theme::FS_SM)
        .text_color(theme::fg_muted())
        .child(text.into())
}

/// The complaint line (`.prompt-hint`). Reserves its height whether or not
/// there is a complaint, so the dialog does not jump the first time you type
/// something git will not take.
pub(crate) fn hint_line(text: impl Into<SharedString>) -> gpui::Div {
    div().min_h(px(16.)).mt(px(6.)).text_size(theme::FS_XS).text_color(theme::danger_text()).child(text.into())
}

/// The primary button, dimmed and inert while the form is not ready.
pub(crate) fn accept_button(id: &'static str, label: String, enabled: bool) -> gpui::Stateful<gpui::Div> {
    let b = button(id, label, ButtonKind::Primary);
    if enabled { b } else { b.opacity(0.5).cursor_default() }
}

/// Whether a key is the dialog's submit chord: Ctrl+Enter (Cmd+Enter on a Mac).
pub(crate) fn is_submit_chord(e: &KeyDownEvent) -> bool {
    let m = &e.keystroke.modifiers;
    e.keystroke.key == "enter" && (m.control || m.platform)
}

// ---------- The dialog ----------

/// Asks for the four things a fan-out needs. A count is a choice, not a line
/// of text: typing "4" into a box is a worse way to pick one of six options.
pub struct FanOutDialog {
    ws: WeakEntity<Workspace>,
    cwd: String,
    task: Entity<TextInput>,
    prompt: Entity<TextInput>,
    count: usize,
    plan: bool,
    settled: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for FanOutDialog {}

impl FanOutDialog {
    pub fn new(ws: WeakEntity<Workspace>, cwd: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let task = cx.new(|cx| TextInput::new("auth-refactor", cx));
        let prompt = cx.new(|cx| TextInput::new("Refactor the auth module to use the new token API", cx));
        let prompt_h = prompt.read(cx).focus_handle(cx);
        let subs = vec![
            cx.subscribe_in(&task, window, move |d, _, e: &InputEvent, window, cx| match e {
                InputEvent::Changed(_) => cx.notify(),
                // A single-line field, so Enter moves on to the prompt.
                InputEvent::Submit(_) => window.focus(&prompt_h, cx),
                InputEvent::Cancel => d.finish(cx),
            }),
            cx.subscribe_in(&prompt, window, |d, _, e: &InputEvent, window, cx| match e {
                InputEvent::Changed(_) => cx.notify(),
                InputEvent::Submit(_) => d.submit(window, cx),
                InputEvent::Cancel => d.finish(cx),
            }),
        ];
        FanOutDialog { ws, cwd, task, prompt, count: 3, plan: false, settled: false, _subs: subs }
    }

    fn form(&self, cx: &App) -> FanOutForm {
        fan_out_form(self.task.read(cx).text(), self.prompt.read(cx).text(), self.count, self.plan)
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        if !self.settled {
            self.settled = true;
            cx.emit(DismissEvent);
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settled || !self.form(cx).can_submit {
            return;
        }
        let req = FanOutRequest {
            task: self.task.read(cx).text().trim().to_string(),
            count: self.count,
            prompt: self.prompt.read(cx).text().trim().to_string(),
            plan: self.plan,
        };
        let cwd = self.cwd.clone();
        self.finish(cx);
        let _ = self.ws.update(cx, |_, cx| run_fan_out(cwd, req, None, window, cx));
    }

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key == "escape" {
            cx.stop_propagation();
            self.finish(cx);
        } else if is_submit_chord(e) {
            cx.stop_propagation();
            self.submit(window, cx);
        }
    }
}

impl Focusable for FanOutDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.task.read(cx).focus_handle(cx)
    }
}

impl Render for FanOutDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = self.form(cx);
        let mut counts = segmented();
        for n in AGENT_COUNTS {
            counts = counts.child(segment(("fanout-count", n), n.to_string(), n == self.count, false).on_click(cx.listener(
                move |d, _, _, cx| {
                    d.count = n;
                    cx.notify();
                },
            )));
        }
        let modes = segmented()
            .child(segment("fanout-build", "Build", !self.plan, true).on_click(cx.listener(|d, _, _, cx| {
                d.plan = false;
                cx.notify();
            })))
            .child(segment("fanout-plan", "Plan first", self.plan, true).on_click(cx.listener(|d, _, _, cx| {
                d.plan = true;
                cx.notify();
            })));
        let body = div()
            .flex()
            .flex_col()
            .pt(theme::SPACE_1)
            .child(field_label("Task name, each agent gets a branch from it").mt_0())
            .child(field_box(&self.task, window, cx))
            .child(field_label("Agents"))
            .child(counts)
            .child(field_label("Mode"))
            .child(modes)
            // The "Plan first" button's tooltip in v1.0.3, said in place.
            .when(self.plan, |d| {
                d.child(
                    div()
                        .mt(theme::SPACE_1)
                        .text_size(theme::FS_XS)
                        .text_color(theme::fg_subtle())
                        .child("Every agent proposes an approach instead of changing files. Cheaper, and far easier to compare."),
                )
            })
            .child(field_label("Prompt, sent to every agent"))
            .child(field_box(&self.prompt, window, cx))
            // Sixteen new folders next to the repository is not a thing to
            // discover afterwards, so the dialog says it before the button.
            .child(cost_line(form.cost.clone()))
            .child(hint_line(form.hint.clone()));
        let mut accept = accept_button("fanout-accept", form.accept_label.clone(), form.can_submit);
        if form.can_submit {
            accept = accept.on_click(cx.listener(|d, _, window, cx| d.submit(window, cx)));
        }
        let footer = div()
            .flex()
            .gap(theme::SPACE_2)
            .child(button("fanout-cancel", "Cancel", ButtonKind::Default).on_click(cx.listener(|d, _, _, cx| d.finish(cx))))
            .child(accept);
        let me = cx.entity().downgrade();
        modal(
            "fanout-modal",
            ModalParts {
                title: Some("Fan-out".into()),
                subtitle: Some("One task, several agents, each on its own branch. Keep the best answer.".into()),
                body: body.into_any_element(),
                footer: Some(footer.into_any_element()),
                width: px(520.),
            },
            move |_, cx| {
                let _ = me.update(cx, |d, cx| d.finish(cx));
            },
        )
        .on_key_down(cx.listener(Self::on_key))
    }
}

/// Tab-bar entry point: ask, then do it.
pub fn open_fan_out(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(cwd) = current_repo_cwd(&ws.store, ws.focused_pane()) else {
        ws.toast(Tone::Error, "Open a pane inside a git repository first, a fan-out needs somewhere to branch from.", None, cx);
        return;
    };
    let me = cx.entity().downgrade();
    let dialog = cx.new(|cx| FanOutDialog::new(me, cwd, window, cx));
    ws.open_overlay(dialog, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::types::{LayoutNode, PaneNode};

    #[test]
    fn the_cost_names_the_first_and_last_branch() {
        let f = fan_out_form("auth", "do it", 4, false);
        assert_eq!(f.cost, "4 worktrees beside the repo: auth-1 \u{2026} auth-4");
        assert_eq!(f.accept_label, "Fan out to 4");
        assert!(f.can_submit);
        assert_eq!(f.hint, "");
    }

    #[test]
    fn an_empty_task_reads_as_task_and_cannot_submit() {
        let f = fan_out_form("  ", "do it", 2, true);
        assert!(f.cost.starts_with("2 worktrees beside the repo: task-1 \u{2026} task-2"));
        assert!(f.cost.ends_with("planning only, no files changed"));
        assert!(!f.can_submit);
        assert_eq!(f.hint, "", "no complaint before anything is typed");
    }

    #[test]
    fn a_prompt_is_required_and_a_bad_name_says_why() {
        assert!(!fan_out_form("auth", "   ", 3, false).can_submit);
        let bad = fan_out_form("has space", "x", 3, false);
        assert!(!bad.can_submit);
        assert!(!bad.hint.is_empty());
    }

    #[test]
    fn no_em_dash_in_what_the_dialog_says() {
        let f = fan_out_form("a", "b", 16, true);
        for s in [f.cost, f.accept_label, f.hint] {
            assert!(!s.contains('\u{2014}'));
        }
    }

    #[test]
    fn every_count_has_a_grid() {
        for n in AGENT_COUNTS {
            let p = layout_id_for(n).and_then(preset).expect("preset");
            assert_eq!(p.count, n);
        }
    }

    #[test]
    fn the_repo_is_the_focused_panes_folder_else_the_first_else_the_tab() {
        let mut s = Store::new();
        assert_eq!(current_repo_cwd(&s, None), None);
        let mut a = PaneNode::new("a");
        a.cwd = Some("/a".into());
        let b = PaneNode::new("b");
        let layout = LayoutNode::Split(model::types::SplitNode {
            orientation: model::types::Orientation::Row,
            children: vec![LayoutNode::Pane(a), LayoutNode::Pane(b)],
            sizes: vec![0.5, 0.5],
        });
        s.state.tabs.push(TabState { id: "t".into(), name: "x".into(), project_path: "/proj".into(), layout });
        s.state.active_tab_id = Some("t".into());
        assert_eq!(current_repo_cwd(&s, Some("a")).as_deref(), Some("/a"));
        assert_eq!(current_repo_cwd(&s, Some("b")).as_deref(), Some("/proj"));
        assert_eq!(current_repo_cwd(&s, Some("zzz")).as_deref(), Some("/a"));
    }
}
