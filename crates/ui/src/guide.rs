//! The guide dialog: one of `model::guides::GUIDES`, with what happened, why,
//! and numbered steps carrying the command to copy or the page to open. For
//! the fixes that are the user's to make, so they are never left holding only
//! an error.
//!
//! Entry points:
//! - `open_guide(ws, "execution-policy", window, cx)`: the guide on its own.
//! - `open_guide_then(ws, id, back, window, cx)`: a guide opened from another
//!   dialog (Setup, the account manager). There is one overlay slot, so the
//!   dialog underneath is handed back in `back` and reopened, state intact,
//!   when the guide closes, the way v1.0.3 stacked one modal over another.
//!
//! An unknown id opens nothing.

use std::rc::Rc;

use gpui::{
    App, ClipboardItem, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, KeyDownEvent, SharedString,
    WeakEntity, Window, div, prelude::*, px,
};
use model::external_url::is_safe_external_url;
use model::guides::{self, Guide, GuideStep};

use crate::components::{self, ButtonKind, ModalParts};
use crate::theme;
use crate::toast::Tone;
use crate::workspace::Workspace;

/// Reopens whatever was showing before the guide.
pub type Back = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// The platform name the guides use for system pages (Node's spelling).
pub fn platform_name() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

/// Show a guide over the workspace.
pub fn open_guide(ws: &mut Workspace, guide_id: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    open(ws, guide_id, None, window, cx);
}

/// Show a guide; closing it runs `back` (which reopens the dialog it came from).
pub fn open_guide_then(ws: &mut Workspace, guide_id: &str, back: Back, window: &mut Window, cx: &mut Context<Workspace>) {
    open(ws, guide_id, Some(back), window, cx);
}

fn open(ws: &mut Workspace, guide_id: &str, back: Option<Back>, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(guide) = guides::guide(guide_id) else { return };
    let me = cx.entity().downgrade();
    let view = cx.new(|cx| GuideView { ws: me, guide, focus: cx.focus_handle(), copied: None, back });
    ws.open_overlay(view, window, cx);
}

/// What a step offers besides its text, after the checks: a web link only if
/// it is http(s), a settings page only if this platform has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepActions {
    pub command: Option<&'static str>,
    pub url: Option<(&'static str, &'static str)>,
    pub page: Option<(&'static str, &'static str)>,
}

pub fn step_actions(step: &GuideStep, platform: &str) -> StepActions {
    StepActions {
        command: step.command,
        url: step.url.filter(|u| is_safe_external_url(u)).map(|u| (u, step.url_label.unwrap_or("Open page"))),
        page: step
            .page
            .and_then(|p| guides::system_page_uri(p.key(), platform))
            .map(|uri| (uri, step.page_label.unwrap_or("Open settings"))),
    }
}

pub struct GuideView {
    ws: WeakEntity<Workspace>,
    guide: &'static Guide,
    focus: FocusHandle,
    /// The step whose command was just copied (its button reads "Copied").
    copied: Option<usize>,
    back: Option<Back>,
}

impl EventEmitter<DismissEvent> for GuideView {}

impl Focusable for GuideView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl GuideView {
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.back.clone() {
            Some(back) => {
                let _ = self.ws.update(cx, |ws, cx| back(ws, window, cx));
            }
            None => cx.emit(DismissEvent),
        }
    }

    fn copy(&mut self, i: usize, command: &'static str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(command.to_string()));
        self.copied = Some(i);
        let _ = self.ws.update(cx, |ws, cx| {
            ws.toast(Tone::Success, "Command copied", Some("Paste it into PowerShell and press Enter.".into()), cx);
        });
        cx.notify();
    }

    fn render_step(&self, i: usize, step: &GuideStep, cx: &mut Context<Self>) -> impl IntoElement {
        let acts = step_actions(step, platform_name());
        let mut col = div().flex().flex_col().items_start().gap(theme::SPACE_2).flex_1().min_w_0().child(
            div().text_color(theme::fg()).line_height(px(20.)).child(SharedString::from(step.text)),
        );
        if let Some(cmd) = acts.command {
            let label = if self.copied == Some(i) { "Copied" } else { "Copy" };
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_2)
                    .w_full()
                    .py(theme::SPACE_1)
                    .pr(theme::SPACE_1)
                    .pl(theme::SPACE_3)
                    .border_1()
                    .border_color(theme::border_strong())
                    .rounded(theme::RADIUS_MD)
                    .bg(theme::bg())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(term::view::FONT_FAMILY)
                            .text_size(theme::FS_SM)
                            .text_color(theme::fg())
                            .child(cmd),
                    )
                    .child(
                        components::small_button(("guide-copy", i), label, ButtonKind::Default)
                            .on_click(cx.listener(move |v, _, _, cx| v.copy(i, cmd, cx))),
                    ),
            );
        }
        if let Some((url, label)) = acts.url {
            col = col.child(
                components::small_button(("guide-url", i), label, ButtonKind::Default).on_click(move |_, _, cx| cx.open_url(url)),
            );
        }
        if let Some((uri, label)) = acts.page {
            col = col.child(
                components::small_button(("guide-page", i), label, ButtonKind::Default).on_click(move |_, _, cx| cx.open_url(uri)),
            );
        }
        // Step numbers drawn explicitly, as v1.0.3's ::before counter did.
        div()
            .flex()
            .items_start()
            .gap(px(10.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(22.))
                    .rounded_full()
                    .bg(theme::accent_soft())
                    .text_color(theme::accent_hover())
                    .text_size(theme::FS_XS)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child((i + 1).to_string()),
            )
            .child(col)
    }
}

impl Render for GuideView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let g = self.guide;
        let mut body = div().flex().flex_col().gap(theme::SPACE_3).child(
            div().text_color(theme::fg_muted()).line_height(px(20.)).child(SharedString::from(g.why)),
        );
        if g.no_admin {
            body = body.child(
                div().flex().child(
                    components::chip("No admin rights needed")
                        .border_color(gpui::transparent_black())
                        .bg(theme::accent_soft())
                        .text_color(theme::accent_hover()),
                ),
            );
        }
        let mut steps = div().flex().flex_col().gap(theme::SPACE_3);
        for (i, step) in g.steps.iter().enumerate() {
            steps = steps.child(self.render_step(i, step, cx));
        }
        body = body.child(steps);
        let footer = components::button("guide-done", "Done", ButtonKind::Primary)
            .on_click(cx.listener(|v, _, window, cx| v.close(window, cx)));
        let me = cx.entity().downgrade();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" || e.keystroke.key == "enter" {
                    v.close(window, cx);
                }
            }))
            .child(components::modal(
                "guide-modal",
                ModalParts {
                    title: Some(g.title.into()),
                    subtitle: None,
                    body: body.into_any_element(),
                    footer: Some(footer.into_any_element()),
                    width: px(540.),
                },
                move |window, cx| {
                    let _ = me.update(cx, |v, cx| v.close(window, cx));
                },
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::guides::{GUIDES, SystemPage};

    #[test]
    fn web_links_pass_the_allow_list_and_others_are_dropped() {
        let ok = GuideStep { text: "x", url: Some("https://example.com/a"), ..Default::default() };
        assert_eq!(step_actions(&ok, "win32").url, Some(("https://example.com/a", "Open page")));
        let bad = GuideStep { text: "x", url: Some("file:///C:/Windows"), url_label: Some("Go"), ..Default::default() };
        assert_eq!(step_actions(&bad, "win32").url, None);
    }

    #[test]
    fn a_settings_page_shows_only_where_the_platform_has_it() {
        let s = GuideStep { text: "x", page: Some(SystemPage::WindowsRansomwareProtection), page_label: Some("Open it"), ..Default::default() };
        assert_eq!(step_actions(&s, "win32").page, Some(("windowsdefender://ransomwareprotection", "Open it")));
        assert_eq!(step_actions(&s, "darwin").page, None);
    }

    #[test]
    fn every_guide_step_has_text() {
        for g in GUIDES {
            for s in g.steps {
                assert!(!s.text.is_empty(), "{}", g.id);
            }
        }
    }
}
