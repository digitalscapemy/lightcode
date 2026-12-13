//! The small dialogs: a confirm, a choice and a one-line prompt, as v1.0.3's
//! confirmDialog, choiceDialog and promptDialog. Drawn as the workspace's
//! overlay; `done` runs only on an answer, and dismissing is saying no.

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Subscription, WeakEntity,
    Window, div, prelude::*, px,
};

use crate::components::{self, ButtonKind, ModalParts};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::Workspace;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogAnswer {
    Yes,
    Pick(usize),
    Text(String),
}

type Validate = Box<dyn Fn(&str) -> Option<String>>;

pub type DialogDone = Box<dyn FnOnce(DialogAnswer, &mut Window, &mut App)>;

pub struct ChoiceOption {
    pub label: String,
    pub note: Option<String>,
}

enum DialogKind {
    Confirm { label: String },
    Choice { options: Vec<ChoiceOption> },
    Prompt { input: Entity<TextInput>, label: String, validate: Validate },
}

/// A confirm, a choice or a one-line prompt, as v1.0.3's confirmDialog,
/// choiceDialog and promptDialog. `done` runs only on an answer; dismissing
/// is saying no and runs nothing.
pub struct Dialog {
    ws: WeakEntity<Workspace>,
    focus: FocusHandle,
    message: String,
    kind: DialogKind,
    error: Option<String>,
    done: Option<DialogDone>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for Dialog {}

impl Focusable for Dialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.kind {
            DialogKind::Prompt { input, .. } => input.read(cx).focus_handle(cx),
            _ => self.focus.clone(),
        }
    }
}

impl Dialog {
    fn finish(&mut self, answer: Option<DialogAnswer>, window: &mut Window, cx: &mut Context<Self>) {
        let done = self.done.take();
        cx.emit(DismissEvent);
        if let (Some(a), Some(f)) = (answer, done) {
            f(a, window, cx);
        }
        refocus_later(self.ws.clone(), window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = match &self.kind {
            DialogKind::Confirm { .. } => DialogAnswer::Yes,
            DialogKind::Choice { .. } => DialogAnswer::Pick(0),
            DialogKind::Prompt { input, validate, .. } => {
                let text = input.read(cx).text().trim().to_string();
                if let Some(e) = validate(&text) {
                    self.error = Some(e);
                    cx.notify();
                    return;
                }
                DialogAnswer::Text(text)
            }
        };
        self.finish(Some(answer), window, cx);
    }
}

impl Render for Dialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div().flex().flex_col().gap(theme::SPACE_3).child(div().text_color(theme::fg()).child(self.message.clone()));
        let mut primary: Option<String> = None;
        match &self.kind {
            DialogKind::Confirm { label } => primary = Some(label.clone()),
            DialogKind::Prompt { input, label, .. } => {
                primary = Some(label.clone());
                body = body.child(
                    div()
                        .h(theme::BUTTON_H)
                        .px(theme::SPACE_2)
                        .flex()
                        .items_center()
                        .border_1()
                        .border_color(theme::border_strong())
                        .rounded(theme::RADIUS_MD)
                        .bg(theme::bg())
                        .child(input.clone()),
                );
                if let Some(e) = &self.error {
                    body = body.child(div().text_size(theme::FS_SM).text_color(theme::danger_text()).child(e.clone()));
                }
            }
            DialogKind::Choice { options } => {
                let mut list = div().flex().flex_col().gap(theme::SPACE_1);
                for (i, o) in options.iter().enumerate() {
                    let mut row = div()
                        .id(("choice", i))
                        .flex()
                        .flex_col()
                        .px(theme::SPACE_3)
                        .py(theme::SPACE_2)
                        .border_1()
                        .border_color(if i == 0 { theme::accent() } else { theme::border_strong() })
                        .rounded(theme::RADIUS_MD)
                        .bg(theme::bg_raised())
                        .hover(|s| s.bg(theme::bg_hover()))
                        .child(div().text_color(if o.note.is_some() { theme::fg_muted() } else { theme::fg() }).child(o.label.clone()))
                        .on_click(cx.listener(move |d, _, window, cx| d.finish(Some(DialogAnswer::Pick(i)), window, cx)));
                    if let Some(n) = &o.note {
                        row = row.child(div().text_size(theme::FS_SM).text_color(theme::fg_subtle()).child(n.clone()));
                    }
                    list = list.child(row);
                }
                body = body.child(list);
            }
        }
        let mut footer = div()
            .flex()
            .gap(theme::SPACE_2)
            .child(components::button("dlg-cancel", "Cancel", ButtonKind::Default).on_click(cx.listener(|d, _, w, cx| d.finish(None, w, cx))));
        if let Some(label) = primary {
            footer = footer.child(components::button("dlg-ok", label, ButtonKind::Primary).on_click(cx.listener(|d, _, w, cx| d.submit(w, cx))));
        }
        let me = cx.entity().downgrade();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|d, e: &KeyDownEvent, w, cx| match e.keystroke.key.as_str() {
                "escape" => d.finish(None, w, cx),
                "enter" if !matches!(d.kind, DialogKind::Choice { .. }) => d.submit(w, cx),
                _ => {}
            }))
            .child(components::modal(
                "dialog",
                ModalParts { title: None, subtitle: None, body: body.into_any_element(), footer: Some(footer.into_any_element()), width: px(440.) },
                move |w, cx| {
                    let _ = me.update(cx, |d, cx| d.finish(None, w, cx));
                },
            ))
    }
}

fn open_dialog(ws: &mut Workspace, message: String, kind: DialogKind, done: DialogDone, window: &mut Window, cx: &mut Context<Workspace>) {
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| {
        let mut subs = Vec::new();
        if let DialogKind::Prompt { input, .. } = &kind {
            subs.push(cx.subscribe_in(input, window, |d: &mut Dialog, _, e: &InputEvent, window, cx| match e {
                InputEvent::Submit(_) => d.submit(window, cx),
                InputEvent::Cancel => d.finish(None, window, cx),
                InputEvent::Changed(_) => {
                    if d.error.take().is_some() {
                        cx.notify();
                    }
                }
            }));
        }
        Dialog { ws: weak, focus: cx.focus_handle(), message, kind, error: None, done: Some(done), _subs: subs }
    });
    ws.open_overlay(view, window, cx);
}

/// Ask yes or no. `done` runs only on yes (with DialogAnswer::Yes), outside
/// any workspace update, so it may update the workspace itself.
pub fn open_confirm(
    ws: &mut Workspace,
    message: String,
    label: &str,
    done: impl FnOnce(DialogAnswer, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_dialog(ws, message, DialogKind::Confirm { label: label.to_string() }, Box::new(done), window, cx);
}

pub fn open_choice(
    ws: &mut Workspace,
    message: String,
    options: Vec<ChoiceOption>,
    done: impl FnOnce(DialogAnswer, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_dialog(ws, message, DialogKind::Choice { options }, Box::new(done), window, cx);
}

#[allow(clippy::too_many_arguments)]
pub fn open_prompt(
    ws: &mut Workspace,
    message: String,
    initial: String,
    label: &str,
    validate: impl Fn(&str) -> Option<String> + 'static,
    done: impl FnOnce(DialogAnswer, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let input = cx.new(|cx| {
        let mut i = TextInput::new("", cx);
        i.set_text(&initial, cx);
        i
    });
    let kind = DialogKind::Prompt { input, label: label.to_string(), validate: Box::new(validate) };
    open_dialog(ws, message, kind, Box::new(done), window, cx);
}

/// Once the dialog is gone and nothing else took its place, the keyboard goes
/// back to the panes.
fn refocus_later(ws: WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| {
        let _ = ws.update(cx, |w, cx| {
            if w.overlay.is_none() {
                w.refocus(window, cx);
            }
        });
    });
}
