//! The layout and state types the UI persists (was src/shared/types.ts).
//!
//! Field names and shapes match the Electron app's state.json exactly, so a
//! state file written by v1.0.3 loads here unchanged and the other way round.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn whole_number<S: serde::Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(x) if x.fract() == 0.0 && x.abs() < 1e15 => s.serialize_i64(*x as i64),
        Some(x) => s.serialize_f64(*x),
        None => s.serialize_none(),
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The role a pane holds, as remembered across restarts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneNodeRole {
    pub id: String,
    /// Folder this squad shares; where reports are written and read.
    pub squad_dir: String,
}

/// Which agent a pane runs, by adapter id ('claude', 'codex', 'gemini',
/// 'shell'). A string rather than an enum so a state file written by a later
/// version still loads; an id nobody knows is treated as no agent named.
pub type AgentKind = String;

/// The crew a pane belongs to: an orchestra lead and the workers it drives.
///
/// Linked by a crew id and a handle, never by pane id. Pane ids are minted
/// afresh on every restart (see regen_pane_ids), so a link stored as one would
/// point at nothing the next morning; an id and a handle on each member's own
/// node come back with the node and need no remapping at all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneNodeCrew {
    /// Stable across restarts. Every member of one crew carries the same id.
    /// Defaulted so a damaged entry loads and normalise_crews can repair or
    /// drop it, instead of the whole state file failing to load.
    #[serde(default)]
    pub id: String,
    /// How the crew addresses this pane: `lc send @developer ...`. Unique per crew.
    #[serde(default)]
    pub handle: String,
    /// The pane conducting. One per crew; normalise_crews settles any dispute.
    #[serde(default, skip_serializing_if = "is_false")]
    pub lead: bool,
    /// The lead's worker strip is folded to one line.
    #[serde(default, skip_serializing_if = "is_false")]
    pub strip_collapsed: bool,
}

/// What the person has allowed a crew, set from the Orchestra panel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrewSettings {
    /// The lead may answer its workers' permission prompts with `lc approve`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_may_approve: Option<bool>,
    /// Driving outside the crew is refused rather than warned about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// The lead's commands to its workers are held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
}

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
    /// Squad role this pane holds, and where its squad keeps its reports.
    ///
    /// On the layout node rather than only in memory so a role survives a
    /// restart. A pane that came back as a plain terminal while still sitting
    /// in its role's worktree would be the worst of both: the branch says it is
    /// the developer, the agent has never been told, and nothing on screen
    /// disagrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<PaneNodeRole>,
    /// The orchestra this pane conducts or plays in. None: an ordinary pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<PaneNodeCrew>,
    /// The agent this pane was opened for. None: whatever the user types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentKind>,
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
    /// Orchestra panel docked open. Absent means closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orch_panel_open: Option<bool>,
    /// Per-crew permissions, keyed by crew id. Absent, or absent for a crew,
    /// means every setting off: the defaults are the cautious ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew_settings: Option<BTreeMap<String, CrewSettings>>,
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
            orch_panel_open: None,
            crew_settings: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn electron_state_round_trips() {
        let json = r#"{"version":1,"activeTabId":"t1","tabs":[{"id":"t1","name":"A","projectPath":"C:\\p","layout":{"type":"split","orientation":"row","children":[{"type":"pane","id":"p1","crew":{"id":"c","handle":"lead","lead":true}},{"type":"pane","id":"p2","agent":"codex"}],"sizes":[0.5,0.5]}}],"fontSize":13,"crewSettings":{"c":{"strict":true}}}"#;
        let s: PersistedState = serde_json::from_str(json).unwrap();
        assert_eq!(s.tabs.len(), 1);
        let back = serde_json::to_string(&s).unwrap();
        let again: PersistedState = serde_json::from_str(&back).unwrap();
        assert_eq!(s, again);
        assert!(back.contains(r#""lead":true"#));
        assert!(!back.contains("stripCollapsed"));
        assert!(back.contains(r#""fontSize":13,"#) || back.contains(r#""fontSize":13}"#), "{back}");
    }

    #[test]
    fn a_crew_missing_its_handle_still_loads() {
        let json = r#"{"version":1,"activeTabId":null,"tabs":[{"id":"t","name":"A","projectPath":"","layout":{"type":"pane","id":"p","crew":{"id":"c"}}}]}"#;
        let s: PersistedState = serde_json::from_str(json).unwrap();
        let LayoutNode::Pane(p) = &s.tabs[0].layout else { panic!() };
        assert_eq!(p.crew.as_ref().unwrap().handle, "");
    }
}
