//! A pane's menu (the header's vertical-dots button): rename, splits, maximize,
//! auto-continue, worktrees and the crew rows. Port of v1.0.3's pane.ts
//! `toggleMenu` / `openMenu`, and app.ts's `crewMenu` (which rows apply).
//!
//! Entry point: [`open_pane_menu`], drawn at `position` (the click, in window
//! coordinates). The integrator calls it on `PaneEvent::MenuRequested`; that
//! event carries no position yet, so until it does, pass the pane header's
//! top-right corner (v1.0.3 opened the menu there, 26px down, 4px in).
//!
//! What other modules own goes out as a [`PanelRequest`] (see
//! `palette::set_panel_router`): auto-continue, "Remove This Worktree..." and
//! the crew rows. "Open Worktree..." is done here: ask for a branch, create the
//! worktree off the UI thread, open it beside the pane.

use std::path::PathBuf;

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, Pixels, Point, SharedString,
    Subscription, Task, WeakEntity, Window, div, prelude::*, px,
};
use model::keys::{self, ShortcutAction};
use model::split_tree;
use model::types::{Orientation, PaneNodeCrew};

use crate::components::{self, ButtonKind, MenuItem, ModalParts};
use crate::palette::{CrewAction, PanelRequest, PanelRouter, request_panel};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::toast::Tone;
use crate::workspace::Workspace;

// ---------- which rows ----------

#[derive(Clone, Debug, PartialEq)]
pub enum PaneMenuAction {
    Rename,
    Split { orientation: Orientation, before: bool },
    ToggleMaximize,
    AutoContinue,
    OpenWorktree,
    RemoveWorktree(PathBuf),
    Crew(CrewAction),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub label: String,
    pub shortcut: Option<ShortcutAction>,
    pub separator: bool,
    pub action: PaneMenuAction,
}

fn entry(label: &str, action: PaneMenuAction) -> Entry {
    Entry { label: label.into(), shortcut: None, separator: false, action }
}

/// What the pane is in, git-wise. Unknown until git answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GitFacts {
    pub repo: bool,
    pub worktree: bool,
    /// Inside a linked worktree this is that worktree's own folder.
    pub root: Option<PathBuf>,
}

/// Everything the menu's rows depend on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuState {
    pub maximized: bool,
    pub auto_continue: bool,
    pub git: Option<GitFacts>,
    pub crew: Option<PaneNodeCrew>,
    /// Some pane, in any tab, conducts an orchestra.
    pub any_lead: bool,
}

/// The crew rows. Only what applies to this pane is offered.
pub fn crew_rows(crew: Option<&PaneNodeCrew>, any_lead: bool) -> Vec<(&'static str, CrewAction)> {
    match crew {
        Some(c) if c.lead => vec![
            ("Add Worker\u{2026}", CrewAction::AddWorker),
            ("Agent \u{25b8}", CrewAction::Agent),
            ("Stop Conducting", CrewAction::Unlink),
        ],
        Some(_) => vec![("Agent \u{25b8}", CrewAction::Agent), ("Unlink from Orchestra", CrewAction::Unlink)],
        None => {
            let mut rows = vec![("Conduct from Here", CrewAction::Conduct)];
            // Offered only when there is an orchestra to join: a row that can
            // only lead to "there is nothing to link to" is noise in a menu
            // this short.
            if any_lead {
                rows.push(("Link to Orchestra\u{2026}", CrewAction::Link));
            }
            rows
        }
    }
}

pub fn entries(s: &MenuState) -> Vec<Entry> {
    use PaneMenuAction as M;
    let mut out = vec![
        entry("Rename", M::Rename),
        Entry {
            shortcut: Some(ShortcutAction::SplitRight),
            separator: true,
            ..entry("Split Right", M::Split { orientation: Orientation::Row, before: false })
        },
        Entry { shortcut: Some(ShortcutAction::SplitDown), ..entry("Split Down", M::Split { orientation: Orientation::Column, before: false }) },
        entry("Split Left", M::Split { orientation: Orientation::Row, before: true }),
        entry("Split Up", M::Split { orientation: Orientation::Column, before: true }),
        Entry {
            shortcut: Some(ShortcutAction::PaneMaximize),
            separator: true,
            ..entry(if s.maximized { "Restore Pane" } else { "Maximize Pane" }, M::ToggleMaximize)
        },
        entry(if s.auto_continue { "Auto-continue: On" } else { "Auto-continue: Off" }, M::AutoContinue),
    ];
    // Only offered where it means something. A pane outside a repository has
    // nothing to branch from, and a greyed-out row that is greyed out most of
    // the time is just noise in a menu this short.
    if let Some(g) = s.git.as_ref().filter(|g| g.repo) {
        out.push(Entry { separator: true, ..entry("Open Worktree\u{2026}", M::OpenWorktree) });
        if g.worktree
            && let Some(root) = &g.root
        {
            out.push(entry("Remove This Worktree\u{2026}", M::RemoveWorktree(root.clone())));
        }
    }
    for (i, (label, action)) in crew_rows(s.crew.as_ref(), s.any_lead).into_iter().enumerate() {
        out.push(Entry { separator: i == 0, ..entry(label, M::Crew(action)) });
    }
    out
}

/// Where the menu goes: at the click, pulled back inside the window.
pub fn clamp_menu(pos: (f32, f32), size: (f32, f32), viewport: (f32, f32)) -> (f32, f32) {
    let x = if pos.0 + size.0 > viewport.0 - 8.0 { (viewport.0 - 8.0 - size.0).max(8.0) } else { pos.0 };
    let y = if pos.1 + size.1 > viewport.1 - 8.0 { (viewport.1 - 8.0 - size.1).max(8.0) } else { pos.1 };
    (x, y)
}

const MENU_W: f32 = 220.;
const ROW_H: f32 = 28.;
const SEP_H: f32 = 9.;

fn menu_height(rows: &[Entry]) -> f32 {
    rows.len() as f32 * ROW_H + rows.iter().filter(|e| e.separator).count() as f32 * SEP_H + 10.
}

// ---------- running a row ----------

pub fn run_pane_menu_action(ws: &mut Workspace, pane_id: &str, action: PaneMenuAction, window: &mut Window, cx: &mut Context<Workspace>) {
    match action {
        PaneMenuAction::Rename => {
            if let Some(p) = ws.panes().get(pane_id).cloned() {
                p.update(cx, |p, cx| p.begin_rename(window, cx));
            }
        }
        PaneMenuAction::Split { orientation, before } => ws.split(pane_id, orientation, before, window, cx),
        PaneMenuAction::ToggleMaximize => ws.toggle_maximize(pane_id, window, cx),
        PaneMenuAction::AutoContinue => request_panel(ws, PanelRequest::ToggleAutoContinue { pane_id: pane_id.into() }, window, cx),
        PaneMenuAction::OpenWorktree => open_worktree_prompt(ws, pane_id, window, cx),
        PaneMenuAction::RemoveWorktree(worktree) => {
            request_panel(ws, PanelRequest::RemoveWorktree { pane_id: pane_id.into(), worktree }, window, cx)
        }
        PaneMenuAction::Crew(action) => request_panel(ws, PanelRequest::Crew { pane_id: pane_id.into(), action }, window, cx),
    }
}

// ---------- the menu ----------

pub struct PaneMenu {
    ws: WeakEntity<Workspace>,
    pane_id: String,
    position: Point<Pixels>,
    state: MenuState,
    focus: FocusHandle,
    _git: Option<Task<()>>,
}

impl EventEmitter<gpui::DismissEvent> for PaneMenu {}

impl Focusable for PaneMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Open a pane's menu at `position`.
pub fn open_pane_menu(ws: &mut Workspace, pane_id: &str, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(pane) = ws.panes().get(pane_id).cloned() else { return };
    let cwd = pane.read(cx).cwd.clone();
    let tab_of = ws.store.tab_of_pane(pane_id);
    let maximized = tab_of.is_some_and(|t| ws.maximized.get(&t.id).map(String::as_str) == Some(pane_id));
    let crew = tab_of.and_then(|t| split_tree::pane_nodes(&t.layout).into_iter().find(|n| n.id == pane_id).and_then(|n| n.crew.clone()));
    let any_lead = ws.store.state.tabs.iter().any(|t| split_tree::pane_nodes(&t.layout).iter().any(|n| n.crew.as_ref().is_some_and(|c| c.lead)));
    let auto_continue = cx.try_global::<PanelRouter>().and_then(|r| r.auto_continue_on.clone()).is_some_and(|q| q(pane_id, cx));
    let state = MenuState { maximized, auto_continue, git: None, crew, any_lead };
    let weak = cx.entity().downgrade();
    let pane_id = pane_id.to_string();
    let view = cx.new(|cx| {
        // Whether the pane sits in a repository decides the worktree rows; git
        // can be slow, so the menu opens at once and the rows join it.
        let dir = PathBuf::from(cwd);
        let task = (!dir.as_os_str().is_empty()).then(|| {
            cx.spawn(async move |this, cx| {
                let info = cx.background_executor().spawn(async move { core_lc::git::git_info(&dir) }).await;
                let _ = this.update(cx, |m: &mut PaneMenu, cx| {
                    m.state.git = Some(GitFacts { repo: info.repo, worktree: info.worktree, root: info.root });
                    cx.notify();
                });
            })
        });
        PaneMenu { ws: weak, pane_id, position, state, focus: cx.focus_handle(), _git: task }
    });
    ws.open_overlay(view, window, cx);
}

impl Render for PaneMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = entries(&self.state);
        let vp = window.viewport_size();
        let (x, y) = clamp_menu(
            (f32::from(self.position.x), f32::from(self.position.y)),
            (MENU_W, menu_height(&rows)),
            (f32::from(vp.width), f32::from(vp.height)),
        );
        let items: Vec<MenuItem> = rows
            .into_iter()
            .map(|e| {
                let (ws, pane_id, action) = (self.ws.clone(), self.pane_id.clone(), e.action);
                let mut item = MenuItem::new(e.label, move |window, cx| {
                    let _ = ws.update(cx, |w, cx| {
                        // Closed first, so whatever the row opens (a rename
                        // box, a dialog) keeps the focus.
                        w.close_overlay(window, cx);
                        run_pane_menu_action(w, &pane_id, action.clone(), window, cx);
                    });
                });
                if let Some(a) = e.shortcut {
                    item = item.shortcut(keys::shortcut_label(a, keys::IS_MAC));
                }
                if e.separator {
                    item = item.separator();
                }
                item
            })
            .collect();
        div()
            .absolute()
            .inset_0()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.emit(gpui::DismissEvent);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(gpui::DismissEvent)))
            .on_mouse_down(MouseButton::Right, cx.listener(|_, _, _, cx| cx.emit(gpui::DismissEvent)))
            .child(div().absolute().left(px(x)).top(px(y)).w(px(MENU_W)).child(components::menu("pane-menu", items)))
    }
}

// ---------- "Open Worktree..." ----------

/// Ask for a branch name, create the worktree and open it beside this pane.
///
/// The branch is named exactly what the person types: no `lc/` prefix and no
/// generated name, because a `git branch` listing full of names you did not
/// choose is worse than one extra thing to type.
pub fn open_worktree_prompt(ws: &mut Workspace, pane_id: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(pane) = ws.panes().get(pane_id).cloned() else { return };
    let cwd = pane.read(cx).cwd.clone();
    let weak = cx.entity().downgrade();
    let pane_id = pane_id.to_string();
    let view = cx.new(|cx| WorktreePrompt::new(weak, pane_id, cwd, window, cx));
    ws.open_overlay(view, window, cx);
}

pub struct WorktreePrompt {
    ws: WeakEntity<Workspace>,
    pane_id: String,
    cwd: String,
    input: Entity<TextInput>,
    error: Option<SharedString>,
    _sub: Subscription,
}

impl EventEmitter<gpui::DismissEvent> for WorktreePrompt {}

impl Focusable for WorktreePrompt {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl WorktreePrompt {
    fn new(ws: WeakEntity<Workspace>, pane_id: String, cwd: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("auth-fix", cx));
        let sub = cx.subscribe_in(&input, window, |p, _, e: &InputEvent, window, cx| match e {
            InputEvent::Changed(_) => {
                if p.error.take().is_some() {
                    cx.notify();
                }
            }
            InputEvent::Submit(_) => p.create(window, cx),
            InputEvent::Cancel => cx.emit(gpui::DismissEvent),
        });
        WorktreePrompt { ws, pane_id, cwd, input, error: None, _sub: sub }
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.input.read(cx).text().to_string();
        if let Some(e) = core_lc::git::branch_name_error(&name) {
            self.error = Some(e.into());
            cx.notify();
            return;
        }
        let (cwd, pane_id) = (PathBuf::from(&self.cwd), self.pane_id.clone());
        let _ = self.ws.update(cx, |w, cx| {
            w.close_overlay(window, cx);
            cx.spawn_in(window, async move |this, cx| {
                let result = cx.background_executor().spawn(async move { core_lc::git::add_worktree(&cwd, &name) }).await;
                let _ = this.update_in(cx, |w, window, cx| match result {
                    // No success message: the new pane appears with the branch
                    // on its header, which says more than a toast would.
                    core_lc::git::WorktreeAddResult::Ok { path, .. } => {
                        w.split_into(&pane_id, Orientation::Row, false, &path.to_string_lossy(), window, cx);
                    }
                    core_lc::git::WorktreeAddResult::Err { error, .. } => {
                        w.toast(Tone::Error, "Could not create the worktree", Some(error), cx);
                    }
                });
            })
            .detach();
        });
    }
}

impl Render for WorktreePrompt {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let (cancel_me, create_me) = (me.clone(), me.clone());
        let mut body = div().flex().flex_col().gap(theme::SPACE_2).child(
            div()
                .h(theme::BUTTON_H)
                .px(theme::SPACE_2)
                .flex()
                .items_center()
                .border_1()
                .border_color(if self.error.is_some() { theme::danger() } else { theme::border_strong() })
                .rounded(theme::RADIUS_MD)
                .bg(theme::bg())
                .child(self.input.clone()),
        );
        if let Some(e) = &self.error {
            body = body.child(div().text_size(theme::FS_SM).text_color(theme::danger_text()).child(e.clone()));
        }
        let footer = div()
            .flex()
            .gap(theme::SPACE_2)
            .child(components::button("wt-cancel", "Cancel", ButtonKind::Default).on_click(move |_, _, cx| {
                let _ = cancel_me.update(cx, |_, cx| cx.emit(gpui::DismissEvent));
            }))
            .child(components::button("wt-create", "Create", ButtonKind::Primary).on_click(move |_, window, cx| {
                let _ = create_me.update(cx, |p, cx| p.create(window, cx));
            }));
        let parts = ModalParts {
            title: Some("New worktree, branch name".into()),
            subtitle: None,
            body: body.into_any_element(),
            footer: Some(footer.into_any_element()),
            width: px(420.),
        };
        div().absolute().inset_0().child(components::modal("worktree-prompt", parts, move |_, cx| {
            let _ = me.update(cx, |_, cx| cx.emit(gpui::DismissEvent));
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crew(lead: bool) -> PaneNodeCrew {
        PaneNodeCrew { id: "c1".into(), handle: if lead { "lead".into() } else { "dev".into() }, lead, strip_collapsed: false }
    }

    fn labels(s: &MenuState) -> Vec<String> {
        entries(s).into_iter().map(|e| e.label).collect()
    }

    #[test]
    fn a_plain_pane_outside_git() {
        assert_eq!(
            labels(&MenuState::default()),
            [
                "Rename",
                "Split Right",
                "Split Down",
                "Split Left",
                "Split Up",
                "Maximize Pane",
                "Auto-continue: Off",
                "Conduct from Here"
            ]
        );
    }

    #[test]
    fn worktree_rows_follow_git() {
        let mut s = MenuState { git: Some(GitFacts { repo: true, worktree: false, root: Some("/r".into()) }), ..Default::default() };
        assert!(labels(&s).contains(&"Open Worktree\u{2026}".to_string()));
        assert!(!labels(&s).contains(&"Remove This Worktree\u{2026}".to_string()));
        s.git = Some(GitFacts { repo: true, worktree: true, root: Some("/r/wt".into()) });
        let e = entries(&s);
        let rm = e.iter().find(|e| e.label == "Remove This Worktree\u{2026}").unwrap();
        assert_eq!(rm.action, PaneMenuAction::RemoveWorktree("/r/wt".into()));
        s.git = Some(GitFacts::default());
        assert!(!labels(&s).iter().any(|l| l.contains("Worktree")));
    }

    #[test]
    fn crew_rows_depend_on_the_pane() {
        assert_eq!(crew_rows(Some(&crew(true)), true).iter().map(|r| r.0).collect::<Vec<_>>(), ["Add Worker\u{2026}", "Agent \u{25b8}", "Stop Conducting"]);
        assert_eq!(crew_rows(Some(&crew(false)), true).iter().map(|r| r.1).collect::<Vec<_>>(), [CrewAction::Agent, CrewAction::Unlink]);
        assert_eq!(crew_rows(None, false).len(), 1);
        assert_eq!(crew_rows(None, true)[1].1, CrewAction::Link);
    }

    #[test]
    fn separators_and_shortcuts() {
        let s = MenuState { maximized: true, auto_continue: true, ..Default::default() };
        let e = entries(&s);
        let seps: Vec<&str> = e.iter().filter(|e| e.separator).map(|e| e.label.as_str()).collect();
        assert_eq!(seps, ["Split Right", "Restore Pane", "Conduct from Here"]);
        assert_eq!(e[1].shortcut, Some(ShortcutAction::SplitRight));
        assert_eq!(e[6].label, "Auto-continue: On");
    }

    #[test]
    fn the_menu_stays_in_the_window() {
        assert_eq!(clamp_menu((100., 100.), (220., 300.), (1200., 800.)), (100., 100.));
        assert_eq!(clamp_menu((1100., 700.), (220., 300.), (1200., 800.)), (972., 492.));
    }
}
