//! Shared building blocks, after v1.0.3's `.btn`, `.chip`, modal and menu
//! styles. Flat: solid fills, one accent, no gradients or glows.

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, Hsla, MouseButton, SharedString, Stateful, Window, div,
    prelude::*, px,
};

use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    Default,
    Primary,
    Ghost,
    Danger,
}

/// `.btn`: 28px tall, 12px side padding (22px / 8px when small).
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: ButtonKind) -> Stateful<Div> {
    let (bg, border, fg, hover_bg, hover_fg): (Hsla, Hsla, Hsla, Hsla, Hsla) = match kind {
        ButtonKind::Default => (theme::bg_raised(), theme::border_strong(), theme::fg(), theme::bg_hover(), theme::fg()),
        ButtonKind::Primary => (theme::accent(), theme::accent(), theme::on_accent(), theme::accent_hover(), theme::on_accent()),
        ButtonKind::Ghost => (gpui::transparent_black(), gpui::transparent_black(), theme::fg_muted(), theme::bg_hover(), theme::fg()),
        ButtonKind::Danger => (theme::bg_raised(), theme::border_strong(), theme::danger_text(), theme::bg_hover(), theme::danger_text()),
    };
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(theme::SPACE_1)
        .h(theme::BUTTON_H)
        .px(theme::SPACE_3)
        .border_1()
        .border_color(border)
        .rounded(theme::RADIUS_MD)
        .bg(bg)
        .text_color(fg)
        .text_size(theme::FS_MD)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .child(label.into())
}

/// A small button (`.btn-sm`).
pub fn small_button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: ButtonKind) -> Stateful<Div> {
    button(id, label, kind).h(px(22.)).px(theme::SPACE_2).text_size(theme::FS_SM)
}

/// A square icon-only button.
pub fn icon_button(id: impl Into<ElementId>, glyph: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(theme::BUTTON_H)
        .h(theme::BUTTON_H)
        .rounded(theme::RADIUS_MD)
        .text_color(theme::fg_muted())
        .cursor_pointer()
        .hover(|s| s.bg(theme::bg_hover()).text_color(theme::fg()))
        .child(glyph.into())
}

/// `.chip`: a small outlined label.
pub fn chip(text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::SPACE_1)
        .h(px(18.))
        .px(px(6.))
        .border_1()
        .border_color(theme::border_strong())
        .rounded(theme::RADIUS_SM)
        .text_color(theme::fg_muted())
        .text_size(theme::FS_XS)
        .child(text.into())
}

/// A keyboard shortcut drawn as a key cap.
pub fn kbd(text: impl Into<SharedString>) -> Div {
    div()
        .px(px(5.))
        .h(px(18.))
        .flex()
        .items_center()
        .rounded(theme::RADIUS_SM)
        .border_1()
        .border_color(theme::border_strong())
        .bg(theme::bg())
        .text_color(theme::fg_muted())
        .text_size(theme::FS_XS)
        .child(text.into())
}

/// What a modal is built from.
pub struct ModalParts {
    pub title: Option<SharedString>,
    pub subtitle: Option<SharedString>,
    pub body: AnyElement,
    pub footer: Option<AnyElement>,
    /// The dialog box's width.
    pub width: gpui::Pixels,
}

type Handler = Box<dyn Fn(&mut Window, &mut App) + 'static>;

/// A centred dialog over a dimmed backdrop. A click on the backdrop or the ×
/// calls `on_dismiss`; Escape is the caller's (its view handles keys).
pub fn modal(id: impl Into<ElementId>, parts: ModalParts, on_dismiss: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    let dismiss: std::rc::Rc<Handler> = std::rc::Rc::new(Box::new(on_dismiss));
    let d1 = dismiss.clone();
    let mut card = div()
        .id("modal-card")
        .flex()
        .flex_col()
        .w(parts.width)
        .max_h(gpui::relative(0.85))
        .bg(theme::bg_panel())
        .border_1()
        .border_color(theme::border_strong())
        .rounded(theme::RADIUS_LG)
        .shadow_lg()
        .overflow_hidden()
        // Clicks inside the card never reach the backdrop.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if let Some(title) = parts.title {
        let mut heading = div().flex().flex_col().gap(px(2.)).flex_1().child(
            div().text_size(theme::FS_LG).text_color(theme::fg()).font_weight(gpui::FontWeight::SEMIBOLD).child(title),
        );
        if let Some(sub) = parts.subtitle {
            heading = heading.child(div().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(sub));
        }
        card = card.child(
            div()
                .flex()
                .items_start()
                .gap(theme::SPACE_2)
                .px(theme::SPACE_4)
                .pt(theme::SPACE_4)
                .pb(theme::SPACE_3)
                .child(heading)
                .child(icon_button("modal-close", "\u{2715}").on_click(move |_, w, cx| d1(w, cx))),
        );
    }
    card = card.child(div().id("modal-body").flex_1().min_h_0().overflow_y_scroll().px(theme::SPACE_4).pb(theme::SPACE_4).child(parts.body));
    if let Some(footer) = parts.footer {
        card = card.child(
            div()
                .flex()
                .justify_end()
                .gap(theme::SPACE_2)
                .px(theme::SPACE_4)
                .py(theme::SPACE_3)
                .border_t_1()
                .border_color(theme::border())
                .child(footer),
        );
    }
    div()
        .id(id)
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::backdrop())
        .on_mouse_down(MouseButton::Left, move |_, w, cx| dismiss(w, cx))
        .child(card)
}

/// One row of a popup menu.
pub struct MenuItem {
    pub label: SharedString,
    pub shortcut: Option<SharedString>,
    pub disabled: bool,
    /// Draw a line above this item.
    pub separator_before: bool,
    pub action: Handler,
}

impl MenuItem {
    pub fn new(label: impl Into<SharedString>, action: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        MenuItem { label: label.into(), shortcut: None, disabled: false, separator_before: false, action: Box::new(action) }
    }
    pub fn shortcut(mut self, s: impl Into<SharedString>) -> Self {
        self.shortcut = Some(s.into());
        self
    }
    pub fn separator(mut self) -> Self {
        self.separator_before = true;
        self
    }
    pub fn disabled(mut self, d: bool) -> Self {
        self.disabled = d;
        self
    }
}

/// A popup menu card. The caller positions it (absolute) and closes it.
pub fn menu(id: impl Into<ElementId>, items: Vec<MenuItem>) -> Stateful<Div> {
    let mut card = div()
        .id(id)
        .flex()
        .flex_col()
        .min_w(px(200.))
        .py(theme::SPACE_1)
        .bg(theme::bg_raised())
        .border_1()
        .border_color(theme::border_strong())
        .rounded(theme::RADIUS_MD)
        .shadow_md()
        .text_size(theme::FS_MD)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    for (i, item) in items.into_iter().enumerate() {
        if item.separator_before {
            card = card.child(div().h(px(1.)).my(theme::SPACE_1).bg(theme::border()));
        }
        let action = item.action;
        let mut row = div()
            .id(("menu-item", i))
            .flex()
            .items_center()
            .gap(theme::SPACE_3)
            .h(px(28.))
            .px(theme::SPACE_3)
            .mx(theme::SPACE_1)
            .rounded(theme::RADIUS_SM)
            .child(div().flex_1().child(item.label));
        if let Some(s) = item.shortcut {
            row = row.child(div().text_size(theme::FS_XS).text_color(theme::fg_subtle()).child(s));
        }
        if item.disabled {
            row = row.text_color(theme::fg_subtle());
        } else {
            row = row
                .text_color(theme::fg())
                .cursor_pointer()
                .hover(|s| s.bg(theme::bg_hover()))
                .on_click(move |_: &ClickEvent, w, cx| action(w, cx));
        }
        card = card.child(row);
    }
    card
}

/// A labelled on/off switch row, as the settings panel uses.
pub fn toggle_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    hint: Option<SharedString>,
    on: bool,
    toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let knob = div()
        .flex_none()
        .w(px(30.))
        .h(px(16.))
        .rounded_full()
        .p(px(2.))
        .flex()
        .when(on, |d| d.justify_end().bg(theme::accent()))
        .when(!on, |d| d.justify_start().bg(theme::bg_active()))
        .child(div().w(px(12.)).h(px(12.)).rounded_full().bg(theme::fg()));
    let mut text = div().flex().flex_col().flex_1().gap(px(2.)).child(div().text_color(theme::fg()).child(label.into()));
    if let Some(h) = hint {
        text = text.child(div().text_size(theme::FS_SM).text_color(theme::fg_muted()).child(h));
    }
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(theme::SPACE_3)
        .py(theme::SPACE_2)
        .child(text)
        .child(knob)
        .on_click(move |_, w, cx| toggle(w, cx))
}
