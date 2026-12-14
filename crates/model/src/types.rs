//! The layout and state types the UI persists (was src/shared/types.ts).
//!
//! Field names and shapes match the Electron app's state.json exactly, so a
//! state file written by v1.0.3 loads here unchanged and the other way round.
//!
//! A v1.0.3 file may still carry what the removed orchestra and squad features
//! saved (`role` and `crew` on a pane, `orchPanelOpen`, `crewSettings`). None of
//! these types deny unknown fields, so those keys are read past and dropped on
//! the next save; nothing else in the file is touched.

use serde::{Deserialize, Serialize};

fn whole_number<S: serde::Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(x) if x.fract() == 0.0 && x.abs() < 1e15 => s.serialize_i64(*x as i64),
        Some(x) => s.serialize_f64(*x),
        None => s.serialize_none(),
    }
}

/// Which agent a pane runs, by adapter id ('claude', 'codex', 'gemini',
/// 'shell'). A string rather than an enum so a state file written by a later
/// version still loads; an id nobody knows is treated as no agent named.
pub type AgentKind = String;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Orientation {
    Row,
    Column,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneNode {
    pub id: String,
    /// User-set title; overrides shell titles and survives restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Last live cwd (from shell integration); respawn opens here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The agent this pane was opened for. None: whatever the user types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentKind>,
    /// Chat mode in this pane, if it was opened: comes back after a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<PaneChat>,
}

/// A pane's chat: which agent, which conversation to carry on, and whether
/// the chat (rather than the terminal) was showing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneChat {
    /// "claude" or "codex".
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default)]
    pub visible: bool,
}

impl PaneNode {
    pub fn new(id: impl Into<String>) -> Self {
        PaneNode { id: id.into(), ..Default::default() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitNode {
    pub orientation: Orientation,
    pub children: Vec<LayoutNode>,
    /// Fractions summing to 1, one per child.
    pub sizes: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum LayoutNode {
    Pane(PaneNode),
    Split(SplitNode),
}

impl LayoutNode {
    pub fn pane(id: impl Into<String>) -> Self {
        LayoutNode::Pane(PaneNode::new(id))
    }
    pub fn as_pane(&self) -> Option<&PaneNode> {
        match self {
            LayoutNode::Pane(p) => Some(p),
            LayoutNode::Split(_) => None,
        }
    }
    pub fn as_pane_mut(&mut self) -> Option<&mut PaneNode> {
        match self {
            LayoutNode::Pane(p) => Some(p),
            LayoutNode::Split(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabState {
    pub id: String,
    pub name: String,
    pub project_path: String,
    pub layout: LayoutNode,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowState {
    pub width: f64,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default)]
    pub maximized: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedState {
    /// Always 1.
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowState>,
    #[serde(default)]
    pub active_tab_id: Option<String>,
    #[serde(default)]
    pub tabs: Vec<TabState>,
    /// Terminal font size in px, shared by every pane. Absent on pre-0.3 state.
    /// Written as an integer when whole (`14`, not `14.0`), as Electron did.
    #[serde(default, skip_serializing_if = "Option::is_none", serialize_with = "whole_number")]
    pub font_size: Option<f64>,
    /// Git tree panel docked open. Absent on pre-0.5 state, which means closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_panel_open: Option<bool>,
    /// The git panel fetches from the remote every few minutes while it is
    /// open. Absent means on: it only ever reads the remote, and a panel that
    /// says "in sync" about a remote it last saw yesterday is worse than one
    /// that asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_auto_fetch: Option<bool>,
}

impl Default for PersistedState {
    fn default() -> Self {
        PersistedState {
            version: 1,
            window: None,
            active_tab_id: None,
            tabs: Vec::new(),
            font_size: None,
            git_panel_open: None,
            git_auto_fetch: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn electron_state_round_trips() {
        let json = r#"{"version":1,"activeTabId":"t1","tabs":[{"id":"t1","name":"A","projectPath":"C:\\p","layout":{"type":"split","orientation":"row","children":[{"type":"pane","id":"p1","name":"api"},{"type":"pane","id":"p2","agent":"codex"}],"sizes":[0.5,0.5]}}],"fontSize":13}"#;
        let s: PersistedState = serde_json::from_str(json).unwrap();
        assert_eq!(s.tabs.len(), 1);
        let back = serde_json::to_string(&s).unwrap();
        let again: PersistedState = serde_json::from_str(&back).unwrap();
        assert_eq!(s, again);
        assert!(back.contains(r#""fontSize":13,"#) || back.contains(r#""fontSize":13}"#), "{back}");
    }

    // A state file from v1.0.3 with an orchestra and a squad in it: everything
    // the removed features saved is read past, and the panes come back plain.
    #[test]
    fn a_v1_0_3_file_with_crews_and_roles_still_loads() {
        let json = r#"{"version":1,"activeTabId":"t1","tabs":[{"id":"t1","name":"A","projectPath":"/p","layout":{"type":"split","orientation":"row","children":[{"type":"pane","id":"p1","crew":{"id":"c","handle":"lead","lead":true,"stripCollapsed":true},"role":{"id":"orchestrator","squadDir":"/p-squad"}},{"type":"pane","id":"p2","agent":"codex","crew":{"id":"c"}}],"sizes":[0.5,0.5]}}],"fontSize":13,"orchPanelOpen":true,"crewSettings":{"c":{"strict":true,"leadMayApprove":true,"paused":false}}}"#;
        let s: PersistedState = serde_json::from_str(json).unwrap();
        let LayoutNode::Split(split) = &s.tabs[0].layout else { panic!() };
        assert_eq!(split.children[0].as_pane(), Some(&PaneNode::new("p1")));
        assert_eq!(split.children[1].as_pane().unwrap().agent.as_deref(), Some("codex"));
        let back = serde_json::to_string(&s).unwrap();
        for gone in ["crew", "role", "orchPanelOpen", "crewSettings", "squadDir"] {
            assert!(!back.contains(gone), "{back}");
        }
    }
}
