//! The command palette: one box that finds anything (a command, an open tab, a
//! saved project) by typing a few letters of its name. Port of v1.0.3's
//! `palette.ts`, plus the command table `main.ts` built in `buildCommands()`.
//!
//! It is the answer to "where is that button": every feature is in the command
//! table, so a feature the toolbar has no room for, or one reached by a gesture
//! nobody remembers, is still one search away.
//!
//! Entry points:
//! - [`toggle_palette`] / [`open_palette`]: `ShortcutAction::CommandPalette`
//!   (Mod+Shift+P) and the tab bar's search pill. Toggle closes an open palette.
//! - [`workspace_commands`]: the command table. The shortcut cheat-sheet reads
//!   it too, so a command and its key are written down once.
//! - [`run_action`]: run one [`PaletteAction`] against the workspace.
//! - [`set_panel_router`]: the integrator routes every [`PanelRequest`] (views
//!   other modules own: setup, usage, settings, about, squad, crew actions...).
//!   Until one is set, a request shows an "not available yet" toast.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, Global, KeyDownEvent, MouseButton, PathPromptOptions,
    ScrollHandle, Subscription, Task, WeakEntity, Window, div, prelude::*, px, relative,
};
use model::commands::{Command, CommandGroup, CommandRegistry};
use model::fuzzy::fuzzy_rank;
use model::keys::{self, ShortcutAction};
use model::store;
use model::types::{LayoutNode, TabState};

use core_lc::types::PaneStatus;

use crate::components;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::toast::Tone;
use crate::workspace::{Workspace, key_event};

// ---------- what a command does ----------

/// What the pane menu's crew rows can ask of a pane's crew. The app decides
/// which apply (see `pane_menu::crew_rows`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrewAction {
    Conduct,
    AddWorker,
    Link,
    Unlink,
    Agent,
}

/// Views and flows other modules own. The palette and the pane menu ask for
/// them; the integrator answers through [`set_panel_router`].
#[derive(Clone, Debug, PartialEq)]
pub enum PanelRequest {
    /// "Setup & tools" (setup.rs).
    Setup,
    /// Usage limits per account (usage_view.rs).
    Usage,
    /// The project shortcuts editor (v1.0.3's `projects-btn`).
    ProjectShortcuts,
    /// The accounts editor (v1.0.3's `accounts-btn`).
    Accounts,
    /// Settings (settings.rs).
    Settings,
    /// About Light Code and what is new (about.rs).
    About,
    /// Ask the updater to check now.
    CheckUpdates,
    /// New orchestra from preset roles (squad_ui.rs).
    Squad,
    /// Toggle auto-continue (the babysitter) for this pane.
    ToggleAutoContinue { pane_id: String },
    /// "Remove This Worktree...": ask, remove the checkout, close the pane.
    RemoveWorktree { pane_id: String, worktree: PathBuf },
    /// One of the pane menu's crew rows.
    Crew { pane_id: String, action: CrewAction },
}

impl PanelRequest {
    /// What the request is called, for the "not available yet" toast.
    pub fn title(&self) -> &'static str {
        match self {
            PanelRequest::Setup => "Setup & tools",
            PanelRequest::Usage => "Usage limits",
            PanelRequest::ProjectShortcuts => "Project shortcuts",
            PanelRequest::Accounts => "Accounts",
            PanelRequest::Settings => "Settings",
            PanelRequest::About => "About",
            PanelRequest::CheckUpdates => "Check for updates",
            PanelRequest::Squad => "Squad",
            PanelRequest::ToggleAutoContinue { .. } => "Auto-continue",
            PanelRequest::RemoveWorktree { .. } => "Remove worktree",
            PanelRequest::Crew { .. } => "Orchestra",
        }
    }
}

/// What picking a palette row does.
#[derive(Clone, Debug, PartialEq)]
pub enum PaletteAction {
    /// Exactly what the key does: the palette is another way in, never another
    /// implementation.
    Shortcut(ShortcutAction),
    /// Open several terminal tabs; only the last one is shown.
    NewTabs(usize),
    RenameActiveTab,
    /// Pick a folder, open a tab there.
    OpenProjectFolder,
    /// A saved project shortcut.
    OpenProject { path: String, name: String },
    ActivateTab(String),
    Panel(PanelRequest),
}

/// What a command's `when` reads and its `run` writes. Commands are data: `run`
/// only names the action, and [`run_action`] performs it, so the table can be
/// tested without a window.
#[derive(Clone, Debug, Default)]
pub struct CommandCtx {
    pub focused_pane: Option<String>,
    pub active_tab: Option<String>,
    /// Set by a command's `run`.
    pub out: Option<PaletteAction>,
}

impl CommandCtx {
    pub fn of(ws: &Workspace) -> Self {
        CommandCtx {
            focused_pane: ws.focused_pane().map(str::to_string),
            active_tab: ws.store.state.active_tab_id.clone(),
            out: None,
        }
    }
}

/// The action a command would run in this context.
pub fn command_action(c: &Command<CommandCtx>, ctx: &CommandCtx) -> Option<PaletteAction> {
    let mut probe = CommandCtx { out: None, ..ctx.clone() };
    (c.run)(&mut probe);
    probe.out
}

fn cmd(id: &str, title: &str, group: CommandGroup, action: PaletteAction) -> Command<CommandCtx> {
    Command::new(id, title, group, move |c: &mut CommandCtx| c.out = Some(action.clone()))
}

fn key_cmd(id: &str, title: &str, group: CommandGroup, a: ShortcutAction) -> Command<CommandCtx> {
    cmd(id, title, group, PaletteAction::Shortcut(a)).shortcut(a)
}

fn panel(id: &str, title: &str, group: CommandGroup, r: PanelRequest) -> Command<CommandCtx> {
    cmd(id, title, group, PaletteAction::Panel(r))
}

fn has_pane(c: &CommandCtx) -> bool {
    c.focused_pane.is_some()
}

/// Every action, by name, for the command palette and the shortcut cheat-sheet.
/// Each one calls exactly what its button or key already calls: the palette is
/// another way in, never another implementation.
pub fn workspace_commands() -> Vec<Command<CommandCtx>> {
    use CommandGroup as G;
    use PaletteAction as P;
    use ShortcutAction as A;
    vec![
        // General
        key_cmd("palette", "Command palette", G::General, A::CommandPalette).icon("search"),
        key_cmd("shortcuts", "Keyboard shortcuts", G::General, A::ShortcutHelp)
            .icon("keyboard")
            .keywords("help keys cheat sheet"),
        panel("setup", "Setup & tools: install Claude, Codex, Antigravity CLI", G::General, PanelRequest::Setup)
            .icon("sparkle")
            .keywords("install agent cli check codex agy antigravity claude help guide"),
        panel("usage", "Usage limits per account (session and week)", G::General, PanelRequest::Usage)
            .icon("usage")
            .keywords("usage limits plan weekly session reset percent account"),
        panel("projects", "Project shortcuts", G::General, PanelRequest::ProjectShortcuts)
            .icon("projects")
            .keywords("folders paths profile"),
        panel("accounts", "Accounts: Claude, Codex, Antigravity", G::General, PanelRequest::Accounts)
            .icon("accounts")
            .keywords("config dir login profile codex agy antigravity claude"),
        panel("settings", "Settings", G::General, PanelRequest::Settings)
            .icon("settings")
            .keywords("preferences options font size install wsl docker"),
        cmd("open-project", "Open project folder", G::General, P::OpenProjectFolder)
            .icon("folder")
            .keywords("new tab pick folder"),
        panel("about", "About Light Code and what is new", G::General, PanelRequest::About)
            .icon("info")
            .keywords("version changelog release notes"),
        panel("updates", "Check for updates", G::General, PanelRequest::CheckUpdates).icon("sparkle").keywords("upgrade version"),
        // Tabs & panes
        key_cmd("new-tab", "New terminal tab", G::TabsAndPanes, A::NewTab).icon("plus"),
        cmd("new-tabs-3", "Open 3 tabs", G::TabsAndPanes, P::NewTabs(3)).icon("plus").keywords("several many bulk"),
        cmd("new-tabs-5", "Open 5 tabs", G::TabsAndPanes, P::NewTabs(5)).icon("plus").keywords("several many bulk"),
        cmd("rename-tab", "Rename tab", G::TabsAndPanes, P::RenameActiveTab)
            .icon("rename")
            .when(|c: &CommandCtx| c.active_tab.is_some()),
        key_cmd("split-right", "Split right", G::TabsAndPanes, A::SplitRight).icon("splitRight").when(has_pane),
        key_cmd("split-down", "Split down", G::TabsAndPanes, A::SplitDown).icon("splitDown").when(has_pane),
        key_cmd("maximize", "Maximize or restore pane", G::TabsAndPanes, A::PaneMaximize)
            .icon("maximize")
            .keywords("zoom fullscreen")
            .when(has_pane),
        key_cmd("close-pane", "Close pane", G::TabsAndPanes, A::ClosePane).icon("close").when(has_pane),
        Command::new("auto-continue", "Toggle auto-continue for this pane", G::TabsAndPanes, |c: &mut CommandCtx| {
            c.out = c.focused_pane.clone().map(|pane_id| P::Panel(PanelRequest::ToggleAutoContinue { pane_id }));
        })
        .icon("repeat")
        .keywords("babysitter continue keep going")
        .when(has_pane),
        // Navigate
        key_cmd("pane-next", "Next pane", G::Navigate, A::PaneNext),
        key_cmd("pane-prev", "Previous pane", G::Navigate, A::PanePrev),
        key_cmd("pane-left", "Focus pane on the left", G::Navigate, A::PaneLeft),
        key_cmd("pane-right", "Focus pane on the right", G::Navigate, A::PaneRight),
        key_cmd("pane-up", "Focus pane above", G::Navigate, A::PaneUp),
        key_cmd("pane-down", "Focus pane below", G::Navigate, A::PaneDown),
        key_cmd("attention", "Jump to the pane that needs you", G::Navigate, A::PaneAttention).keywords("waiting approval attention"),
        // Agents
        key_cmd("fan-out", "Fan-out: one task, several agents", G::Agents, A::FanOut)
            .icon("fanOut")
            .keywords("worktrees parallel branches"),
        panel("squad", "New orchestra from preset roles (Squad)", G::Agents, PanelRequest::Squad)
            .icon("squad")
            .keywords("squad roles developer reviewer security devops"),
        key_cmd("orchestra", "Orchestra panel", G::Agents, A::OrchPanel).icon("orchestra").keywords("lead workers crew conduct"),
        key_cmd("approve", "Approve the waiting worker", G::Agents, A::CrewApprove).icon("check").keywords("yes permission prompt"),
        // Panels
        key_cmd("worktrees", "Worktrees panel", G::Panels, A::GitTree).icon("worktrees").keywords("git tree branches"),
        key_cmd("mission", "Mission Control", G::Panels, A::MissionControl)
            .icon("mission")
            .keywords("all sessions broadcast overview"),
        // Layout
        key_cmd("layout", "Choose pane layout", G::Layout, A::LayoutPicker).icon("layout").keywords("grid split arrange"),
        // View
        key_cmd("font-larger", "Larger text", G::View, A::FontLarger).keywords("zoom in font size"),
        key_cmd("font-smaller", "Smaller text", G::View, A::FontSmaller).keywords("zoom out font size"),
        key_cmd("font-reset", "Reset text size", G::View, A::FontReset).keywords("zoom font size default"),
    ]
}

/// The table in a registry, which refuses duplicate ids.
pub fn command_registry() -> CommandRegistry<CommandCtx> {
    let mut reg = CommandRegistry::new();
    // The table is static and a test checks it; an error here is a typo.
    let _ = reg.register(workspace_commands());
    reg
}

// ---------- routing what other modules own ----------

pub type PanelRoute = Rc<dyn Fn(&mut Workspace, PanelRequest, &mut Window, &mut Context<Workspace>)>;
pub type AutoContinueQuery = Rc<dyn Fn(&str, &App) -> bool>;

/// How [`PanelRequest`]s reach the views that answer them. Set once by the
/// integrator with [`set_panel_router`].
#[derive(Clone)]
pub struct PanelRouter {
    pub route: PanelRoute,
    /// Whether auto-continue is on for a pane, for the pane menu's label.
    pub auto_continue_on: Option<AutoContinueQuery>,
}

impl Global for PanelRouter {}

pub fn set_panel_router(cx: &mut App, router: PanelRouter) {
    cx.set_global(router);
}

/// Hand a request to whoever answers it. Nobody yet: say so rather than
/// silently doing nothing.
pub fn request_panel(ws: &mut Workspace, req: PanelRequest, window: &mut Window, cx: &mut Context<Workspace>) {
    match cx.try_global::<PanelRouter>().map(|r| r.route.clone()) {
        Some(route) => route(ws, req, window, cx),
        None => {
            ws.toast(Tone::Info, format!("{} is not available yet", req.title()), None, cx);
        }
    }
}

/// Perform one palette action against the workspace.
pub fn run_action(ws: &mut Workspace, action: PaletteAction, window: &mut Window, cx: &mut Context<Workspace>) {
    match action {
        PaletteAction::Shortcut(a) => {
            ws.run_shortcut(a, window, cx);
        }
        PaletteAction::NewTabs(n) => open_tabs(ws, n, window, cx),
        PaletteAction::RenameActiveTab => {
            if let Some(id) = ws.store.state.active_tab_id.clone() {
                ws.begin_tab_rename(&id, window, cx);
            }
        }
        PaletteAction::OpenProjectFolder => open_project_folder(window, cx),
        PaletteAction::OpenProject { path, name } => {
            let tab = TabState { id: store::new_id("t"), name, project_path: path, layout: LayoutNode::pane(store::new_id("p")) };
            ws.open_tab(tab, window, cx);
        }
        PaletteAction::ActivateTab(id) => ws.activate_tab(&id, window, cx),
        PaletteAction::Panel(req) => request_panel(ws, req, window, cx),
    }
}

/// Open several tabs at once instead of clicking N times.
///
/// Only the last tab activates: activating each in turn would lay out and
/// focus N-1 tabs nobody ever sees. The others still start their shells now.
fn open_tabs(ws: &mut Workspace, count: usize, window: &mut Window, cx: &mut Context<Workspace>) {
    if count == 0 {
        return;
    }
    for _ in 1..count {
        let path = ws.default_cwd.clone();
        let tab = TabState { id: store::new_id("t"), name: "Terminal".into(), project_path: path, layout: LayoutNode::pane(store::new_id("p")) };
        let id = tab.id.clone();
        ws.store.state.tabs.push(tab);
        ws.deferred.push(id.clone());
        ws.materialize_tab(&id, window, cx);
    }
    ws.new_tab(None, window, cx);
}

/// The explicit "open project" flow: pick a folder first.
fn open_project_folder(window: &mut Window, cx: &mut Context<Workspace>) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(paths))) = rx.await else { return };
        let Some(folder) = paths.into_iter().next() else { return };
        let _ = this.update_in(cx, |w, window, cx| w.new_tab(Some(folder.to_string_lossy().into_owned()), window, cx));
    })
    .detach();
}

// ---------- the palette's rows ----------

const RECENT_FILE: &str = "palette-recent.json";
const RECENT_MAX: usize = 5;

/// One palette row.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub key: String,
    pub title: String,
    pub hint: Option<String>,
    pub keywords: String,
    pub icon: &'static str,
    pub shortcut: Option<String>,
    pub action: PaletteAction,
}

/// The available commands as rows. Not "Command palette" itself: inside the
/// palette it is just noise.
pub fn command_items(ctx: &CommandCtx, mac: bool) -> Vec<Item> {
    let reg = command_registry();
    reg.available(ctx)
        .into_iter()
        .filter(|c| c.id != "palette")
        .filter_map(|c| {
            let action = command_action(c, ctx)?;
            Some(Item {
                key: format!("cmd:{}", c.id),
                title: c.title.clone(),
                hint: Some(c.group.label().to_string()),
                keywords: format!("{} {}", c.group.label(), c.keywords.as_deref().unwrap_or("")),
                icon: c.icon.unwrap_or("command"),
                shortcut: c.shortcut.map(|a| keys::shortcut_label(a, mac)),
                action,
            })
        })
        .collect()
}

pub fn tab_hint(status: PaneStatus) -> &'static str {
    match status {
        PaneStatus::WaitingApproval => "needs approval",
        PaneStatus::WaitingInput => "waiting",
        _ => "tab",
    }
}

/// Every tab but the one on screen, as "Go to" rows.
pub fn tab_items(ws: &Workspace) -> Vec<Item> {
    let active = ws.store.state.active_tab_id.as_deref();
    ws.store
        .state
        .tabs
        .iter()
        .filter(|t| Some(t.id.as_str()) != active)
        .map(|t| Item {
            key: format!("tab:{}", t.id),
            title: format!("Go to {}", t.name),
            hint: Some(tab_hint(ws.store.tab_status(t)).to_string()),
            keywords: format!("tab switch {}", t.project_path),
            icon: "terminal",
            shortcut: None,
            action: PaletteAction::ActivateTab(t.id.clone()),
        })
        .collect()
}

/// The saved project shortcuts as "Open" rows.
pub fn project_items(paths: &[core_lc::shortcuts::PathShortcut]) -> Vec<Item> {
    paths
        .iter()
        .filter(|p| !p.name.is_empty() && !p.path.is_empty())
        .map(|p| Item {
            key: format!("proj:{}", p.path),
            title: format!("Open {}", p.name),
            hint: Some("project".into()),
            keywords: format!("project folder {} {}", p.path, p.category.as_deref().unwrap_or("")),
            icon: "folder",
            shortcut: None,
            action: PaletteAction::OpenProject { path: p.path.clone(), name: p.name.clone() },
        })
        .collect()
}

/// What the list shows. With no query: the recent picks first, then every
/// command. With one: everything (commands, tabs, projects) ranked by match.
pub fn shown_items(query: &str, commands: &[Item], tabs: &[Item], projects: &[Item], recent: &[String]) -> Vec<Item> {
    let pool: Vec<Item> = commands.iter().chain(tabs).chain(projects).cloned().collect();
    if query.trim().is_empty() {
        let mut out: Vec<Item> = recent.iter().filter_map(|k| pool.iter().find(|i| &i.key == k).cloned()).collect();
        out.extend(commands.iter().filter(|i| !recent.contains(&i.key)).cloned());
        return out;
    }
    fuzzy_rank(query, &pool, |i: &Item| vec![i.title.clone(), i.keywords.clone()]).into_iter().cloned().collect()
}

/// The recent list after picking `key`: it moves to the front, at most five.
pub fn push_recent(recent: &[String], key: &str) -> Vec<String> {
    std::iter::once(key.to_string()).chain(recent.iter().filter(|k| *k != key).cloned()).take(RECENT_MAX).collect()
}

/// Read leniently: a missing or damaged file is no recents, never an error.
pub fn parse_recent(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<serde_json::Value>>(raw)
        .map(|v| v.into_iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn read_recent(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join(RECENT_FILE)).map(|s| parse_recent(&s)).unwrap_or_default()
}

/// The icon slot's glyph for an icon name from the command table.
pub fn icon_glyph(name: &str) -> &'static str {
    match name {
        "search" => "\u{2315}",
        "keyboard" => "\u{2328}",
        "sparkle" => "\u{2726}",
        "usage" => "\u{25d4}",
        "projects" | "folder" => "\u{25b8}",
        "accounts" => "\u{25c9}",
        "settings" => "\u{2699}",
        "info" => "i",
        "plus" => "+",
        "rename" => "\u{270e}",
        "splitRight" => "\u{25eb}",
        "splitDown" => "\u{229f}",
        "maximize" => "\u{25a2}",
        "close" => "\u{00d7}",
        "repeat" => "\u{21bb}",
        "fanOut" => "\u{2442}",
        "squad" | "orchestra" => "\u{266a}",
        "check" => "\u{2713}",
        "worktrees" => "\u{2387}",
        "mission" => "\u{25a6}",
        "layout" => "\u{25a4}",
        "terminal" => ">",
        _ => "\u{203a}",
    }
}

// ---------- the view ----------

pub struct Palette {
    ws: WeakEntity<Workspace>,
    input: Entity<TextInput>,
    data_dir: PathBuf,
    commands: Vec<Item>,
    tabs: Vec<Item>,
    projects: Vec<Item>,
    recent: Vec<String>,
    shown: Vec<Item>,
    active: usize,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
    _load: Option<Task<()>>,
}

impl EventEmitter<gpui::DismissEvent> for Palette {}

/// Mod+Shift+P and the search pill: open the palette, or close it if open.
pub fn toggle_palette(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if ws.overlay.as_ref().is_some_and(|o| o.clone().downcast::<Palette>().is_ok()) {
        ws.close_overlay(window, cx);
        return;
    }
    open_palette(ws, window, cx);
}

pub fn open_palette(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let ctx = CommandCtx::of(ws);
    let commands = command_items(&ctx, keys::IS_MAC);
    let tabs = tab_items(ws);
    let data_dir = ws.data_dir.clone();
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| Palette::new(weak, data_dir, commands, tabs, window, cx));
    ws.open_overlay(view, window, cx);
}

impl Palette {
    fn new(
        ws: WeakEntity<Workspace>,
        data_dir: PathBuf,
        commands: Vec<Item>,
        tabs: Vec<Item>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new("Search commands, tabs and projects\u{2026}", cx));
        let sub = cx.subscribe_in(&input, window, |p, _, e: &InputEvent, window, cx| match e {
            InputEvent::Changed(_) => {
                p.active = 0;
                p.refilter(cx);
            }
            InputEvent::Submit(_) => p.run_active(window, cx),
            InputEvent::Cancel => cx.emit(gpui::DismissEvent),
        });
        // Saved projects and the recent picks come from disk; add them when
        // they arrive, the palette is usable before.
        let dir = data_dir.clone();
        let load = cx.spawn(async move |this, cx| {
            let (cfg, recent) = cx
                .background_executor()
                .spawn(async move { (core_lc::shortcuts::load_shortcuts(&dir), read_recent(&dir)) })
                .await;
            let _ = this.update(cx, |p, cx| {
                p.projects = project_items(&cfg.paths);
                p.recent = recent;
                p.refilter(cx);
            });
        });
        let mut p = Palette {
            ws,
            input,
            data_dir,
            commands,
            tabs,
            projects: Vec::new(),
            recent: Vec::new(),
            shown: Vec::new(),
            active: 0,
            scroll: ScrollHandle::new(),
            _subs: vec![sub],
            _load: Some(load),
        };
        p.shown = shown_items("", &p.commands, &p.tabs, &p.projects, &p.recent);
        p
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let q = self.input.read(cx).text().to_string();
        self.shown = shown_items(&q, &self.commands, &self.tabs, &self.projects, &self.recent);
        self.active = self.active.min(self.shown.len().saturating_sub(1));
        cx.notify();
    }

    fn move_active(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.shown.is_empty() {
            return;
        }
        let last = self.shown.len() as isize - 1;
        self.active = (self.active as isize + delta).clamp(0, last) as usize;
        self.scroll.scroll_to_item(self.active);
        cx.notify();
    }

    fn run_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(self.active, window, cx);
    }

    fn run(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.shown.get(index).cloned() else { return };
        self.recent = push_recent(&self.recent, &item.key);
        let (dir, list) = (self.data_dir.clone(), self.recent.clone());
        cx.background_executor()
            .spawn(async move {
                // The palette works without recents: a failed write is ignored.
                if let Ok(json) = serde_json::to_string(&list) {
                    let _ = std::fs::write(dir.join(RECENT_FILE), json);
                }
            })
            .detach();
        // Close first, then run: whatever the action opens gets the focus
        // rather than losing it to the pane the close hands it back to.
        let _ = self.ws.update(cx, |w, cx| {
            w.close_overlay(window, cx);
            run_action(w, item.action, window, cx);
        });
    }

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e.keystroke.key.as_str() {
            "down" => self.move_active(1, cx),
            "up" => self.move_active(-1, cx),
            "escape" => cx.emit(gpui::DismissEvent),
            "enter" => self.run_active(window, cx),
            _ => {
                // The palette's own key closes it again.
                if let Some(k) = key_event(&e.keystroke)
                    && keys::match_shortcut(&k, keys::IS_MAC) == Some(ShortcutAction::CommandPalette)
                {
                    cx.emit(gpui::DismissEvent);
                }
                return;
            }
        }
        cx.stop_propagation();
    }

    fn render_row(&self, i: usize, item: &Item, cx: &mut Context<Self>) -> gpui::AnyElement {
        let active = i == self.active;
        let mut row = div()
            .id(("palette-row", i))
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::SPACE_3)
            .h(px(36.))
            .px(theme::SPACE_3)
            .rounded(theme::RADIUS_MD)
            .text_color(theme::fg())
            .cursor_pointer()
            .when(active, |d| d.bg(theme::bg_active()))
            .child(
                div()
                    .flex_none()
                    .w(px(16.))
                    .flex()
                    .justify_center()
                    .text_color(if active { theme::accent_hover() } else { theme::fg_muted() })
                    .child(icon_glyph(item.icon)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(item.title.clone()),
            );
        if let Some(h) = &item.hint {
            row = row.child(div().flex_none().whitespace_nowrap().text_size(theme::FS_SM).text_color(theme::fg_subtle()).child(h.clone()));
        }
        if let Some(k) = &item.shortcut {
            row = row.child(components::kbd(k.clone()));
        }
        row.on_mouse_move(cx.listener(move |p, _, _, cx| {
            if p.active != i {
                p.active = i;
                cx.notify();
            }
        }))
        .on_click(cx.listener(move |p, _, window, cx| p.run(i, window, cx)))
        .into_any_element()
    }
}

impl Focusable for Palette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let max_list = f32::from(window.viewport_size().height * 0.55).min(420.);
        let mut list = div()
            .id("palette-list")
            .flex()
            .flex_col()
            .max_h(px(max_list))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(theme::SPACE_1);
        if self.shown.is_empty() {
            list = list.child(div().p(theme::SPACE_5).flex().justify_center().text_color(theme::fg_muted()).child("Nothing matches."));
        } else {
            let rows: Vec<gpui::AnyElement> = self.shown.clone().iter().enumerate().map(|(i, item)| self.render_row(i, item, cx)).collect();
            list = list.children(rows);
        }
        let field = div()
            .flex()
            .items_center()
            .gap(theme::SPACE_2)
            .h(px(48.))
            .px(theme::SPACE_4)
            .border_b_1()
            .border_color(theme::border())
            .text_color(theme::fg_muted())
            .child(div().flex_none().text_size(px(16.)).child(icon_glyph("search")))
            .child(div().flex_1().min_w_0().child(self.input.clone()));
        let foot = div()
            .py(px(6.))
            .px(theme::SPACE_4)
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::bg())
            .text_color(theme::fg_subtle())
            .text_size(theme::FS_XS)
            .child("\u{2191}\u{2193} to move \u{00b7} Enter to run \u{00b7} Esc to close");
        let card = div()
            .id("palette")
            .flex()
            .flex_col()
            .w(px(600.))
            .max_w(window.viewport_size().width - px(32.))
            .bg(theme::bg_panel())
            .border_1()
            .border_color(theme::border_strong())
            .rounded(theme::RADIUS_LG)
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(field)
            .child(list)
            .child(foot);
        div()
            .id("palette-overlay")
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(relative(0.12))
            .bg(theme::backdrop())
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(gpui::DismissEvent)))
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn ctx(pane: bool) -> CommandCtx {
        CommandCtx { focused_pane: pane.then(|| "p1".into()), active_tab: Some("t1".into()), out: None }
    }

    #[test]
    fn the_table_has_unique_ids() {
        let mut reg = CommandRegistry::new();
        assert!(reg.register(workspace_commands()).is_ok());
    }

    #[test]
    fn every_shortcut_has_a_command() {
        let with_keys: HashSet<ShortcutAction> = workspace_commands().iter().filter_map(|c| c.shortcut).collect();
        for (a, _) in keys::SHORTCUT_KEYS {
            assert!(with_keys.contains(&a), "{a:?} has no command");
        }
    }

    #[test]
    fn a_keyed_command_runs_its_own_key() {
        for c in workspace_commands() {
            if let Some(a) = c.shortcut {
                assert_eq!(command_action(&c, &ctx(true)), Some(PaletteAction::Shortcut(a)), "{}", c.id);
            }
        }
    }

    #[test]
    fn pane_commands_need_a_pane_and_the_palette_hides_itself() {
        let without: Vec<String> = command_items(&ctx(false), false).into_iter().map(|i| i.key).collect();
        assert!(!without.contains(&"cmd:split-right".to_string()));
        assert!(!without.contains(&"cmd:auto-continue".to_string()));
        assert!(!without.contains(&"cmd:palette".to_string()));
        let with: Vec<Item> = command_items(&ctx(true), false);
        let auto = with.iter().find(|i| i.key == "cmd:auto-continue").unwrap();
        assert_eq!(auto.action, PaletteAction::Panel(PanelRequest::ToggleAutoContinue { pane_id: "p1".into() }));
        let split = with.iter().find(|i| i.key == "cmd:split-right").unwrap();
        assert_eq!(split.shortcut.as_deref(), Some("Ctrl+Shift+E"));
        assert_eq!(split.hint.as_deref(), Some("Tabs & panes"));
    }

    fn item(key: &str, title: &str) -> Item {
        Item { key: key.into(), title: title.into(), hint: None, keywords: String::new(), icon: "command", shortcut: None, action: PaletteAction::NewTabs(1) }
    }

    #[test]
    fn empty_query_puts_recents_first_then_the_commands() {
        let cmds = vec![item("cmd:a", "Alpha"), item("cmd:b", "Beta"), item("cmd:c", "Gamma")];
        let tabs = vec![item("tab:1", "Go to Web")];
        let recent = vec!["tab:1".to_string(), "cmd:c".to_string(), "gone".to_string()];
        let keys: Vec<String> = shown_items(" ", &cmds, &tabs, &[], &recent).into_iter().map(|i| i.key).collect();
        assert_eq!(keys, ["tab:1", "cmd:c", "cmd:a", "cmd:b"]);
    }

    #[test]
    fn a_query_searches_tabs_and_projects_too() {
        let cmds = vec![item("cmd:a", "Split right")];
        let projects = vec![item("proj:x", "Open webshop")];
        let keys: Vec<String> = shown_items("websh", &cmds, &[], &projects, &[]).into_iter().map(|i| i.key).collect();
        assert_eq!(keys, ["proj:x"]);
        assert!(shown_items("zzzz", &cmds, &[], &projects, &[]).is_empty());
    }

    #[test]
    fn recents_move_to_the_front_and_stop_at_five() {
        let r: Vec<String> = ["a", "b", "c", "d", "e"].iter().map(|s| s.to_string()).collect();
        assert_eq!(push_recent(&r, "c"), ["c", "a", "b", "d", "e"]);
        assert_eq!(push_recent(&r, "f"), ["f", "a", "b", "c", "d"]);
    }

    #[test]
    fn a_damaged_recent_file_is_no_recents() {
        assert_eq!(parse_recent(r#"["cmd:a", 3, "tab:x"]"#), ["cmd:a", "tab:x"]);
        assert!(parse_recent("{not json").is_empty());
        assert!(parse_recent(r#"{"a":1}"#).is_empty());
    }

    #[test]
    fn projects_without_a_name_or_path_are_left_out() {
        use core_lc::shortcuts::PathShortcut;
        let paths = vec![
            PathShortcut { name: "web".into(), path: "C:/web".into(), category: Some("work".into()) },
            PathShortcut { name: String::new(), path: "C:/x".into(), category: None },
        ];
        let items = project_items(&paths);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Open web");
        assert_eq!(items[0].keywords, "project folder C:/web work");
    }

    #[test]
    fn tab_hints() {
        assert_eq!(tab_hint(PaneStatus::WaitingApproval), "needs approval");
        assert_eq!(tab_hint(PaneStatus::WaitingInput), "waiting");
        assert_eq!(tab_hint(PaneStatus::Working), "tab");
    }
}
