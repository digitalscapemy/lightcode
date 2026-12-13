//! Where every way in meets the view it opens: shortcuts, the tab bar's
//! toolbar, the palette's panel requests and the hooks the views leave open.
//! One table, so a button and its shortcut can never drift apart.

use std::rc::Rc;

use gpui::{App, Context, Window};
use model::keys::ShortcutAction;

use crate::palette::{self, CrewAction as MenuCrew, PanelRequest, PanelRouter};
use crate::workspace::Workspace;
use crate::{
    about, fan_out_ui, git_tree, layout_picker, mission_control, orch_panel, settings, setup, shortcut_help, squad_ui,
    usage_view, welcome,
};

/// The shortcuts the workspace hands on (everything that opens a view).
pub fn route_shortcut(ws: &mut Workspace, action: ShortcutAction, window: &mut Window, cx: &mut Context<Workspace>) -> bool {
    use ShortcutAction as A;
    match action {
        A::CommandPalette => palette::toggle_palette(ws, window, cx),
        A::ShortcutHelp => shortcut_help::open_shortcut_help(ws, window, cx),
        A::LayoutPicker => layout_picker::toggle_layout_picker(ws, None, window, cx),
        A::FanOut => fan_out_ui::open_fan_out(ws, window, cx),
        A::OrchPanel => orch_panel::toggle_orch_panel(ws, window, cx),
        A::CrewApprove => ws.approve_focused_crew(window, cx),
        A::GitTree => git_tree::toggle_git_panel(ws, window, cx),
        A::MissionControl => mission_control::open_mission_control(ws, window, cx),
        _ => return false,
    }
    true
}

/// A toolbar button: what it shows and what it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Layout,
    FanOut,
    Squad,
    Orchestra,
    Worktrees,
    Mission,
    Projects,
    Accounts,
    Usage,
    Settings,
}

impl Tool {
    /// v1.0.3's groups, in order, separated by a thin line.
    pub const GROUPS: &'static [&'static [Tool]] = &[
        &[Tool::Layout],
        &[Tool::FanOut, Tool::Squad, Tool::Orchestra],
        &[Tool::Worktrees, Tool::Mission],
        &[Tool::Projects, Tool::Accounts, Tool::Usage, Tool::Settings],
    ];

    pub fn icon(self) -> &'static str {
        palette::icon_glyph(match self {
            Tool::Layout => "layout",
            Tool::FanOut => "fanOut",
            Tool::Squad => "squad",
            Tool::Orchestra => "orchestra",
            Tool::Worktrees => "worktrees",
            Tool::Mission => "mission",
            Tool::Projects => "projects",
            Tool::Accounts => "accounts",
            Tool::Usage => "usage",
            Tool::Settings => "settings",
        })
    }

    /// Only the agent features carry a word beside the icon, as in v1.0.3.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Tool::FanOut => Some("Fan-out"),
            Tool::Squad => Some("Squad"),
            Tool::Orchestra => Some("Orchestra"),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Tool::Layout => "layout-btn",
            Tool::FanOut => "fanout-btn",
            Tool::Squad => "squad-btn",
            Tool::Orchestra => "orch-btn",
            Tool::Worktrees => "git-btn",
            Tool::Mission => "mission-btn",
            Tool::Projects => "projects-btn",
            Tool::Accounts => "accounts-btn",
            Tool::Usage => "usage-btn",
            Tool::Settings => "settings-btn",
        }
    }

    /// Pressed while its panel is open.
    pub fn is_on(self, ws: &Workspace) -> bool {
        match self {
            Tool::Orchestra => ws.store.state.orch_panel_open,
            Tool::Worktrees => ws.store.state.git_panel_open,
            _ => false,
        }
    }

    pub fn run(self, ws: &mut Workspace, anchor: Option<gpui::Point<gpui::Pixels>>, window: &mut Window, cx: &mut Context<Workspace>) {
        match self {
            Tool::Layout => layout_picker::toggle_layout_picker(ws, anchor, window, cx),
            Tool::FanOut => fan_out_ui::open_fan_out(ws, window, cx),
            Tool::Squad => squad_ui::open_squad(ws, window, cx),
            Tool::Orchestra => orch_panel::toggle_orch_panel(ws, window, cx),
            Tool::Worktrees => git_tree::toggle_git_panel(ws, window, cx),
            Tool::Mission => mission_control::open_mission_control(ws, window, cx),
            Tool::Projects => settings::open_projects(ws, window, cx),
            Tool::Accounts => settings::open_accounts(ws, window, cx),
            Tool::Usage => usage_view::open_usage(ws, window, cx),
            Tool::Settings => settings::open_settings(ws, window, cx),
        }
    }
}

fn route_panel(ws: &mut Workspace, req: PanelRequest, window: &mut Window, cx: &mut Context<Workspace>) {
    match req {
        PanelRequest::Setup => setup::open_setup(ws, window, cx),
        PanelRequest::Usage => usage_view::open_usage(ws, window, cx),
        PanelRequest::ProjectShortcuts => settings::open_projects(ws, window, cx),
        PanelRequest::Accounts => settings::open_accounts(ws, window, cx),
        PanelRequest::Settings => settings::open_settings(ws, window, cx),
        PanelRequest::About | PanelRequest::CheckUpdates => about::open_about(ws, window, cx),
        PanelRequest::Squad => squad_ui::open_squad(ws, window, cx),
        PanelRequest::ToggleAutoContinue { pane_id } => ws.toggle_babysitter(&pane_id, cx),
        PanelRequest::RemoveWorktree { pane_id, .. } => git_tree::remove_pane_worktree(ws, &pane_id, window, cx),
        PanelRequest::Crew { pane_id, action } => {
            let a = match action {
                MenuCrew::Conduct => orch_panel::CrewAction::Conduct,
                MenuCrew::AddWorker => orch_panel::CrewAction::AddWorker,
                MenuCrew::Link => orch_panel::CrewAction::Link,
                MenuCrew::Unlink => orch_panel::CrewAction::Unlink,
                MenuCrew::Agent => orch_panel::CrewAction::Agent,
            };
            ws.crew_action(&pane_id, a, window, cx);
        }
    }
}

/// Once, at start-up: answer every hook the views leave open.
pub fn install(cx: &mut App, lc: Option<settings::SettingsHooks>) {
    palette::set_panel_router(
        cx,
        PanelRouter {
            route: Rc::new(route_panel),
            auto_continue_on: Some(Rc::new(|pane: &str, cx: &App| crate::babysitter_ui::is_on(pane, cx))),
        },
    );
    welcome::set_welcome_hooks(
        welcome::WelcomeHooks {
            open_setup: Some(Rc::new(setup::open_setup)),
            manage_projects: Some(Rc::new(settings::open_projects)),
        },
        cx,
    );
    let mut hooks = lc.unwrap_or(settings::SettingsHooks {
        lc_is_enabled: None,
        lc_set_enabled: None,
        open_usage: None,
        open_whats_new: None,
        check_updates: None,
    });
    hooks.open_usage = Some(Rc::new(usage_view::open_usage));
    hooks.open_whats_new = Some(Rc::new(about::open_about));
    cx.set_global(hooks);
}

/// After the workspace is built: panels that were open come back.
pub fn restore_panels(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    git_tree::restore_git_panel(ws, window, cx);
    orch_panel::restore_orch_panel(ws, window, cx);
    // The empty Orchestra panel's "Start an orchestra" opens the squad dialog.
    let me = cx.entity().downgrade();
    orch_panel::set_open_squad_hook(cx, move |window, cx| {
        let _ = me.update(cx, |ws, cx| squad_ui::open_squad(ws, window, cx));
    });
}
