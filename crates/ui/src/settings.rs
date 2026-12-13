//! Settings, and the Projects / Accounts managers it leads to.
//!
//! Settings: every setting the app has, in one place, plus the installation
//! details. Nothing here is new behaviour: each control calls exactly what its
//! other way in already calls (Ctrl +/- for the text size, the git panel's
//! auto-fetch, the lc switch), so the two can never disagree.
//!
//! Projects and accounts, as a picker: one card per entry, like a browser's
//! "who's using" screen. Click a project to open it in a new tab; click an
//! account to start its CLI in a new tab. Each card edits and deletes from its
//! corner, and the last card adds a new one. Every change is saved as it is
//! made. Saving writes shortcuts.json first and $PROFILE second, so the
//! shortcuts work in Light Code panes even when Windows blocks $PROFILE.
//!
//! Entry points:
//! - `open_settings(ws, window, cx)`: the gear button / palette "Settings".
//! - `open_settings_at(ws, Section::Install, window, cx)`: Settings on a section.
//! - `open_projects(ws, window, cx)`: the toolbar's Projects button.
//! - `open_accounts(ws, window, cx)`: the toolbar's Accounts button.
//! - `SettingsHooks` (a gpui Global, optional): what Settings reaches outside
//!   this crate for, the lc server, the usage view, release notes, update
//!   checks. Whatever is not set is left out of the dialog (or, for lc, only
//!   remembered for the next launch).

use std::path::PathBuf;
use std::rc::Rc;

use core_lc::account_providers::{AccountProvider, PROVIDERS};
use core_lc::lc_server::{load_lc_enabled, save_lc_enabled};
use core_lc::shortcut_paths::{account_target, is_inside, is_valid_category, project_target};
use core_lc::shortcuts::{
    AccountShortcut, ImportResult, PathShortcut, SaveResult, ShortcutsConfig, Style, effective_execution_policy, import_candidates,
    load_shortcuts, parse_profiles, save_shortcuts,
};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Global, Hsla, KeyDownEvent, PathPromptOptions,
    SharedString, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use model::keys::ShortcutAction;
use model::store::{self, FONT_SIZE_DEFAULT};
use model::types::{LayoutNode, TabState};

use crate::components::{self, ButtonKind, ModalParts};
use crate::guide;
use crate::setup::{self, InstallSection, home_dir, shortcut_places};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::toast::{Tone, ToastAction};
use crate::workspace::Workspace;

const WINDOWS: bool = cfg!(windows);
const SEP: char = if WINDOWS { '\\' } else { '/' };
const PROFILE_LABEL: &str = if WINDOWS { "$PROFILE" } else { "~/.zshrc" };

// ---------- Hooks the app fills in ----------

pub type WsHook = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;
pub type LcIsEnabled = Rc<dyn Fn(&App) -> bool>;
pub type LcSetEnabled = Rc<dyn Fn(bool, &mut App) -> bool>;
pub type CheckUpdates = Rc<dyn Fn(&mut App) -> gpui::Task<UpdateCheck>>;

/// The result of an update check, as v1.0.3's updater reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheck {
    Dev,
    Latest,
    Available(String),
    Failed(String),
}

pub fn update_status_text(r: &UpdateCheck) -> String {
    match r {
        UpdateCheck::Dev => "Update checks are off in dev mode.".into(),
        UpdateCheck::Latest => "You're on the latest version.".into(),
        UpdateCheck::Available(v) => format!("v{v} is available, see the notification at the bottom right."),
        UpdateCheck::Failed(m) => format!("Check failed: {m}"),
    }
}

/// What Settings needs from outside this crate. Set once at start-up with
/// `cx.set_global(SettingsHooks { .. })`; every field is optional.
#[derive(Default, Clone)]
pub struct SettingsHooks {
    /// Is the lc server listening right now.
    pub lc_is_enabled: Option<LcIsEnabled>,
    /// Switch the lc server and remember the choice (`save_lc_enabled`);
    /// returns whether it is listening afterwards, so a bind that failed does
    /// not come back looking like one that worked.
    pub lc_set_enabled: Option<LcSetEnabled>,
    /// Open the usage limits view.
    pub open_usage: Option<WsHook>,
    /// Open the release notes ("What's new").
    pub open_whats_new: Option<WsHook>,
    /// Check for an update.
    pub check_updates: Option<CheckUpdates>,
}

impl Global for SettingsHooks {}

fn hooks(cx: &App) -> SettingsHooks {
    cx.try_global::<SettingsHooks>().cloned().unwrap_or_default()
}

// ---------- Pure helpers ----------

/// "2 Claude · 1 Codex", providers in their fixed order, or "None yet".
pub fn account_counts(accounts: &[AccountShortcut]) -> String {
    let parts: Vec<String> = PROVIDERS
        .iter()
        .map(|p| (p, accounts.iter().filter(|a| a.provider() == p.id).count()))
        .filter(|(_, n)| *n > 0)
        .map(|(p, n)| format!("{n} {}", p.label))
        .collect();
    if parts.is_empty() { "None yet".into() } else { parts.join(" \u{00b7} ") }
}

/// Two letters for an avatar: the first letters of the first two words
/// (camelCase, spaces, `_ - .` all split words), else the first two letters.
pub fn initials(name: &str) -> String {
    let mut spaced = String::new();
    let mut prev_lower = false;
    for ch in name.chars() {
        if prev_lower && ch.is_ascii_uppercase() {
            spaced.push(' ');
        }
        prev_lower = ch.is_ascii_lowercase();
        spaced.push(ch);
    }
    let parts: Vec<&str> = spaced.split(|c: char| c.is_whitespace() || matches!(c, '_' | '-' | '.')).filter(|s| !s.is_empty()).collect();
    let s: String = if parts.len() > 1 {
        parts[0].chars().take(1).chain(parts[1].chars().take(1)).collect()
    } else {
        name.chars().take(2).collect()
    };
    s.to_uppercase()
}

/// A steady colour per name, from a small flat palette.
const AVATAR_COLORS: [u32; 8] = [0x3b82f6, 0x8b5cf6, 0xec4899, 0xf59e0b, 0x10b981, 0x06b6d4, 0xef4444, 0x84cc16];

pub fn color_for(name: &str) -> u32 {
    // UTF-16 units, as the TS original hashed them.
    let h = name.to_lowercase().encode_utf16().fold(0u32, |h, u| h.wrapping_mul(31).wrapping_add(u as u32));
    AVATAR_COLORS[(h as usize) % AVATAR_COLORS.len()]
}

pub fn provider_color(p: AccountProvider) -> u32 {
    match p {
        AccountProvider::Claude => 0xd97757,
        AccountProvider::Codex => 0x10a37f,
        AccountProvider::Antigravity => 0x4285f4,
    }
}

/// The project grid's groups: (category, indexes into `paths`). Grouped by
/// category when there are any, "" for the rest ("Other"). None when a search
/// matches nothing.
pub fn group_projects(paths: &[PathShortcut], categories: &[String], q: &str) -> Option<Vec<(String, Vec<usize>)>> {
    let q = q.trim().to_lowercase();
    let shown: Vec<usize> = (0..paths.len())
        .filter(|&i| q.is_empty() || paths[i].name.to_lowercase().contains(&q) || paths[i].path.to_lowercase().contains(&q))
        .collect();
    if !q.is_empty() && shown.is_empty() {
        return None;
    }
    let mut groups: Vec<(String, Vec<usize>)> = categories.iter().map(|c| (c.clone(), Vec::new())).collect();
    for i in shown {
        let key = match &paths[i].category {
            Some(c) if categories.contains(c) => c.clone(),
            _ => String::new(),
        };
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, l)) => l.push(i),
            None => groups.push((key, vec![i])),
        }
    }
    let grouped = !categories.is_empty();
    if !grouped && !groups.iter().any(|(k, _)| k.is_empty()) {
        groups.push((String::new(), Vec::new()));
    }
    // Empty categories still show while not searching: somewhere to add into.
    // "Other" only when something is in it.
    groups.retain(|(cat, list)| !(list.is_empty() && (!q.is_empty() || (grouped && cat.is_empty()))));
    Some(groups)
}

/// The accounts shown for a provider filter (None: all) and a search.
pub fn filter_accounts(accounts: &[AccountShortcut], provider: Option<AccountProvider>, q: &str) -> Vec<usize> {
    let q = q.trim().to_lowercase();
    (0..accounts.len())
        .filter(|&i| {
            let a = &accounts[i];
            provider.is_none_or(|p| a.provider() == p)
                && (q.is_empty() || a.name.to_lowercase().contains(&q) || a.config_dir.to_lowercase().contains(&q))
        })
        .collect()
}

/// Projects already laid out as `<root>\<category>\<name>` teach their
/// categories when a main folder is chosen. Returns how many were sorted.
pub fn learn_categories(root: &str, paths: &mut [PathShortcut], categories: &mut Vec<String>, windows: bool) -> usize {
    let base = root.trim_end_matches(['\\', '/']).len();
    let mut learned = 0;
    for p in paths.iter_mut() {
        if p.category.is_some() || !is_inside(root, &p.path, windows) {
            continue;
        }
        let Some(rel) = p.path.get(base + 1..) else { continue };
        let parts: Vec<&str> = rel.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
        if parts.len() != 2 || !is_valid_category(parts[0]) {
            continue;
        }
        let known = categories.iter().find(|c| c.eq_ignore_ascii_case(parts[0])).cloned();
        if known.is_none() {
            categories.push(parts[0].to_string());
        }
        learned += 1;
        p.category = Some(known.unwrap_or_else(|| parts[0].to_string()));
    }
    learned
}

/// Indexes of `incoming` names not already known (case-insensitive), first one
/// of a repeated name only.
pub fn new_entries<'a>(known: impl IntoIterator<Item = &'a str>, incoming: &[&str]) -> Vec<usize> {
    let mut seen: std::collections::HashSet<String> = known.into_iter().map(str::to_lowercase).collect();
    (0..incoming.len()).filter(|&i| seen.insert(incoming[i].to_lowercase())).collect()
}

/// What an import that added nothing says.
pub fn import_nothing_text(r: &ImportResult) -> (String, bool) {
    if !r.unreadable.is_empty() {
        return (format!("Could not read {}", r.unreadable.join(" \u{00b7} ")), true);
    }
    if r.found == 0 {
        (format!("There is no {PROFILE_LABEL} on this computer yet, so there is nothing to import."), false)
    } else {
        (format!("No new entries found in {PROFILE_LABEL}."), false)
    }
}

/// The status line after a successful save.
pub fn saved_text(r: &SaveResult) -> (String, bool) {
    if r.warnings.is_empty() {
        ("Saved. New panes have it; open panes: reload the profile.".into(), false)
    } else {
        (r.warnings.join(" \u{00b7} "), true)
    }
}

// ---------- Shared bits of drawing ----------

/// `.set-row`: a setting's name and what it does, with the control on the right.
fn setting_row(title: &str, detail: &str, control: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(theme::SPACE_4)
        .p(theme::SPACE_3)
        .border_1()
        .border_color(theme::border())
        .rounded(theme::RADIUS_MD)
        .bg(theme::bg())
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(div().text_color(theme::fg()).text_size(theme::FS_MD).child(title.to_string()))
                .child(div().mt(px(2.)).text_color(theme::fg_muted()).text_size(theme::FS_SM).line_height(px(17.)).child(detail.to_string())),
        )
        .child(control)
}

/// `.set-switch`: a flat on/off switch.
fn switch(id: &'static str, on: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .w(px(34.))
        .h(px(20.))
        .p(px(2.))
        .flex()
        .items_center()
        .rounded(px(10.))
        .border_1()
        .when(on, |d| d.justify_end().bg(theme::accent()).border_color(theme::accent()))
        .when(!on, |d| d.justify_start().bg(theme::bg_active()).border_color(theme::border_strong()))
        .child(div().size(px(14.)).rounded_full().bg(if on { theme::on_accent() } else { theme::fg_muted() }))
}

fn value_text(text: impl Into<SharedString>) -> gpui::Div {
    div().min_w(px(40.)).flex().justify_center().text_color(theme::fg()).text_size(theme::FS_SM).whitespace_nowrap().child(text.into())
}

/// A text field in a box (`.pf-input`), its border lit while focused.
fn field_box(input: &Entity<TextInput>, height: gpui::Pixels, window: &Window, cx: &App) -> gpui::Div {
    let focused = input.focus_handle(cx).is_focused(window);
    div()
        .flex()
        .items_center()
        .h(height)
        .px(theme::SPACE_3)
        .border_1()
        .border_color(if focused { theme::accent() } else { theme::border_strong() })
        .rounded(theme::RADIUS_MD)
        .bg(theme::bg())
        .overflow_hidden()
        .child(input.clone())
}

/// `.pf-seg`: a segmented control.
fn seg() -> gpui::Div {
    div().flex().flex_none().p(px(2.)).gap(px(2.)).border_1().border_color(theme::border_strong()).rounded(theme::RADIUS_MD).bg(theme::bg())
}

fn seg_button(id: impl Into<gpui::ElementId>, on: bool, h: gpui::Pixels) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.))
        .h(h)
        .px(theme::SPACE_2)
        .rounded(theme::RADIUS_SM)
        .text_size(theme::FS_SM)
        .when(on, |d| d.bg(theme::bg_active()).text_color(theme::fg()))
        .when(!on, |d| d.text_color(theme::fg_muted()).hover(|s| s.text_color(theme::fg())))
}

fn dot(color: Hsla) -> gpui::Div {
    div().flex_none().size(px(8.)).rounded_full().bg(color)
}

/// `.shortcuts-secondary`: a quiet outlined button.
fn secondary_button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    components::button(id, label, ButtonKind::Default).bg(gpui::transparent_black()).border_color(theme::border()).text_color(theme::fg_muted())
}

// ---------- Settings ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    General,
    Install,
    Shortcuts,
    About,
}

const SECTIONS: [(Section, &str); 4] = [
    (Section::General, "General"),
    (Section::Install, "Installation"),
    (Section::Shortcuts, "Projects & accounts"),
    (Section::About, "About"),
];

struct Summary {
    projects: usize,
    accounts: String,
    root: Option<String>,
}

pub struct SettingsView {
    ws: WeakEntity<Workspace>,
    data_dir: PathBuf,
    focus: FocusHandle,
    section: Section,
    install: Option<Entity<InstallSection>>,
    lc_on: bool,
    summary: Option<Summary>,
    update_status: Option<String>,
}

impl EventEmitter<DismissEvent> for SettingsView {}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

pub fn open_settings(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    open_settings_at(ws, Section::General, window, cx);
}

pub fn open_settings_at(ws: &mut Workspace, section: Section, window: &mut Window, cx: &mut Context<Workspace>) {
    let me = cx.entity().downgrade();
    let data_dir = ws.data_dir.clone();
    let view = cx.new(|cx| {
        let h = hooks(cx);
        let lc_on = match &h.lc_is_enabled {
            Some(f) => f(cx),
            None => load_lc_enabled(&data_dir),
        };
        let mut v = SettingsView {
            ws: me,
            data_dir,
            focus: cx.focus_handle(),
            section: Section::General,
            install: None,
            lc_on,
            summary: None,
            update_status: None,
        };
        v.load_summary(cx);
        v
    });
    view.update(cx, |v, cx| v.show(section, cx));
    ws.open_overlay(view, window, cx);
}

impl SettingsView {
    fn load_summary(&mut self, cx: &mut Context<Self>) {
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |this, cx| {
            let cfg = cx.background_executor().spawn(async move { load_shortcuts(&data_dir) }).await;
            let _ = this.update(cx, |v, cx| {
                v.summary = Some(Summary {
                    projects: cfg.paths.len(),
                    accounts: account_counts(&cfg.accounts),
                    root: cfg.project_root.filter(|r| !r.is_empty()),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn show(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        // Built afresh each time it is shown, so it checks again, as v1.0.3 did.
        self.install = (section == Section::Install).then(|| {
            let ws = self.ws.clone();
            let data_dir = self.data_dir.clone();
            let host = setup::reopen(cx.entity().downgrade());
            cx.new(|cx| {
                let mut s = InstallSection::new(ws, data_dir, cx);
                s.set_host(host);
                s
            })
        });
        cx.notify();
    }

    fn font(&mut self, action: ShortcutAction, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.ws.update(cx, |ws, cx| ws.run_shortcut(action, window, cx));
        cx.notify();
    }

    fn set_git_fetch(&mut self, on: bool, cx: &mut Context<Self>) {
        let _ = self.ws.update(cx, |ws, cx| {
            ws.store.state.git_auto_fetch = on;
            ws.persist();
            cx.notify();
        });
        cx.notify();
    }

    fn set_lc(&mut self, on: bool, cx: &mut Context<Self>) {
        self.lc_on = match hooks(cx).lc_set_enabled {
            Some(f) => f(on, cx),
            None => {
                // Nothing to switch in this build: remembered for the next launch.
                save_lc_enabled(&self.data_dir, on);
                on
            }
        };
        cx.notify();
    }

    /// Settings makes way for another dialog (one overlay at a time).
    fn hand_over(&mut self, open: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>), window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.ws.update(cx, |ws, cx| open(ws, window, cx));
    }

    fn check_updates(&mut self, cx: &mut Context<Self>) {
        let Some(check) = hooks(cx).check_updates else { return };
        self.update_status = Some("Checking\u{2026}".into());
        cx.notify();
        let task = check(cx);
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |v, cx| {
                v.update_status = Some(update_status_text(&r));
                cx.notify();
            });
        })
        .detach();
    }

    fn general(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let (size, git_fetch) = self
            .ws
            .upgrade()
            .map(|w| {
                let s = &w.read(cx).store.state;
                (s.font_size, s.git_auto_fetch)
            })
            .unwrap_or((FONT_SIZE_DEFAULT, true));
        let step = |id: &'static str, label: &'static str, action: ShortcutAction, cx: &mut Context<Self>| {
            components::small_button(id, label, ButtonKind::Default).on_click(cx.listener(move |v, _, window, cx| v.font(action, window, cx)))
        };
        let stepper = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::SPACE_2)
            .child(step("font-smaller", "-", ShortcutAction::FontSmaller, cx))
            .child(value_text(format!("{size}px")))
            .child(step("font-larger", "+", ShortcutAction::FontLarger, cx))
            .child(step("font-reset", "Reset", ShortcutAction::FontReset, cx));
        let lc_on = self.lc_on;
        div()
            .flex()
            .flex_col()
            .gap(theme::SPACE_3)
            .child(setting_row("Terminal text size", "Applies to every pane. Ctrl + and Ctrl - do the same.", stepper))
            .child(setting_row(
                "Fetch git remotes automatically",
                "While the worktree panel is open, it fetches every few minutes so \"in sync\" is current. Only ever reads the remote.",
                switch("git-fetch-switch", git_fetch).on_click(cx.listener(move |v, _, _, cx| v.set_git_fetch(!git_fetch, cx))),
            ))
            .child(setting_row(
                "Agent CLI (lc)",
                "Lets an agent run `lc` to drive other panes, as the Orchestra does. Panes it drives are marked. Off means nothing is listening.",
                switch("lc-switch", lc_on).on_click(cx.listener(move |v, _, _, cx| v.set_lc(!lc_on, cx))),
            ))
    }

    fn install_section(&mut self) -> gpui::Div {
        let Some(section) = self.install.clone() else { return div() };
        let s2 = section.clone();
        div()
            .flex()
            .flex_col()
            .gap(theme::SPACE_3)
            .child(
                div().flex().justify_end().child(
                    components::small_button("settings-recheck", "Check again", ButtonKind::Default)
                        .on_click(move |_, _, cx| s2.update(cx, |s, cx| s.recheck(cx))),
                ),
            )
            .child(section)
    }

    fn shortcuts_section(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let (projects, accounts, root) = match &self.summary {
            Some(s) => (s.projects.to_string(), s.accounts.clone(), s.root.clone().unwrap_or_else(|| "Not set".into())),
            None => ("\u{2026}".into(), "\u{2026}".into(), "\u{2026}".into()),
        };
        let manage = |id: &'static str, label: &'static str, open: fn(&mut Workspace, &mut Window, &mut Context<Workspace>), cx: &mut Context<Self>| {
            components::small_button(id, label, ButtonKind::Default).on_click(cx.listener(move |v, _, window, cx| v.hand_over(open, window, cx)))
        };
        let with_value = |v: String, b: gpui::Stateful<gpui::Div>| div().flex().flex_none().items_center().gap(theme::SPACE_2).child(value_text(v)).child(b);
        let mut box_ = div()
            .flex()
            .flex_col()
            .gap(theme::SPACE_3)
            .child(setting_row(
                "Projects",
                "Folders you open with one click, or by typing their name in any pane.",
                with_value(projects, manage("manage-projects", "Manage", open_projects, cx)),
            ))
            .child(setting_row(
                "Main projects folder",
                "New projects are created under it, sorted by category.",
                div().max_w(px(280.)).overflow_hidden().whitespace_nowrap().text_ellipsis_start().text_color(theme::fg_muted()).text_size(theme::FS_SM).child(root),
            ))
            .child(setting_row(
                "Accounts",
                "Claude, Codex and Antigravity logins, one folder each. Type the name in a pane to start it.",
                with_value(accounts, manage("manage-accounts", "Manage", open_accounts, cx)),
            ));
        if let Some(open_usage) = hooks(cx).open_usage {
            box_ = box_.child(setting_row(
                "Usage limits",
                "Plan limits per Claude account, live: this session and this week, with reset times.",
                components::small_button("open-usage", "Open", ButtonKind::Default)
                    .on_click(cx.listener(move |v, _, window, cx| v.hand_over(|ws, w, cx| open_usage(ws, w, cx), window, cx))),
            ));
        }
        box_
    }

    fn about_section(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let h = hooks(cx);
        let mut ver = div().flex().flex_none().items_center().gap(theme::SPACE_2).child(value_text(format!("v{}", env!("CARGO_PKG_VERSION"))));
        if let Some(open_notes) = h.open_whats_new {
            ver = ver.child(
                components::small_button("whats-new", "What's new", ButtonKind::Default)
                    .on_click(cx.listener(move |v, _, window, cx| v.hand_over(|ws, w, cx| open_notes(ws, w, cx), window, cx))),
            );
        }
        let mut box_ = div().flex().flex_col().gap(theme::SPACE_3).child(setting_row(
            "Version",
            "Light Code. Free for the community under MIT with the Commons Clause: not for sale.",
            ver,
        ));
        if h.check_updates.is_some() {
            box_ = box_.child(setting_row(
                "Updates",
                "Light Code checks on launch and tells you when a new version is ready.",
                components::small_button("check-updates", "Check for updates", ButtonKind::Default)
                    .on_click(cx.listener(|v, _, _, cx| v.check_updates(cx))),
            ));
            if let Some(s) = &self.update_status {
                box_ = box_.child(div().text_color(theme::fg_muted()).text_size(theme::FS_SM).child(s.clone()));
            }
        }
        box_
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut nav = div().flex().flex_col().flex_none().w(px(190.)).gap(px(2.)).py(theme::SPACE_3).pr(theme::SPACE_2).border_r_1().border_color(theme::border());
        for (i, (id, label)) in SECTIONS.iter().enumerate() {
            let on = *id == self.section;
            let id = *id;
            nav = nav.child(
                div()
                    .id(("set-nav", i))
                    .flex()
                    .items_center()
                    .h(px(30.))
                    .px(theme::SPACE_2)
                    .rounded(theme::RADIUS_MD)
                    .text_size(theme::FS_MD)
                    .when(on, |d| d.bg(theme::bg_active()).text_color(theme::fg()))
                    .when(!on, |d| d.text_color(theme::fg_muted()).hover(|s| s.bg(theme::bg_hover()).text_color(theme::fg())))
                    .child(*label)
                    .on_click(cx.listener(move |v, _, _, cx| v.show(id, cx))),
            );
        }
        let heading = SECTIONS.iter().find(|(s, _)| *s == self.section).map_or("", |(_, l)| l);
        let content = match self.section {
            Section::General => self.general(cx),
            Section::Install => self.install_section(),
            Section::Shortcuts => self.shortcuts_section(cx),
            Section::About => self.about_section(cx),
        };
        let pane = div()
            .id(("set-pane", self.section as usize))
            .flex_1()
            .min_w_0()
            .overflow_y_scroll()
            .p(theme::SPACE_4)
            .child(
                div().mb(theme::SPACE_3).text_color(theme::fg()).text_size(theme::FS_LG).font_weight(gpui::FontWeight::SEMIBOLD).child(heading),
            )
            .child(content);
        let body = div().flex().h(px(520.)).border_t_1().border_color(theme::border()).child(nav).child(pane);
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
                "settings-modal",
                ModalParts {
                    title: Some("Settings".into()),
                    subtitle: Some("Everything Light Code lets you change, and what is installed.".into()),
                    body: body.into_any_element(),
                    footer: None,
                    width: px(860.),
                },
                move |_, cx| {
                    let _ = me.update(cx, |_, cx| cx.emit(DismissEvent));
                },
            ))
    }
}

// ---------- Projects and accounts ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Paths,
    Accounts,
}

struct Editor {
    /// The entry being edited (its index), None for a new one.
    original: Option<usize>,
    name: Entity<TextInput>,
    folder: Entity<TextInput>,
    category: String,
    provider: AccountProvider,
    /// The folder was typed or picked: stop filling it in from the name.
    manual: bool,
    error: String,
    saving: bool,
    _subs: Vec<Subscription>,
}

enum Mode {
    Grid,
    Edit(Box<Editor>),
    Confirm(String),
}

pub struct ShortcutsManager {
    ws: WeakEntity<Workspace>,
    data_dir: PathBuf,
    focus: FocusHandle,
    kind: Kind,
    paths: Vec<PathShortcut>,
    accounts: Vec<AccountShortcut>,
    project_root: String,
    categories: Vec<String>,
    home: String,
    loaded: bool,
    filter: String,
    provider_filter: Option<AccountProvider>,
    status: Option<(String, bool)>,
    setup_open: bool,
    mode: Mode,
    search: Entity<TextInput>,
    cat_input: Entity<TextInput>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for ShortcutsManager {}

impl Focusable for ShortcutsManager {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

pub fn open_projects(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    open_manager(ws, Kind::Paths, window, cx);
}

pub fn open_accounts(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    open_manager(ws, Kind::Accounts, window, cx);
}

fn open_manager(ws: &mut Workspace, kind: Kind, window: &mut Window, cx: &mut Context<Workspace>) {
    let me = cx.entity().downgrade();
    let data_dir = ws.data_dir.clone();
    let view = cx.new(|cx| ShortcutsManager::new(me, data_dir, kind, window, cx));
    ws.open_overlay(view, window, cx);
}

impl ShortcutsManager {
    fn new(ws: WeakEntity<Workspace>, data_dir: PathBuf, kind: Kind, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::new(if kind == Kind::Paths { "Search projects" } else { "Search accounts" }, cx));
        let cat_input = cx.new(|cx| TextInput::new("+ category", cx));
        let subs = vec![
            cx.subscribe_in(&search, window, |m, _, e: &InputEvent, window, cx| match e {
                InputEvent::Changed(t) => {
                    m.filter = t.clone();
                    cx.notify();
                }
                InputEvent::Cancel => m.escape(window, cx),
                InputEvent::Submit(_) => {}
            }),
            cx.subscribe_in(&cat_input, window, |m, _, e: &InputEvent, window, cx| match e {
                InputEvent::Submit(t) => m.add_category(t.clone(), window, cx),
                InputEvent::Cancel => m.escape(window, cx),
                InputEvent::Changed(_) => {}
            }),
        ];
        let mut m = ShortcutsManager {
            ws,
            data_dir,
            focus: cx.focus_handle(),
            kind,
            paths: Vec::new(),
            accounts: Vec::new(),
            project_root: String::new(),
            categories: Vec::new(),
            home: home_dir(),
            loaded: false,
            filter: String::new(),
            provider_filter: None,
            status: None,
            setup_open: false,
            mode: Mode::Grid,
            search,
            cat_input,
            _subs: subs,
        };
        m.load(cx);
        m
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |this, cx| {
            let cfg = cx.background_executor().spawn(async move { load_shortcuts(&data_dir) }).await;
            let _ = this.update(cx, |m, cx| {
                let first = !m.loaded;
                m.paths = cfg.paths;
                m.accounts = cfg.accounts;
                m.project_root = cfg.project_root.unwrap_or_default();
                m.categories = cfg.categories.unwrap_or_default();
                m.loaded = true;
                if first {
                    m.setup_open = m.project_root.is_empty() && m.kind == Kind::Paths;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn config(&self) -> ShortcutsConfig {
        ShortcutsConfig {
            version: 1,
            paths: self.paths.clone(),
            accounts: self.accounts.clone(),
            project_root: (!self.project_root.is_empty()).then(|| self.project_root.clone()),
            categories: (!self.categories.is_empty()).then(|| self.categories.clone()),
        }
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool, cx: &mut Context<Self>) {
        self.status = Some((text.into(), error));
        cx.notify();
    }

    /// Save everything, then `then(errors)`; errors is empty on success.
    fn persist(&mut self, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, Vec<String>, &mut Context<Self>) + 'static) {
        let cfg = self.config();
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let places = shortcut_places(&data_dir);
                    let policy = if WINDOWS { effective_execution_policy() } else { None };
                    save_shortcuts(&cfg, &places, policy.as_deref())
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                let errors = if result.ok {
                    m.after_save(&result, cx);
                    Vec::new()
                } else {
                    result.errors.clone()
                };
                then(m, errors, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn after_save(&mut self, r: &SaveResult, cx: &mut Context<Self>) {
        let (text, err) = saved_text(r);
        self.set_status(text, err, cx);
        let ws = self.ws.clone();
        for &id in &r.guides {
            let Some(g) = model::guides::guide(id) else { continue };
            let w = ws.clone();
            let action: ToastAction = Rc::new(move |window, cx| {
                let _ = w.update(cx, |ws, cx| guide::open_guide(ws, id, window, cx));
            });
            let _ = ws.update(cx, |ws, cx| {
                ws.toast_with(
                    Tone::Warning,
                    g.title,
                    Some("Your shortcuts are saved and work in Light Code panes.".into()),
                    Some(("How to fix".into(), action)),
                    cx,
                );
            });
        }
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Grid => cx.emit(DismissEvent),
            _ => self.back_to_grid(window, cx),
        }
    }

    fn back_to_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = Mode::Grid;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    // ---------- Open ----------

    fn open_project(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.paths.get(i).cloned() else { return };
        let _ = self.ws.update(cx, |ws, cx| {
            ws.close_overlay(window, cx);
            let tab = TabState { id: store::new_id("t"), name: p.name, project_path: p.path, layout: LayoutNode::pane(store::new_id("p")) };
            ws.open_tab(tab, window, cx);
        });
    }

    /// A new tab in the current project folder, with the account's shortcut typed in.
    fn start_account(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.accounts.get(i).cloned() else { return };
        let home = self.home.clone();
        let _ = self.ws.update(cx, |ws, cx| {
            ws.close_overlay(window, cx);
            let folder = ws.store.active_tab().map(|t| t.project_path.clone()).filter(|p| !p.is_empty()).unwrap_or(home);
            setup::run_in_new_tab(ws, &a.name, &folder, &a.name, window, cx);
        });
    }

    fn delete(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let before = (self.paths.clone(), self.accounts.clone());
        match self.kind {
            Kind::Paths => self.paths.retain(|p| p.name != name),
            Kind::Accounts => self.accounts.retain(|a| a.name != name),
        }
        self.back_to_grid(window, cx);
        self.persist(cx, move |m, errors, cx| {
            if errors.is_empty() {
                m.set_status(format!("\"{name}\" deleted."), false, cx);
            } else {
                (m.paths, m.accounts) = before;
                m.set_status(errors.join(" \u{00b7} "), true, cx);
            }
        });
    }

    // ---------- Editing ----------

    fn edit(&mut self, original: Option<usize>, preset_category: Option<String>, preset_provider: Option<AccountProvider>, window: &mut Window, cx: &mut Context<Self>) {
        let (name, folder, category, provider) = match self.kind {
            Kind::Paths => {
                let p = original.and_then(|i| self.paths.get(i));
                (
                    p.map(|p| p.name.clone()).unwrap_or_default(),
                    p.map(|p| p.path.clone()).unwrap_or_default(),
                    p.and_then(|p| p.category.clone()).or(preset_category).unwrap_or_default(),
                    AccountProvider::Claude,
                )
            }
            Kind::Accounts => {
                let a = original.and_then(|i| self.accounts.get(i));
                (
                    a.map(|a| a.name.clone()).unwrap_or_default(),
                    a.map(|a| a.config_dir.clone()).unwrap_or_default(),
                    String::new(),
                    a.map(|a| a.provider()).or(preset_provider).unwrap_or_default(),
                )
            }
        };
        let name_in = cx.new(|cx| {
            let mut t = TextInput::new("name, e.g. shop or work", cx);
            t.set_text(&name, cx);
            t
        });
        let folder_placeholder = match self.kind {
            Kind::Paths if !self.project_root.is_empty() => "type a name, the folder fills in",
            Kind::Paths => {
                if WINDOWS {
                    "C:\\path\\to\\project"
                } else {
                    "~/path/to/project"
                }
            }
            Kind::Accounts => {
                if WINDOWS {
                    "C:\\Users\\you\\.claude-work"
                } else {
                    "~/.claude-work"
                }
            }
        };
        let folder_in = cx.new(|cx| {
            let mut t = TextInput::new(folder_placeholder, cx);
            t.set_text(&folder, cx);
            t
        });
        let subs = vec![
            cx.subscribe_in(&name_in, window, |m, _, e: &InputEvent, window, cx| match e {
                InputEvent::Changed(_) => m.refresh_auto(cx),
                InputEvent::Submit(_) => m.save_edit(window, cx),
                InputEvent::Cancel => m.back_to_grid(window, cx),
            }),
            cx.subscribe_in(&folder_in, window, |m, _, e: &InputEvent, window, cx| match e {
                InputEvent::Changed(t) => {
                    if let Mode::Edit(ed) = &mut m.mode {
                        ed.manual = !t.trim().is_empty();
                    }
                    m.refresh_auto(cx);
                }
                InputEvent::Submit(_) => m.save_edit(window, cx),
                InputEvent::Cancel => m.back_to_grid(window, cx),
            }),
        ];
        let fresh = original.is_none();
        let h = name_in.focus_handle(cx);
        self.mode = Mode::Edit(Box::new(Editor {
            original,
            name: name_in,
            folder: folder_in,
            category,
            provider,
            manual: !fresh || !folder.is_empty(),
            error: String::new(),
            saving: false,
            _subs: subs,
        }));
        self.refresh_auto(cx);
        window.focus(&h, cx);
        cx.notify();
    }

    /// The folder a fresh entry gets from its name, or None when there is none.
    fn auto_folder(&self, ed: &Editor, name: &str) -> Option<String> {
        if name.is_empty() {
            return None;
        }
        match self.kind {
            Kind::Paths => (!self.project_root.is_empty())
                .then(|| project_target(&self.project_root, Some(ed.category.as_str()).filter(|c| !c.is_empty()), name, SEP)),
            Kind::Accounts => (!self.home.is_empty()).then(|| account_target(&self.home, name, SEP, ed.provider.def().dir_prefix)),
        }
    }

    fn refresh_auto(&mut self, cx: &mut Context<Self>) {
        let Mode::Edit(ed) = &self.mode else { return };
        if ed.manual {
            return;
        }
        let name = ed.name.read(cx).text().trim().to_string();
        if let Some(auto) = self.auto_folder(ed, &name) {
            ed.folder.update(cx, |f, cx| f.set_text(&auto, cx));
        }
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |m, cx| {
                if let Mode::Edit(ed) = &mut m.mode {
                    ed.manual = true;
                    ed.folder.update(cx, |f, cx| f.set_text(&dir.to_string_lossy(), cx));
                }
            });
        })
        .detach();
    }

    fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.kind;
        let Mode::Edit(ed) = &mut self.mode else { return };
        if ed.saving {
            return;
        }
        let n = ed.name.read(cx).text().trim().to_string();
        let f = ed.folder.read(cx).text().trim().to_string();
        if n.is_empty() {
            ed.error = "Give it a name.".into();
            let h = ed.name.focus_handle(cx);
            window.focus(&h, cx);
            cx.notify();
            return;
        }
        if f.is_empty() {
            ed.error = "Choose a folder.".into();
            let h = ed.folder.focus_handle(cx);
            window.focus(&h, cx);
            cx.notify();
            return;
        }
        ed.saving = true;
        let original = ed.original;
        let before = (self.paths.clone(), self.accounts.clone());
        match kind {
            Kind::Paths => {
                let next = PathShortcut { name: n, path: f, category: Some(ed.category.clone()).filter(|c| !c.is_empty()) };
                match original.and_then(|i| self.paths.get_mut(i)) {
                    Some(slot) => *slot = next,
                    None => self.paths.push(next),
                }
            }
            Kind::Accounts => {
                let provider = ed.provider;
                let next = AccountShortcut { name: n, config_dir: f, provider: (provider != AccountProvider::Claude).then_some(provider) };
                match original.and_then(|i| self.accounts.get_mut(i)) {
                    Some(slot) => *slot = next,
                    None => self.accounts.push(next),
                }
            }
        }
        // The view's own focus: the editor's fields go with it, and Escape
        // must still close the dialog.
        window.focus(&self.focus, cx);
        cx.notify();
        self.persist(cx, move |m, errors, cx| {
            if errors.is_empty() {
                m.mode = Mode::Grid;
            } else {
                (m.paths, m.accounts) = before;
                if let Mode::Edit(ed) = &mut m.mode {
                    ed.saving = false;
                    ed.error = errors.join(" \u{00b7} ");
                }
            }
            cx.notify();
        });
    }

    // ---------- Main folder & categories ----------

    fn choose_root(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |m, cx| {
                m.project_root = dir.to_string_lossy().into_owned();
                let learned = learn_categories(&m.project_root, &mut m.paths, &mut m.categories, WINDOWS);
                m.setup_open = true;
                m.persist(cx, move |m, errors, cx| {
                    if !errors.is_empty() {
                        m.set_status(errors.join(" \u{00b7} "), true, cx);
                    } else if learned > 0 {
                        m.set_status(format!("Main folder set. {learned} project(s) sorted into categories from their folders."), false, cx);
                    }
                });
            });
        })
        .detach();
    }

    fn clear_root(&mut self, cx: &mut Context<Self>) {
        self.project_root.clear();
        self.persist(cx, |_, _, _| {});
    }

    fn remove_category(&mut self, c: String, cx: &mut Context<Self>) {
        let used = self.paths.iter().filter(|p| p.category.as_deref() == Some(c.as_str())).count();
        if used > 0 {
            self.set_status(format!("\"{c}\" still has {used} project(s), move them to another category first."), true, cx);
            return;
        }
        self.categories.retain(|k| *k != c);
        self.persist(cx, |_, _, _| {});
    }

    fn add_category(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = text.trim().to_string();
        if name.is_empty() {
            return;
        }
        if !is_valid_category(&name) {
            self.set_status(format!("\"{name}\" can't be a folder name (no \\ / : * ? \" < > |, no trailing dot or space)."), true, cx);
            return;
        }
        if self.categories.iter().any(|c| c.eq_ignore_ascii_case(&name)) {
            self.set_status(format!("Category \"{name}\" already exists."), true, cx);
            return;
        }
        self.categories.push(name);
        self.cat_input.update(cx, |t, cx| t.reset(window, cx));
        self.setup_open = true;
        self.persist(cx, |_, _, _| {});
    }

    // ---------- Import ----------

    fn run_import(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_executor()
                .spawn(async {
                    let (docs, home, style) = (setup::documents_dir(), PathBuf::from(home_dir()), Style::host());
                    parse_profiles(&import_candidates(style, &docs, &home), &home, style)
                })
                .await;
            let _ = this.update(cx, |m, cx| m.merge_import(r, cx));
        })
        .detach();
    }

    fn merge_import(&mut self, r: ImportResult, cx: &mut Context<Self>) {
        let added = match self.kind {
            Kind::Paths => {
                let incoming: Vec<&str> = r.paths.iter().map(|p| p.name.as_str()).collect();
                let new = new_entries(self.paths.iter().map(|p| p.name.as_str()), &incoming);
                self.paths.extend(new.iter().map(|&i| r.paths[i].clone()));
                new.len()
            }
            Kind::Accounts => {
                let incoming: Vec<&str> = r.accounts.iter().map(|a| a.name.as_str()).collect();
                let new = new_entries(self.accounts.iter().map(|a| a.name.as_str()), &incoming);
                self.accounts.extend(new.iter().map(|&i| r.accounts[i].clone()));
                new.len()
            }
        };
        if added == 0 {
            let (text, err) = import_nothing_text(&r);
            self.set_status(text, err, cx);
            return;
        }
        self.persist(cx, move |m, errors, cx| {
            if errors.is_empty() {
                m.set_status(format!("{added} imported from {PROFILE_LABEL}."), false, cx);
            } else {
                m.load(cx);
                m.set_status(errors.join(" \u{00b7} "), true, cx);
            }
        });
    }

    // ---------- Drawing ----------

    #[allow(clippy::too_many_arguments)]
    fn card(
        &self,
        id: SharedString,
        top: String,
        name: String,
        sub: String,
        color: Hsla,
        on_open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        on_edit: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        on_delete: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let tool = |id: SharedString, glyph: &'static str| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(theme::RADIUS_SM)
                .text_size(theme::FS_SM)
                .text_color(theme::fg_muted())
                .hover(|s| s.bg(theme::bg_active()).text_color(theme::fg()))
                .child(glyph)
        };
        let tools = div()
            .absolute()
            .top(px(6.))
            .right(px(6.))
            .flex()
            .gap(px(2.))
            .opacity(0.)
            .group_hover("pf-card", |s| s.opacity(1.))
            .child(tool(format!("{id}-edit").into(), "\u{270E}").on_click(cx.listener(move |m, _, w, cx| {
                cx.stop_propagation();
                on_edit(m, w, cx);
            })))
            .child(tool(format!("{id}-del").into(), "\u{2715}").on_click(cx.listener(move |m, _, w, cx| {
                cx.stop_propagation();
                on_delete(m, w, cx);
            })));
        card_shell(id)
            .group("pf-card")
            .bg(theme::bg_raised())
            .hover(|s| s.bg(theme::bg_hover()).border_color(theme::border_strong()))
            .child(tools)
            .child(card_top(top))
            .child(avatar(initials(&name), color, theme::on_accent()))
            .child(div().max_w_full().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(theme::FS_MD).child(name))
            // A long path keeps its end, the part that tells two projects apart.
            .child(div().max_w_full().overflow_hidden().whitespace_nowrap().text_ellipsis_start().text_size(theme::FS_XS).text_color(theme::fg_subtle()).child(sub))
            .on_click(cx.listener(move |m, _, w, cx| on_open(m, w, cx)))
    }

    fn add_card(&self, id: SharedString, on_add: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        card_shell(id)
            .border_dashed()
            .hover(|s| s.bg(theme::bg_hover()).border_color(theme::border_strong()))
            .child(card_top("Add".into()))
            .child(avatar("+".into(), theme::bg_active(), theme::fg_muted()))
            .child(div().text_size(theme::FS_XS).text_color(theme::fg_subtle()).child("New"))
            .on_click(cx.listener(move |m, _, w, cx| on_add(m, w, cx)))
    }

    fn render_bar(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let mut bar = div().flex().flex_none().items_center().gap(theme::SPACE_2).child(div().flex_1().min_w(px(120.)).child(field_box(&self.search, px(28.), window, cx)));
        match self.kind {
            Kind::Accounts => {
                let mut s = seg();
                let options: Vec<(Option<AccountProvider>, &str)> =
                    std::iter::once((None, "All")).chain(PROVIDERS.iter().map(|p| (Some(p.id), p.label))).collect();
                for (i, (p, label)) in options.into_iter().enumerate() {
                    s = s.child(seg_button(("pf-filter", i), self.provider_filter == p, px(22.)).child(label).on_click(cx.listener(move |m, _, _, cx| {
                        m.provider_filter = p;
                        cx.notify();
                    })));
                }
                bar = bar.child(s);
            }
            Kind::Paths => {
                bar = bar.child(components::small_button("pf-setup-btn", "Folder & categories", ButtonKind::Default).on_click(cx.listener(|m, _, _, cx| {
                    m.setup_open = !m.setup_open;
                    cx.notify();
                })));
            }
        }
        let label = if self.kind == Kind::Paths { "+ Add project" } else { "+ Add account" };
        bar.child(components::small_button("pf-add-btn", label, ButtonKind::Primary).on_click(cx.listener(|m, _, w, cx| {
            let preset = m.provider_filter;
            m.edit(None, None, preset, w, cx);
        })))
    }

    fn render_setup(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let label = |t: &'static str| div().flex_none().w(px(80.)).text_size(theme::FS_XS).font_weight(gpui::FontWeight::SEMIBOLD).text_color(theme::fg_muted()).child(t);
        let has_root = !self.project_root.is_empty();
        let mut root_line = div()
            .flex()
            .items_center()
            .gap(theme::SPACE_2)
            .min_w_0()
            .child(label("Main folder"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(theme::FS_SM)
                    .when(has_root, |d| d.text_color(theme::fg()))
                    .when(!has_root, |d| d.text_color(theme::fg_muted()).italic())
                    .child(if has_root { self.project_root.clone() } else { "Not set: new projects need a folder chosen by hand".into() }),
            )
            .child(
                secondary_button("pf-choose-root", if has_root { "Change\u{2026}" } else { "Choose\u{2026}" })
                    .on_click(cx.listener(|m, _, _, cx| m.choose_root(cx))),
            );
        if has_root {
            root_line = root_line.child(components::icon_button("pf-clear-root", "\u{2715}").on_click(cx.listener(|m, _, _, cx| m.clear_root(cx))));
        }
        let mut chips = div().flex_1().flex().flex_wrap().items_center().gap(theme::SPACE_1).min_w_0();
        for (i, c) in self.categories.iter().enumerate() {
            let used = self.paths.iter().filter(|p| p.category.as_deref() == Some(c.as_str())).count();
            let text = if used > 0 { format!("{c} \u{00b7} {used}") } else { c.clone() };
            let c2 = c.clone();
            chips = chips.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .pl(theme::SPACE_2)
                    .pr(px(2.))
                    .py(px(1.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::bg())
                    .text_size(theme::FS_XS)
                    .text_color(theme::fg())
                    .child(text)
                    .child(
                        div()
                            .id(("pf-cat-x", i))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(16.))
                            .rounded(px(8.))
                            .text_color(theme::fg_muted())
                            .hover(|s| s.bg(theme::bg_hover()).text_color(theme::fg()))
                            .child("\u{00d7}")
                            .on_click(cx.listener(move |m, _, _, cx| m.remove_category(c2.clone(), cx))),
                    ),
            );
        }
        let focused = self.cat_input.focus_handle(cx).is_focused(window);
        chips = chips.child(
            div()
                .w(px(110.))
                .h(px(22.))
                .px(theme::SPACE_2)
                .flex()
                .items_center()
                .rounded(px(10.))
                .border_1()
                .when(focused, |d| d.border_color(theme::accent()))
                .when(!focused, |d| d.border_dashed().border_color(theme::border()))
                .text_size(theme::FS_XS)
                .overflow_hidden()
                .child(self.cat_input.clone()),
        );
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(theme::SPACE_2)
            .pb(theme::SPACE_3)
            .border_b_1()
            .border_color(theme::border())
            .child(root_line)
            .child(div().flex().items_center().gap(theme::SPACE_2).min_w_0().child(label("Categories")).child(chips))
    }

    fn render_grid(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let grid = || div().grid().grid_cols(5).gap(theme::SPACE_3);
        let mut col = div().flex().flex_col();
        let empty = |t: &'static str| div().py(theme::SPACE_4).text_color(theme::fg_muted()).text_size(theme::FS_SM).child(t);
        match self.kind {
            Kind::Paths => {
                let Some(groups) = group_projects(&self.paths, &self.categories, &self.filter) else {
                    return col.child(empty("No project matches."));
                };
                let grouped = !self.categories.is_empty();
                for (gi, (cat, list)) in groups.into_iter().enumerate() {
                    if grouped {
                        col = col.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(theme::SPACE_2)
                                .mt(if gi == 0 { px(0.) } else { theme::SPACE_4 })
                                .mb(theme::SPACE_2)
                                .text_color(theme::fg_subtle())
                                .text_size(theme::FS_XS)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(if cat.is_empty() { "OTHER".to_string() } else { cat.to_uppercase() })
                                .child(div().font_weight(gpui::FontWeight::NORMAL).child(list.len().to_string())),
                        );
                    }
                    let mut g = grid();
                    for i in list {
                        let p = &self.paths[i];
                        g = g.child(self.card(
                            format!("pf-p-{i}").into(),
                            p.category.clone().unwrap_or_else(|| "Project".into()),
                            p.name.clone(),
                            p.path.clone(),
                            theme::c(color_for(&p.name)),
                            move |m, w, cx| m.open_project(i, w, cx),
                            move |m, w, cx| m.edit(Some(i), None, None, w, cx),
                            move |m, _, cx| {
                                if let Some(p) = m.paths.get(i) {
                                    m.mode = Mode::Confirm(p.name.clone());
                                    cx.notify();
                                }
                            },
                            cx,
                        ));
                    }
                    let preset = (!cat.is_empty()).then_some(cat.clone());
                    g = g.child(self.add_card(format!("pf-add-{gi}").into(), move |m, w, cx| m.edit(None, preset.clone(), None, w, cx), cx));
                    col = col.child(g);
                }
            }
            Kind::Accounts => {
                let shown = filter_accounts(&self.accounts, self.provider_filter, &self.filter);
                if !self.filter.trim().is_empty() && shown.is_empty() {
                    col = col.child(empty("No account matches."));
                }
                let mut g = grid();
                for i in shown {
                    let a = &self.accounts[i];
                    let p = a.provider();
                    g = g.child(self.card(
                        format!("pf-a-{i}").into(),
                        p.def().label.to_string(),
                        a.name.clone(),
                        a.config_dir.clone(),
                        theme::c(provider_color(p)),
                        move |m, w, cx| m.start_account(i, w, cx),
                        move |m, w, cx| m.edit(Some(i), None, None, w, cx),
                        move |m, _, cx| {
                            if let Some(a) = m.accounts.get(i) {
                                m.mode = Mode::Confirm(a.name.clone());
                                cx.notify();
                            }
                        },
                        cx,
                    ));
                }
                let preset = self.provider_filter;
                g = g.child(self.add_card("pf-add-a".into(), move |m, w, cx| m.edit(None, None, preset, w, cx), cx));
                col = col.child(g);
            }
        }
        col
    }

    fn render_editor(&mut self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let Mode::Edit(ed) = &self.mode else { return div() };
        let fresh = ed.original.is_none();
        let heading = match (self.kind, ed.original) {
            (Kind::Paths, None) => "New project".to_string(),
            (Kind::Accounts, None) => "New account".to_string(),
            (Kind::Paths, Some(i)) => format!("Edit {}", self.paths.get(i).map_or("", |p| p.name.as_str())),
            (Kind::Accounts, Some(i)) => format!("Edit {}", self.accounts.get(i).map_or("", |a| a.name.as_str())),
        };
        let label = |t: &'static str| div().text_color(theme::fg_muted()).text_size(theme::FS_SM).font_weight(gpui::FontWeight::SEMIBOLD).child(t);
        let hint = |t: String| div().text_color(theme::fg_subtle()).text_size(theme::FS_SM).line_height(px(18.)).child(t);
        let field = |l: &'static str| div().flex().flex_col().gap(px(6.)).child(label(l));

        let mut form = div()
            .flex()
            .flex_col()
            .gap(theme::SPACE_4)
            .w_full()
            .max_w(px(520.))
            .mx_auto()
            .child(div().text_color(theme::fg()).text_size(theme::FS_LG).font_weight(gpui::FontWeight::SEMIBOLD).child(heading))
            .child(
                field("Name")
                    .child(field_box(&ed.name, px(30.), window, cx))
                    .child(hint("Letters, digits, - and _. This is also the command you type in a pane.".into())),
            );

        match self.kind {
            Kind::Paths if !self.categories.is_empty() => {
                let mut options: Vec<String> = std::iter::once(String::new()).chain(self.categories.iter().cloned()).collect();
                if !ed.category.is_empty() && !self.categories.contains(&ed.category) {
                    options.push(ed.category.clone());
                }
                let mut s = seg().flex_wrap();
                for (i, c) in options.into_iter().enumerate() {
                    let on = c == ed.category;
                    let label = if c.is_empty() { "None".to_string() } else { c.clone() };
                    s = s.child(seg_button(("pf-cat-opt", i), on, px(26.)).px(theme::SPACE_3).child(label).on_click(cx.listener(move |m, _, _, cx| {
                        if let Mode::Edit(ed) = &mut m.mode {
                            ed.category = c.clone();
                        }
                        m.refresh_auto(cx);
                        cx.notify();
                    })));
                }
                let h = if fresh { "Also the sub-folder it is created in." } else { "Moving a saved project to another category does not move its folder." };
                form = form.child(field("Category").child(div().flex().child(s)).child(hint(h.into())));
            }
            Kind::Paths => {}
            Kind::Accounts => {
                let mut s = seg();
                for (i, p) in PROVIDERS.iter().enumerate() {
                    let id = p.id;
                    s = s.child(
                        seg_button(("pf-provider", i), ed.provider == id, px(26.))
                            .px(theme::SPACE_3)
                            .child(dot(theme::c(provider_color(id))))
                            .child(p.label)
                            .on_click(cx.listener(move |m, _, _, cx| {
                                if let Mode::Edit(ed) = &mut m.mode {
                                    ed.provider = id;
                                }
                                m.refresh_auto(cx);
                                cx.notify();
                            })),
                    );
                }
                form = form.child(field("Agent").child(div().flex().child(s)).child(hint(ed.provider.def().note.into())));
            }
        }

        let mut folder = field("Folder").child(
            div()
                .flex()
                .gap(theme::SPACE_2)
                .child(div().flex_1().min_w_0().child(field_box(&ed.folder, px(30.), window, cx)))
                .child(components::button("pf-browse", "Browse\u{2026}", ButtonKind::Default).h(px(30.)).on_click(cx.listener(|m, _, _, cx| m.browse(cx)))),
        );
        if fresh {
            folder = folder.child(hint("Filled in from the name; created on save if it does not exist.".into()));
        }
        let save_label = if ed.saving { "Saving\u{2026}" } else { "Save" };
        form.child(folder)
            .child(div().min_h(px(16.)).text_color(theme::danger_text()).text_size(theme::FS_SM).child(ed.error.clone()))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(theme::SPACE_2)
                    .child(components::button("pf-cancel", "Cancel", ButtonKind::Default).on_click(cx.listener(|m, _, w, cx| m.back_to_grid(w, cx))))
                    .child(components::button("pf-save", save_label, ButtonKind::Primary).on_click(cx.listener(|m, _, w, cx| m.save_edit(w, cx)))),
            )
    }

    fn render_confirm(&mut self, name: &str, cx: &mut Context<Self>) -> gpui::Div {
        let n = name.to_string();
        div().flex().flex_1().items_center().justify_center().child(
            div()
                .flex()
                .flex_col()
                .gap(theme::SPACE_4)
                .p(theme::SPACE_4)
                .w(px(420.))
                .border_1()
                .border_color(theme::border_strong())
                .rounded(theme::RADIUS_LG)
                .bg(theme::bg_raised())
                .child(div().text_color(theme::fg()).child(format!("Delete \"{name}\"? Its folder and files are kept.")))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(theme::SPACE_2)
                        .child(components::button("pf-confirm-no", "Cancel", ButtonKind::Default).on_click(cx.listener(|m, _, w, cx| m.back_to_grid(w, cx))))
                        .child(
                            components::button("pf-confirm-yes", "Delete", ButtonKind::Danger)
                                .on_click(cx.listener(move |m, _, w, cx| m.delete(n.clone(), w, cx))),
                        ),
                ),
        )
    }
}

fn card_shell(id: SharedString) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .flex()
        .flex_col()
        .items_center()
        .gap(theme::SPACE_2)
        .min_w_0()
        .pt(theme::SPACE_3)
        .px(theme::SPACE_3)
        .pb(theme::SPACE_4)
        .border_1()
        .border_color(theme::border())
        .rounded(theme::RADIUS_LG)
        .text_color(theme::fg())
}

fn card_top(text: String) -> gpui::Div {
    div()
        .max_w_full()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_size(theme::FS_SM)
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text)
}

fn avatar(text: String, bg: Hsla, fg: Hsla) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(64.))
        .my(theme::SPACE_1)
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(px(22.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text)
}

impl Render for ShortcutsManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, subtitle) = match self.kind {
            Kind::Paths => ("Projects", "Click a project to open it in a new tab, or type its name in any pane to jump there."),
            Kind::Accounts => ("Accounts", "Click an account to start it in a new tab, or type its name in any pane."),
        };
        let confirm = match &self.mode {
            Mode::Confirm(n) => Some(n.clone()),
            _ => None,
        };
        let inner = if let Some(n) = confirm {
            self.render_confirm(&n, cx)
        } else if matches!(self.mode, Mode::Edit(_)) {
            div().flex().flex_col().flex_1().min_h_0().child(div().id("pf-form").flex_1().min_h_0().overflow_y_scroll().child(self.render_editor(window, cx)))
        } else {
            let mut d = div().flex().flex_col().flex_1().min_h_0().gap(theme::SPACE_3).child(self.render_bar(window, cx));
            if self.kind == Kind::Paths && self.setup_open {
                d = d.child(self.render_setup(window, cx));
            }
            let grid = if self.loaded { self.render_grid(cx) } else { div() };
            d.child(div().id("pf-scroll").flex_1().min_h_0().overflow_y_scroll().pt(px(2.)).pb(theme::SPACE_2).child(grid))
        };
        let body = div().flex().flex_col().h(px(520.)).child(inner);

        let (status, err) = self.status.clone().unwrap_or_default();
        let footer = div()
            .flex()
            .flex_1()
            .items_center()
            .gap(theme::SPACE_2)
            .child(secondary_button("pf-import", format!("Import from {PROFILE_LABEL}")).on_click(cx.listener(|m, _, _, cx| m.run_import(cx))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(theme::FS_XS)
                    .text_color(if err { theme::danger_text() } else { theme::fg_muted() })
                    .child(status),
            )
            .child(components::button("pf-done", "Done", ButtonKind::Primary).on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))));
        let me = cx.entity().downgrade();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|m, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    m.escape(window, cx);
                }
            }))
            .child(components::modal(
                "profiles-modal",
                ModalParts {
                    title: Some(title.into()),
                    subtitle: Some(subtitle.into()),
                    body: body.into_any_element(),
                    footer: Some(footer.into_any_element()),
                    width: px(820.),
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

    fn p(name: &str, path: &str, cat: Option<&str>) -> PathShortcut {
        PathShortcut { name: name.into(), path: path.into(), category: cat.map(Into::into) }
    }

    fn a(name: &str, provider: Option<AccountProvider>) -> AccountShortcut {
        AccountShortcut { name: name.into(), config_dir: format!("/h/.x-{name}"), provider }
    }

    #[test]
    fn initials_split_words_and_camel_case() {
        assert_eq!(initials("shop"), "SH");
        assert_eq!(initials("myShop"), "MS");
        assert_eq!(initials("light-code"), "LC");
        assert_eq!(initials("a_b.c"), "AB");
        assert_eq!(initials("x"), "X");
    }

    #[test]
    fn colours_are_steady_and_case_blind() {
        assert_eq!(color_for("Shop"), color_for("shop"));
        assert!(AVATAR_COLORS.contains(&color_for("anything")));
        // The TS hash: h = (h * 31 + code) >>> 0 over "ab" = 97*31+98 = 3105, % 8 = 1.
        assert_eq!(color_for("ab"), AVATAR_COLORS[1]);
    }

    #[test]
    fn account_counts_follow_provider_order() {
        assert_eq!(account_counts(&[]), "None yet");
        let list = [a("x", Some(AccountProvider::Codex)), a("y", None), a("z", None)];
        assert_eq!(account_counts(&list), "2 Claude \u{00b7} 1 Codex");
    }

    #[test]
    fn projects_without_categories_are_one_group() {
        let paths = [p("a", "/a", None), p("b", "/b", None)];
        assert_eq!(group_projects(&paths, &[], ""), Some(vec![(String::new(), vec![0, 1])]));
        // No projects yet: still one (empty) group, for the Add card.
        assert_eq!(group_projects(&[], &[], ""), Some(vec![(String::new(), vec![])]));
    }

    #[test]
    fn categories_group_and_other_shows_only_when_used() {
        let cats = vec!["web".to_string(), "tools".to_string()];
        let paths = [p("a", "/a", Some("web")), p("b", "/b", Some("gone"))];
        assert_eq!(
            group_projects(&paths, &cats, ""),
            Some(vec![("web".into(), vec![0]), ("tools".into(), vec![]), (String::new(), vec![1])])
        );
        let only_web = [p("a", "/a", Some("web"))];
        assert_eq!(group_projects(&only_web, &cats, ""), Some(vec![("web".into(), vec![0]), ("tools".into(), vec![])]));
    }

    #[test]
    fn searching_hides_empty_groups_and_says_when_nothing_matches() {
        let cats = vec!["web".to_string(), "tools".to_string()];
        let paths = [p("shop", "/w/shop", Some("web")), p("cli", "/t/cli", Some("tools"))];
        assert_eq!(group_projects(&paths, &cats, " SHOP "), Some(vec![("web".into(), vec![0])]));
        assert_eq!(group_projects(&paths, &cats, "/t/"), Some(vec![("tools".into(), vec![1])]));
        assert_eq!(group_projects(&paths, &cats, "nothing"), None);
    }

    #[test]
    fn accounts_filter_by_provider_and_text() {
        let list = [a("work", None), a("home", Some(AccountProvider::Codex)), a("agy", Some(AccountProvider::Antigravity))];
        assert_eq!(filter_accounts(&list, None, ""), vec![0, 1, 2]);
        assert_eq!(filter_accounts(&list, Some(AccountProvider::Claude), ""), vec![0]);
        assert_eq!(filter_accounts(&list, None, "HOM"), vec![1]);
        assert_eq!(filter_accounts(&list, Some(AccountProvider::Codex), "work"), Vec::<usize>::new());
    }

    #[test]
    fn choosing_a_root_learns_categories_from_folders() {
        let mut paths = vec![
            p("shop", r"C:\Dev\Web\shop", None),
            p("blog", r"C:\dev\web\blog", None),
            p("cli", r"C:\Dev\Tools\cli", None),
            p("deep", r"C:\Dev\a\b\deep", None),
            p("flat", r"C:\Dev\flat", None),
            p("kept", r"C:\Dev\Web\kept", Some("Mine")),
            p("away", r"D:\other\x\y", None),
        ];
        let mut cats = vec!["web".to_string()];
        let n = learn_categories(r"C:\Dev\", &mut paths, &mut cats, true);
        assert_eq!(n, 3);
        assert_eq!(cats, vec!["web".to_string(), "Tools".to_string()]);
        assert_eq!(paths[0].category.as_deref(), Some("web"));
        assert_eq!(paths[1].category.as_deref(), Some("web"));
        assert_eq!(paths[2].category.as_deref(), Some("Tools"));
        assert_eq!(paths[3].category, None);
        assert_eq!(paths[4].category, None);
        assert_eq!(paths[5].category.as_deref(), Some("Mine"));
        assert_eq!(paths[6].category, None);
    }

    #[test]
    fn import_adds_only_new_names_once() {
        assert_eq!(new_entries(["Shop"], &["shop", "blog", "BLOG", "cli"]), vec![1, 3]);
    }

    #[test]
    fn import_and_save_messages() {
        let none = ImportResult::default();
        assert_eq!(import_nothing_text(&none).0, format!("There is no {PROFILE_LABEL} on this computer yet, so there is nothing to import."));
        let found = ImportResult { found: 2, ..Default::default() };
        assert_eq!(import_nothing_text(&found), (format!("No new entries found in {PROFILE_LABEL}."), false));
        let bad = ImportResult { found: 1, unreadable: vec!["a: denied".into(), "b: locked".into()], ..Default::default() };
        assert_eq!(import_nothing_text(&bad), ("Could not read a: denied \u{00b7} b: locked".into(), true));
        let ok = SaveResult { ok: true, ..Default::default() };
        assert!(!saved_text(&ok).1);
        let warn = SaveResult { ok: true, warnings: vec!["x".into(), "y".into()], ..Default::default() };
        assert_eq!(saved_text(&warn), ("x \u{00b7} y".into(), true));
    }

    #[test]
    fn update_texts() {
        assert_eq!(update_status_text(&UpdateCheck::Available("1.1.0".into())), "v1.1.0 is available, see the notification at the bottom right.");
        assert_eq!(update_status_text(&UpdateCheck::Failed("offline".into())), "Check failed: offline");
    }
}
