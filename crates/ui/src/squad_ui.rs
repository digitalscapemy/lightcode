//! Opening a squad: one orchestrator and a set of specialists, each in its own
//! terminal, on one task (was squadUi.ts).
//!
//! Entry point: [`open_squad`], for the tab bar's orchestra button, the Squad
//! shortcut and the palette's command.
//!
//! The sibling of fan-out and the opposite of it. Fan-out is several agents
//! competing on the same brief, kept apart by a branch each. A squad is several
//! agents doing *different* jobs on one brief, so only the ones that write code
//! need a branch, and the rest read and report. See core_lc::roles.
//!
//! Agents start the way fan-out's do: queued in `Store::pending_command` and
//! typed at the pane's first prompt (see fan_out_ui and
//! `Workspace::flush_pending_command`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use core_lc::roles::{PendingOverride, ROLES_OVERRIDE, Role, RolesResult, approve_override, branch_for_role, load_roles, task_name_error};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Subscription, WeakEntity, Window, div,
    prelude::*, px,
};
use model::agent_picker::{AgentOption, agent_options};
use model::crew::crew_id_for;
use model::layouts::build_layout;
use model::split_tree;
use model::squad::{SquadNodeOptions, SquadRequest, command_for, role_agent, roles_for, squad_cost, squad_layout_spec, squad_nodes};
use model::store;
use model::types::{PaneNode, TabState};

use crate::components::{ButtonKind, ModalParts, button, modal, small_button};
use crate::fan_out_ui::{accept_button, cost_line, create_worktrees_serially, current_repo_cwd, field_box, field_label, hint_line, is_submit_chord};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::toast::Tone;
use crate::workspace::Workspace;

const NO_SQUAD_DIR: &str = "Could not create the squad folder beside the repository.";

// ---------- Running a squad ----------

/// Where a squad landed: each pane and the role it plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SquadPane {
    pub pane: String,
    pub role: String,
}

/// Told where a squad's panes went, or None when nothing opened.
pub type SquadDone = Box<dyn FnOnce(Option<Vec<SquadPane>>, &mut Window, &mut Context<Workspace>)>;

/// Create the shared folder, the branches, and a tab of panes holding the
/// squad. The folder and the worktrees are made off the UI thread.
///
/// Order matters: the squad folder first, because every pane's environment
/// names it and a pane that spawned before it existed would be pointed at
/// nothing.
pub fn run_squad(cwd: String, roles: Vec<Role>, req: SquadRequest, done: Option<SquadDone>, window: &mut Window, cx: &mut Context<Workspace>) {
    let chosen = roles_for(&roles, &req.role_ids);
    if chosen.is_empty() {
        if let Some(f) = done {
            f(None, window, cx);
        }
        return;
    }
    let branches: Vec<String> = chosen.iter().filter_map(|r| branch_for_role(&req.task, r)).collect();
    let task = cx.spawn_in(window, async move |this, cx| {
        let (dir, name) = (PathBuf::from(&cwd), req.task.clone());
        let prepared = cx
            .background_executor()
            .spawn(async move {
                let squad_dir = core_lc::git::prepare_squad(&dir, &name).ok_or_else(|| NO_SQUAD_DIR.to_string())?;
                // Already cleaned up after itself when it fails; the error says why.
                let created = create_worktrees_serially(&dir, &branches)?;
                Ok::<_, String>((squad_dir, created))
            })
            .await;
        let _ = this.update_in(cx, |ws, window, cx| {
            let result = match prepared {
                Ok((squad_dir, created)) => Some(open_squad_tab(ws, &cwd, &chosen, &req, &squad_dir, &created, window, cx)),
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

/// Each writing role's worktree, by role id: the writers in order, paired
/// with the worktrees made for them in the same order.
pub fn worktree_for(chosen: &[Role], created: &[PathBuf]) -> HashMap<String, String> {
    chosen
        .iter()
        .filter(|r| r.writes)
        .zip(created)
        .map(|(r, p)| (r.id.clone(), p.to_string_lossy().into_owned()))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn open_squad_tab(
    ws: &mut Workspace,
    cwd: &str,
    chosen: &[Role],
    req: &SquadRequest,
    squad_dir: &Path,
    created: &[PathBuf],
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Vec<SquadPane> {
    let mut layout = build_layout(&squad_layout_spec(chosen.len().saturating_sub(1)), &mut || store::new_id("p"));
    // build_layout fills in reading order and squad_layout_spec puts the large
    // slot first, so node 0 is the orchestrator: the same order roles_for
    // guarantees.
    let mut nodes: Vec<PaneNode> = split_tree::pane_nodes(&layout).into_iter().cloned().collect();
    let dir = squad_dir.to_string_lossy().into_owned();
    let worktrees = worktree_for(chosen, created);

    // A squad for this task may still be open from before, with the same
    // folder and so the same crew id; the new one gets its own rather than
    // joining it.
    let crew = crew_id_for(&dir);
    let in_use = ws
        .store
        .state
        .tabs
        .iter()
        .any(|t| split_tree::pane_nodes(&t.layout).iter().any(|n| n.crew.as_ref().is_some_and(|c| c.id == crew)));
    let fresh = in_use.then(|| store::new_id("c"));
    let options = SquadNodeOptions { cwd, squad_dir: &dir, worktree_for: &worktrees, crew_id: fresh.as_deref(), agents: req.agents.as_ref() };
    let stamped = squad_nodes(&mut nodes, chosen, &options);
    let mut queued: Vec<(String, String)> = Vec::new();
    for s in &stamped {
        // The same choice squad_nodes stamped, asked again rather than read back
        // off node.agent: Claude is never stamped, and an absent agent would let
        // command_for fall back to whatever roles.json names for the role.
        let agent = role_agent(s.role, req.agents.as_ref());
        let command = command_for(s.role, &req.prompt, cfg!(windows), Some(agent));
        // A role played by a plain shell starts nothing, and nothing is coming.
        if !command.is_empty() {
            queued.push((s.pane.clone(), command));
        }
    }
    let panes: Vec<SquadPane> = stamped.iter().map(|s| SquadPane { pane: s.pane.clone(), role: s.role.id.clone() }).collect();
    for n in split_tree::pane_nodes_mut(&mut layout) {
        if let Some(stamped) = nodes.iter().find(|x| x.id == n.id) {
            *n = stamped.clone();
        }
    }
    for (pane, command) in queued {
        ws.queue_agent(&pane, command);
    }
    ws.open_tab(TabState { id: store::new_id("t"), name: req.task.clone(), project_path: cwd.to_string(), layout }, window, cx);
    panes
}

// ---------- The dialog's pure parts ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SquadForm {
    pub hint: String,
    pub cost: String,
    pub accept_label: String,
    pub can_submit: bool,
}

pub fn squad_form(task: &str, prompt: &str, roles: &[Role], picked: &HashSet<String>) -> SquadForm {
    let typed = task.trim();
    let issue = if typed.is_empty() { None } else { task_name_error(typed) };
    let ids: Vec<&String> = picked.iter().collect();
    let chosen = roles_for(roles, &ids);
    SquadForm {
        hint: issue.unwrap_or("").to_string(),
        cost: squad_cost(if typed.is_empty() { "task" } else { typed }, &chosen),
        accept_label: format!("Open squad of {}", chosen.len()),
        can_submit: !typed.is_empty() && !prompt.trim().is_empty() && issue.is_none() && chosen.len() >= 2,
    }
}

/// What a role does, in three words beside its name.
pub fn role_note(role: &Role) -> &'static str {
    if role.is_orchestrator() {
        "directs the others"
    } else if role.writes {
        "own branch"
    } else {
        "reads and reports"
    }
}

/// Record a pick from a role's agent picker. Only the roles whose agent was
/// changed here are kept; picking the role's own default again forgets it.
pub fn choose_agent(agents: &mut HashMap<String, String>, role: &Role, value: &str) {
    if value == role_agent(role, None) {
        agents.remove(&role.id);
    } else {
        agents.insert(role.id.clone(), value.to_string());
    }
}

/// The approval notice's text: what the file is and why it waits.
pub fn pending_notice(p: &PendingOverride) -> String {
    format!(
        "{ROLES_OVERRIDE} in this repository defines {} roles. Their prompts go into every squad agent's system prompt, \
so they are used only once you approve this exact file. Until then the squad runs on the built-in roles.",
        p.roles.len()
    )
}

fn agent_label(id: &str) -> &'static str {
    core_lc::agents::agent(id).map_or("Claude Code", |a| a.label)
}

// ---------- The dialog ----------

pub struct SquadDialog {
    ws: WeakEntity<Workspace>,
    cwd: String,
    data_dir: PathBuf,
    roles: Vec<Role>,
    /// A repository roles.json nobody has approved yet.
    pending: Option<PendingOverride>,
    show_pending: bool,
    approving: bool,
    options: Vec<AgentOption>,
    /// Every role is on by default: the squad is the point, and a user who
    /// wants fewer can say so faster than one who has to assemble it from
    /// nothing.
    picked: HashSet<String>,
    /// Only the roles whose agent was changed here; the rest keep their own.
    agents: HashMap<String, String>,
    /// The role whose agent picker is open.
    agent_menu: Option<String>,
    task: Entity<TextInput>,
    prompt: Entity<TextInput>,
    settled: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for SquadDialog {}

impl SquadDialog {
    pub fn new(
        ws: WeakEntity<Workspace>,
        cwd: String,
        data_dir: PathBuf,
        roles: RolesResult,
        available: HashMap<String, bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let task = cx.new(|cx| TextInput::new("auth-refactor", cx));
        let prompt = cx.new(|cx| TextInput::new("Add rate limiting to the public API, then have it reviewed", cx));
        let prompt_h = prompt.read(cx).focus_handle(cx);
        let subs = vec![
            cx.subscribe_in(&task, window, move |d, _, e: &InputEvent, window, cx| match e {
                InputEvent::Changed(_) => cx.notify(),
                InputEvent::Submit(_) => window.focus(&prompt_h, cx),
                InputEvent::Cancel => d.finish(cx),
            }),
            cx.subscribe_in(&prompt, window, |d, _, e: &InputEvent, window, cx| match e {
                InputEvent::Changed(_) => cx.notify(),
                InputEvent::Submit(_) => d.submit(window, cx),
                InputEvent::Cancel => d.finish(cx),
            }),
        ];
        let picked = roles.roles.iter().map(|r| r.id.clone()).collect();
        SquadDialog {
            ws,
            cwd,
            data_dir,
            roles: roles.roles,
            pending: roles.pending,
            show_pending: false,
            approving: false,
            options: agent_options(&available),
            picked,
            agents: HashMap::new(),
            agent_menu: None,
            task,
            prompt,
            settled: false,
            _subs: subs,
        }
    }

    fn form(&self, cx: &App) -> SquadForm {
        squad_form(self.task.read(cx).text(), self.prompt.read(cx).text(), &self.roles, &self.picked)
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
        // In the order offered, as v1.0.3 kept them.
        let role_ids: Vec<String> = self.roles.iter().filter(|r| self.picked.contains(&r.id)).map(|r| r.id.clone()).collect();
        let req = SquadRequest {
            task: self.task.read(cx).text().trim().to_string(),
            role_ids,
            prompt: self.prompt.read(cx).text().trim().to_string(),
            agents: (!self.agents.is_empty()).then(|| self.agents.clone()),
        };
        let (cwd, roles) = (self.cwd.clone(), self.roles.clone());
        self.finish(cx);
        let _ = self.ws.update(cx, |_, cx| run_squad(cwd, roles, req, None, window, cx));
    }

    fn toggle_role(&mut self, id: &str, cx: &mut Context<Self>) {
        // The orchestrator is what makes this a squad rather than a grid of
        // terminals, so it is not a choice: leaving it out has no meaning.
        if self.roles.iter().any(|r| r.id == id && r.is_orchestrator()) {
            return;
        }
        if !self.picked.remove(id) {
            self.picked.insert(id.to_string());
        }
        cx.notify();
    }

    /// Trust this exact roles.json from now on, and use it in this dialog.
    fn approve(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.pending.clone() else { return };
        if self.approving {
            return;
        }
        self.approving = true;
        cx.notify();
        let data_dir = self.data_dir.clone();
        let hash = p.hash.clone();
        let task = cx.spawn(async move |this, cx| {
            let saved = cx.background_executor().spawn(async move { approve_override(&data_dir, &hash) }).await;
            let _ = this.update(cx, |d, cx| {
                d.approving = false;
                if saved {
                    d.picked = p.roles.iter().map(|r| r.id.clone()).collect();
                    d.roles = p.roles;
                    d.pending = None;
                    d.agents.clear();
                    d.agent_menu = None;
                } else {
                    let _ = d.ws.update(cx, |ws, cx| {
                        ws.toast(Tone::Error, "Could not save the approval", Some("The squad keeps using the built-in roles.".into()), cx)
                    });
                }
                cx.notify();
            });
        });
        task.detach();
    }

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key == "escape" {
            cx.stop_propagation();
            if self.agent_menu.take().is_some() {
                cx.notify();
            } else {
                self.finish(cx);
            }
        } else if is_submit_chord(e) {
            cx.stop_propagation();
            self.submit(window, cx);
        }
    }

    fn render_pending(&self, p: &PendingOverride, cx: &mut Context<Self>) -> gpui::Div {
        let mut box_ = div()
            .mt(theme::SPACE_1)
            .mb(theme::SPACE_2)
            .p(theme::SPACE_3)
            .flex()
            .flex_col()
            .gap(theme::SPACE_2)
            .rounded(theme::RADIUS_MD)
            .border_1()
            .border_color(theme::border_strong())
            .bg(theme::bg())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_2)
                    .child(div().flex_none().w(px(14.)).text_color(theme::warning()).child("!"))
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child("This repository brings its own roles")),
            )
            .child(div().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(pending_notice(p)))
            .child(
                div()
                    .flex()
                    .gap(theme::SPACE_2)
                    .child(
                        small_button("squad-pending-show", if self.show_pending { "Hide prompts" } else { "Read the prompts" }, ButtonKind::Default)
                            .on_click(cx.listener(|d, _, _, cx| {
                                d.show_pending = !d.show_pending;
                                cx.notify();
                            })),
                    )
                    .child(
                        small_button("squad-pending-approve", if self.approving { "Saving\u{2026}" } else { "Approve and use them" }, ButtonKind::Primary)
                            .on_click(cx.listener(|d, _, _, cx| d.approve(cx))),
                    ),
            );
        if self.show_pending {
            for r in &p.roles {
                box_ = box_.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .pt(theme::SPACE_2)
                        .border_t_1()
                        .border_color(theme::border())
                        .child(div().text_size(theme::FS_SM).font_weight(gpui::FontWeight::SEMIBOLD).child(format!(
                            "{} {} ({}){}",
                            r.emoji,
                            r.label,
                            role_note(r),
                            r.agent.as_deref().map(|a| format!(", played by {}", agent_label(a))).unwrap_or_default()
                        )))
                        .child(div().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(r.prompt.clone())),
                );
            }
        }
        box_
    }

    fn render_roles(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut list = div().mt(theme::SPACE_2).flex().flex_col().gap(px(2.)).p(theme::SPACE_1).border_1().border_color(theme::border()).rounded(theme::RADIUS_MD).bg(theme::bg());
        for (i, role) in self.roles.iter().enumerate() {
            let checked = self.picked.contains(&role.id);
            let locked = role.is_orchestrator();
            let current = self.agents.get(&role.id).map(String::as_str).unwrap_or_else(|| role_agent(role, None));
            let check = div()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .w(px(14.))
                .h(px(14.))
                .rounded(px(3.))
                .border_1()
                .when(checked, |d| d.bg(theme::accent()).border_color(theme::accent()).text_color(theme::on_accent()).text_size(px(10.)).child("\u{2713}"))
                .when(!checked, |d| d.border_color(theme::border_strong()))
                .when(locked, |d| d.opacity(0.5));
            let id = role.id.clone();
            let pick = div()
                .id(("squad-role", i))
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(theme::SPACE_2)
                .h_full()
                .when(!locked, |d| d.cursor_pointer())
                .child(check)
                .child(div().flex_none().text_color(theme::fg()).child(format!("{} {}", role.emoji, role.label)))
                .child(div().ml_auto().min_w_0().overflow_hidden().text_size(theme::FS_XS).text_color(theme::fg_muted()).child(role_note(role)))
                .on_click(cx.listener(move |d, _, _, cx| d.toggle_role(&id, cx)));
            let menu_id = role.id.clone();
            // Which agent plays it. Claude unless the role or the person says
            // else; one whose command was not found on PATH is dimmed and says
            // so, but can still be picked: the pane's shell may well find it.
            let picker = div()
                .id(("squad-agent", i))
                .flex_none()
                .flex()
                .items_center()
                .gap(theme::SPACE_1)
                .h(px(24.))
                .px(theme::SPACE_1)
                .border_1()
                .border_color(theme::border_strong())
                .rounded(theme::RADIUS_SM)
                .bg(theme::bg_raised())
                .text_size(theme::FS_SM)
                .text_color(theme::fg())
                .hover(|s| s.bg(theme::bg_hover()))
                .child(agent_label(current))
                .child(div().text_color(theme::fg_subtle()).child("\u{25be}"))
                .on_click(cx.listener(move |d, _, _, cx| {
                    d.agent_menu = if d.agent_menu.as_deref() == Some(menu_id.as_str()) { None } else { Some(menu_id.clone()) };
                    cx.notify();
                }));
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_2)
                    .min_h(px(32.))
                    .px(theme::SPACE_2)
                    .rounded(theme::RADIUS_SM)
                    .whitespace_nowrap()
                    .text_size(theme::FS_SM)
                    .hover(|s| s.bg(theme::bg_hover()))
                    .child(pick)
                    .child(picker),
            );
            if self.agent_menu.as_deref() == Some(role.id.as_str()) {
                list = list.child(self.render_agent_menu(i, role, current, cx));
            }
        }
        list
    }

    fn render_agent_menu(&self, i: usize, role: &Role, current: &str, cx: &mut Context<Self>) -> gpui::Div {
        let mut menu = div()
            .ml(px(30.))
            .mb(theme::SPACE_1)
            .py(theme::SPACE_1)
            .flex()
            .flex_col()
            .border_1()
            .border_color(theme::border_strong())
            .rounded(theme::RADIUS_MD)
            .bg(theme::bg_raised());
        for (j, o) in self.options.iter().enumerate() {
            let (value, r) = (o.id, role.clone());
            let mut row = div()
                .id(("squad-agent-option", i * 64 + j))
                .flex()
                .items_center()
                .gap(theme::SPACE_2)
                .h(px(26.))
                .px(theme::SPACE_2)
                .mx(theme::SPACE_1)
                .rounded(theme::RADIUS_SM)
                .text_size(theme::FS_SM)
                .text_color(theme::fg())
                .hover(|s| s.bg(theme::bg_hover()))
                .child(div().w(px(12.)).text_color(theme::accent()).child(if o.id == current { "\u{2713}" } else { "" }))
                .child(div().flex_none().child(o.label.clone()))
                .on_click(cx.listener(move |d, _, _, cx| {
                    choose_agent(&mut d.agents, &r, value);
                    d.agent_menu = None;
                    cx.notify();
                }));
            // An agent whose command was not found: still pickable, visibly in doubt.
            if let Some(note) = &o.note {
                row = row.opacity(0.55).child(div().min_w_0().overflow_hidden().text_size(theme::FS_XS).text_color(theme::fg_muted()).child(note.clone()));
            }
            menu = menu.child(row);
        }
        menu
    }
}

impl Focusable for SquadDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.task.read(cx).focus_handle(cx)
    }
}

impl Render for SquadDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = self.form(cx);
        let mut body = div().flex().flex_col().pt(theme::SPACE_1);
        if let Some(p) = self.pending.clone() {
            body = body.child(self.render_pending(&p, cx));
        }
        body = body
            .child(field_label("Task name, the branches and the squad folder take their name from it").mt_0())
            .child(field_box(&self.task, window, cx))
            .child(field_label("Roles"))
            .child(self.render_roles(cx))
            .child(field_label("Brief, goes to the orchestrator, which delegates it"))
            .child(field_box(&self.prompt, window, cx))
            .child(cost_line(form.cost.clone()))
            .child(hint_line(form.hint.clone()));
        let mut accept = accept_button("squad-accept", form.accept_label.clone(), form.can_submit);
        if form.can_submit {
            accept = accept.on_click(cx.listener(|d, _, window, cx| d.submit(window, cx)));
        }
        let footer = div()
            .flex()
            .gap(theme::SPACE_2)
            .child(button("squad-cancel", "Cancel", ButtonKind::Default).on_click(cx.listener(|d, _, _, cx| d.finish(cx))))
            .child(accept);
        let me = cx.entity().downgrade();
        modal(
            "squad-modal",
            ModalParts {
                title: Some("New orchestra".into()),
                subtitle: Some("A lead that delegates to specialist roles. Builders get a branch; reviewers write reports.".into()),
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

/// Tab-bar entry point: find the repository, load its roles, ask, then do it.
pub fn open_squad(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(cwd) = current_repo_cwd(&ws.store, ws.focused_pane()) else {
        ws.toast(Tone::Error, "Open a pane inside a git repository first, a squad needs somewhere to branch from.", None, cx);
        return;
    };
    let data_dir = ws.data_dir.clone();
    let task = cx.spawn_in(window, async move |this, cx| {
        let (dir, data) = (PathBuf::from(&cwd), data_dir.clone());
        // git and a PATH search: both off the UI thread.
        let (roles, available) = cx
            .background_executor()
            .spawn(async move {
                let available: HashMap<String, bool> =
                    core_lc::agent_bins::agent_availability().into_iter().map(|(k, v)| (k.to_string(), v)).collect();
                (load_roles(&dir, &data), available)
            })
            .await;
        let _ = this.update_in(cx, |ws, window, cx| {
            // Said before the dialog, not instead of it: the built-in squad
            // still works, and burying the reason would leave someone
            // wondering why their roles.json had no effect.
            if let Some(e) = &roles.error {
                ws.toast(Tone::Warning, "Using the built-in roles", Some(e.clone()), cx);
            }
            let me = cx.entity().downgrade();
            let dialog = cx.new(|cx| SquadDialog::new(me, cwd, data_dir, roles, available, window, cx));
            ws.open_overlay(dialog, window, cx);
        });
    });
    task.detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_lc::roles::builtin_roles;

    fn all() -> HashSet<String> {
        builtin_roles().into_iter().map(|r| r.id).collect()
    }

    #[test]
    fn a_full_squad_says_what_it_costs() {
        let f = squad_form("auth", "brief", &builtin_roles(), &all());
        assert_eq!(f.accept_label, "Open squad of 5");
        assert!(f.can_submit);
        assert!(f.cost.contains("auth-developer"));
        assert!(f.cost.contains("auth-devops"));
    }

    #[test]
    fn a_squad_needs_two_roles_a_name_and_a_brief() {
        let lead: HashSet<String> = ["orchestrator".to_string()].into();
        assert!(!squad_form("auth", "brief", &builtin_roles(), &lead).can_submit);
        assert!(!squad_form("", "brief", &builtin_roles(), &all()).can_submit);
        assert!(!squad_form("auth", " ", &builtin_roles(), &all()).can_submit);
        let bad = squad_form("a b", "brief", &builtin_roles(), &all());
        assert!(!bad.can_submit);
        assert!(!bad.hint.is_empty());
        assert!(squad_form("", "", &builtin_roles(), &all()).cost.contains("task-developer"));
    }

    #[test]
    fn notes_follow_what_a_role_does() {
        let r = builtin_roles();
        let by = |id: &str| r.iter().find(|x| x.id == id).unwrap();
        assert_eq!(role_note(by("orchestrator")), "directs the others");
        assert_eq!(role_note(by("developer")), "own branch");
        assert_eq!(role_note(by("security")), "reads and reports");
    }

    #[test]
    fn picking_the_default_again_forgets_the_choice() {
        let r = builtin_roles().remove(1);
        let mut agents = HashMap::new();
        let other = core_lc::agents::agent_ids().find(|id| *id != role_agent(&r, None)).unwrap();
        choose_agent(&mut agents, &r, other);
        assert_eq!(agents.get(&r.id).map(String::as_str), Some(other));
        choose_agent(&mut agents, &r, role_agent(&r, None));
        assert!(agents.is_empty());
    }

    #[test]
    fn worktrees_pair_with_the_writers_in_order() {
        let roles = builtin_roles();
        let created = vec![PathBuf::from("/w/dev"), PathBuf::from("/w/ops")];
        let m = worktree_for(&roles, &created);
        assert_eq!(m.len(), 2);
        assert_eq!(m.get("developer").map(String::as_str), Some("/w/dev"));
        assert_eq!(m.get("devops").map(String::as_str), Some("/w/ops"));
    }

    #[test]
    fn the_notice_names_the_file_and_has_no_em_dash() {
        let p = PendingOverride { hash: "h".into(), roles: builtin_roles() };
        let t = pending_notice(&p);
        assert!(t.contains(ROLES_OVERRIDE));
        assert!(t.contains("5 roles"));
        assert!(!t.contains('\u{2014}'));
    }
}
