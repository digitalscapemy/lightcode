//! Auto-continue ("babysitter"): when on for a pane, an agent that stops and
//! waits for input is nudged to carry on, up to a cap. The rules are
//! model::babysitter's; this keeps the one instance, feeds it statuses and
//! typing, and types its nudges.

use std::time::Duration;

use core_lc::pty::now_ms;
use core_lc::types::PaneStatus;
use gpui::{App, Context, Global};
use model::babysitter::Babysitter;

use crate::toast::Tone;
use crate::workspace::Workspace;

#[derive(Default)]
pub struct Sitter(pub Babysitter);

impl Global for Sitter {}

pub fn is_on(pane: &str, cx: &App) -> bool {
    cx.try_global::<Sitter>().is_some_and(|s| s.0.is_on(pane))
}

impl Workspace {
    pub fn toggle_babysitter(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        let status = self.store.pane_status.get(pane_id).cloned();
        let on = cx.default_global::<Sitter>().0.toggle(pane_id, None, status.as_ref(), now_ms());
        let title = if on { "Auto-continue on" } else { "Auto-continue off" };
        let detail = on.then(|| format!("Nudges the agent to keep going when it stops, up to {} times in a row.", Babysitter::MAX));
        self.toast(Tone::Info, title, detail, cx);
        self.ensure_babysitter_ticks(cx);
        cx.notify();
    }

    /// Every status change goes through here.
    pub fn babysitter_status(&mut self, pane_id: &str, next: PaneStatus, estimated: bool, cx: &mut Context<Self>) {
        if let Some(s) = cx.try_global::<Sitter>()
            && s.0.is_on(pane_id)
        {
            cx.global_mut::<Sitter>().0.handle_status_change(pane_id, next, estimated, now_ms());
        }
    }

    /// A person typed here: the consecutive-nudge count starts over.
    pub fn babysitter_manual_input(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        if cx.has_global::<Sitter>() {
            cx.global_mut::<Sitter>().0.note_manual_input(pane_id);
        }
    }

    pub fn babysitter_forget(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        if cx.has_global::<Sitter>() {
            cx.global_mut::<Sitter>().0.forget_pane(pane_id);
        }
    }

    /// One timer for every pane, started on first use.
    fn ensure_babysitter_ticks(&mut self, cx: &mut Context<Self>) {
        if self.babysitter_ticking {
            return;
        }
        self.babysitter_ticking = true;
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(1000)).await;
                let alive = this
                    .update(cx, |w, cx| {
                        let statuses = w.store.pane_status.clone();
                        let nudges = cx.default_global::<Sitter>().0.tick(now_ms(), |id| statuses.get(id));
                        for n in nudges {
                            // The nudge and its Enter, typed straight into the pty.
                            if let Some(s) = w.bridge.session(&n.pane_id) {
                                s.write_raw(n.data.as_bytes());
                            }
                        }
                        if cx.global_mut::<Sitter>().0.take_changed() {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        self._tasks.push(task);
    }
}
