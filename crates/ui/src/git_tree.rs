//! The Worktrees panel (v1.0.3's gitTree.ts) and the worktree dialogs
//! (worktrees.ts, plus the pane menu's Open/Remove Worktree).
//!
//! Every worktree of one repository, docked beside the panes, and where each
//! one stands against main and against the remote.
//!
//! This is a read view first, and the distinction from a diff viewer is not a
//! quibble. "Which checkout is ahead of main, which has not been pushed, and
//! which terminal is sitting in it" is navigation: it is the question a window
//! holding four agents raises constantly, and answering it by hand means a
//! round of `git worktree list`, `git status` and `git log` in every folder.
//! "What changed inside that branch" is an editor's job, and this app does not
//! do it.
//!
//! Worktrees rather than branches, because a worktree is the thing with a
//! folder, a pane and uncommitted work in it. Branches nobody has checked out
//! are still listed, folded away underneath.
//!
//! Docked rather than a modal for the same reason: it is meant to be glanced at
//! while you work. Refreshed on the shell-prompt signal every other git reader
//! uses. The one clock is the remote's: nothing local announces that someone
//! pushed, so while the panel is open it fetches every few minutes, and that
//! can be switched off.
//!
//! # Entry points (for the integrator)
//!
//! - [`toggle_git_panel`]: the `git-tree` shortcut, the title-bar git button
//!   and the palette's "Worktrees panel" command.
//! - [`restore_git_panel`]: call once after the workspace has restored its
//!   state (v1.0.3 opened the panel at start-up when `git_panel_open` was
//!   saved), and after any other overlay closes, since for now the panel is an
//!   overlay and another overlay replaces it.
//! - [`refresh_git_panel`]: call on every `UiMsg::Cwd` (a prompt was drawn,
//!   so a commit, checkout or merge may just have finished). Focus changes are
//!   picked up on their own by observing the workspace.
//! - [`set_git_auto_fetch`]: the Settings toggle for the background fetch.
//! - [`open_worktree_dialog`]: pane menu "Open Worktree...".
//! - [`remove_pane_worktree`]: pane menu "Remove This Worktree...".
//! - [`remove_worktree_asking`]: remove a worktree by path, asking first.
//! - [`git_panel_view`]: the panel itself, for docking it as a real column.
//!
//! The panel is drawn by [`GitPanel`] (only the panel, filling its parent) and
//! positioned by [`GitDock`] (an overlay that pins it to the right below the
//! tab bar and does not dim anything). Docking it as a side column later means
//! putting `git_panel_view(..)` in a `w(PANEL_W)` column and dropping GitDock.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use core_lc::git::{self, GitBranchRow, GitTree, GitWorktreeRow, WorktreeAddResult, WorktreeRemoveResult};
use core_lc::pty::now_ms;
use gpui::{
    Animation, AnimationExt, AnyElement, AnyView, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, Global, KeyDownEvent, MouseButton, Pixels, SharedString, Subscription, Task, WeakEntity, Window, div,
    prelude::*, pulsating_between, px,
};
use model::split_tree;
use model::types::Orientation;

use crate::components::{self, ButtonKind, ModalParts};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::toast::Tone;
use crate::workspace::{Workspace, basename};

/// The panel's width (`#git-panel { flex: 0 0 260px }`). Fixed, because the
/// useful content is short (a branch name and two counts) and a resizable
/// panel would be a gutter to maintain for nothing.
pub const PANEL_W: Pixels = px(260.);

/// How stale the remote may get before the panel fetches on its own.
const AUTO_FETCH_MS: u64 = 5 * 60_000;
/// How often it checks whether that has happened. Checking is free; fetching
/// is not.
const AUTO_CHECK_MS: u64 = 60_000;
/// Refreshes are coalesced: every pane signals on each prompt, so sixteen busy
/// panes mean sixteen signals a second, and each read is a handful of git
/// processes. A short window collapses a burst into one read, and the trailing
/// timer means the last signal still produces a fresh picture.
const COALESCE_MS: u64 = 700;

// ---------- pure helpers ----------

/// Milliseconds since the epoch for an ISO-8601 time as git and core write it
/// (`2024-05-01T12:34:56+02:00`, `...56.123Z`). None when it does not parse.
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        if t.bytes().all(|c| c.is_ascii_digit()) { t.parse().ok() } else { None }
    };
    let (y, mo, d, h, mi, se) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut rest = &s[19..];
    let mut frac_ms = 0i64;
    if let Some(r) = rest.strip_prefix('.') {
        let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return None;
        }
        let mut three: String = digits.chars().take(3).collect();
        while three.len() < 3 {
            three.push('0');
        }
        frac_ms = three.parse().ok()?;
        rest = &r[digits.len()..];
    }
    let offset_s = match rest {
        "" | "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let t = rest[1..].replace(':', "");
            if t.len() != 4 || !t.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let oh: i64 = t[..2].parse().ok()?;
            let om: i64 = t[2..].parse().ok()?;
            sign * (oh * 3600 + om * 60)
        }
    };
    let days = days_from_civil(y, mo, d);
    Some((days * 86_400 + h * 3600 + mi * 60 + se - offset_s) * 1000 + frac_ms)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// "just now", "5m ago", "3h ago", "2d ago"; empty when the time is unreadable.
pub fn relative(iso: &str, now: u64) -> String {
    let Some(then) = parse_iso_ms(iso) else { return String::new() };
    let mins = (now as i64 - then).div_euclid(60_000);
    if mins < 1 {
        return "just now".into();
    }
    if mins < 60 {
        return format!("{mins}m ago");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    format!("{}d ago", hours / 24)
}

/// One spelling for a path, so git's and the shell's can be compared.
///
/// git prints `C:/Projects/app` and PowerShell reports `C:\Projects\app`, and
/// on Windows and macOS the case of a folder name is not part of its identity.
pub fn normal_path(p: &str, case_sensitive: bool) -> String {
    let slashed = p.replace('\\', "/");
    let trimmed = slashed.trim_end_matches('/');
    if case_sensitive { trimmed.to_string() } else { trimmed.to_lowercase() }
}

fn case_sensitive_paths() -> bool {
    cfg!(target_os = "linux")
}

/// A pane as the panel needs it: who it is and where its shell stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneAt {
    pub id: String,
    pub name: String,
    /// normal_path'd.
    pub cwd: String,
}

/// Every pane whose shell is in this folder or somewhere below it.
pub fn panes_at<'a>(panes: &'a [PaneAt], path: &str, case_sensitive: bool) -> Vec<&'a PaneAt> {
    let root = normal_path(path, case_sensitive);
    let below = format!("{root}/");
    panes.iter().filter(|p| p.cwd == root || p.cwd.starts_with(&below)).collect()
}

/// A name that can be typed into a shell as it is.
///
/// git allows `;`, `$`, `&` and backticks in a branch name, and PowerShell and
/// bash quote differently, so rather than quote for two shells anything outside
/// the ordinary set is not typed at all. The panel says so instead.
pub fn shell_safe(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"._/-".contains(&c))
}

/// The counts a row carries, worktree or plain branch alike.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub ahead: u32,
    pub behind: u32,
    pub upstream: Option<String>,
    pub upstream_ahead: u32,
    pub upstream_behind: u32,
    pub upstream_gone: bool,
}

impl From<&GitWorktreeRow> for Counts {
    fn from(r: &GitWorktreeRow) -> Self {
        Counts {
            ahead: r.ahead,
            behind: r.behind,
            upstream: r.upstream.clone(),
            upstream_ahead: r.upstream_ahead,
            upstream_behind: r.upstream_behind,
            upstream_gone: r.upstream_gone,
        }
    }
}

impl From<&GitBranchRow> for Counts {
    fn from(r: &GitBranchRow) -> Self {
        Counts {
            ahead: r.ahead,
            behind: r.behind,
            upstream: r.upstream.clone(),
            upstream_ahead: r.upstream_ahead,
            upstream_behind: r.upstream_behind,
            upstream_gone: r.upstream_gone,
        }
    }
}

/// What Push should type, or None when there is nothing to push.
///
/// A branch never pushed gets `-u <remote> HEAD`, which publishes it under its
/// own name and sets the tracking in one go, and never has to spell the branch
/// name out. It is offered only once there is something on it: a fan-out's
/// fresh branches are level with main, and a Push on every one of them is noise.
pub fn push_command(remote: Option<&str>, base: &str, branch: Option<&str>, c: &Counts) -> Option<String> {
    let (remote, branch) = (remote?, branch?);
    let unpublished = c.upstream.is_none() || c.upstream_gone;
    if unpublished {
        if c.ahead == 0 && branch != base {
            return None;
        }
        return shell_safe(remote).then(|| format!("git push -u {remote} HEAD"));
    }
    (c.upstream_ahead > 0).then(|| "git push".to_string())
}

/// The arrows against the base (`↑2 ↓1`) and their tooltip; None on the base
/// itself, on a detached checkout and when level.
pub fn base_counts(base: &str, branch: Option<&str>, c: &Counts) -> Option<(String, String)> {
    let branch = branch?;
    if branch == base || (c.ahead == 0 && c.behind == 0) {
        return None;
    }
    let mut parts = Vec::new();
    if c.ahead > 0 {
        parts.push(format!("\u{2191}{}", c.ahead));
    }
    if c.behind > 0 {
        parts.push(format!("\u{2193}{}", c.behind));
    }
    let tip = format!("{} commit(s) {base} does not have, {} it has that this does not", c.ahead, c.behind);
    Some((parts.join(" "), tip))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncTone {
    Muted,
    /// Unpushed or unpulled work: the thing to act on, so it takes the accent.
    Pending,
    Warn,
}

/// Where a branch stands against its remote: label, tone, tooltip. Nothing is
/// said in a repository with no remote, nor about a detached checkout, which
/// has no branch to push.
pub fn upstream_state(remote: Option<&str>, branch: Option<&str>, c: &Counts) -> Option<(String, SyncTone, String)> {
    let (remote, branch) = (remote?, branch?);
    let up = c.upstream.as_deref().unwrap_or("");
    Some(if c.upstream_gone {
        ("gone".into(), SyncTone::Warn, format!("{up} was deleted on the remote, merged and cleaned up, usually"))
    } else if c.upstream.is_none() {
        ("local".into(), SyncTone::Muted, format!("Never pushed: there is no {remote}/{branch} yet"))
    } else if c.upstream_ahead > 0 || c.upstream_behind > 0 {
        let mut parts = Vec::new();
        if c.upstream_ahead > 0 {
            parts.push(format!("\u{21e1}{}", c.upstream_ahead));
        }
        if c.upstream_behind > 0 {
            parts.push(format!("\u{21e3}{}", c.upstream_behind));
        }
        let tip = format!(
            "{} commit(s) not pushed to {up}, {} on it not pulled yet (as of the last fetch)",
            c.upstream_ahead, c.upstream_behind
        );
        (parts.join(" "), SyncTone::Pending, tip)
    } else {
        ("\u{2713}".into(), SyncTone::Muted, format!("Level with {up} as of the last fetch"))
    })
}

/// A worktree's name on its row.
pub fn worktree_label(branch: Option<&str>, head: &str) -> String {
    match branch {
        Some(b) => b.to_string(),
        None => format!("detached @{}", head.get(..7).unwrap_or(head)),
    }
}

/// The meta line under a worktree.
///
/// The pane column is what turns "four worktrees" into "these four terminals",
/// which is the entire reason this panel exists in a window full of agents.
/// One pane is named; several are counted. A repository checkout with six
/// shells in it would otherwise read "PowerShell, PowerShell, PowerShell, P...",
/// which names nothing and pushes the folder and subject off the row.
pub fn worktree_meta(sitting: &[&str], is_main: bool, path: &str, when: &str, subject: &str, now: u64) -> String {
    let panes = match sitting {
        [] => None,
        [one] => Some(format!("\u{25a3} {one}")),
        many => Some(format!("\u{25a3} {} panes", many.len())),
    };
    let folder = if is_main { "repo".to_string() } else { basename(path) };
    [panes, Some(folder), Some(relative(when, now)), Some(subject.to_string())]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" \u{00b7} ")
}

/// The note above the rows when worktree folders were deleted behind git's back.
pub fn missing_note(n: usize) -> String {
    if n == 1 {
        "1 worktree folder has been deleted, but git still lists it and keeps the branch checked out.".into()
    } else {
        format!("{n} worktree folders have been deleted, but git still lists them and keeps the branch checked out.")
    }
}

/// The question asked before removing a worktree that panes are standing in.
pub fn panes_close_question(names: &[String], path: &str) -> String {
    let many = names.len() != 1;
    format!(
        "{} pane{} open in {} ({}). Removing the worktree closes {}.",
        names.len(),
        if many { "s are" } else { " is" },
        basename(path),
        names.join(", "),
        if many { "them" } else { "it" }
    )
}

/// The force button's label. It carries the count: "Delete anyway" invites the
/// reading that the app is being over-careful and can be waved past; a button
/// that says how many files it deletes cannot be pressed by someone who
/// believes there are none.
pub fn force_label(doomed: usize) -> String {
    match doomed {
        0 => "Delete anyway".into(),
        1 => "Delete 1 file".into(),
        n => format!("Delete {n} files"),
    }
}

/// Whether the remote picture is stale enough to fetch on its own.
///
/// Measured from whichever is later, the last fetch anyone made or the last
/// one this panel tried: a `git pull` typed in a pane counts, switching to a
/// repository fetched a minute ago costs nothing, and a failing remote is
/// retried every few minutes rather than on every prompt.
pub fn fetch_due(now: u64, tried: u64, last_fetch: Option<&str>) -> bool {
    let fetched = last_fetch.and_then(parse_iso_ms).unwrap_or(0).max(0) as u64;
    now.saturating_sub(tried.max(fetched)) >= AUTO_FETCH_MS
}

/// The prompt's complaint about what is typed: None when it can be submitted,
/// Some("") when nothing is typed yet (no complaint, no button).
fn prompt_problem(value: &str, validate: fn(&str) -> Option<&'static str>) -> Option<String> {
    let v = value.trim();
    if v.is_empty() {
        return Some(String::new());
    }
    validate(v).map(str::to_string)
}

// ---------- tooltip ----------

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(320.))
            .px(theme::SPACE_2)
            .py(theme::SPACE_1)
            .bg(theme::bg_raised())
            .border_1()
            .border_color(theme::border_strong())
            .rounded(theme::RADIUS_SM)
            .font_family(theme::FONT_UI)
            .text_size(theme::FS_XS)
            .text_color(theme::fg())
            .child(self.0.clone())
    }
}

fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |_, cx| cx.new(|_| Tip(text.clone())).into()
}

// ---------- dialogs ----------

type Answer<T> = Box<dyn FnOnce(T, &mut Window, &mut App)>;

/// A one-line question (promptDialog): validated on every keystroke so a bad
/// name is refused before Enter rather than after; the button stays disabled
/// and the line under the field says why, which is a better way to learn a
/// rule than a `fatal:` from git afterwards.
pub struct Prompt {
    message: SharedString,
    confirm_label: SharedString,
    input: Entity<TextInput>,
    validate: fn(&str) -> Option<&'static str>,
    problem: Option<String>,
    on_done: Option<Answer<String>>,
    _sub: Subscription,
}

impl EventEmitter<DismissEvent> for Prompt {}

impl Prompt {
    fn new(
        message: &str,
        placeholder: &str,
        confirm_label: &str,
        validate: fn(&str) -> Option<&'static str>,
        on_done: Answer<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new(placeholder.to_string(), cx));
        let sub = cx.subscribe(&input, |this: &mut Self, _, e: &InputEvent, cx| match e {
            InputEvent::Changed(text) => {
                this.problem = prompt_problem(text, this.validate);
                cx.notify();
            }
            InputEvent::Submit(_) => this.submit(cx),
            InputEvent::Cancel => cx.emit(DismissEvent),
        });
        Prompt {
            message: message.to_string().into(),
            confirm_label: confirm_label.to_string().into(),
            input,
            validate,
            problem: Some(String::new()),
            on_done: Some(on_done),
            _sub: sub,
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let value = self.input.read(cx).text().trim().to_string();
        if prompt_problem(&value, self.validate).is_some() {
            return;
        }
        let Some(done) = self.on_done.take() else { return };
        cx.emit(DismissEvent);
        // After the dialog has gone, so whatever the answer opens next is not
        // replaced by this one closing.
        cx.defer(move |cx| {
            if let Some(w) = cx.active_window() {
                let _ = w.update(cx, |_, window, cx| done(value, window, cx));
            }
        });
    }
}

impl Focusable for Prompt {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl Render for Prompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let can_submit = self.problem.is_none();
        let body = div()
            .flex()
            .flex_col()
            .pt(theme::SPACE_4)
            .text_size(theme::FS_MD)
            .text_color(theme::fg())
            .child(div().child(self.message.clone()))
            .child(
                div()
                    .mt(theme::SPACE_3)
                    .h(px(30.))
                    .px(theme::SPACE_2)
                    .flex()
                    .items_center()
                    .bg(theme::bg())
                    .border_1()
                    .border_color(if focused { theme::accent() } else { theme::border_strong() })
                    .rounded(theme::RADIUS_SM)
                    .child(self.input.clone()),
            )
            // Reserves its line whether or not there is a complaint, so the
            // dialog does not jump the first time something git will not take
            // is typed.
            .child(
                div()
                    .min_h(px(16.))
                    .mt(px(6.))
                    .text_size(theme::FS_XS)
                    .text_color(theme::danger_text())
                    .child(self.problem.clone().unwrap_or_default()),
            );
        let m1 = me.clone();
        let mut accept = components::button("git-prompt-ok", self.confirm_label.clone(), ButtonKind::Primary);
        if can_submit {
            let m2 = me.clone();
            accept = accept.on_click(move |_, _, cx| {
                let _ = m2.update(cx, |p, cx| p.submit(cx));
            });
        } else {
            accept = accept.opacity(0.5);
        }
        let footer = div()
            .flex()
            .gap(theme::SPACE_2)
            .child(components::button("git-prompt-cancel", "Cancel", ButtonKind::Default).on_click(move |_, _, cx| {
                let _ = m1.update(cx, |_, cx| cx.emit(DismissEvent));
            }))
            .child(accept);
        components::modal(
            "git-prompt",
            ModalParts { title: None, subtitle: None, body: body.into_any_element(), footer: Some(footer.into_any_element()), width: px(400.) },
            move |_, cx| {
                let _ = me.update(cx, |_, cx| cx.emit(DismissEvent));
            },
        )
    }
}

/// A message with Cancel and one answer, or (alert) with OK only. Enter picks
/// the answer; Escape and a click outside are a "no": the destructive answer is
/// never the one you get by dismissing something.
pub struct Confirm {
    message: SharedString,
    label: SharedString,
    cancel: bool,
    focus: FocusHandle,
    on_done: Option<Answer<bool>>,
}

impl EventEmitter<DismissEvent> for Confirm {}

impl Confirm {
    fn finish(&mut self, yes: bool, cx: &mut Context<Self>) {
        let Some(done) = self.on_done.take() else { return };
        cx.emit(DismissEvent);
        cx.defer(move |cx| {
            if let Some(w) = cx.active_window() {
                let _ = w.update(cx, |_, window, cx| done(yes, window, cx));
            }
        });
    }
}

impl Focusable for Confirm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Confirm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let body = div().pt(theme::SPACE_4).text_size(theme::FS_MD).text_color(theme::fg()).child(self.message.clone());
        let mut footer = div().flex().gap(theme::SPACE_2);
        if self.cancel {
            let m = me.clone();
            footer = footer.child(components::button("git-confirm-cancel", "Cancel", ButtonKind::Default).on_click(move |_, _, cx| {
                let _ = m.update(cx, |c, cx| c.finish(false, cx));
            }));
        }
        let m = me.clone();
        footer = footer.child(components::button("git-confirm-ok", self.label.clone(), ButtonKind::Primary).on_click(move |_, _, cx| {
            let _ = m.update(cx, |c, cx| c.finish(true, cx));
        }));
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| match ev.keystroke.key.as_str() {
                "escape" => this.finish(false, cx),
                "enter" => this.finish(true, cx),
                _ => {}
            }))
            .child(components::modal(
                "git-confirm",
                ModalParts { title: None, subtitle: None, body: body.into_any_element(), footer: Some(footer.into_any_element()), width: px(400.) },
                move |_, cx| {
                    let _ = me.update(cx, |c, cx| c.finish(false, cx));
                },
            ))
    }
}

/// Show a dialog over everything. If the Worktrees panel was up it comes back
/// once the dialog has gone, since for now both are overlays.
fn show_dialog<V>(ws: &mut Workspace, view: Entity<V>, window: &mut Window, cx: &mut Context<Workspace>)
where
    V: Render + Focusable + EventEmitter<DismissEvent>,
{
    ws.open_overlay(view.clone(), window, cx);
    let sub = cx.subscribe_in(&view, window, |_, _, _: &DismissEvent, window, cx| {
        cx.defer_in(window, restore_git_panel);
    });
    ws.subs.insert("git-dialog".into(), sub);
}

/// Ask a yes/no question; `then` runs only on yes.
fn confirm(
    ws: &mut Workspace,
    message: String,
    label: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    then: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let me = cx.entity().downgrade();
    let done: Answer<bool> = Box::new(move |yes, window, cx| {
        if yes {
            let _ = me.update(cx, |ws, cx| then(ws, window, cx));
        }
    });
    let view = cx.new(|cx| Confirm { message: message.into(), label: label.to_string().into(), cancel: true, focus: cx.focus_handle(), on_done: Some(done) });
    show_dialog(ws, view, window, cx);
}

/// Say one thing that has to be read rather than glanced at.
fn alert(ws: &mut Workspace, message: String, window: &mut Window, cx: &mut Context<Workspace>) {
    let view = cx.new(|cx| Confirm { message: message.into(), label: "OK".into(), cancel: false, focus: cx.focus_handle(), on_done: Some(Box::new(|_, _, _| {})) });
    show_dialog(ws, view, window, cx);
}

/// Ask for a new branch name.
fn ask_branch_name(
    ws: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    then: impl FnOnce(String, &mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let me = cx.entity().downgrade();
    let done: Answer<String> = Box::new(move |name, window, cx| {
        let _ = me.update(cx, |ws, cx| then(name, ws, window, cx));
    });
    let view = cx.new(|cx| Prompt::new("New worktree, branch name", "auth-fix", "Create", git::branch_name_error, done, cx));
    show_dialog(ws, view, window, cx);
}

// ---------- off the UI thread ----------

/// Run blocking git work on the background executor, then come back to the
/// workspace with its answer.
fn bg_then<R: Send + 'static>(
    ws: WeakEntity<Workspace>,
    cx: &mut App,
    work: impl FnOnce() -> R + Send + 'static,
    then: impl FnOnce(R, &mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    cx.spawn(async move |cx| {
        let r = cx.background_executor().spawn(async move { work() }).await;
        let _ = ws.update_in(cx, |ws, window, cx| then(r, ws, window, cx));
    })
    .detach();
}

// ---------- the workspace side ----------

#[derive(Default)]
struct GitGlobal {
    panel: Option<Entity<GitPanel>>,
    dock: Option<WeakEntity<GitDock>>,
}

impl Global for GitGlobal {}

fn panel_entity(cx: &App) -> Option<Entity<GitPanel>> {
    cx.try_global::<GitGlobal>().and_then(|g| g.panel.clone())
}

/// The panel view, created on first use and kept for the life of the app (it
/// remembers when each repository was last fetched).
pub fn git_panel_view(_ws: &mut Workspace, cx: &mut Context<Workspace>) -> Entity<GitPanel> {
    if let Some(p) = panel_entity(cx) {
        return p;
    }
    let wse = cx.entity();
    let panel = cx.new(|cx| GitPanel::new(wse, cx));
    cx.default_global::<GitGlobal>().panel = Some(panel.clone());
    panel
}

fn dock_shown(ws: &Workspace, cx: &App) -> bool {
    let dock = cx.try_global::<GitGlobal>().and_then(|g| g.dock.as_ref()).and_then(|d| d.upgrade());
    match (dock, ws.overlay.as_ref()) {
        (Some(d), Some(o)) => d.entity_id() == o.entity_id(),
        _ => false,
    }
}

fn show_dock(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let panel = git_panel_view(ws, cx);
    let dock = cx.new(|_| GitDock { panel });
    cx.default_global::<GitGlobal>().dock = Some(dock.downgrade());
    ws.open_overlay(dock, window, cx);
    // Glanced at while you work: the keyboard stays with the pane.
    ws.refocus(window, cx);
    refresh_soon(cx, true);
}

/// Open or close the Worktrees panel, and remember which.
pub fn toggle_git_panel(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if dock_shown(ws, cx) {
        set_open(ws, false, window, cx);
    } else {
        ws.store.state.git_panel_open = true;
        ws.persist();
        show_dock(ws, window, cx);
    }
}

fn set_open(ws: &mut Workspace, open: bool, window: &mut Window, cx: &mut Context<Workspace>) {
    ws.store.state.git_panel_open = open;
    ws.persist();
    if open {
        if !dock_shown(ws, cx) {
            show_dock(ws, window, cx);
        }
    } else if dock_shown(ws, cx) {
        ws.close_overlay(window, cx);
    }
    cx.notify();
}

/// Bring the panel back if it is meant to be open and nothing else is drawn
/// over the workspace: at start-up, and after another overlay closes.
pub fn restore_git_panel(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if ws.store.state.git_panel_open && ws.overlay.is_none() {
        show_dock(ws, window, cx);
    }
}

/// A shell prompt was drawn somewhere: the tree may have changed.
pub fn refresh_git_panel(_ws: &mut Workspace, cx: &mut Context<Workspace>) {
    refresh_soon(cx, false);
}

/// Turn the panel's background fetch on or off (its own chip, and Settings).
pub fn set_git_auto_fetch(ws: &mut Workspace, on: bool, cx: &mut Context<Workspace>) {
    ws.store.state.git_auto_fetch = on;
    ws.persist();
    if let Some(p) = panel_entity(cx) {
        cx.defer(move |cx| {
            p.update(cx, |p, cx| {
                p.maybe_auto_fetch(cx);
                cx.notify();
            })
        });
    }
}

/// Refresh the panel at the end of this cycle, never inside another update.
fn refresh_soon(cx: &mut App, now: bool) {
    if let Some(p) = panel_entity(cx) {
        cx.defer(move |cx| {
            p.update(cx, |p, cx| if now { p.refresh_now(cx) } else { p.refresh(cx) });
        });
    }
}

/// Every pane, with its display name and normalised cwd.
fn pane_snapshot(ws: &Workspace, cx: &App) -> Vec<PaneAt> {
    let cs = case_sensitive_paths();
    let mut out = Vec::new();
    for tab in &ws.store.state.tabs {
        for node in split_tree::pane_nodes(&tab.layout) {
            let view = ws.panes.get(&node.id).map(|p| p.read(cx));
            let cwd = node.cwd.clone().or_else(|| view.map(|v| v.cwd.clone())).filter(|c| !c.is_empty()).unwrap_or_else(|| tab.project_path.clone());
            let name = node.name.clone().or_else(|| view.map(|v| v.title())).unwrap_or_else(|| tab.name.clone());
            out.push(PaneAt { id: node.id.clone(), name, cwd: normal_path(&cwd, cs) });
        }
    }
    out
}

/// The directory the panel describes: whichever pane has the focus.
fn subject_cwd(ws: &Workspace, cx: &App) -> Option<String> {
    let tab = ws.store.active_tab()?;
    let nodes = split_tree::pane_nodes(&tab.layout);
    let node = nodes.iter().find(|n| Some(n.id.as_str()) == ws.store.state.focused_pane_id.as_deref()).or(nodes.first())?;
    let live = ws.panes.get(&node.id).map(|p| p.read(cx).cwd.clone());
    node.cwd.clone().or(live).filter(|c| !c.is_empty()).or_else(|| Some(tab.project_path.clone()))
}

/// Put a pane in this folder and bring it forward: a new split beside the
/// focused pane, or a new tab when there is none. `command` waits for the new
/// shell's first prompt (store.pending_command).
fn open_at(ws: &mut Workspace, path: &str, command: Option<String>, window: &mut Window, cx: &mut Context<Workspace>) {
    let before = ws.focused_pane.clone();
    let target = ws.store.active_tab().and_then(|tab| {
        let ids = split_tree::pane_ids(&tab.layout);
        ws.store.state.focused_pane_id.clone().filter(|f| ids.contains(f)).or_else(|| ids.first().cloned())
    });
    match target {
        Some(t) => ws.split_into(&t, Orientation::Row, false, path, window, cx),
        None => ws.new_tab(Some(path.to_string()), window, cx),
    }
    if let Some(cmd) = command
        && let Some(new_id) = ws.focused_pane.clone().filter(|id| Some(id) != before.as_ref())
    {
        ws.store.pending_command.insert(new_id, cmd);
    }
}

/// Open a pane where this worktree is, or jump to the one already there.
fn focus_or_open(ws: &mut Workspace, path: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    let snap = pane_snapshot(ws, cx);
    let first = panes_at(&snap, path, case_sensitive_paths()).first().map(|p| p.id.clone());
    match first {
        Some(id) => ws.focus_pane(&id, window, cx),
        None => open_at(ws, path, None, window, cx),
    }
}

/// Type a git command into the worktree's own pane.
///
/// The app does not pull or push by itself, and that is the point rather than
/// a limitation: a pull can conflict and a push can ask for a password, and
/// both belong in a terminal where the question can be answered and the output
/// read. A pane with Claude running in it is not typed into (the command would
/// land in the agent's prompt as a request), so a fresh pane is opened beside.
fn run_in_worktree(ws: &mut Workspace, path: &str, command: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    let snap = pane_snapshot(ws, cx);
    let free = panes_at(&snap, path, case_sensitive_paths()).into_iter().map(|p| p.id.clone()).find(|id| !ws.ptys.has_session(id));
    match free {
        Some(id) => {
            ws.focus_pane(&id, window, cx);
            ws.ptys.write(&id, format!("{command}\r").as_bytes());
        }
        None => open_at(ws, path, Some(command.to_string()), window, cx),
    }
}

/// Remove a worktree, asking before anything in it is lost. `then` runs once
/// it is gone.
///
/// The first attempt never forces, so nothing is deleted before the removal
/// has been described. What comes back is the list of files at stake, and that
/// list is the question: "uncommitted changes" was too vague to survive contact
/// with a header saying clean, and the one case where being vague costs
/// something irreplaceable (an untracked file, on no branch and in no commit)
/// is exactly the case the old wording described worst. The branch survives
/// either way.
fn remove_flow(
    _ws: &mut Workspace,
    cwd: PathBuf,
    path: PathBuf,
    cx: &mut Context<Workspace>,
    then: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let me = cx.entity().downgrade();
    let (c1, p1) = (cwd.clone(), path.clone());
    bg_then(me, cx, move || git::remove_worktree(&c1, &p1, false), move |first: WorktreeRemoveResult, ws, window, cx| {
        if first.ok {
            then(ws, window, cx);
            return;
        }
        if first.needs_force != Some(true) {
            ws.toast(Tone::Error, "Could not remove the worktree", first.error, cx);
            return;
        }
        let doomed = first.pending.as_ref().map(|p| p.modified.len() + p.untracked.len()).unwrap_or(0);
        // Only reached without a list when git refused over something the
        // status read could not see, and then git's own sentence is all there is.
        let message = first.pending.as_ref().and_then(git::pending_work_warning).unwrap_or_else(|| {
            format!(
                "Removing this worktree deletes the folder and everything in it. git says: {}",
                first.error.as_deref().unwrap_or("it still holds work")
            )
        });
        confirm(ws, message, &force_label(doomed), window, cx, move |_, _, cx| {
            let me = cx.entity().downgrade();
            bg_then(me, cx, move || git::remove_worktree(&cwd, &path, true), move |second: WorktreeRemoveResult, ws, window, cx| {
                if second.ok {
                    then(ws, window, cx);
                } else {
                    ws.toast(Tone::Error, "Could not remove the worktree", second.error, cx);
                }
            });
        });
    });
}

/// Remove a worktree and close the panes standing in it, saying so first.
///
/// A shell whose directory has just been deleted from under it is useless, so
/// those panes have to close, but closing a terminal somebody is looking at is
/// not something to do as a side effect. `except` is a pane that asked for the
/// removal itself and need not be named.
fn remove_with_panes(ws: &mut Workspace, cwd: PathBuf, path: String, except: Option<String>, window: &mut Window, cx: &mut Context<Workspace>) {
    let snap = pane_snapshot(ws, cx);
    let sitting: Vec<PaneAt> = panes_at(&snap, &path, case_sensitive_paths()).into_iter().cloned().collect();
    let close: Vec<String> = sitting.iter().map(|p| p.id.clone()).collect();
    let others: Vec<String> = sitting.iter().filter(|p| Some(&p.id) != except.as_ref()).map(|p| p.name.clone()).collect();
    let question = panes_close_question(&others, &path);
    let go = move |ws: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
        remove_flow(ws, cwd, PathBuf::from(&path), cx, move |ws, window, cx| {
            for id in &close {
                if ws.panes.contains_key(id) {
                    ws.close_pane(id, window, cx);
                }
            }
            refresh_soon(cx, true);
        });
    };
    if others.is_empty() {
        go(ws, window, cx);
    } else {
        confirm(ws, question, "Continue", window, cx, go);
    }
}

/// Remove the worktree at `path`, asking first: about the panes open in it,
/// then (if git refuses) about the files it still holds. Closes those panes
/// once it is gone. The branch is kept.
pub fn remove_worktree_asking(ws: &mut Workspace, path: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    remove_with_panes(ws, PathBuf::from(path), path.to_string(), None, window, cx);
}

/// The pane menu's "Remove This Worktree...": the worktree this pane sits in.
///
/// Inside a linked worktree, git's toplevel is that worktree's directory, not
/// the repository's. So that is the thing being removed, and git is happy to
/// remove it while we are standing in it (verified: `worktree remove .`).
pub fn remove_pane_worktree(ws: &mut Workspace, pane_id: &str, _window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(cwd) = ws.panes.get(pane_id).map(|p| p.read(cx).cwd.clone()) else { return };
    let me = cx.entity().downgrade();
    let pane = pane_id.to_string();
    let dir = PathBuf::from(&cwd);
    bg_then(me, cx, move || git::git_info(&dir), move |info, ws, window, cx| {
        let Some(root) = info.root.filter(|_| info.repo && info.worktree) else {
            ws.toast(Tone::Info, "This pane is not in a linked worktree", None, cx);
            return;
        };
        remove_with_panes(ws, PathBuf::from(cwd), root.to_string_lossy().into_owned(), Some(pane), window, cx);
    });
}

/// The pane menu's "Open Worktree...": create a worktree on a new branch and
/// open it beside this pane.
///
/// The branch is named exactly what the user types: no `lc/` prefix and no
/// generated name, because a `git branch` listing full of names you did not
/// choose is worse than one extra thing to type.
pub fn open_worktree_dialog(ws: &mut Workspace, pane_id: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(cwd) = ws.panes.get(pane_id).map(|p| p.read(cx).cwd.clone()) else { return };
    let pane = pane_id.to_string();
    ask_branch_name(ws, window, cx, move |name, _, _, cx| {
        let me = cx.entity().downgrade();
        bg_then(me, cx, move || git::add_worktree(Path::new(&cwd), &name), move |r, ws, window, cx| match r {
            WorktreeAddResult::Err { error, .. } => {
                ws.toast(Tone::Error, "Could not create the worktree", Some(error), cx);
            }
            // No success message: the new pane appears with the branch on its
            // header, which says more than a toast would and needs no dismissing.
            WorktreeAddResult::Ok { path, .. } => {
                ws.split_into(&pane, Orientation::Row, false, &path.to_string_lossy(), window, cx);
                refresh_soon(cx, true);
            }
        });
    });
}

// ---------- the dock (overlay positioning) ----------

/// Pins the panel to the right edge below the tab bar, over the panes,
/// without dimming anything. Clicks outside the panel go through to the panes.
pub struct GitDock {
    panel: Entity<GitPanel>,
}

impl EventEmitter<DismissEvent> for GitDock {}

impl Focusable for GitDock {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.panel.read(cx).focus.clone()
    }
}

impl Render for GitDock {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().relative().child(div().absolute().right_0().top(theme::TABBAR_H).bottom_0().w(PANEL_W).child(self.panel.clone()))
    }
}

// ---------- the panel ----------

/// The Worktrees panel. Draws only itself, filling its parent.
pub struct GitPanel {
    ws: WeakEntity<Workspace>,
    focus: FocusHandle,
    /// The repository being described.
    showing: Option<GitTree>,
    /// A read has finished at least once (before that, nothing is said).
    read_once: bool,
    /// The directory the last read was for.
    subject: Option<String>,
    busy: bool,
    pending: Option<Task<()>>,
    last_read: u64,
    fetching: bool,
    /// The last fetch's failure, shown until the next one succeeds or it is
    /// dismissed.
    fetch_error: Option<String>,
    /// Set while Integrate is looking for the base pane, so a second click
    /// cannot start another.
    integrating: bool,
    /// The branches-without-a-worktree list is folded until asked for.
    branches_open: bool,
    hovered: Option<String>,
    /// When each repository was last attempted, success or not. A fetch that
    /// fails does not touch FETCH_HEAD, so without this an offline laptop would
    /// retry on every single prompt.
    fetch_attempt: HashMap<PathBuf, u64>,
    _ticker: Task<()>,
    _observe: Subscription,
}

impl EventEmitter<DismissEvent> for GitPanel {}

impl Focusable for GitPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl GitPanel {
    fn new(ws: Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(AUTO_CHECK_MS)).await;
                if this.update(cx, |p, cx| p.maybe_auto_fetch(cx)).is_err() {
                    break;
                }
            }
        });
        // The tree describes whichever pane has the focus, so moving the focus
        // is a change of subject. Without this it kept describing the pane you
        // left until the one you arrived at happened to draw a prompt, which,
        // in a pane sitting idle at a shell, is never.
        let observe = cx.observe(&ws, |p: &mut Self, ws, cx| {
            let now = subject_cwd(ws.read(cx), cx);
            if now.is_some() && now != p.subject {
                p.refresh_now(cx);
            }
        });
        GitPanel {
            ws: ws.downgrade(),
            focus: cx.focus_handle(),
            showing: None,
            read_once: false,
            subject: None,
            busy: false,
            pending: None,
            last_read: 0,
            fetching: false,
            fetch_error: None,
            integrating: false,
            branches_open: false,
            hovered: None,
            fetch_attempt: HashMap::new(),
            _ticker: ticker,
            _observe: observe,
        }
    }

    fn is_open(&self, cx: &App) -> bool {
        self.ws.upgrade().is_some_and(|w| w.read(cx).store.state.git_panel_open)
    }

    fn auto_fetch_on(&self, cx: &App) -> bool {
        self.ws.upgrade().is_some_and(|w| w.read(cx).store.state.git_auto_fetch)
    }

    /// Ask for a fresh picture, coalesced (see COALESCE_MS).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.is_open(cx) || self.pending.is_some() {
            return;
        }
        let wait = COALESCE_MS.saturating_sub(now_ms().saturating_sub(self.last_read));
        self.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(wait)).await;
            let _ = this.update(cx, |p, cx| {
                p.pending = None;
                p.read(cx);
            });
        }));
    }

    /// Refresh without waiting out the coalescing window: the user just did
    /// something.
    pub fn refresh_now(&mut self, cx: &mut Context<Self>) {
        self.last_read = 0;
        self.refresh(cx);
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        if !self.is_open(cx) {
            return;
        }
        if self.busy {
            // A read is already in flight. Come back rather than dropping this
            // signal: the in-flight one started before whatever just changed,
            // so its answer is already stale.
            self.refresh(cx);
            return;
        }
        let Some(ws) = self.ws.upgrade() else { return };
        let Some(cwd) = subject_cwd(ws.read(cx), cx) else { return };
        self.last_read = now_ms();
        self.busy = true;
        self.subject = Some(cwd.clone());
        let task = cx.spawn(async move |this, cx| {
            let tree = cx.background_executor().spawn(async move { git::git_tree(Path::new(&cwd)) }).await;
            let _ = this.update(cx, |p, cx| {
                p.busy = false;
                p.read_once = true;
                p.showing = tree;
                cx.notify();
                p.maybe_auto_fetch(cx);
            });
        });
        task.detach();
    }

    fn maybe_auto_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.showing.as_ref() else { return };
        if tree.remote.is_none() || self.fetching || !self.auto_fetch_on(cx) || !self.is_open(cx) {
            return;
        }
        let tried = self.fetch_attempt.get(&tree.root).copied().unwrap_or(0);
        if fetch_due(now_ms(), tried, tree.last_fetch.as_deref()) {
            self.fetch_now(cx);
        }
    }

    /// Fetch from the remote, and say so if it fails, never more loudly than a
    /// note. A dialog would be the wrong weight: this also runs on its own every
    /// few minutes, and an offline laptop is not an emergency. Everything local
    /// keeps working with the last-known remote state.
    fn fetch_now(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.showing.as_ref() else { return };
        if self.fetching || tree.remote.is_none() {
            return;
        }
        let root = tree.root.clone();
        self.fetching = true;
        self.fetch_attempt.insert(root.clone(), now_ms());
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { git::fetch_remotes(&root) }).await;
            let _ = this.update(cx, |p, cx| {
                p.fetching = false;
                p.fetch_error = if r.ok { None } else { Some(r.error.unwrap_or_else(|| "git gave no reason".into())) };
                cx.notify();
                p.refresh_now(cx);
            });
        });
        task.detach();
    }

    fn toggle_auto(&mut self, cx: &mut Context<Self>) {
        let _ = self.ws.update(cx, |ws, cx| {
            ws.store.state.git_auto_fetch = !ws.store.state.git_auto_fetch;
            ws.persist();
            cx.notify();
        });
        self.maybe_auto_fetch(cx);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.ws.update(cx, |ws, cx| set_open(ws, false, window, cx));
    }

    /// Run something against the workspace from a click in the panel.
    fn with_ws(&self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)) {
        let _ = self.ws.update(cx, |ws, cx| f(ws, window, cx));
    }

    fn new_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.showing.as_ref() else { return };
        let root = tree.root.clone();
        self.with_ws(window, cx, move |ws, window, cx| {
            // Branched from whatever the repository's own checkout is on, which
            // is what `git worktree add -b` does when it is run there.
            ask_branch_name(ws, window, cx, move |name, _, _, cx| {
                let me = cx.entity().downgrade();
                bg_then(me, cx, move || git::add_worktree(&root, &name), |r, ws, window, cx| match r {
                    WorktreeAddResult::Err { error, .. } => {
                        ws.toast(Tone::Error, "Could not create the worktree", Some(error), cx);
                    }
                    WorktreeAddResult::Ok { path, .. } => {
                        open_at(ws, &path.to_string_lossy(), None, window, cx);
                        refresh_soon(cx, true);
                    }
                });
            });
        });
    }

    fn checkout(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.showing.as_ref() else { return };
        let root = tree.root.clone();
        self.with_ws(window, cx, move |_, _, cx| {
            let me = cx.entity().downgrade();
            bg_then(me, cx, move || (git::checkout_worktree(&root, &branch), branch), |(r, branch), ws, window, cx| match r {
                WorktreeAddResult::Err { error, .. } => {
                    ws.toast(Tone::Error, format!("Could not open {branch}"), Some(error), cx);
                }
                WorktreeAddResult::Ok { path, .. } => {
                    open_at(ws, &path.to_string_lossy(), None, window, cx);
                    refresh_soon(cx, true);
                }
            });
        });
    }

    fn prune(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.showing.as_ref() else { return };
        let root = tree.root.clone();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().spawn(async move { git::prune_worktrees(&root) }).await;
            let _ = this.update(cx, |p, cx| p.refresh_now(cx));
        });
        task.detach();
    }

    fn remove(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.showing.as_ref() else { return };
        let root = tree.root.clone();
        self.with_ws(window, cx, move |ws, window, cx| {
            remove_with_panes(ws, root, path.to_string_lossy().into_owned(), None, window, cx);
        });
    }

    /// Merge a branch into the base, by typing the command into the base pane.
    ///
    /// The app does not run the merge itself, and that is the point rather than
    /// a limitation. Everything about this is already `git`: the command, the
    /// output, the conflict, the resolution. What was missing was never the
    /// merging, it was remembering which branch, in which pane, in which order.
    /// So the app supplies that and the terminal supplies the rest, which also
    /// means the whole thing is visible, interruptible, and in your shell
    /// history afterwards.
    ///
    /// Refuses rather than guesses when the preconditions are not met. Merging
    /// into a pane with uncommitted work, or one that is not on the base
    /// branch, is how an automated sequence produces a mess nobody can unpick.
    fn integrate(&mut self, branch: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.integrating {
            return;
        }
        let Some(tree) = self.showing.clone() else { return };
        if tree.merge_in_progress {
            let msg = format!("A merge is already half-finished on {}. Finish or abort it in that pane first.", tree.base);
            self.with_ws(window, cx, move |ws, window, cx| alert(ws, msg, window, cx));
            return;
        }
        if !shell_safe(&branch) {
            let msg = format!("{branch} has characters a shell would read as more than a name, so it is not typed for you. Run the merge by hand.");
            self.with_ws(window, cx, move |ws, window, cx| alert(ws, msg, window, cx));
            return;
        }
        let Some(ws) = self.ws.upgrade() else { return };
        let panes: Vec<(String, String)> = ws.read(cx).panes.iter().map(|(id, p)| (id.clone(), p.read(cx).cwd.clone())).collect();
        let wsw = ws.downgrade();
        self.integrating = true;
        let this = cx.entity().downgrade();
        let task = cx.spawn(async move |_, cx| {
            let (base, root) = (tree.base.clone(), tree.root.clone());
            // Each pane's git facts, read off the UI thread.
            let found = cx
                .background_executor()
                .spawn(async move {
                    let cs = case_sensitive_paths();
                    let want = normal_path(&root.to_string_lossy(), cs);
                    let mut seen: HashMap<String, git::GitInfo> = HashMap::new();
                    let mut ids: Vec<(String, String)> = panes;
                    ids.sort();
                    for (id, cwd) in ids {
                        let info = seen.entry(cwd.clone()).or_insert_with(|| git::git_info(Path::new(&cwd))).clone();
                        let on_base = info.branch.as_deref() == Some(base.as_str())
                            && info.main_root.as_ref().is_some_and(|m| normal_path(&m.to_string_lossy(), cs) == want)
                            && !info.worktree;
                        if on_base {
                            return Some((id, info.dirty));
                        }
                    }
                    None
                })
                .await;
            let _ = this.update(cx, |p, _| p.integrating = false);
            let base = tree.base.clone();
            let _ = wsw.update_in(cx, |ws, window, cx| match found {
                None => alert(
                    ws,
                    format!("No pane is on {base}. Open one in the repository itself and check out {base}, so the merge happens where you can see it."),
                    window,
                    cx,
                ),
                Some((_, true)) => alert(
                    ws,
                    format!("The {base} pane has uncommitted changes. Commit or stash them first, merging over them is how work disappears."),
                    window,
                    cx,
                ),
                Some((id, false)) => {
                    ws.focus_pane(&id, window, cx);
                    // One command, typed, and then left alone. Not a queue of
                    // merges: the second one would run against whatever the
                    // first left behind, and if that is a conflict it compounds
                    // silently.
                    ws.ptys.write(&id, format!("git merge --no-ff {branch}\r").as_bytes());
                }
            });
        });
        task.detach();
    }

    fn set_hover(&mut self, key: &str, hovered: bool, cx: &mut Context<Self>) {
        if hovered {
            self.hovered = Some(key.to_string());
        } else if self.hovered.as_deref() == Some(key) {
            self.hovered = None;
        }
        cx.notify();
    }

    // ---------- drawing ----------

    fn header_button(id: &'static str, glyph: &'static str) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .px(theme::SPACE_1)
            .py(px(2.))
            .rounded(theme::RADIUS_SM)
            .text_size(theme::FS_MD)
            .text_color(theme::fg_muted())
            .cursor_pointer()
            .hover(|s| s.text_color(theme::fg()).bg(theme::bg_raised()))
            .child(glyph)
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let tree = self.showing.as_ref();
        let remote = tree.and_then(|t| t.remote.clone());
        let mut actions = div().flex().items_center().gap(px(2.));
        if tree.is_some() {
            actions = actions.child(
                Self::header_button("git-add", "+")
                    .tooltip(tip("New worktree on a new branch"))
                    .on_click(cx.listener(|p, _, window, cx| p.new_worktree(window, cx))),
            );
        }
        if let Some(remote) = remote {
            let when = match tree.and_then(|t| t.last_fetch.as_deref()) {
                Some(iso) => format!("last fetched {}", relative(iso, now_ms())),
                None => "never fetched".into(),
            };
            let fetch = if self.fetching {
                // Only the fetch button moves, and only while git is actually
                // talking to the remote: the one wait here long enough to need
                // saying.
                Self::header_button("git-fetch", "\u{27f3}")
                    .text_color(theme::accent())
                    .tooltip(tip(format!("Fetching from {remote}\u{2026}")))
                    .with_animation("git-fetch-pulse", Animation::new(Duration::from_millis(900)).repeat().with_easing(pulsating_between(0.35, 1.0)), |d, t| {
                        d.opacity(t)
                    })
                    .into_any_element()
            } else {
                Self::header_button("git-fetch", "\u{27f3}")
                    .tooltip(tip(format!("Fetch from {remote} ({when})")))
                    .on_click(cx.listener(|p, _, _, cx| p.fetch_now(cx)))
                    .into_any_element()
            };
            let on = self.auto_fetch_on(cx);
            let chip_tip = if on {
                "Fetching on its own every 5 minutes while this panel is open. Click to stop."
            } else {
                "Only fetching when asked. Click to fetch every 5 minutes while this panel is open."
            };
            let chip = div()
                .id("git-auto")
                .mx(px(2.))
                .px(px(5.))
                .py(px(1.))
                .border_1()
                .border_color(if on { theme::accent() } else { theme::border() })
                .rounded(px(8.))
                .text_size(theme::FS_XS)
                .text_color(if on { theme::accent() } else { theme::fg_muted() })
                .cursor_pointer()
                .child("AUTO")
                .tooltip(tip(chip_tip))
                .on_click(cx.listener(|p, _, _, cx| p.toggle_auto(cx)));
            actions = actions.child(fetch).child(chip);
        }
        actions = actions.child(
            Self::header_button("git-close", "\u{00d7}")
                .text_size(theme::FS_LG)
                .px(px(2.))
                .py_0()
                .tooltip(tip("Hide the worktree panel"))
                .on_click(cx.listener(|p, _, window, cx| p.close(window, cx))),
        );
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .pl(px(10.))
            .pr(theme::SPACE_2)
            .py(px(6.))
            .border_b_1()
            .border_color(theme::border())
            .child(div().text_size(theme::FS_XS).text_color(theme::fg_muted()).child("WORKTREES"))
            .child(actions)
            .into_any_element()
    }

    fn note(&self, id: &'static str, text: String, action: Option<(&'static str, AnyHandler)>) -> AnyElement {
        // An unfinished merge is the one state here that stops other actions
        // working, so notes are said in the warning colour rather than as
        // another muted line.
        let mut el = div()
            .flex()
            .items_start()
            .gap(theme::SPACE_2)
            .p(px(10.))
            .border_b_1()
            .border_color(theme::border())
            .text_size(theme::FS_XS)
            .text_color(theme::warning())
            .child(div().flex_1().min_w_0().child(text));
        if let Some((label, run)) = action {
            el = el.child(
                div()
                    .id(id)
                    .flex_none()
                    .px(theme::SPACE_2)
                    .py(px(1.))
                    .border_1()
                    .border_color(theme::warning())
                    .rounded(px(8.))
                    .cursor_pointer()
                    .child(label)
                    .on_click(move |_, window, cx| run(window, cx)),
            );
        }
        el.into_any_element()
    }

    fn row_action(id: SharedString, label: &'static str, tooltip: String, run: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
        div()
            .id(id)
            .px(theme::SPACE_2)
            .py(px(1.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme::border())
            .bg(theme::bg_panel())
            .text_size(theme::FS_XS)
            .text_color(theme::fg_muted())
            .cursor_pointer()
            .hover(|s| s.text_color(theme::fg()).border_color(theme::accent()))
            .child(label)
            .tooltip(tip(tooltip))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                run(window, cx);
            })
            .into_any_element()
    }

    fn render_counts(tree: &GitTree, branch: Option<&str>, c: &Counts) -> AnyElement {
        let mut right = div().ml_auto().flex().flex_none().items_center().gap(px(6.)).text_size(theme::FS_XS);
        if let Some((text, t)) = base_counts(&tree.base, branch, c) {
            right = right.child(div().id("counts").text_color(theme::fg_muted()).child(text).tooltip(tip(t)));
        }
        if let Some((text, tone, t)) = upstream_state(tree.remote.as_deref(), branch, c) {
            let color = match tone {
                SyncTone::Muted => theme::fg_muted(),
                SyncTone::Pending => theme::accent(),
                SyncTone::Warn => theme::warning(),
            };
            right = right.child(div().id("upstream").text_color(color).child(text).tooltip(tip(t)));
        }
        right.into_any_element()
    }

    fn render_worktree(&self, tree: &GitTree, row: &GitWorktreeRow, panes: &[PaneAt], i: usize, cx: &mut Context<Self>) -> AnyElement {
        let now = now_ms();
        let path = row.path.to_string_lossy().into_owned();
        let key = format!("wt:{path}");
        let counts = Counts::from(row);
        let sitting: Vec<&PaneAt> = if row.prunable { Vec::new() } else { panes_at(panes, &path, case_sensitive_paths()) };
        let names: Vec<&str> = sitting.iter().map(|p| p.name.as_str()).collect();

        let mut top = div().flex().items_center().gap(px(6.)).min_w_0();
        let mut name = div()
            .min_w_0()
            .truncate()
            .text_size(theme::FS_SM)
            .text_color(theme::fg())
            .child(worktree_label(row.branch.as_deref(), &row.head));
        // The base branch is the thing everything else is measured against, so
        // it reads as the anchor rather than as one row among many.
        if row.is_main {
            name = name.font_weight(gpui::FontWeight::SEMIBOLD);
        }
        if row.prunable {
            name = name.opacity(0.6);
        }
        top = top.child(name);
        let untracked = row.untracked.unwrap_or(0);
        if row.dirty == Some(true) || untracked > 0 {
            let mut notes = Vec::new();
            if row.dirty == Some(true) {
                notes.push("uncommitted changes".to_string());
            }
            if untracked > 0 {
                notes.push(format!("{untracked} untracked"));
            }
            top = top.child(div().id("dirty").flex_none().text_size(px(9.)).text_color(theme::warning()).child("\u{25cf}").tooltip(tip(notes.join(", "))));
        }
        if row.locked {
            top = top.child(badge("locked", "git worktree lock, git will not remove it", false));
        }
        if row.prunable {
            top = top.child(badge("missing", "The folder is gone. Prune to forget it.", true));
        }
        top = top.child(Self::render_counts(tree, row.branch.as_deref(), &counts));

        let meta_tip = [path.clone(), row.subject.clone(), if names.len() > 1 { format!("Panes: {}", names.join(", ")) } else { String::new() }]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let mut meta = div()
            .id("meta")
            .mt(px(2.))
            .truncate()
            .text_size(theme::FS_XS)
            .text_color(theme::fg_muted())
            .child(worktree_meta(&names, row.is_main, &path, &row.when, &row.subject, now))
            .tooltip(tip(meta_tip));
        if row.prunable {
            meta = meta.opacity(0.6);
        }

        let mut el = div()
            .id(SharedString::from(key.clone()))
            .relative()
            .px(px(10.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme::border())
            .child(top)
            .child(meta);
        {
            let k = key.clone();
            el = el.on_hover(cx.listener(move |p, h: &bool, _, cx| p.set_hover(&k, *h, cx)));
        }
        if !row.prunable {
            let p2 = path.clone();
            el = el
                .cursor_pointer()
                .hover(|s| s.bg(theme::bg_raised()))
                .on_click(cx.listener(move |p, _, window, cx| {
                    let path = p2.clone();
                    p.with_ws(window, cx, move |ws, window, cx| focus_or_open(ws, &path, window, cx));
                }));
        }

        if self.hovered.as_deref() == Some(key.as_str()) {
            // Hidden until the row is hovered: every worktree would otherwise
            // carry three buttons, and a column of them reads as a wall of
            // things to press.
            let mut acts: Vec<AnyElement> = Vec::new();
            let me = cx.entity().downgrade();
            if let Some(branch) = row.branch.clone().filter(|_| !row.prunable) {
                if counts.upstream.is_some() && !counts.upstream_gone && counts.upstream_behind > 0 {
                    let (m, p) = (me.clone(), path.clone());
                    acts.push(Self::row_action(format!("pull-{i}").into(), "Pull", "git pull --ff-only, in this worktree's pane".into(), move |w, cx| {
                        let p = p.clone();
                        let _ = m.update(cx, |panel, cx| panel.with_ws(w, cx, move |ws, w, cx| run_in_worktree(ws, &p, "git pull --ff-only", w, cx)));
                    }));
                }
                if let Some(push) = push_command(tree.remote.as_deref(), &tree.base, Some(&branch), &counts) {
                    let (m, p) = (me.clone(), path.clone());
                    acts.push(Self::row_action(format!("push-{i}").into(), "Push", format!("{push}, in this worktree's pane"), move |w, cx| {
                        let (p, push) = (p.clone(), push.clone());
                        let _ = m.update(cx, |panel, cx| panel.with_ws(w, cx, move |ws, w, cx| run_in_worktree(ws, &p, &push, w, cx)));
                    }));
                }
            }
            // Integrate is offered only where it means something: a branch with
            // commits the base lacks, which is not the base itself.
            if let Some(branch) = row.branch.clone().filter(|b| *b != tree.base && row.ahead > 0) {
                let m = me.clone();
                let t = format!("Merge {branch} into {}, in the pane that is on {}", tree.base, tree.base);
                acts.push(Self::row_action(format!("integrate-{i}").into(), "Integrate", t, move |w, cx| {
                    let b = branch.clone();
                    let _ = m.update(cx, |panel, cx| panel.integrate(b, w, cx));
                }));
            }
            if !row.is_main {
                let (m, p) = (me.clone(), row.path.clone());
                acts.push(Self::row_action(format!("remove-{i}").into(), "Remove", "Remove this worktree. The branch is kept.".into(), move |w, cx| {
                    let p = p.clone();
                    let _ = m.update(cx, |panel, cx| panel.remove(p, w, cx));
                }));
            }
            if !acts.is_empty() {
                el = el.child(div().absolute().right(theme::SPACE_2).bottom(theme::SPACE_1).flex().gap(theme::SPACE_1).pl(theme::SPACE_2).bg(theme::bg_panel()).children(acts));
            }
        }
        el.into_any_element()
    }

    fn render_branch(&self, tree: &GitTree, row: &GitBranchRow, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let key = format!("br:{}", row.branch);
        let counts = Counts::from(row);
        let top = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .child(div().min_w_0().truncate().text_size(theme::FS_SM).text_color(theme::fg()).child(row.branch.clone()))
            .child(Self::render_counts(tree, Some(&row.branch), &counts));
        let meta_text = [relative(&row.when, now_ms()), row.subject.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" \u{00b7} ");
        let meta = div().id("meta").mt(px(2.)).truncate().text_size(theme::FS_XS).text_color(theme::fg_muted()).child(meta_text).tooltip(tip(row.subject.clone()));
        let k = key.clone();
        let mut el = div()
            .id(SharedString::from(key.clone()))
            .relative()
            .px(px(10.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme::border())
            .child(top)
            .child(meta)
            .on_hover(cx.listener(move |p, h: &bool, _, cx| p.set_hover(&k, *h, cx)));
        if self.hovered.as_deref() == Some(key.as_str()) {
            let me = cx.entity().downgrade();
            let mut acts: Vec<AnyElement> = Vec::new();
            let (m, b) = (me.clone(), row.branch.clone());
            acts.push(Self::row_action(
                format!("open-{i}").into(),
                "Open worktree",
                format!("Check {} out in a worktree of its own, and open a pane there", row.branch),
                move |w, cx| {
                    let b = b.clone();
                    let _ = m.update(cx, |panel, cx| panel.checkout(b, w, cx));
                },
            ));
            if row.branch != tree.base && row.ahead > 0 {
                let (m, b) = (me.clone(), row.branch.clone());
                let t = format!("Merge {} into {}, in the pane that is on {}", row.branch, tree.base, tree.base);
                acts.push(Self::row_action(format!("bintegrate-{i}").into(), "Integrate", t, move |w, cx| {
                    let b = b.clone();
                    let _ = m.update(cx, |panel, cx| panel.integrate(b, w, cx));
                }));
            }
            el = el.child(div().absolute().right(theme::SPACE_2).bottom(theme::SPACE_1).flex().gap(theme::SPACE_1).pl(theme::SPACE_2).bg(theme::bg_panel()).children(acts));
        }
        el.into_any_element()
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().id("git-panel-body").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().py(theme::SPACE_1);
        let Some(tree) = self.showing.clone() else {
            if self.read_once {
                // Not an error: a terminal in a plain folder has not gone wrong.
                body = body.child(div().p(px(10.)).text_size(theme::FS_XS).text_color(theme::fg_muted()).child("This pane is not in a git repository."));
            }
            return body.into_any_element();
        };
        let me = cx.entity().downgrade();
        if tree.merge_in_progress {
            body = body.child(self.note(
                "note-merge",
                format!("A merge is unfinished on {}. Resolve it in that pane before integrating anything else.", tree.base),
                None,
            ));
        }
        if let Some(err) = self.fetch_error.clone().filter(|_| tree.remote.is_some()) {
            // Not "from origin": the fetch covers every remote, and the one that
            // failed is named in git's own sentence. The others were still
            // brought up to date.
            let m = me.clone();
            let dismiss: AnyHandler = Box::new(move |_, cx| {
                let _ = m.update(cx, |p, cx| {
                    p.fetch_error = None;
                    cx.notify();
                });
            });
            body = body.child(self.note("note-fetch", format!("Fetch failed: {err}"), Some(("Dismiss", dismiss))));
        }
        let missing = tree.worktrees.iter().filter(|w| w.prunable).count();
        if missing > 0 {
            let m = me.clone();
            let prune: AnyHandler = Box::new(move |_, cx| {
                let _ = m.update(cx, |p, cx| p.prune(cx));
            });
            body = body.child(self.note("note-prune", missing_note(missing), Some(("Prune", prune))));
        }
        let panes = self.ws.upgrade().map(|w| pane_snapshot(w.read(cx), cx)).unwrap_or_default();
        for (i, row) in tree.worktrees.iter().enumerate() {
            body = body.child(self.render_worktree(&tree, row, &panes, i, cx));
        }
        if !tree.branches.is_empty() {
            let arrow = if self.branches_open { "\u{25be}" } else { "\u{25b8}" };
            body = body.child(
                div()
                    .id("git-branches-header")
                    .px(px(10.))
                    .py(theme::SPACE_2)
                    .border_b_1()
                    .border_color(theme::border())
                    .text_size(theme::FS_XS)
                    .text_color(theme::fg_muted())
                    .cursor_pointer()
                    .truncate()
                    .hover(|s| s.text_color(theme::fg()))
                    .child(format!("{arrow} BRANCHES WITHOUT A WORKTREE ({})", tree.branches.len()))
                    .on_click(cx.listener(|p, _, _, cx| {
                        p.branches_open = !p.branches_open;
                        cx.notify();
                    })),
            );
            if self.branches_open {
                for (i, row) in tree.branches.iter().enumerate() {
                    body = body.child(self.render_branch(&tree, row, i, cx));
                }
            }
        }
        body.into_any_element()
    }
}

type AnyHandler = Box<dyn Fn(&mut Window, &mut App)>;

fn badge(text: &'static str, tooltip: &'static str, warn: bool) -> AnyElement {
    let color = if warn { theme::warning() } else { theme::fg_muted() };
    div()
        .id(text)
        .flex_none()
        .px(theme::SPACE_1)
        .border_1()
        .border_color(if warn { theme::warning() } else { theme::border() })
        .rounded(theme::RADIUS_MD)
        .text_size(px(9.))
        .text_color(color)
        .child(text)
        .tooltip(tip(tooltip))
        .into_any_element()
}

impl Render for GitPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(cx);
        let body = self.render_body(cx);
        div()
            .id("git-panel")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg_panel())
            .border_l_1()
            .border_color(theme::border())
            .overflow_hidden()
            .font_family(theme::FONT_UI)
            .text_color(theme::fg())
            .track_focus(&self.focus)
            // Over the panes for now: clicks here must not reach them.
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|p, _, window, cx| window.focus(&p.focus, cx)))
            .on_key_down(cx.listener(|p, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    p.close(window, cx);
                }
            }))
            .child(header)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_and_core_times() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parse_iso_ms("1970-01-01T02:00:00+02:00"), Some(0));
        assert_eq!(parse_iso_ms("1969-12-31T19:00:00-0500"), Some(0));
        assert_eq!(parse_iso_ms("2024-03-01T00:00:00Z"), Some(1_709_251_200_000));
        assert_eq!(parse_iso_ms("not a date"), None);
        assert_eq!(parse_iso_ms(""), None);
    }

    #[test]
    fn relative_times() {
        let t = parse_iso_ms("2024-03-01T00:00:00Z").unwrap() as u64;
        assert_eq!(relative("2024-03-01T00:00:00Z", t + 30_000), "just now");
        assert_eq!(relative("2024-03-01T00:00:00Z", t - 60_000), "just now");
        assert_eq!(relative("2024-03-01T00:00:00Z", t + 5 * 60_000), "5m ago");
        assert_eq!(relative("2024-03-01T00:00:00Z", t + 3 * 3_600_000), "3h ago");
        assert_eq!(relative("2024-03-01T00:00:00Z", t + 50 * 3_600_000), "2d ago");
        assert_eq!(relative("garbage", t), "");
    }

    #[test]
    fn paths_compare_across_spellings() {
        assert_eq!(normal_path("C:\\Projects\\App\\", false), "c:/projects/app");
        assert_eq!(normal_path("/home/Me/app/", true), "/home/Me/app");
        let panes = vec![
            PaneAt { id: "a".into(), name: "A".into(), cwd: "c:/p/app".into() },
            PaneAt { id: "b".into(), name: "B".into(), cwd: "c:/p/app/src".into() },
            PaneAt { id: "c".into(), name: "C".into(), cwd: "c:/p/app-worktrees/x".into() },
        ];
        let at: Vec<&str> = panes_at(&panes, "C:/P/App", false).iter().map(|p| p.id.as_str()).collect();
        assert_eq!(at, vec!["a", "b"]);
    }

    #[test]
    fn only_plain_names_are_typed() {
        assert!(shell_safe("feature/auth-fix_2.0"));
        assert!(!shell_safe("-x"));
        assert!(!shell_safe("a;rm"));
        assert!(!shell_safe("a$b"));
        assert!(!shell_safe(""));
    }

    fn counts(ahead: u32, up: Option<&str>, ua: u32, ub: u32, gone: bool) -> Counts {
        Counts { ahead, behind: 0, upstream: up.map(str::to_string), upstream_ahead: ua, upstream_behind: ub, upstream_gone: gone }
    }

    #[test]
    fn push_is_offered_only_with_something_to_push() {
        // Fresh fan-out branch, level with main: nothing.
        assert_eq!(push_command(Some("origin"), "main", Some("a"), &counts(0, None, 0, 0, false)), None);
        // Unpublished with commits: publish under its own name.
        assert_eq!(push_command(Some("origin"), "main", Some("a"), &counts(2, None, 0, 0, false)).as_deref(), Some("git push -u origin HEAD"));
        // The base itself, unpublished.
        assert_eq!(push_command(Some("origin"), "main", Some("main"), &counts(0, None, 0, 0, false)).as_deref(), Some("git push -u origin HEAD"));
        // Upstream gone counts as unpublished.
        assert_eq!(push_command(Some("origin"), "main", Some("a"), &counts(1, Some("origin/a"), 0, 0, true)).as_deref(), Some("git push -u origin HEAD"));
        // Tracked and ahead of it.
        assert_eq!(push_command(Some("origin"), "main", Some("a"), &counts(0, Some("origin/a"), 3, 0, false)).as_deref(), Some("git push"));
        assert_eq!(push_command(Some("origin"), "main", Some("a"), &counts(3, Some("origin/a"), 0, 0, false)), None);
        // No remote, detached, or a remote name a shell would misread.
        assert_eq!(push_command(None, "main", Some("a"), &counts(3, None, 0, 0, false)), None);
        assert_eq!(push_command(Some("origin"), "main", None, &counts(3, None, 0, 0, false)), None);
        assert_eq!(push_command(Some("o;x"), "main", Some("a"), &counts(3, None, 0, 0, false)), None);
    }

    #[test]
    fn counts_and_upstream_labels() {
        let c = Counts { ahead: 2, behind: 1, ..Default::default() };
        assert_eq!(base_counts("main", Some("a"), &c).map(|x| x.0).as_deref(), Some("\u{2191}2 \u{2193}1"));
        assert_eq!(base_counts("main", Some("main"), &c), None);
        assert_eq!(base_counts("main", None, &c), None);
        assert_eq!(base_counts("main", Some("a"), &Counts::default()), None);

        assert_eq!(upstream_state(None, Some("a"), &c), None);
        assert_eq!(upstream_state(Some("origin"), None, &c), None);
        let (t, tone, _) = upstream_state(Some("origin"), Some("a"), &counts(0, None, 0, 0, false)).unwrap();
        assert_eq!((t.as_str(), tone), ("local", SyncTone::Muted));
        let (t, tone, _) = upstream_state(Some("origin"), Some("a"), &counts(0, Some("origin/a"), 0, 0, true)).unwrap();
        assert_eq!((t.as_str(), tone), ("gone", SyncTone::Warn));
        let (t, tone, _) = upstream_state(Some("origin"), Some("a"), &counts(0, Some("origin/a"), 1, 2, false)).unwrap();
        assert_eq!((t.as_str(), tone), ("\u{21e1}1 \u{21e3}2", SyncTone::Pending));
        let (t, _, _) = upstream_state(Some("origin"), Some("a"), &counts(0, Some("origin/a"), 0, 0, false)).unwrap();
        assert_eq!(t, "\u{2713}");
    }

    #[test]
    fn row_text() {
        assert_eq!(worktree_label(Some("feat"), "abcdef0123"), "feat");
        assert_eq!(worktree_label(None, "abcdef0123"), "detached @abcdef0");
        assert_eq!(worktree_label(None, "abc"), "detached @abc");
        let now = parse_iso_ms("2024-03-01T01:00:00Z").unwrap() as u64;
        assert_eq!(worktree_meta(&["PowerShell"], false, "C:/p/app-worktrees/x", "2024-03-01T00:00:00Z", "fix", now), "\u{25a3} PowerShell \u{00b7} x \u{00b7} 1h ago \u{00b7} fix");
        assert_eq!(worktree_meta(&["a", "b"], true, "C:/p/app", "", "", now), "\u{25a3} 2 panes \u{00b7} repo");
        assert_eq!(worktree_meta(&[], true, "C:/p/app", "", "init", now), "repo \u{00b7} init");
        assert!(missing_note(1).starts_with("1 worktree folder has"));
        assert!(missing_note(3).starts_with("3 worktree folders have"));
        assert_eq!(force_label(0), "Delete anyway");
        assert_eq!(force_label(1), "Delete 1 file");
        assert_eq!(force_label(4), "Delete 4 files");
        assert_eq!(panes_close_question(&["A".into()], "C:/p/x"), "1 pane is open in x (A). Removing the worktree closes it.");
        assert_eq!(panes_close_question(&["A".into(), "B".into()], "C:/p/x"), "2 panes are open in x (A, B). Removing the worktree closes them.");
    }

    #[test]
    fn auto_fetch_waits_for_the_later_of_fetch_and_attempt() {
        let fetched = parse_iso_ms("2024-03-01T00:00:00Z").unwrap() as u64;
        let iso = Some("2024-03-01T00:00:00Z");
        assert!(!fetch_due(fetched + 60_000, 0, iso));
        assert!(fetch_due(fetched + AUTO_FETCH_MS, 0, iso));
        // A recent failed attempt holds the next one off.
        assert!(!fetch_due(fetched + AUTO_FETCH_MS, fetched + AUTO_FETCH_MS - 1000, iso));
        // Never fetched, never tried: due at once.
        assert!(fetch_due(fetched, 0, None));
    }

    #[test]
    fn prompt_complains_only_about_something_typed() {
        assert_eq!(prompt_problem("  ", git::branch_name_error), Some(String::new()));
        assert_eq!(prompt_problem("auth-fix", git::branch_name_error), None);
        assert!(prompt_problem("a b", git::branch_name_error).is_some_and(|p| !p.is_empty()));
    }
}
