//! Setup & tools: which agent CLIs are installed, installing the ones that are
//! not, whether Light Code can write what its features need, and the guides for
//! what only the user can change.
//!
//! Installing types the vendor's official command (core_lc::tools) into a new
//! terminal tab, in plain view: the user watches it run, can stop it, and sees
//! the real error if there is one. Light Code then checks every five seconds
//! and says so when the tool appears; new panes get the updated PATH.
//!
//! Entry points:
//! - `open_setup(ws, window, cx)`: the Setup & tools dialog (toolbar button,
//!   palette command).
//! - `install_tool(ws, "claude", window, cx)`: start one install (the welcome
//!   page's Install buttons can call it too).
//! - `InstallSection`: the section itself, also placed in Settings, so the two
//!   can never disagree.
//! - `run_in_new_tab(ws, name, folder, command, window, cx)`: open a tab and
//!   type a command at its shell's first prompt.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use core_lc::agent_bins::Platform;
use core_lc::permission_check::{PermissionCheck, check_permissions, git_version};
use core_lc::shortcuts::{ShortcutPlaces, Style, effective_execution_policy, load_shortcuts};
use core_lc::tool_check::{check_tools, expand_win_vars};
use core_lc::tools::{ToolDef, ToolGroup, ToolStatus, install_command, tool_by_id, tools_for};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Global, KeyDownEvent, SharedString,
    WeakEntity, Window, div, prelude::*, px,
};
use model::external_url::is_safe_external_url;
use model::store;
use model::types::{LayoutNode, TabState};

use crate::components::{self, ButtonKind, ModalParts};
use crate::guide::{self, Back};
use crate::theme;
use crate::toast::{Tone, ToastAction};
use crate::workspace::Workspace;

/// How often an install is checked, and for how long.
const WATCH_EVERY: Duration = Duration::from_secs(5);
const WATCH_FOR: Duration = Duration::from_secs(10 * 60);
/// A shell without the prompt hook never says it is ready; the command is
/// typed anyway after this long (the pty keeps it until the shell reads).
const PROMPT_WAIT: Duration = Duration::from_secs(20);

// ---------- Places ----------

pub fn home_dir() -> String {
    std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()
}

/// A value out of `reg query ... /v <name>` output, variables expanded.
pub fn parse_reg_value(out: &str, name: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    for line in out.lines() {
        let t = line.trim_start();
        let mut parts = t.split_whitespace();
        if parts.next().is_some_and(|n| n.eq_ignore_ascii_case(name)) && parts.next().is_some_and(|ty| ty.starts_with("REG_")) {
            let idx = t.find("REG_")?;
            let value = t[idx..].split_once(char::is_whitespace).map_or("", |(_, v)| v).trim();
            return (!value.is_empty()).then(|| expand_win_vars(value, lookup));
        }
    }
    None
}

/// The Documents folder, where PowerShell keeps $PROFILE. It must come from the
/// known-folder setting, not `~/Documents`: OneDrive moves it. Blocking (a
/// `reg` call the first time); call it off the UI thread.
pub fn documents_dir() -> PathBuf {
    static DOCS: OnceLock<PathBuf> = OnceLock::new();
    DOCS.get_or_init(|| {
        let home = PathBuf::from(home_dir());
        #[cfg(windows)]
        {
            let mut cmd = core_lc::proc::hidden("reg.exe");
            cmd.args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders", "/v", "Personal"]);
            let lookup = |n: &str| std::env::vars().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
            if let Some(o) = core_lc::proc::run(cmd, Duration::from_secs(3)).filter(|o| o.success)
                && let Some(v) = parse_reg_value(&o.stdout, "Personal", &lookup)
            {
                return PathBuf::from(v);
            }
        }
        home.join("Documents")
    })
    .clone()
}

/// Where the shortcuts and profiles live. Blocking: see `documents_dir`.
pub fn shortcut_places(data_dir: &Path) -> ShortcutPlaces {
    ShortcutPlaces { data_dir: data_dir.to_path_buf(), docs: documents_dir(), home: PathBuf::from(home_dir()), style: Style::host() }
}

// ---------- A command typed at a new shell's first prompt ----------

/// The shell has drawn a prompt once its hook reported a cwd. None: the pane is gone.
fn prompt_drawn(ws: &Workspace, pane_id: &str) -> Option<bool> {
    let tab = ws.store.tab_of_pane(pane_id)?;
    let node = model::split_tree::pane_nodes(&tab.layout).into_iter().find(|n| n.id == pane_id)?;
    Some(node.cwd.is_some())
}

/// Type `command` into the pane once its shell is ready to be typed into: when
/// it draws its first prompt (typed earlier, a profile still loading can eat
/// it). After `PROMPT_WAIT` it goes in regardless.
pub fn queue_command(pane_id: String, command: String, cx: &mut Context<Workspace>) {
    cx.spawn(async move |this, cx| {
        let start = Instant::now();
        loop {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            match this.update(cx, |ws, _| prompt_drawn(ws, &pane_id)) {
                Ok(Some(true)) => break,
                Ok(Some(false)) if start.elapsed() < PROMPT_WAIT => {}
                Ok(Some(false)) => break,
                _ => return,
            }
        }
        let _ = this.update(cx, |ws, _| ws.ptys().write(&pane_id, format!("{command}\r").as_bytes()));
    })
    .detach();
}

/// A new tab in `folder` named `name`, with `command` typed at its first prompt.
pub fn run_in_new_tab(ws: &mut Workspace, name: &str, folder: &str, command: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    let pane = store::new_id("p");
    let tab = TabState { id: store::new_id("t"), name: name.to_string(), project_path: folder.to_string(), layout: LayoutNode::pane(pane.clone()) };
    ws.open_tab(tab, window, cx);
    queue_command(pane, command.to_string(), cx);
}

// ---------- Tool status, shared by every view that shows it ----------

/// The last check, and the installs being watched.
#[derive(Default)]
pub struct ToolsState {
    pub last: Option<Vec<ToolStatus>>,
    pub watching: HashSet<&'static str>,
}

impl Global for ToolsState {}

fn tools_state(cx: &mut App) -> &mut ToolsState {
    if !cx.has_global::<ToolsState>() {
        cx.set_global(ToolsState::default());
    }
    cx.global_mut::<ToolsState>()
}

fn set_last(statuses: Vec<ToolStatus>, cx: &mut App) {
    tools_state(cx);
    cx.update_global::<ToolsState, _>(|s, _| s.last = Some(statuses));
}

/// Ask which tools are installed, off the UI thread. Cheap enough to call when
/// a view opens; every view showing tools repaints when the answer lands.
pub fn refresh_tools(cx: &mut App) {
    tools_state(cx);
    cx.spawn(async move |cx| {
        let s = cx.background_executor().spawn(async { check_tools() }).await;
        cx.update(|cx| set_last(s, cx));
    })
    .detach();
}

/// Open a tab that runs the official installer, then watch for the result.
pub fn install_tool(ws: &mut Workspace, id: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(tool) = tool_by_id(id) else { return };
    let home = home_dir();
    let folder = if home.is_empty() { ws.store.state.tabs.first().map(|t| t.project_path.clone()).unwrap_or_default() } else { home };
    run_in_new_tab(ws, &format!("Install {}", tool.label), &folder, install_command(tool, Platform::current()), window, cx);
    ws.toast(
        Tone::Info,
        format!("Installing {}", tool.label),
        Some("The official installer is running in the new tab. Light Code will tell you when it is ready.".into()),
        cx,
    );
    watch_install(tool, cx);
}

fn guide_action(ws: WeakEntity<Workspace>, id: &'static str) -> ToastAction {
    Rc::new(move |window, cx| {
        let _ = ws.update(cx, |ws, cx| guide::open_guide(ws, id, window, cx));
    })
}

/// The success notice for a finished install.
pub fn installed_detail(tool: &ToolDef, version: Option<&str>) -> String {
    format!(
        "{} \u{00b7} new panes can run \"{}\". Panes that were already open need restarting.",
        version.unwrap_or(tool.bin),
        tool.bin
    )
}

/// Check every five seconds for up to ten minutes; announce the outcome once.
fn watch_install(tool: &'static ToolDef, cx: &mut Context<Workspace>) {
    if !tools_state(cx).watching.insert(tool.id) {
        return;
    }
    cx.notify();
    cx.spawn(async move |this, cx| {
        let started = Instant::now();
        loop {
            cx.background_executor().timer(WATCH_EVERY).await;
            let all = cx.background_executor().spawn(async { check_tools() }).await;
            let found = all.iter().find(|s| s.id == tool.id).filter(|s| s.installed).map(|s| s.version.clone());
            cx.update(|cx| set_last(all, cx));
            let timed_out = started.elapsed() > WATCH_FOR;
            if found.is_none() && !timed_out {
                continue;
            }
            cx.update(|cx| {
                cx.update_global::<ToolsState, _>(|s, _| {
                    s.watching.remove(tool.id);
                })
            });
            let weak = this.clone();
            let _ = this.update(cx, |ws, cx| match found {
                Some(version) => {
                    ws.toast_with(
                        Tone::Success,
                        format!("{} is installed", tool.label),
                        Some(installed_detail(tool, version.as_deref())),
                        Some(("Why".into(), guide_action(weak, "path-after-install"))),
                        cx,
                    );
                }
                None => {
                    ws.toast_with(
                        Tone::Warning,
                        format!("{} was not found yet", tool.label),
                        Some("Check the install tab for an error.".into()),
                        Some(("What to do".into(), guide_action(weak, "install-failed"))),
                        cx,
                    );
                }
            });
            return;
        }
    })
    .detach();
}

/// The chip beside a tool's name.
pub fn status_chip_text(status: Option<&ToolStatus>) -> String {
    match status {
        None => "Checking\u{2026}".into(),
        Some(s) if s.installed => match &s.version {
            Some(v) => format!("Installed \u{00b7} {v}"),
            None => "Installed".into(),
        },
        Some(_) => "Not installed".into(),
    }
}

/// The guides offered under "Help with things Light Code cannot change".
pub fn guide_ids(windows: bool) -> &'static [&'static str] {
    if windows {
        &["execution-policy", "controlled-folder-access", "path-after-install", "install-failed"]
    } else {
        &["path-after-install", "install-failed"]
    }
}

// ---------- The installation section ----------

/// Makes the `Back` that reopens the dialog hosting a section, at the moment a
/// guide is opened from it (holding it strongly only then avoids a cycle).
pub type HostFactory = Rc<dyn Fn() -> Option<Back>>;

pub fn reopen<V>(weak: WeakEntity<V>) -> HostFactory
where
    V: Render + Focusable + EventEmitter<DismissEvent>,
{
    Rc::new(move || {
        let e: Entity<V> = weak.upgrade()?;
        let back: Back = Rc::new(move |ws, window, cx| ws.open_overlay(e.clone(), window, cx));
        Some(back)
    })
}

/// Agent CLIs, system tools (WSL, Docker), the permission checks and the
/// guides. Every tool is optional; a missing one only offers its Install button.
pub struct InstallSection {
    ws: WeakEntity<Workspace>,
    data_dir: PathBuf,
    perms: Option<Vec<PermissionCheck>>,
    host: Option<HostFactory>,
    _observe: gpui::Subscription,
}

impl InstallSection {
    pub fn new(ws: WeakEntity<Workspace>, data_dir: PathBuf, cx: &mut Context<Self>) -> Self {
        tools_state(cx);
        let observe = cx.observe_global::<ToolsState>(|_, cx| cx.notify());
        let mut s = InstallSection { ws, data_dir, perms: None, host: None, _observe: observe };
        s.recheck(cx);
        s
    }

    /// The dialog this section sits in, reopened when a guide from it closes.
    pub fn set_host(&mut self, host: HostFactory) {
        self.host = Some(host);
    }

    pub fn recheck(&mut self, cx: &mut Context<Self>) {
        refresh_tools(cx);
        self.perms = None;
        cx.notify();
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |this, cx| {
            let checks = cx
                .background_executor()
                .spawn(async move {
                    let places = shortcut_places(&data_dir);
                    let root = load_shortcuts(&data_dir).project_root;
                    let policy = if cfg!(windows) { effective_execution_policy() } else { None };
                    check_permissions(&places, root.as_deref(), policy.as_deref(), git_version().as_deref())
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.perms = Some(checks);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_guide(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let back = self.host.as_ref().and_then(|h| h());
        let _ = self.ws.update(cx, |ws, cx| match back {
            Some(b) => guide::open_guide_then(ws, id, b, window, cx),
            None => guide::open_guide(ws, id, window, cx),
        });
    }

    fn install(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        // The dialog makes way for the install tab, so the installer is in view.
        let _ = self.ws.update(cx, |ws, cx| {
            ws.close_overlay(window, cx);
            install_tool(ws, id, window, cx);
        });
    }

    fn tool_row(&self, tool: &'static ToolDef, status: Option<&ToolStatus>, watching: bool, cx: &mut Context<Self>) -> gpui::Div {
        let installed = status.is_some_and(|s| s.installed);
        let mut chip = components::chip(status_chip_text(status));
        if installed {
            chip = chip.border_color(gpui::transparent_black()).bg(theme::success().opacity(0.14)).text_color(theme::success());
        }
        let blurb = match (status, tool.install_note) {
            (Some(s), Some(note)) if !s.installed => format!("{} {}", tool.blurb, note),
            _ => tool.blurb.to_string(),
        };
        let text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(div().flex().items_center().gap(theme::SPACE_2).text_color(theme::fg()).child(tool.label).child(chip))
            .child(div().mt(px(2.)).text_size(theme::FS_SM).text_color(theme::fg_muted()).child(blurb));
        let mut actions = div().flex().items_center().gap(theme::SPACE_1);
        if status.is_some_and(|s| !s.installed) {
            let id = tool.id;
            let label = if watching { "Installing\u{2026}" } else { "Install" };
            let mut b = components::small_button(SharedString::from(format!("install-{id}")), label, ButtonKind::Primary);
            if watching {
                b = b.opacity(0.4);
            } else {
                b = b.on_click(cx.listener(move |s, _, window, cx| s.install(id, window, cx)));
            }
            actions = actions.child(b);
        }
        let docs = tool.docs;
        if is_safe_external_url(docs) {
            actions = actions.child(
                components::small_button(SharedString::from(format!("docs-{}", tool.id)), "Docs", ButtonKind::Ghost)
                    .on_click(move |_, _, cx| cx.open_url(docs)),
            );
        }
        div().flex().items_center().gap(theme::SPACE_3).p(theme::SPACE_3).child(text).child(actions)
    }

    fn perm_row(&self, i: usize, c: &PermissionCheck, cx: &mut Context<Self>) -> gpui::Div {
        let (glyph, color) = if c.ok { ("\u{2713}", theme::success()) } else { ("!", theme::warning()) };
        let mut row = div()
            .flex()
            .items_center()
            .gap(theme::SPACE_3)
            .py(theme::SPACE_2)
            .px(theme::SPACE_3)
            .child(div().flex_none().w(px(16.)).flex().justify_center().text_color(color).child(glyph))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_color(theme::fg()).child(c.label.clone()))
                    .child(
                        div()
                            .mt(px(2.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(term::view::FONT_FAMILY)
                            .text_size(theme::FS_XS)
                            .text_color(theme::fg_muted())
                            .child(c.detail.clone()),
                    ),
            );
        if !c.ok
            && let Some(id) = c.guide
        {
            row = row.child(
                components::small_button(("perm-fix", i), "How to fix", ButtonKind::Default)
                    .on_click(cx.listener(move |s, _, window, cx| s.open_guide(id, window, cx))),
            );
        }
        row
    }
}

/// `.tool-list`: rows in one bordered box, a line between each.
fn list(rows: Vec<gpui::Div>) -> gpui::Div {
    let mut l = div().flex().flex_col().border_1().border_color(theme::border()).rounded(theme::RADIUS_MD).bg(theme::bg());
    for (i, r) in rows.into_iter().enumerate() {
        l = l.child(if i > 0 { r.border_t_1().border_color(theme::border()) } else { r });
    }
    l
}

/// `.setup-head`: a small uppercase heading.
pub fn section_head(text: &str) -> gpui::Div {
    div().text_color(theme::fg_subtle()).text_size(theme::FS_XS).font_weight(gpui::FontWeight::SEMIBOLD).child(text.to_uppercase())
}

impl Render for InstallSection {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let platform = Platform::current();
        let (last, watching) = {
            let s = tools_state(cx);
            (s.last.clone(), s.watching.clone())
        };
        let rows = |group: ToolGroup, me: &Self, cx: &mut Context<Self>| -> Vec<gpui::Div> {
            tools_for(platform, Some(group))
                .map(|t| {
                    let st = last.as_ref().and_then(|l| l.iter().find(|s| s.id == t.id));
                    me.tool_row(t, st, watching.contains(t.id), cx)
                })
                .collect()
        };
        let agents = list(rows(ToolGroup::Agent, self, cx));
        let system = list(rows(ToolGroup::System, self, cx));
        let perms = match &self.perms {
            None => list(vec![div().py(theme::SPACE_2).px(theme::SPACE_3).text_color(theme::fg_muted()).child("Checking\u{2026}")]),
            Some(checks) => {
                let checks = checks.clone();
                list(checks.iter().enumerate().map(|(i, c)| self.perm_row(i, c, cx)).collect())
            }
        };
        let mut guides = div().flex().flex_col().gap(theme::SPACE_1);
        for &id in guide_ids(cfg!(windows)) {
            let Some(g) = model::guides::guide(id) else { continue };
            guides = guides.child(
                div()
                    .id(SharedString::from(format!("guide-link-{id}")))
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_2)
                    .p(theme::SPACE_2)
                    .rounded(theme::RADIUS_MD)
                    .text_color(theme::fg())
                    .hover(|s| s.bg(theme::bg_hover()))
                    .child(
                        div()
                            .flex_none()
                            .size(px(16.))
                            .rounded_full()
                            .border_1()
                            .border_color(theme::accent_hover())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.))
                            .text_color(theme::accent_hover())
                            .child("i"),
                    )
                    .child(g.title)
                    .on_click(cx.listener(move |s, _, window, cx| s.open_guide(id, window, cx))),
            );
        }
        let windows = platform == Platform::Windows;
        div()
            .flex()
            .flex_col()
            .gap(theme::SPACE_3)
            .child(section_head("Agent CLIs"))
            .child(agents)
            .child(
                div()
                    .mt(-theme::SPACE_1)
                    .text_size(theme::FS_SM)
                    .text_color(theme::fg_subtle())
                    .child("All optional. Install opens a new tab and runs the official command from the vendor, so you can watch it and stop it."),
            )
            .child(section_head(if windows { "WSL and Docker" } else { "Docker" }))
            .child(system)
            .child(section_head("Permissions"))
            .child(perms)
            .child(section_head("Help with things Light Code cannot change"))
            .child(guides)
    }
}

// ---------- The Setup & tools dialog ----------

pub struct SetupView {
    section: Entity<InstallSection>,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for SetupView {}

impl Focusable for SetupView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The Setup & tools dialog: the installation section on its own.
pub fn open_setup(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let me = cx.entity().downgrade();
    let data_dir = ws.data_dir.clone();
    let view = cx.new(|cx| {
        let section = cx.new(|cx| InstallSection::new(me, data_dir, cx));
        SetupView { section, focus: cx.focus_handle() }
    });
    let host = reopen(view.downgrade());
    view.update(cx, |v, cx| v.section.update(cx, |s, _| s.set_host(host)));
    ws.open_overlay(view, window, cx);
}

impl Render for SetupView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.section.clone();
        let footer = div()
            .flex()
            .flex_1()
            .items_center()
            .gap(theme::SPACE_2)
            .child(
                components::button("setup-recheck", "Check again", ButtonKind::Default)
                    .on_click(move |_, _, cx| section.update(cx, |s, cx| s.recheck(cx))),
            )
            .child(div().flex_1())
            .child(
                components::button("setup-done", "Done", ButtonKind::Primary).on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
            );
        let me = cx.entity().downgrade();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.emit(DismissEvent);
                }
            }))
            .child(components::modal(
                "setup-modal",
                ModalParts {
                    title: Some("Setup & tools".into()),
                    subtitle: Some("The tools Light Code can run, and help with what it cannot change for you.".into()),
                    body: self.section.clone().into_any_element(),
                    footer: Some(footer.into_any_element()),
                    width: px(600.),
                },
                move |_, cx| {
                    let _ = me.update(cx, |_, cx| cx.emit(DismissEvent));
                },
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(name: &str) -> Option<String> {
        name.eq_ignore_ascii_case("USERPROFILE").then(|| r"C:\Users\me".to_string())
    }

    #[test]
    fn reads_the_documents_folder_out_of_reg_output() {
        let out = "\r\nHKEY_CURRENT_USER\\Software\\...\\User Shell Folders\r\n    Personal    REG_EXPAND_SZ    %USERPROFILE%\\OneDrive\\Documents\r\n";
        assert_eq!(parse_reg_value(out, "Personal", &vars).as_deref(), Some(r"C:\Users\me\OneDrive\Documents"));
        let spaced = "    Personal    REG_SZ    D:\\My Docs\r\n";
        assert_eq!(parse_reg_value(spaced, "personal", &vars).as_deref(), Some(r"D:\My Docs"));
        assert_eq!(parse_reg_value("ERROR: The system was unable to find the specified registry key", "Personal", &vars), None);
    }

    #[test]
    fn the_chip_says_what_is_known() {
        assert_eq!(status_chip_text(None), "Checking\u{2026}");
        let mut s = ToolStatus { id: "claude", installed: false, path: None, version: None };
        assert_eq!(status_chip_text(Some(&s)), "Not installed");
        s.installed = true;
        assert_eq!(status_chip_text(Some(&s)), "Installed");
        s.version = Some("2.1.0".into());
        assert_eq!(status_chip_text(Some(&s)), "Installed \u{00b7} 2.1.0");
    }

    #[test]
    fn install_notice_falls_back_to_the_command_name() {
        let t = tool_by_id("claude").unwrap();
        assert!(installed_detail(t, None).starts_with("claude \u{00b7} new panes can run \"claude\""));
        assert!(installed_detail(t, Some("2.0")).starts_with("2.0 \u{00b7}"));
    }

    #[test]
    fn windows_only_guides_stay_on_windows() {
        assert_eq!(guide_ids(false), &["path-after-install", "install-failed"]);
        assert!(guide_ids(true).contains(&"execution-policy"));
        for id in guide_ids(true) {
            assert!(model::guides::guide(id).is_some(), "{id}");
        }
    }
}
