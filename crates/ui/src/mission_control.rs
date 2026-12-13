//! Mission Control: every agent session in the window on one sheet, by tab,
//! an orchestra's panes together under its colour (was missionControl.ts).
//! Click a row to go to that pane; tick rows and broadcast a line to them.
//!
//! Public entry point: `open_mission_control(ws, window, cx)`, for the
//! MissionControl shortcut, the toolbar button and the palette command.
//! Escape, the ×, a click outside, or going to a pane closes it.
//!
//! Also home to two formatters the crew views share: `fmt_elapsed` and `meta_text`.

use std::collections::HashSet;
use std::time::Duration;

use core_lc::pty::now_ms;
use core_lc::types::PaneStatus;
use core_lc::usage::UsageUpdate;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Global, KeyDownEvent, MouseButton,
    SharedString, Subscription, Task, WeakEntity, Window, div, prelude::*, px,
};
use model::crew::{crew_hue, group_by_crew};
use model::split_tree;
use model::store::collect_pane_ids;
use model::types::PaneNodeCrew;

use crate::components::{self, ButtonKind, ModalParts};
use crate::crew_strip::{hue_color, status_text};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::usage_badge::{context_window_for, fmt_tokens};
use crate::workspace::{Workspace, basename};

/// How long ago, in the one unit that matters: 42s, 7m, 3h.
pub fn fmt_elapsed(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        return format!("{s}s");
    }
    let m = s / 60;
    if m < 60 {
        return format!("{m}m");
    }
    format!("{}h", m / 60)
}

/// A pane's status and usage in a few words: "working  ·  opus-4-8  ·  ctx 12%  ·  out 40k".
pub fn meta_text(status: Option<PaneStatus>, usage: Option<&UsageUpdate>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(s) = status.filter(|s| *s != PaneStatus::Idle) {
        parts.push(status_text(s).to_string());
    }
    if let Some(u) = usage {
        if let Some(m) = &u.model {
            parts.push(m.strip_prefix("claude-").unwrap_or(m).to_string());
        }
        if u.context_tokens > 0 {
            let pct = (u.context_tokens as f64 / context_window_for(u.model.as_deref()) as f64 * 100.0).round() as i64;
            parts.push(format!("ctx {pct}%"));
        }
        // Output tokens, not the all-in sum: that sum is ~99% cache reads (the
        // same prefix re-counted each turn) and reaches hundreds of millions
        // saying nothing.
        if u.totals.output > 0 {
            parts.push(format!("out {}", fmt_tokens(u.totals.output)));
        }
    }
    parts.join("  \u{00b7}  ")
}

/// The broadcast selection: kept across openings, as v1.0.3 kept it.
#[derive(Default)]
struct MissionSelection(HashSet<String>);
impl Global for MissionSelection {}

pub struct MissionControl {
    ws: WeakEntity<Workspace>,
    focus: FocusHandle,
    compose: Entity<TextInput>,
    _subs: Vec<Subscription>,
    _tick: Task<()>,
}

impl EventEmitter<DismissEvent> for MissionControl {}

impl Focusable for MissionControl {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.compose.read(cx).focus_handle(cx)
    }
}

/// The panes listed: ones with an agent session that still have a pane.
fn session_panes(ws: &Workspace, tab: &model::types::TabState) -> Vec<String> {
    collect_pane_ids(tab).into_iter().filter(|id| ws.store.pane_status.contains_key(id) && ws.panes.contains_key(id)).collect()
}

impl MissionControl {
    fn new(ws: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let compose = cx.new(|cx| TextInput::new("Broadcast a command to selected panes\u{2026}", cx));
        let sub = cx.subscribe_in(&compose, window, |m, _, e: &InputEvent, window, cx| match e {
            InputEvent::Submit(_) => m.broadcast(cx),
            InputEvent::Cancel => m.close(window, cx),
            InputEvent::Changed(_) => cx.notify(),
        });
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        MissionControl { ws, focus: cx.focus_handle(), compose, _subs: vec![sub], _tick: tick }
    }

    fn close(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn each_row(&self, cx: &App, mut f: impl FnMut(&str, Option<PaneStatus>)) {
        let Some(ws) = self.ws.upgrade() else { return };
        let w = ws.read(cx);
        for tab in &w.store.state.tabs {
            for id in session_panes(w, tab) {
                f(&id, w.store.pane_status.get(&id).map(|s| s.status));
            }
        }
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let mut ids = Vec::new();
        self.each_row(cx, |id, _| ids.push(id.to_string()));
        cx.default_global::<MissionSelection>().0.extend(ids);
        cx.notify();
    }

    fn select_waiting(&mut self, cx: &mut Context<Self>) {
        let mut ids = Vec::new();
        self.each_row(cx, |id, s| {
            if matches!(s, Some(PaneStatus::WaitingInput | PaneStatus::WaitingApproval)) {
                ids.push(id.to_string());
            }
        });
        let sel = &mut cx.default_global::<MissionSelection>().0;
        sel.clear();
        sel.extend(ids);
        cx.notify();
    }

    fn select_none(&mut self, cx: &mut Context<Self>) {
        cx.default_global::<MissionSelection>().0.clear();
        cx.notify();
    }

    fn broadcast(&mut self, cx: &mut Context<Self>) {
        let text = self.compose.read(cx).text().to_string();
        let selected: Vec<String> = cx.try_global::<MissionSelection>().map(|s| s.0.iter().cloned().collect()).unwrap_or_default();
        if text.trim().is_empty() || selected.is_empty() {
            return;
        }
        if let Some(ws) = self.ws.upgrade() {
            ws.update(cx, |w, _| {
                for id in &selected {
                    if w.panes.contains_key(id) {
                        w.ptys.write(id, format!("{text}\r").as_bytes());
                    }
                }
            });
        }
        self.compose.update(cx, |i, cx| i.set_text("", cx));
        cx.notify();
    }
}

impl Render for MissionControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(ws_entity) = self.ws.upgrade() else { return div().into_any_element() };
        // Prune the selection of panes that vanished.
        {
            let alive: HashSet<String> = ws_entity.read(cx).panes.keys().cloned().collect();
            if cx.has_global::<MissionSelection>() {
                cx.global_mut::<MissionSelection>().0.retain(|id| alive.contains(id));
            }
        }
        let selected: HashSet<String> = cx.try_global::<MissionSelection>().map(|s| s.0.clone()).unwrap_or_default();
        let ws = ws_entity.read(cx);
        let now = now_ms();

        let mut list = div().flex().flex_col();
        let mut any = false;
        for tab in &ws.store.state.tabs {
            let ids = session_panes(ws, tab);
            if ids.is_empty() {
                continue;
            }
            any = true;
            list = list.child(
                div().pt(theme::SPACE_3).pb(theme::SPACE_1).text_size(theme::FS_XS).font_weight(gpui::FontWeight::SEMIBOLD).text_color(theme::fg_subtle()).child(tab.name.to_uppercase()),
            );
            // An orchestra's panes together, under its colour. A tab with no
            // crew in it is one plain group and lists exactly as it always did.
            let nodes = split_tree::pane_nodes(&tab.layout);
            let crew_of = |id: &String| -> Option<PaneNodeCrew> { nodes.iter().find(|n| &n.id == id).and_then(|n| n.crew.clone()) };
            for block in group_by_crew(ids, |id| crew_of(id).map(|c| c.id)) {
                if let Some(crew_id) = &block.crew {
                    let lead = block.items.iter().find(|id| crew_of(id).is_some_and(|c| c.lead));
                    let label = lead.and_then(|l| ws.panes.get(l)).map(|p| p.read(cx).title()).unwrap_or_else(|| "orchestra".into());
                    let hue = crew_hue(crew_id);
                    list = list.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::SPACE_2)
                            .pt(theme::SPACE_1)
                            .text_size(theme::FS_SM)
                            .text_color(hue_color(hue, 0.7, 0.72))
                            .child(div().w(px(8.)).h(px(8.)).rounded(px(2.)).bg(hue_color(hue, 0.6, 0.5)))
                            .child(format!("\u{266a} {label}")),
                    );
                }
                for id in &block.items {
                    let status = ws.store.pane_status.get(id);
                    let node = nodes.iter().find(|n| &n.id == id);
                    // A crew member is named the way its lead addresses it.
                    let name = match node.and_then(|n| n.crew.as_ref()) {
                        Some(c) if !c.lead => format!("@{}", c.handle),
                        _ => ws.panes.get(id).map(|p| p.read(cx).title()).unwrap_or_else(|| "Terminal".into()),
                    };
                    let cwd = node.and_then(|n| n.cwd.clone()).unwrap_or_else(|| tab.project_path.clone());
                    let meta = meta_text(status.map(|s| s.status), ws.store.pane_usage.get(id));
                    let elapsed = status.filter(|s| s.last_activity > 0).map(|s| fmt_elapsed(now.saturating_sub(s.last_activity))).unwrap_or_default();
                    let on = selected.contains(id);
                    let (id_check, id_row) = (id.clone(), id.clone());
                    let ws_weak = self.ws.clone();
                    let dot = div().flex_none().w(px(8.)).h(px(8.)).rounded_full();
                    let dot = match status.map(|s| s.status).and_then(theme::status) {
                        Some(c) => dot.bg(c),
                        None => dot.border_1().border_color(theme::fg_subtle()),
                    };
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("mission-row-{id}")))
                            .flex()
                            .items_center()
                            .gap(theme::SPACE_3)
                            .h(px(30.))
                            .px(theme::SPACE_2)
                            .rounded(theme::RADIUS_MD)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::bg_hover()))
                            .child(
                                div()
                                    .id(SharedString::from(format!("mission-check-{id}")))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .w(px(14.))
                                    .h(px(14.))
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(if on { theme::accent() } else { theme::border_strong() })
                                    .when(on, |d| d.bg(theme::accent()).text_color(theme::on_accent()).text_size(px(10.)).child("\u{2713}"))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.stop_propagation();
                                        let sel = &mut cx.default_global::<MissionSelection>().0;
                                        if !sel.remove(&id_check) {
                                            sel.insert(id_check.clone());
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(dot)
                            .child(div().w(px(160.)).flex_none().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme::fg()).child(name))
                            .child(div().w(px(120.)).flex_none().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(theme::fg_muted()).child(basename(&cwd)))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(meta))
                            .child(div().flex_none().text_size(theme::FS_SM).text_color(theme::fg_subtle()).child(elapsed))
                            .on_click(cx.listener(move |m, _, window, cx| {
                                if let Some(ws) = ws_weak.upgrade() {
                                    ws.update(cx, |w, cx| w.focus_pane(&id_row, window, cx));
                                }
                                m.close(window, cx);
                            })),
                    );
                }
            }
        }
        if !any {
            list = list.child(div().py(theme::SPACE_5).text_color(theme::fg_muted()).child("No active Claude sessions yet, run claude in a pane."));
        }

        // Whether this window is the one remembering its layout. Said out loud
        // because the failure is otherwise invisible: a second Light Code used
        // to overwrite the first one's tabs on quit, and nothing admitted it.
        let mut body = div().flex().flex_col();
        if !ws.state_store.owns() {
            body = body.child(
                div()
                    .mb(theme::SPACE_2)
                    .px(theme::SPACE_3)
                    .py(theme::SPACE_2)
                    .rounded(theme::RADIUS_MD)
                    .bg(theme::bg_raised())
                    .text_size(theme::FS_SM)
                    .text_color(theme::warning())
                    .child("Layout is not being saved, another Light Code window owns it. Everything else works normally."),
            );
        }
        let toolbar = div()
            .flex()
            .gap(theme::SPACE_2)
            .pb(theme::SPACE_2)
            .border_b_1()
            .border_color(theme::border())
            .child(components::small_button("mc-all", "Select all", ButtonKind::Default).on_click(cx.listener(|m, _, _, cx| m.select_all(cx))))
            .child(components::small_button("mc-waiting", "Waiting", ButtonKind::Default).on_click(cx.listener(|m, _, _, cx| m.select_waiting(cx))))
            .child(components::small_button("mc-none", "None", ButtonKind::Default).on_click(cx.listener(|m, _, _, cx| m.select_none(cx))));
        body = body.child(toolbar).child(list);

        let n = selected.len();
        let empty = self.compose.read(cx).text().trim().is_empty();
        let can_send = n > 0 && !empty;
        let send_label = if n > 0 { format!("Send \u{2192} {n}") } else { "Send".to_string() };
        let mut send = components::button("mc-send", send_label, if can_send { ButtonKind::Primary } else { ButtonKind::Default });
        if can_send {
            send = send.on_click(cx.listener(|m, _, _, cx| m.broadcast(cx)));
        } else {
            send = send.opacity(0.5);
        }
        let footer = div()
            .flex()
            .flex_1()
            .items_center()
            .gap(theme::SPACE_2)
            .child(
                div()
                    .flex_1()
                    .h(theme::BUTTON_H)
                    .px(theme::SPACE_2)
                    .flex()
                    .items_center()
                    .border_1()
                    .border_color(theme::border_strong())
                    .rounded(theme::RADIUS_MD)
                    .bg(theme::bg())
                    .child(self.compose.clone()),
            )
            .child(div().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(if n > 0 { format!("{n} selected") } else { String::new() }))
            .child(send);

        let me = cx.entity().downgrade();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|m, e: &KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    m.close(w, cx);
                }
            }))
            .child(components::modal(
                "mission-control",
                ModalParts {
                    title: Some("Mission Control".into()),
                    subtitle: None,
                    body: body.into_any_element(),
                    footer: Some(footer.into_any_element()),
                    width: px(760.),
                },
                move |w, cx| {
                    let _ = me.update(cx, |m, cx| m.close(w, cx));
                },
            ))
            .into_any_element()
    }
}

/// Open Mission Control over the workspace.
pub fn open_mission_control(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| MissionControl::new(weak, window, cx));
    ws.open_overlay(view, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_lc::usage::UsageTotals;

    #[test]
    fn elapsed_is_in_one_unit() {
        assert_eq!(fmt_elapsed(0), "0s");
        assert_eq!(fmt_elapsed(42_900), "42s");
        assert_eq!(fmt_elapsed(7 * 60_000 + 5), "7m");
        assert_eq!(fmt_elapsed(3 * 3_600_000 + 59 * 60_000), "3h");
    }

    #[test]
    fn meta_says_status_model_context_and_output() {
        assert_eq!(meta_text(None, None), "");
        assert_eq!(meta_text(Some(PaneStatus::Idle), None), "");
        let u = UsageUpdate {
            pane_id: "p".into(),
            session_id: "s".into(),
            model: Some("claude-haiku-4-5".into()),
            totals: UsageTotals { output: 40_000, ..Default::default() },
            context_tokens: 50_000,
        };
        assert_eq!(meta_text(Some(PaneStatus::WaitingApproval), Some(&u)), "needs approval  \u{00b7}  haiku-4-5  \u{00b7}  ctx 25%  \u{00b7}  out 40k");
    }
}
