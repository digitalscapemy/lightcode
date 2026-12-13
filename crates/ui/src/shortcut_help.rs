//! The keyboard shortcut cheat-sheet: every shortcut, grouped, the answer to
//! "what was the key for...". Port of v1.0.3's `openShortcutHelp` (palette.ts).
//!
//! Entry point: [`open_shortcut_help`], for `ShortcutAction::ShortcutHelp`
//! (Mod+Shift+/) and the palette's "Keyboard shortcuts" command (which runs
//! that same shortcut). Escape, the x or a click outside closes it.
//!
//! The rows come from the palette's command table, so a shortcut and its name
//! are written down once.

use gpui::{App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Window, div, prelude::*, px};
use model::commands::GROUP_ORDER;
use model::keys;

use crate::components::{self, ModalParts};
use crate::palette::workspace_commands;
use crate::theme;
use crate::workspace::Workspace;

/// One group of the sheet: its heading and its (command, keys) rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub heading: &'static str,
    pub rows: Vec<(String, String)>,
}

/// The sheet's contents, in the palette's group order. Groups without a
/// shortcut are left out.
pub fn sections(mac: bool) -> Vec<Section> {
    let commands = workspace_commands();
    GROUP_ORDER
        .iter()
        .filter_map(|g| {
            let rows: Vec<(String, String)> = commands
                .iter()
                .filter(|c| c.group == *g)
                .filter_map(|c| c.shortcut.map(|a| (c.title.clone(), keys::shortcut_label(a, mac))))
                .collect();
            (!rows.is_empty()).then(|| Section { heading: g.label(), rows })
        })
        .collect()
}

pub struct ShortcutHelp {
    focus: FocusHandle,
}

impl EventEmitter<gpui::DismissEvent> for ShortcutHelp {}

pub fn open_shortcut_help(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let view = cx.new(|cx| ShortcutHelp { focus: cx.focus_handle() });
    ws.open_overlay(view, window, cx);
}

impl Focusable for ShortcutHelp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn section_el(s: &Section) -> gpui::AnyElement {
    let mut el = div().flex().flex_col().flex_1().min_w_0().child(
        div()
            .mb(theme::SPACE_2)
            .text_size(theme::FS_XS)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(theme::fg_subtle())
            .child(s.heading.to_uppercase()),
    );
    for (title, k) in &s.rows {
        el = el.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(theme::SPACE_3)
                .min_h(px(28.))
                .text_color(theme::fg())
                .child(div().min_w_0().child(title.clone()))
                .child(components::kbd(k.clone())),
        );
    }
    el.into_any_element()
}

impl Render for ShortcutHelp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Two columns, filled row by row like the CSS grid it replaces, so a
        // section's neighbour starts at the same height.
        let all = sections(keys::IS_MAC);
        let mut body = div().flex().flex_col().gap(theme::SPACE_5);
        for pair in all.chunks(2) {
            let mut row = div().flex().items_start().gap(theme::SPACE_6);
            for s in pair {
                row = row.child(section_el(s));
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1());
            }
            body = body.child(row);
        }
        let me = cx.entity().downgrade();
        let parts = ModalParts {
            title: Some("Keyboard shortcuts".into()),
            subtitle: Some("Everything else is in the command palette.".into()),
            body: body.into_any_element(),
            footer: None,
            width: px(720.),
        };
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
            .child(components::modal("shortcut-help", parts, move |_, cx| {
                let _ = me.update(cx, |_, cx| cx.emit(gpui::DismissEvent));
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shortcut_is_on_the_sheet_once() {
        let s = sections(false);
        let n: usize = s.iter().map(|s| s.rows.len()).sum();
        assert_eq!(n, keys::SHORTCUT_KEYS.len());
        for (a, _) in keys::SHORTCUT_KEYS {
            let label = keys::shortcut_label(a, false);
            assert!(s.iter().any(|s| s.rows.iter().any(|(_, k)| *k == label)), "{a:?}");
        }
    }

    #[test]
    fn groups_keep_the_palette_order() {
        let headings: Vec<&str> = sections(false).iter().map(|s| s.heading).collect();
        assert_eq!(headings, ["General", "Tabs & panes", "Navigate", "Agents", "Panels", "Layout", "View"]);
        let general = &sections(false)[0];
        assert_eq!(general.rows[0], ("Command palette".to_string(), "Ctrl+Shift+P".to_string()));
    }
}
