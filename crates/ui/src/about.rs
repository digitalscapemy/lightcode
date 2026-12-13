//! The About dialog: the mark, the version, who made it, what is new in this
//! version, the licence, and links. Ported from about.ts.
//!
//! Public entry point: [`open_about`]`(ws, window, cx)`, for the version
//! button and the palette's "About" command.
//!
//! Not ported: "Check for updates" (there is no updater in the Rust app yet);
//! the footer links to the latest release instead.

use gpui::{
    App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, FontWeight, KeyDownEvent, SharedString, Window,
    div, prelude::*, px,
};
use model::changelog::{DEVELOPER, about_entry};
use model::external_url::is_safe_external_url;

use crate::components::{ButtonKind, ModalParts, button, modal, small_button};
use crate::theme;
use crate::welcome::logo;
use crate::workspace::Workspace;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/digitalscapemy/lightcode";
pub const RELEASES_URL: &str = "https://github.com/digitalscapemy/lightcode/releases/latest";
pub const LICENSE_URL: &str = "https://github.com/digitalscapemy/lightcode/blob/main/LICENSE";
pub const LICENSE_LINE: &str = "MIT License with the Commons Clause. Copyright 2026 Digital Scape MY.";

/// The entry heading, as v1.0.3 wrote it: "v1.0.3 \u{00b7} 2026-12-10".
fn entry_head(version: &str, date: &str) -> String {
    format!("v{version} \u{00b7} {date}")
}

/// Open a link in the browser, only if it is a plain web address.
fn open_link(url: &str, cx: &mut App) {
    if is_safe_external_url(url) {
        cx.open_url(url);
    }
}

pub struct AboutView {
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for AboutView {}

impl Focusable for AboutView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AboutView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hero = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(theme::SPACE_1)
            .pt(theme::SPACE_2)
            .pb(theme::SPACE_1)
            // The same mark as the welcome page, still.
            .child(logo("about-logo", 64.0, false))
            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(theme::fg()).child("Light Code"))
            .child(div().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(format!("v{VERSION}")))
            .child(div().text_size(theme::FS_XS).text_color(theme::fg_muted()).child(format!("Developed by {DEVELOPER}")));

        // Only the running version's notes: history lives in the repo.
        let mut log = div()
            .id("about-changelog")
            .flex()
            .flex_col()
            .max_h(px(220.))
            .overflow_y_scroll()
            .border_1()
            .border_color(theme::border())
            .rounded(theme::RADIUS_MD)
            .py(theme::SPACE_2)
            .px(px(10.))
            .text_size(theme::FS_XS);
        if let Some(entry) = about_entry(VERSION) {
            log = log.child(div().text_color(theme::fg()).mb(theme::SPACE_1).child(entry_head(entry.version, entry.date)));
            for note in entry.notes {
                log = log.child(
                    div()
                        .flex()
                        .gap(theme::SPACE_2)
                        .pl(theme::SPACE_1)
                        .text_color(theme::fg_muted())
                        .line_height(gpui::relative(1.6))
                        .child(div().flex_none().child("\u{2022}"))
                        .child(div().flex_1().min_w_0().child(*note)),
                );
            }
        }

        let link = |id: &'static str, label: &'static str, url: &'static str| {
            small_button(id, label, ButtonKind::Ghost).on_click(move |_, _, cx| open_link(url, cx))
        };
        let licence = div()
            .flex()
            .flex_col()
            .gap(theme::SPACE_1)
            .child(div().text_size(theme::FS_XS).text_color(theme::fg_muted()).child(LICENSE_LINE))
            .child(
                div()
                    .flex()
                    .gap(theme::SPACE_1)
                    .child(link("about-source", "Source code", REPO_URL))
                    .child(link("about-license", "License", LICENSE_URL)),
            );

        let body = div()
            .flex()
            .flex_col()
            .gap(theme::SPACE_2)
            .child(hero)
            .child(div().mt(theme::SPACE_1).text_size(theme::FS_SM).font_weight(FontWeight::SEMIBOLD).text_color(theme::fg()).child("What's new"))
            .child(log)
            .child(licence);

        let footer = div()
            .flex()
            .gap(theme::SPACE_2)
            .child(button("about-releases", "Latest release", ButtonKind::Default).on_click(|_, _, cx| open_link(RELEASES_URL, cx)))
            .child(button("about-done", "Done", ButtonKind::Primary).on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))));

        let me = cx.entity().downgrade();
        modal(
            "about",
            ModalParts {
                title: Some(SharedString::from("About")),
                subtitle: None,
                body: body.into_any_element(),
                footer: Some(footer.into_any_element()),
                width: px(480.),
            },
            move |_, cx| {
                let _ = me.update(cx, |_, cx| cx.emit(DismissEvent));
            },
        )
        .track_focus(&self.focus)
        .on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
            if ev.keystroke.key == "escape" {
                cx.stop_propagation();
                cx.emit(DismissEvent);
            }
        }))
    }
}

/// Show the About dialog (the version button, the palette's "About").
pub fn open_about(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let view = cx.new(|cx| AboutView { focus: cx.focus_handle() });
    ws.open_overlay(view, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_and_running_version() {
        assert_eq!(entry_head("1.0.3", "2026-12-10"), "v1.0.3 \u{00b7} 2026-12-10");
        // The running version always has notes to show (its own, or the newest).
        assert!(about_entry(VERSION).is_some());
    }

    #[test]
    fn links_are_safe_to_open() {
        for url in [REPO_URL, RELEASES_URL, LICENSE_URL] {
            assert!(is_safe_external_url(url), "{url}");
        }
    }

    #[test]
    fn no_em_dash_in_text() {
        assert!(!LICENSE_LINE.contains('\u{2014}'));
    }
}
