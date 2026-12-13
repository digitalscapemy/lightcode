//! The welcome page: what the window shows when no tab is open, on the very
//! first launch and whenever the last tab is closed. Ported from welcome.ts.
//!
//! It never stands in the way. Enter (or the big button) opens a plain
//! terminal at once, exactly what the app did before this page existed;
//! everything else here is an offer, not a step.
//!
//! Public entry points (for the integrator):
//! - [`welcome_empty_state`]`(ws, cx) -> AnyElement`: draw it in
//!   `Workspace::render` in place of the "No terminals open" block when there
//!   is no active tab.
//! - [`welcome_enter_key`]`(ws, ev, window, cx) -> bool`: call first thing in
//!   `Workspace::on_key_capture` (before the overlay early return is fine too:
//!   it checks for an overlay itself); true means it opened a terminal and
//!   the caller should `cx.stop_propagation()`. The empty state is not on the
//!   focus path (the workspace's own handle has focus then), so Enter has to be
//!   caught by the workspace.
//! - [`open_welcome`]`(ws, window, cx)`: the same page as an overlay, for the
//!   palette's "Welcome" command.
//! - [`note_recent_project`]`(ws, path, cx)`: call whenever a tab opens in a
//!   project folder (new_tab / open_tab with a project path). The list lives
//!   in `recent-projects.json` in the data dir.
//! - [`set_welcome_hooks`]`(hooks, cx)`: optional; wires "Setup & tools",
//!   "Install" and the Projects "Manage" button to the setup and projects
//!   views. A button whose hook is unset is not shown.
//! - [`logo`]`(id, size, animated)`: the Light Code mark, also used by About.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use core_lc::agent_bins::Platform;
use core_lc::tools::{ToolGroup, ToolStatus, tools_for};
use gpui::{
    Animation, AnimationExt, AnyElement, App, ClickEvent, Context, DismissEvent, Div, EventEmitter, FocusHandle,
    Focusable, FontWeight, Global, Hsla, KeyDownEvent, PathPromptOptions, Rgba, WeakEntity, Window, div,
    prelude::*, px,
};
use model::keys::{self, ShortcutAction};
use model::recent_projects::{note_recent_project as note_list, parse_recent_projects, serialize_recent_projects};
use model::store;
use model::types::{LayoutNode, TabState};

use crate::components::{ButtonKind, button, chip, icon_button, kbd, small_button};
use crate::theme;
use crate::workspace::{Workspace, basename};

/// The file the recent folders are kept in, inside the data dir.
pub const RECENT_FILE: &str = "recent-projects.json";
/// How many projects the page lists (saved shortcuts first, then recent).
const MAX_SHOWN: usize = 6;
/// The page re-reads its lists when shown after this long: the TS page
/// re-rendered every time it became visible, so projects were always current.
const STALE_AFTER: Duration = Duration::from_secs(3);

const TITLE_SIZE: gpui::Pixels = px(26.);
const PAGE_W: gpui::Pixels = px(760.);
const BIG_BUTTON_H: gpui::Pixels = px(36.);

// ---------- hooks ----------

pub type WelcomeHook = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// Views owned by other modules that the page links to. All optional.
#[derive(Clone, Default)]
pub struct WelcomeHooks {
    /// "Setup & tools" and each "Install" button.
    pub open_setup: Option<WelcomeHook>,
    /// The Projects section's "Manage" button.
    pub manage_projects: Option<WelcomeHook>,
}

impl Global for WelcomeHooks {}

pub fn set_welcome_hooks(hooks: WelcomeHooks, cx: &mut App) {
    cx.set_global(hooks);
}

// ---------- data ----------

/// What the page shows, read off the UI thread and kept between frames.
#[derive(Default)]
struct WelcomeCache {
    recent: Vec<String>,
    /// Saved project shortcuts: (name, path).
    saved: Vec<(String, String)>,
    /// None while the first check runs.
    tools: Option<Vec<ToolStatus>>,
    tools_checking: bool,
    loaded_at: Option<Instant>,
    loading: bool,
}

impl Global for WelcomeCache {}

/// Read-modify-write of the recent list is serialised: two tabs opened in
/// quick succession would otherwise each write a list missing the other.
static RECENT_LOCK: Mutex<()> = Mutex::new(());

fn recent_file(data_dir: &Path) -> PathBuf {
    data_dir.join(RECENT_FILE)
}

fn read_recent(data_dir: &Path) -> Vec<String> {
    parse_recent_projects(std::fs::read_to_string(recent_file(data_dir)).ok().as_deref())
}

fn read_saved(data_dir: &Path) -> Vec<(String, String)> {
    core_lc::shortcuts::load_shortcuts(data_dir)
        .paths
        .into_iter()
        .filter(|p| !p.name.is_empty() && !p.path.is_empty())
        .map(|p| (p.name, p.path))
        .collect()
}

/// Saved shortcuts first, then recent folders not already listed (case
/// ignored), at most [`MAX_SHOWN`].
fn merge_projects(saved: &[(String, String)], recent: &[String]) -> Vec<(String, String)> {
    let known: Vec<String> = saved.iter().map(|(_, p)| p.to_lowercase()).collect();
    saved
        .iter()
        .cloned()
        .chain(recent.iter().filter(|p| !known.contains(&p.to_lowercase())).map(|p| (basename(p), p.clone())))
        .take(MAX_SHOWN)
        .collect()
}

/// Remember that a tab opened in `path`. Call it whenever a tab opens in a
/// project folder. The in-memory list updates at once; the file is written
/// off the UI thread.
pub fn note_recent_project(ws: &Workspace, path: &str, cx: &mut App) {
    if path.is_empty() {
        return;
    }
    let cache = cx.default_global::<WelcomeCache>();
    cache.recent = note_list(&cache.recent, path);
    let dir = ws.data_dir.clone();
    let path = path.to_string();
    cx.background_executor()
        .spawn(async move {
            let _guard = RECENT_LOCK.lock();
            let next = note_list(&read_recent(&dir), &path);
            let _ = std::fs::create_dir_all(&dir);
            core_lc::instance::atomic_write(&recent_file(&dir), &serialize_recent_projects(&next));
        })
        .detach();
}

/// Re-read the lists when they are stale, and check the agent CLIs once per
/// session (or again when `recheck_tools`). Notifies the workspace when done.
fn ensure_fresh(ws: &Workspace, recheck_tools: bool, cx: &mut Context<Workspace>) {
    let dir = ws.data_dir.clone();
    let cache = cx.default_global::<WelcomeCache>();
    let stale = cache.loaded_at.is_none_or(|t| t.elapsed() > STALE_AFTER);
    let lists = stale && !cache.loading;
    let tools = (cache.tools.is_none() || recheck_tools) && !cache.tools_checking;
    if lists {
        cache.loading = true;
    }
    if tools {
        cache.tools_checking = true;
    }
    if lists {
        cx.spawn(async move |this, cx| {
            let (recent, saved) = cx.background_executor().spawn(async move { (read_recent(&dir), read_saved(&dir)) }).await;
            let _ = this.update(cx, |_, cx| {
                let c = cx.default_global::<WelcomeCache>();
                c.recent = recent;
                c.saved = saved;
                c.loaded_at = Some(Instant::now());
                c.loading = false;
                cx.notify();
            });
        })
        .detach();
    }
    if tools {
        cx.spawn(async move |this, cx| {
            // Blocking: it runs every CLI's --version.
            let found = cx.background_executor().spawn(async move { core_lc::tool_check::check_tools() }).await;
            let _ = this.update(cx, |_, cx| {
                let c = cx.default_global::<WelcomeCache>();
                c.tools = Some(found);
                c.tools_checking = false;
                cx.notify();
            });
        })
        .detach();
    }
}

// ---------- actions ----------

#[derive(Clone, Debug, PartialEq)]
enum Action {
    NewTerminal,
    OpenProject,
    /// (name, path)
    OpenPath(String, String),
    Shortcut(ShortcutAction),
    Setup,
    ManageProjects,
}

fn perform(w: &mut Workspace, a: Action, window: &mut Window, cx: &mut Context<Workspace>) {
    match a {
        Action::NewTerminal => w.new_tab(None, window, cx),
        Action::OpenProject => {
            let rx = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Open project".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(Some(paths))) = rx.await else { return };
                let Some(p) = paths.into_iter().next() else { return };
                let path = p.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |w, window, cx| {
                    note_recent_project(w, &path, cx);
                    w.new_tab(Some(path.clone()), window, cx);
                });
            })
            .detach();
        }
        Action::OpenPath(name, path) => {
            note_recent_project(w, &path, cx);
            let tab = TabState { id: store::new_id("t"), name, project_path: path, layout: LayoutNode::pane(store::new_id("p")) };
            w.open_tab(tab, window, cx);
        }
        Action::Shortcut(s) => {
            w.run_shortcut(s, window, cx);
        }
        Action::Setup => {
            if let Some(h) = cx.try_global::<WelcomeHooks>().and_then(|h| h.open_setup.clone()) {
                h(w, window, cx);
            }
        }
        Action::ManageProjects => {
            if let Some(h) = cx.try_global::<WelcomeHooks>().and_then(|h| h.manage_projects.clone()) {
                h(w, window, cx);
            }
        }
    }
}

/// A click handler for one action. From the overlay, the overlay closes first,
/// directly rather than through DismissEvent: the event is delivered later and
/// would close whatever overlay the action itself opened (fan-out, help).
fn on_action(
    ws: &WeakEntity<Workspace>,
    a: Action,
    from_overlay: bool,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let ws = ws.clone();
    move |_, window, cx| {
        let a = a.clone();
        let _ = ws.update(cx, |w, cx| {
            if from_overlay {
                w.close_overlay(window, cx);
            }
            perform(w, a, window, cx);
        });
    }
}

/// Enter on the welcome page opens a terminal: the old behaviour, one key
/// away. True when it did (the caller stops propagation).
pub fn welcome_enter_key(ws: &mut Workspace, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Workspace>) -> bool {
    let m = &ev.keystroke.modifiers;
    let plain = !(m.control || m.alt || m.shift || m.platform);
    if ev.keystroke.key != "enter" || !plain || ws.overlay.is_some() || ws.tab_rename.is_some() || ws.store.active_tab().is_some() {
        return false;
    }
    ws.new_tab(None, window, cx);
    true
}

// ---------- the logo ----------

fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    let l = |x: f32, y: f32| x + (y - x) * t;
    Rgba { r: l(a.r, b.r), g: l(a.g, b.g), b: l(a.b, b.b), a: l(a.a, b.a) }.into()
}

/// The mark's shapes in a 100-unit box, after ui/logo.ts: a disc holding two
/// interlocking "L" brackets. Drawn with divs (gpui's svg() needs an asset
/// source): each stroke is a bar with round ends, and a square at the corner
/// keeps the joint mitred as the svg's was.
fn logo_parts(size: f32, stroke: Hsla) -> Vec<AnyElement> {
    let u = size / 100.0;
    let sw = 10.5 * u;
    let r = sw / 2.0;
    let rect = |x: f32, y: f32, w: f32, h: f32, round: bool| {
        div()
            .absolute()
            .left(px(x * u - if round { r } else { 0.0 }))
            .top(px(y * u - if round { r } else { 0.0 }))
            .w(px(w))
            .h(px(h))
            .when(round, |d| d.rounded(px(r)))
            .bg(stroke)
            .into_any_element()
    };
    let len = 24.0 * u + sw;
    vec![
        div().absolute().left(px(2.0 * u)).top(px(2.0 * u)).size(px(96.0 * u)).rounded_full().bg(theme::bg_active()).into_any_element(),
        // Bracket a: M49.5 26.5 H73.5 V50.5
        rect(49.5, 26.5, len, sw, true),
        rect(73.5, 26.5, sw, len, true),
        rect(73.5 - 5.25, 26.5 - 5.25, sw, sw, false),
        // Bracket b: M26.5 49.5 V73.5 H50.5
        rect(26.5, 49.5, sw, len, true),
        rect(26.5, 73.5, len, sw, true),
        rect(26.5 - 5.25, 73.5 - 5.25, sw, sw, false),
    ]
}

/// The Light Code mark. Animated (the welcome page): the disc fades in and the
/// brackets cool from the accent to grey, once, about a second and a half.
/// The TS version also drew the strokes in and let them breathe; this keeps
/// the arrival only, flat colours, nothing running afterwards.
pub fn logo(id: &'static str, size: f32, animated: bool) -> AnyElement {
    let base = div().relative().flex_none().size(px(size));
    if !animated {
        return base.children(logo_parts(size, theme::fg_muted())).into_any_element();
    }
    const TOTAL: f32 = 1.4;
    base.with_animation(id, Animation::new(Duration::from_millis(1400)), move |el, t| {
        let secs = t * TOTAL;
        let fade = (secs / 0.45).min(1.0);
        let cool = ((secs - 0.5) / 0.9).clamp(0.0, 1.0);
        el.opacity(fade).children(logo_parts(size, mix(theme::accent(), theme::fg_muted(), cool)))
    })
    .into_any_element()
}

// ---------- the page ----------

struct Feature {
    title: &'static str,
    text: &'static str,
    action: ShortcutAction,
    glyph: fn() -> Div,
}

fn dot(d: f32) -> Div {
    div().flex_none().size(px(d)).rounded_full().bg(theme::accent_hover())
}

fn glyph_fan_out() -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(3.))
        .child(dot(4.))
        .child(div().flex().flex_col().gap(px(2.)).child(dot(4.)).child(dot(4.)).child(dot(4.)))
}

fn glyph_orchestra() -> Div {
    div().flex().items_center().gap(px(3.)).child(dot(7.)).child(div().flex().flex_col().gap(px(2.)).child(dot(3.)).child(dot(3.)).child(dot(3.)))
}

fn glyph_mission() -> Div {
    let sq = || div().size(px(6.)).rounded(px(1.5)).bg(theme::accent_hover());
    div().flex().flex_col().gap(px(2.)).child(div().flex().gap(px(2.)).child(sq()).child(sq())).child(div().flex().gap(px(2.)).child(sq()).child(sq()))
}

const FEATURES: [Feature; 3] = [
    Feature {
        title: "Fan-out",
        text: "Give one task to several agents at once, each on its own branch. Keep the best answer.",
        action: ShortcutAction::FanOut,
        glyph: glyph_fan_out,
    },
    Feature {
        title: "Orchestra",
        text: "One lead pane directs the others and you watch every worker from one place.",
        action: ShortcutAction::OrchPanel,
        glyph: glyph_orchestra,
    },
    Feature {
        title: "Mission Control",
        text: "Every Claude session in the window at a glance. Send one message to many.",
        action: ShortcutAction::MissionControl,
        glyph: glyph_mission,
    },
];

/// A small folder outline, the project rows' icon.
fn folder_icon() -> Div {
    div()
        .flex_none()
        .relative()
        .w(px(15.))
        .h(px(12.))
        .child(div().absolute().left_0().top_0().w(px(6.)).h(px(3.)).rounded(px(1.5)).border_1().border_color(theme::fg_subtle()))
        .child(div().absolute().left_0().top(px(2.)).w(px(15.)).h(px(10.)).rounded(px(2.)).border_1().border_color(theme::fg_subtle()))
}

fn section_title(text: &'static str) -> Div {
    div().text_color(theme::fg_subtle()).text_size(theme::FS_XS).font_weight(FontWeight::SEMIBOLD).child(text.to_uppercase())
}

/// The chip after a tool's name: what the check found.
fn tool_chip(status: Option<&ToolStatus>) -> Div {
    match status {
        None => chip("Checking\u{2026}"),
        Some(s) if s.installed => {
            let text = match &s.version {
                Some(v) => format!("Installed \u{00b7} {v}"),
                None => "Installed".to_string(),
            };
            chip(text).text_color(theme::success()).border_color(theme::success())
        }
        Some(_) => chip("Not installed"),
    }
}

fn page(c: &WelcomeCache, hooks: &WelcomeHooks, ws: &WeakEntity<Workspace>, from_overlay: bool) -> Div {
    let act = |a: Action| on_action(ws, a, from_overlay);
    let mac = keys::IS_MAC;

    // Brand and start.
    let hero = div()
        .flex()
        .flex_col()
        .items_center()
        .gap(theme::SPACE_2)
        .child(div().mb(theme::SPACE_3).child(logo("welcome-logo", 88.0, true)))
        .child(div().text_size(TITLE_SIZE).font_weight(FontWeight::SEMIBOLD).text_color(theme::fg()).child("Light Code"))
        .child(div().text_size(theme::FS_LG).text_color(theme::fg_muted()).child("Terminals for Claude Code. Many agents, one calm window."))
        .child(
            div()
                .flex()
                .gap(theme::SPACE_2)
                .mt(theme::SPACE_4)
                .child(
                    button("wl-new-terminal", "New terminal", ButtonKind::Primary)
                        .h(BIG_BUTTON_H)
                        .px(theme::SPACE_4)
                        .gap(theme::SPACE_2)
                        .child(
                            div()
                                .ml(theme::SPACE_1)
                                .px(px(5.))
                                .rounded(theme::RADIUS_SM)
                                .bg(theme::on_accent().opacity(0.16))
                                .text_size(theme::FS_XS)
                                .child("\u{21b5}"),
                        )
                        .on_click(act(Action::NewTerminal)),
                )
                .child(
                    button("wl-open-project", "Open project\u{2026}", ButtonKind::Default)
                        .h(BIG_BUTTON_H)
                        .px(theme::SPACE_4)
                        .on_click(act(Action::OpenProject)),
                ),
        );

    let mut root = div().flex().flex_col().gap(theme::SPACE_6).child(hero);

    // Agent CLIs: what is installed, and one click to install the rest.
    let mut head = div().flex().items_center().justify_between().child(section_title("Agent CLIs"));
    if hooks.open_setup.is_some() {
        head = head.child(small_button("wl-setup", "Setup & tools", ButtonKind::Ghost).on_click(act(Action::Setup)));
    }
    let mut list = div().flex().flex_col().border_1().border_color(theme::border()).rounded(theme::RADIUS_MD).bg(theme::bg_panel());
    for (i, t) in tools_for(Platform::current(), Some(ToolGroup::Agent)).enumerate() {
        let status = c.tools.as_ref().and_then(|s| s.iter().find(|x| x.id == t.id));
        let mut row = div()
            .flex()
            .items_center()
            .gap(theme::SPACE_3)
            .py(theme::SPACE_2)
            .px(theme::SPACE_3)
            .when(i > 0, |d| d.border_t_1().border_color(theme::border()))
            .child(div().flex().flex_1().min_w_0().items_center().gap(theme::SPACE_2).text_color(theme::fg()).child(t.label).child(tool_chip(status)));
        if status.is_some_and(|s| !s.installed) && hooks.open_setup.is_some() {
            row = row.child(small_button(("wl-install", i), "Install", ButtonKind::Primary).on_click(act(Action::Setup)));
        }
        list = list.child(row);
    }
    root = root.child(div().flex().flex_col().gap(theme::SPACE_3).child(head).child(list));

    // Projects: saved shortcuts first, then recent folders not already listed.
    let projects = merge_projects(&c.saved, &c.recent);
    if !projects.is_empty() {
        let mut head = div().flex().items_center().justify_between().child(section_title("Projects"));
        if hooks.manage_projects.is_some() {
            head = head.child(small_button("wl-manage", "Manage", ButtonKind::Ghost).on_click(act(Action::ManageProjects)));
        }
        let mut grid = div().grid().grid_cols(2).gap(theme::SPACE_2);
        for (i, (name, path)) in projects.into_iter().enumerate() {
            grid = grid.child(
                div()
                    .id(("wl-project", i))
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_3)
                    .min_w_0()
                    .py(theme::SPACE_2)
                    .px(theme::SPACE_3)
                    .border_1()
                    .border_color(theme::border())
                    .rounded(theme::RADIUS_MD)
                    .bg(theme::bg_panel())
                    .hover(|s| s.border_color(theme::border_strong()).bg(theme::bg_raised()))
                    .child(folder_icon())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(div().text_color(theme::fg()).truncate().child(name.clone()))
                            .child(div().text_color(theme::fg_subtle()).text_size(theme::FS_XS).truncate().child(path.clone())),
                    )
                    .on_click(act(Action::OpenPath(name, path))),
            );
        }
        root = root.child(div().flex().flex_col().gap(theme::SPACE_3).child(head).child(grid));
    }

    // What it can do.
    let mut cards = div().grid().grid_cols(3).gap(theme::SPACE_3);
    for (i, f) in FEATURES.iter().enumerate() {
        cards = cards.child(
            div()
                .id(("wl-card", i))
                .flex()
                .flex_col()
                .gap(theme::SPACE_2)
                .min_w_0()
                .p(theme::SPACE_4)
                .border_1()
                .border_color(theme::border())
                .rounded(theme::RADIUS_LG)
                .bg(theme::bg_panel())
                .hover(|s| s.border_color(theme::border_strong()).bg(theme::bg_raised()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::SPACE_2)
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .size(px(30.))
                                .rounded(theme::RADIUS_MD)
                                .bg(theme::accent_soft())
                                .child((f.glyph)()),
                        )
                        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::fg()).child(f.title)),
                )
                .child(div().flex_1().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(f.text))
                .child(div().text_size(theme::FS_SM).text_color(theme::accent_hover()).child("Try it \u{2192}"))
                .on_click(act(Action::Shortcut(f.action))),
        );
    }
    root = root.child(div().flex().flex_col().gap(theme::SPACE_3).child(section_title("When one agent is not enough")).child(cards));

    // Keys.
    let hint = |label: &'static str, a: ShortcutAction| {
        div().flex().items_center().gap(theme::SPACE_2).child(kbd(keys::shortcut_label(a, mac))).child(label)
    };
    root.child(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_x(theme::SPACE_5)
            .gap_y(theme::SPACE_2)
            .pt(theme::SPACE_4)
            .border_t_1()
            .border_color(theme::border())
            .text_color(theme::fg_muted())
            .text_size(theme::FS_SM)
            .child(hint("Command palette", ShortcutAction::CommandPalette))
            .child(hint("New tab", ShortcutAction::NewTab))
            .child(hint("Split right", ShortcutAction::SplitRight))
            .child(small_button("wl-all-shortcuts", "All shortcuts", ButtonKind::Ghost).on_click(act(Action::Shortcut(ShortcutAction::ShortcutHelp)))),
    )
}

/// The scrolling frame around the page: one calm column, centred.
fn frame(id: &'static str, page: Div) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .size_full()
        .overflow_y_scroll()
        .bg(theme::bg())
        .flex()
        .flex_col()
        .items_center()
        .child(div().w_full().max_w(PAGE_W + theme::SPACE_5 * 2.0).px(theme::SPACE_5).pt(px(72.)).pb(theme::SPACE_6).child(page))
}

/// The welcome page as the window's empty state (no tab open). Call from
/// `Workspace::render` when `store.active_tab()` is None.
pub fn welcome_empty_state(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    ensure_fresh(ws, false, cx);
    let weak = cx.entity().downgrade();
    let hooks = cx.try_global::<WelcomeHooks>().cloned().unwrap_or_default();
    let cache = cx.default_global::<WelcomeCache>();
    frame("welcome-empty", page(cache, &hooks, &weak, false)).into_any_element()
}

// ---------- the overlay ----------

/// The same page over the current tabs, opened from the palette.
pub struct WelcomeView {
    ws: WeakEntity<Workspace>,
    focus: FocusHandle,
    _observe: gpui::Subscription,
}

impl EventEmitter<DismissEvent> for WelcomeView {}

impl Focusable for WelcomeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for WelcomeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hooks = cx.try_global::<WelcomeHooks>().cloned().unwrap_or_default();
        let cache = cx.default_global::<WelcomeCache>();
        let body = page(cache, &hooks, &self.ws, true);
        let ws = self.ws.clone();
        div()
            .id("welcome-overlay")
            .absolute()
            .top(theme::TABBAR_H)
            .left_0()
            .right_0()
            .bottom_0()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(move |_, ev: &KeyDownEvent, window, cx| {
                let m = &ev.keystroke.modifiers;
                let plain = !(m.control || m.alt || m.shift || m.platform);
                match ev.keystroke.key.as_str() {
                    "escape" => cx.emit(DismissEvent),
                    "enter" if plain => {
                        let _ = ws.update(cx, |w, cx| {
                            w.close_overlay(window, cx);
                            w.new_tab(None, window, cx);
                        });
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(frame("welcome-overlay-scroll", body))
            .child(
                div()
                    .absolute()
                    .top(theme::SPACE_3)
                    .right(theme::SPACE_4)
                    .child(icon_button("welcome-close", "\u{2715}").on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))),
            )
    }
}

/// Show the welcome page over the workspace (the palette's "Welcome"
/// command). Escape closes it; Enter opens a terminal.
pub fn open_welcome(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    ensure_fresh(ws, true, cx);
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| WelcomeView {
        ws: weak,
        focus: cx.focus_handle(),
        _observe: cx.observe_global::<WelcomeCache>(|_, cx| cx.notify()),
    });
    ws.open_overlay(view, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn saved_come_first_and_recent_skip_saved_folders() {
        let saved = vec![("Site".to_string(), "C:\\Work\\Site".to_string())];
        let recent = s(&["c:\\work\\site", "C:\\Work\\Api\\", "/home/me/x"]);
        let got = merge_projects(&saved, &recent);
        assert_eq!(
            got,
            vec![
                ("Site".to_string(), "C:\\Work\\Site".to_string()),
                ("Api".to_string(), "C:\\Work\\Api\\".to_string()),
                ("x".to_string(), "/home/me/x".to_string()),
            ]
        );
    }

    #[test]
    fn at_most_six_projects() {
        let recent = s(&["/1", "/2", "/3", "/4", "/5", "/6", "/7"]);
        assert_eq!(merge_projects(&[], &recent).len(), MAX_SHOWN);
    }

    #[test]
    fn recent_file_round_trips() {
        let dir = std::env::temp_dir().join(format!("lc-welcome-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let list = note_list(&[], "C:\\a");
        assert!(core_lc::instance::atomic_write(&recent_file(&dir), &serialize_recent_projects(&list)));
        assert_eq!(read_recent(&dir), s(&["C:\\a"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mix_ends_at_its_endpoints() {
        let a = theme::accent();
        let b = theme::fg_muted();
        let close = |x: Hsla, y: Hsla| {
            let (x, y) = (x.to_rgb(), y.to_rgb());
            (x.r - y.r).abs() < 1e-3 && (x.g - y.g).abs() < 1e-3 && (x.b - y.b).abs() < 1e-3
        };
        assert!(close(mix(a, b, 0.0), a));
        assert!(close(mix(a, b, 1.0), b));
    }
}
