//! Toasts: short notices stacked bottom-right. Flat, following the theme, no
//! coloured left stripe: the tone shows in the icon only. Errors stay until
//! dismissed; everything else leaves after five seconds. At most four show.

use std::rc::Rc;

use gpui::{App, SharedString, Window, div, prelude::*, px};

use crate::components::{ButtonKind, small_button};
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Info,
    Success,
    Warning,
    Error,
}

pub const MAX_VISIBLE: usize = 4;
pub const LIFETIME_MS: u64 = 5000;

pub type ToastAction = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct Toast {
    pub id: u64,
    pub tone: Tone,
    pub title: SharedString,
    pub detail: Option<SharedString>,
    pub action: Option<(SharedString, ToastAction)>,
    /// None: stays until dismissed.
    pub expires_at: Option<u64>,
}

/// How long a toast of this tone stays, in ms. None: until dismissed.
pub fn lifetime(tone: Tone, duration: Option<u64>) -> Option<u64> {
    if tone == Tone::Error { None } else { Some(duration.unwrap_or(LIFETIME_MS)) }
}

fn icon(t: Tone) -> (&'static str, gpui::Hsla) {
    match t {
        Tone::Info => ("i", theme::accent()),
        Tone::Success => ("\u{2713}", theme::success()),
        Tone::Warning => ("!", theme::warning()),
        Tone::Error => ("\u{2715}", theme::danger()),
    }
}

/// The stack, newest at the bottom. `dismiss(id)` is the caller's.
pub fn render_stack(toasts: &[Toast], dismiss: impl Fn(u64, &mut Window, &mut App) + Clone + 'static) -> impl IntoElement {
    let shown = toasts.iter().rev().take(MAX_VISIBLE).rev();
    let mut stack = div().absolute().right(theme::SPACE_4).bottom(theme::SPACE_4).flex().flex_col().gap(theme::SPACE_2).w(px(360.));
    for t in shown {
        let (glyph, color) = icon(t.tone);
        let mut text = div().flex().flex_col().flex_1().gap(px(2.)).child(div().text_color(theme::fg()).child(t.title.clone()));
        if let Some(d) = &t.detail {
            text = text.child(div().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(d.clone()));
        }
        let id = t.id;
        let d1 = dismiss.clone();
        let mut row = div()
            .id(("toast", t.id))
            .occlude()
            .cursor(gpui::CursorStyle::Arrow)
            .flex()
            .items_start()
            .gap(theme::SPACE_3)
            .p(theme::SPACE_3)
            .bg(theme::bg_raised())
            .border_1()
            .border_color(theme::border_strong())
            .rounded(theme::RADIUS_MD)
            .shadow_md()
            .text_size(theme::FS_MD)
            .child(div().flex_none().w(px(16.)).text_color(color).child(glyph))
            .child(text);
        if let Some((label, run)) = t.action.clone() {
            let d2 = dismiss.clone();
            row = row.child(small_button(("toast-action", id), label, ButtonKind::Default).on_click(move |_, w, cx| {
                run(w, cx);
                d2(id, w, cx);
            }));
        }
        row = row.child(
            div()
                .id(("toast-close", id))
                .flex_none()
                .text_color(theme::fg_subtle())
                .hover(|s| s.text_color(theme::fg()))
                .child("\u{00d7}")
                .on_click(move |_, w, cx| d1(id, w, cx)),
        );
        stack = stack.child(row);
    }
    stack
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_stay_others_leave() {
        assert_eq!(lifetime(Tone::Error, Some(100)), None);
        assert_eq!(lifetime(Tone::Info, None), Some(5000));
        assert_eq!(lifetime(Tone::Success, Some(800)), Some(800));
    }
}
