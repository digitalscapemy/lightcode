//! A desktop notification when an agent goes from working to waiting, unless
//! the person is already looking at it. Clicking it brings the pane forward.

use std::collections::HashMap;

use core_lc::pty::now_ms;
use core_lc::types::{PaneStatus, StatusSource, StatusUpdate};
use gpui::{Context, Global, SystemNotification, Window};
use model::split_tree;

use crate::workspace::Workspace;

/// One notification per pane per five seconds at most.
pub const COOLDOWN_MS: u64 = 5000;

#[derive(Default)]
struct LastNotified(HashMap<String, u64>);

impl Global for LastNotified {}

/// The title and body, as v1.0.3 wrote them. An estimated status (≈) comes
/// from an agent that is not Claude, and only ever says a turn seems to have
/// ended.
pub fn notice_text(label: &str, u: &StatusUpdate, agent_label: Option<&str>) -> (String, String) {
    let title = if u.status == PaneStatus::WaitingApproval {
        format!("{label}: needs approval")
    } else {
        format!("{label}: waiting for you")
    };
    let body = if u.status == PaneStatus::WaitingApproval {
        match &u.last_tool {
            Some(t) => format!("Claude wants to run {t}"),
            None => "Claude is waiting for a permission".to_string(),
        }
    } else if u.source == Some(StatusSource::Heuristic) {
        format!("{} seems to have finished its turn", agent_label.unwrap_or("The agent"))
    } else {
        "Claude finished its turn".to_string()
    };
    (title, body)
}

impl Workspace {
    fn pane_label(&self, pane_id: &str) -> String {
        let Some(tab) = self.store.tab_of_pane(pane_id) else { return "Claude".into() };
        let crew = split_tree::pane_nodes(&tab.layout).into_iter().find(|n| n.id == pane_id).and_then(|n| n.crew.clone());
        match crew {
            None => tab.name.clone(),
            Some(c) if c.lead => format!("{} \u{00b7} \u{266a} orchestra", tab.name),
            Some(c) => format!("{} \u{00b7} @{}", tab.name, c.handle),
        }
    }

    /// Whether the person can already see that this pane is waiting: its own
    /// tab is on screen, or, for a worker, its lead's is, where the strip
    /// shows the card.
    fn in_view(&self, pane_id: &str, window: &Window) -> bool {
        if !window.is_window_active() {
            return false;
        }
        let active = self.store.state.active_tab_id.as_deref();
        let Some(tab) = self.store.tab_of_pane(pane_id) else { return false };
        if Some(tab.id.as_str()) == active {
            return true;
        }
        let crew = split_tree::pane_nodes(&tab.layout).into_iter().find(|n| n.id == pane_id).and_then(|n| n.crew.clone());
        let Some(crew) = crew.filter(|c| !c.lead) else { return false };
        self.store.state.tabs.iter().any(|t| {
            Some(t.id.as_str()) == active
                && split_tree::pane_nodes(&t.layout).iter().any(|n| n.crew.as_ref().is_some_and(|c| c.id == crew.id && c.lead))
        })
    }

    /// Only on the working to waiting edge, never for a pane in view.
    pub fn maybe_notify(&mut self, prev: Option<PaneStatus>, u: &StatusUpdate, window: &Window, cx: &mut Context<Self>) {
        if !matches!(u.status, PaneStatus::WaitingInput | PaneStatus::WaitingApproval) || prev != Some(PaneStatus::Working) {
            return;
        }
        if self.in_view(&u.pane_id, window) {
            return;
        }
        let now = now_ms();
        let last = cx.default_global::<LastNotified>();
        if now.saturating_sub(last.0.get(&u.pane_id).copied().unwrap_or(0)) < COOLDOWN_MS {
            return;
        }
        last.0.insert(u.pane_id.clone(), now);
        let agent = self
            .store
            .tab_of_pane(&u.pane_id)
            .and_then(|t| split_tree::pane_nodes(&t.layout).into_iter().find(|n| n.id == u.pane_id).and_then(|n| n.agent.clone()))
            .and_then(|a| core_lc::agents::agent(&a).map(|ad| ad.label));
        let (title, body) = notice_text(&self.pane_label(&u.pane_id), u, agent);
        cx.show_system_notification(SystemNotification {
            tag: format!("lightcode-{}", u.pane_id).into(),
            title: title.into(),
            body: body.into(),
            actions: Vec::new(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upd(status: PaneStatus, tool: Option<&str>, source: Option<StatusSource>) -> StatusUpdate {
        StatusUpdate { pane_id: "p".into(), status, last_tool: tool.map(Into::into), last_activity: 0, source }
    }

    #[test]
    fn texts() {
        assert_eq!(
            notice_text("api", &upd(PaneStatus::WaitingApproval, Some("Bash"), None), None),
            ("api: needs approval".into(), "Claude wants to run Bash".into())
        );
        assert_eq!(notice_text("api", &upd(PaneStatus::WaitingInput, None, None), None).1, "Claude finished its turn");
        assert_eq!(
            notice_text("api", &upd(PaneStatus::WaitingInput, None, Some(StatusSource::Heuristic)), Some("Codex")).1,
            "Codex seems to have finished its turn"
        );
    }
}
