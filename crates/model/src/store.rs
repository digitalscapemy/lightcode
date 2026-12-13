//! The renderer's in-memory app state and its persistence helpers (was
//! src/renderer/src/store.ts).
//!
//! The TypeScript kept these as module globals; here they are one plain
//! `Store` the UI layer owns. The event emitter (`statusListeners`) became a
//! queue of pane ids the UI drains, and the debounced save became an explicit
//! deadline the UI's clock checks: no timers in here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use core_lc::types::{PaneStatus, StatusUpdate};
use core_lc::usage::UsageUpdate;

use crate::types::{CrewSettings, LayoutNode, PersistedState, TabState};

/// Terminal font size, in px, shared by every pane.
///
/// One size for all panes rather than per-pane: the reason to change it is
/// almost always "this layout got dense, fit more in", which applies to the
/// whole grid at once.
pub const FONT_SIZE_DEFAULT: u32 = 14;
pub const FONT_SIZE_MIN: u32 = 8;
pub const FONT_SIZE_MAX: u32 = 32;

pub fn clamp_font_size(px: f64) -> u32 {
    if px.is_nan() {
        return FONT_SIZE_DEFAULT;
    }
    px.round().clamp(FONT_SIZE_MIN as f64, FONT_SIZE_MAX as f64) as u32
}

/// How long a save waits after the last mutation (the TS `persist` debounce).
pub const SAVE_DEBOUNCE_MS: u64 = 500;

/// What the app remembers, the part of it that is saved.
#[derive(Clone, Debug, PartialEq)]
pub struct AppState {
    pub tabs: Vec<TabState>,
    pub active_tab_id: Option<String>,
    pub focused_pane_id: Option<String>,
    pub font_size: u32,
    /// The git tree panel is docked open. Closed until asked for, and remembered.
    pub git_panel_open: bool,
    /// The panel fetches from the remote every few minutes while it is open.
    pub git_auto_fetch: bool,
    /// The Orchestra panel is docked open. Closed until asked for, and remembered.
    pub orch_panel_open: bool,
    /// What the person has allowed each crew, by crew id. Empty for most people.
    pub crew_settings: BTreeMap<String, CrewSettings>,
}

impl Default for AppState {
    fn default() -> Self {
        AppState {
            tabs: Vec::new(),
            active_tab_id: None,
            focused_pane_id: None,
            font_size: FONT_SIZE_DEFAULT,
            git_panel_open: false,
            git_auto_fetch: true,
            orch_panel_open: false,
            crew_settings: BTreeMap::new(),
        }
    }
}

/// The last text typed into a crew member from outside it, and by whom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastSent {
    pub text: String,
    /// When (ms).
    pub at: u64,
    pub by: String,
}

/// One crew setting, as the Orchestra panel toggles it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrewSettingKey {
    LeadMayApprove,
    Strict,
    Paused,
}

#[derive(Debug, Default)]
pub struct Store {
    pub state: AppState,

    /// Latest Claude activity state per pane (ephemeral: never persisted).
    pub pane_status: HashMap<String, StatusUpdate>,

    /// Commands waiting for their pane's first shell prompt.
    ///
    /// A freshly spawned shell is not ready to be typed into (it is still
    /// sourcing rc files) and guessing how long that takes is the class of bug
    /// this app keeps removing. The prompt hook already reports the exact moment
    /// a prompt is drawn, so a command sits here until then. Consumed once, by
    /// the pane's first cwd report (see `take_pending_command`).
    pub pending_command: HashMap<String, String>,

    /// Panes where an agent has been asked for but has not reported yet.
    ///
    /// A fan-out queues `claude` and returns; the agent needs a second or two
    /// more before its first hook arrives and the pane gains a status. In that
    /// window `lc wait --for idle` used to refuse the pane outright ("no agent is
    /// running") which broke the documented fan-then-wait sequence for anyone
    /// quick enough to run it back to back. Knowing that we asked is the honest
    /// difference between "there is no agent here" and "there is not one yet".
    pub expecting_agent: HashSet<String>,

    /// Latest token usage per pane (ephemeral: mirrors what the badge shows).
    pub pane_usage: HashMap<String, UsageUpdate>,

    // What an orchestra's worker cards show beyond status. Ephemeral, and kept
    // only for panes in a crew: nothing writes here for a plain pane. Every
    // entry has to go when its pane does: see forget_crew_signals, which
    // closing a pane, closing a tab and a layout's dropped panes all call.
    /// When each crew member last printed anything (ms).
    pub last_output_at: HashMap<String, u64>,
    /// The last line on each crew member's screen that says something.
    pub pane_last_line: HashMap<String, String>,
    /// The last text typed into each crew member from outside it, and by whom.
    pub last_sent: HashMap<String, LastSent>,
    /// Crew members with a report filed that nobody has looked at yet.
    pub report_landed: HashSet<String>,
    /// Crew members brought back by a restart and silent since. A restart gives
    /// every pane a fresh shell and starts no agent in it, so the card says so
    /// ("restored, agent not running") rather than "no agent", which would read
    /// as though the worker had never had one. Cleared by the pane's first status.
    pub restored_quiet: HashSet<String>,

    /// Panes whose state may have moved since the UI last looked.
    status_notes: Vec<String>,
    /// When the debounced save is due (ms), if one is.
    save_due_at: Option<u64>,
}

const fn status_rank(s: PaneStatus) -> u8 {
    match s {
        PaneStatus::WaitingApproval => 3,
        PaneStatus::WaitingInput => 2,
        PaneStatus::Working => 1,
        PaneStatus::Idle => 0,
    }
}

/// Every pane id in a tab's layout, left to right, top to bottom.
pub fn collect_pane_ids(tab: &TabState) -> Vec<String> {
    fn walk(node: &LayoutNode, ids: &mut Vec<String>) {
        match node {
            LayoutNode::Pane(p) => ids.push(p.id.clone()),
            LayoutNode::Split(s) => s.children.iter().for_each(|c| walk(c, ids)),
        }
    }
    let mut ids = Vec::new();
    walk(&tab.layout, &mut ids);
    ids
}

fn contains_pane(tab: &TabState, pane_id: &str) -> bool {
    collect_pane_ids(tab).iter().any(|id| id == pane_id)
}

/// A fresh id: `prefix_` and eight base-36 characters, like the TS
/// `Math.random().toString(36).slice(2, 10)`.
pub fn new_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        h.write_u128(d.as_nanos());
    }
    let mut n = h.finish();
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut s = String::with_capacity(prefix.len() + 9);
    s.push_str(prefix);
    s.push('_');
    for _ in 0..8 {
        s.push(DIGITS[(n % 36) as usize] as char);
        n /= 36;
    }
    s
}

impl Store {
    pub fn new() -> Self {
        Self::default()
    }

    // ---- status ----

    /// Say a pane's state may have moved: a status report, its shell exiting,
    /// the pane closing. Only the pane id is recorded; whoever drains the queue
    /// reads whatever it cares about from the maps.
    ///
    /// This is what `lc wait` waits on. It used to poll every 250ms because
    /// status arrives by several routes and a poll cannot miss one; the routes
    /// all pass through the few places that call notify_status now, and the
    /// wait keeps a slow poll anyway as a net for a route somebody adds later
    /// and forgets to wire.
    pub fn notify_status(&mut self, pane_id: &str) {
        self.status_notes.push(pane_id.to_string());
    }

    /// The panes notified since the last call, oldest first, repeats kept.
    pub fn take_status_notifications(&mut self) -> Vec<String> {
        std::mem::take(&mut self.status_notes)
    }

    /// Record a status report; returns the status the pane had before.
    ///
    /// The store's part of app.applyStatus. An agent a fan-out asked for has
    /// now reported, so the pane is no longer merely expected to have one. Left
    /// set, it would make `lc wait --for idle` hang for ever on a pane whose
    /// agent has since finished and exited, because that pane reports `idle`
    /// and the expectation says to keep waiting. And something is running in it
    /// again, so a restored card stops saying otherwise.
    pub fn note_status(&mut self, u: StatusUpdate) -> Option<PaneStatus> {
        if u.status != PaneStatus::Idle {
            self.expecting_agent.remove(&u.pane_id);
        }
        self.restored_quiet.remove(&u.pane_id);
        self.pane_status.insert(u.pane_id.clone(), u).map(|p| p.status)
    }

    /// The command queued for a pane's first prompt, taken so it runs once.
    pub fn take_pending_command(&mut self, pane_id: &str) -> Option<String> {
        self.pending_command.remove(pane_id)
    }

    pub fn forget_crew_signals(&mut self, pane_id: &str) {
        self.last_output_at.remove(pane_id);
        self.pane_last_line.remove(pane_id);
        self.last_sent.remove(pane_id);
        self.report_landed.remove(pane_id);
        self.restored_quiet.remove(pane_id);
    }

    /// The most attention-worthy status across a tab's panes (drives the tab dot).
    pub fn tab_status(&self, tab: &TabState) -> PaneStatus {
        let mut best = PaneStatus::Idle;
        for id in collect_pane_ids(tab) {
            if let Some(u) = self.pane_status.get(&id)
                && status_rank(u.status) > status_rank(best)
            {
                best = u.status;
            }
        }
        best
    }

    // ---- tabs ----

    pub fn active_tab(&self) -> Option<&TabState> {
        let id = self.state.active_tab_id.as_deref()?;
        self.state.tabs.iter().find(|t| t.id == id)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut TabState> {
        let id = self.state.active_tab_id.clone()?;
        self.state.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn tab_of_pane(&self, pane_id: &str) -> Option<&TabState> {
        self.state.tabs.iter().find(|t| contains_pane(t, pane_id))
    }

    pub fn tab_of_pane_mut(&mut self, pane_id: &str) -> Option<&mut TabState> {
        self.state.tabs.iter_mut().find(|t| contains_pane(t, pane_id))
    }

    // ---- crew settings ----

    pub fn crew_settings(&self, crew_id: &str) -> Option<&CrewSettings> {
        self.state.crew_settings.get(crew_id)
    }

    pub fn crew_paused(&self, crew_id: &str) -> bool {
        self.crew_settings(crew_id).and_then(|s| s.paused) == Some(true)
    }

    pub fn crew_strict(&self, crew_id: &str) -> bool {
        self.crew_settings(crew_id).and_then(|s| s.strict) == Some(true)
    }

    /// Settings are stored only while true, and a crew with none left has no
    /// entry at all, so the state file of a crew nobody has changed says
    /// nothing about it. (Was app.ts writeCrewSetting.)
    pub fn write_crew_setting(&mut self, crew_id: &str, key: CrewSettingKey, on: bool) {
        let mut settings = self.state.crew_settings.get(crew_id).cloned().unwrap_or_default();
        let slot = match key {
            CrewSettingKey::LeadMayApprove => &mut settings.lead_may_approve,
            CrewSettingKey::Strict => &mut settings.strict,
            CrewSettingKey::Paused => &mut settings.paused,
        };
        *slot = if on { Some(true) } else { None };
        if settings == CrewSettings::default() {
            self.state.crew_settings.remove(crew_id);
        } else {
            self.state.crew_settings.insert(crew_id.to_string(), settings);
        }
    }

    /// A crew disbanded: what the person had allowed it goes with it.
    pub fn remove_crew_settings(&mut self, crew_id: &str) {
        self.state.crew_settings.remove(crew_id);
    }

    // ---- persistence ----

    /// The state as saved to state.json.
    pub fn serialize(&self) -> PersistedState {
        let s = &self.state;
        PersistedState {
            version: 1,
            window: None,
            active_tab_id: s.active_tab_id.clone(),
            tabs: s.tabs.clone(),
            font_size: Some(s.font_size as f64),
            git_panel_open: Some(s.git_panel_open),
            git_auto_fetch: Some(s.git_auto_fetch),
            // Only while open, like crew_settings below: a state file that never
            // had an orchestra in it stays exactly what it was.
            orch_panel_open: s.orch_panel_open.then_some(true),
            // Only once some crew has a setting, so the state file of somebody
            // who has never opened an orchestra is byte for byte what it was.
            crew_settings: (!s.crew_settings.is_empty()).then(|| s.crew_settings.clone()),
        }
    }

    /// Take the saved settings back (the settings half of app.restore). Tabs,
    /// pane ids and crews are rebuilt by the layout code, not here.
    ///
    /// Before any pane is built: a pane reads the font size at construction.
    pub fn restore_settings(&mut self, p: &PersistedState) {
        if let Some(px) = p.font_size
            && px != 0.0
            && !px.is_nan()
        {
            self.state.font_size = clamp_font_size(px);
        }
        self.state.git_panel_open = p.git_panel_open.unwrap_or(false);
        self.state.git_auto_fetch = p.git_auto_fetch.unwrap_or(true);
        self.state.orch_panel_open = p.orch_panel_open.unwrap_or(false);
        self.state.crew_settings = p.crew_settings.clone().unwrap_or_default();
    }

    /// Debounced save: call after every mutation. The save falls due
    /// SAVE_DEBOUNCE_MS after the last call.
    pub fn persist(&mut self, now_ms: u64) {
        self.save_due_at = Some(now_ms + SAVE_DEBOUNCE_MS);
    }

    /// When the pending save falls due, for the UI to schedule a wake-up.
    pub fn save_due_at(&self) -> Option<u64> {
        self.save_due_at
    }

    /// The state to write, once the debounce has run out; None before then or
    /// when nothing changed.
    pub fn take_due_save(&mut self, now_ms: u64) -> Option<PersistedState> {
        match self.save_due_at {
            Some(at) if now_ms >= at => Some(self.flush_persist()),
            _ => None,
        }
    }

    /// Immediate save: used for the quit flush. Cancels the pending one.
    pub fn flush_persist(&mut self) -> PersistedState {
        self.save_due_at = None;
        self.serialize()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Orientation, PaneNode, PaneNodeCrew, SplitNode};

    fn tab(id: &str, layout: LayoutNode) -> TabState {
        TabState { id: id.into(), name: id.into(), project_path: "C:\\p".into(), layout }
    }

    fn split(children: Vec<LayoutNode>) -> LayoutNode {
        let n = children.len();
        LayoutNode::Split(SplitNode { orientation: Orientation::Row, children, sizes: vec![1.0 / n as f64; n] })
    }

    fn status(pane: &str, s: PaneStatus) -> StatusUpdate {
        StatusUpdate { pane_id: pane.into(), status: s, last_tool: None, last_activity: 0, source: None }
    }

    #[test]
    fn font_size_is_clamped_and_rounded() {
        assert_eq!(clamp_font_size(3.0), FONT_SIZE_MIN);
        assert_eq!(clamp_font_size(99.0), FONT_SIZE_MAX);
        assert_eq!(clamp_font_size(13.5), 14);
        assert_eq!(clamp_font_size(13.4), 13);
    }

    #[test]
    fn collects_pane_ids_in_layout_order() {
        let t = tab("t", split(vec![LayoutNode::pane("a"), split(vec![LayoutNode::pane("b"), LayoutNode::pane("c")])]));
        assert_eq!(collect_pane_ids(&t), ["a", "b", "c"]);
    }

    #[test]
    fn finds_the_active_tab_and_the_tab_of_a_pane() {
        let mut s = Store::new();
        s.state.tabs = vec![tab("t1", LayoutNode::pane("a")), tab("t2", split(vec![LayoutNode::pane("b")]))];
        assert!(s.active_tab().is_none());
        s.state.active_tab_id = Some("t2".into());
        assert_eq!(s.active_tab().unwrap().id, "t2");
        assert_eq!(s.tab_of_pane("b").unwrap().id, "t2");
        assert_eq!(s.tab_of_pane("a").unwrap().id, "t1");
        assert!(s.tab_of_pane("zz").is_none());
    }

    #[test]
    fn tab_status_is_the_most_attention_worthy_of_its_panes() {
        let mut s = Store::new();
        let t = tab("t", split(vec![LayoutNode::pane("a"), LayoutNode::pane("b"), LayoutNode::pane("c")]));
        assert_eq!(s.tab_status(&t), PaneStatus::Idle);
        s.note_status(status("a", PaneStatus::Working));
        assert_eq!(s.tab_status(&t), PaneStatus::Working);
        s.note_status(status("b", PaneStatus::WaitingApproval));
        s.note_status(status("c", PaneStatus::WaitingInput));
        assert_eq!(s.tab_status(&t), PaneStatus::WaitingApproval);
        // A pane in another tab does not count.
        s.note_status(status("b", PaneStatus::Idle));
        s.note_status(status("elsewhere", PaneStatus::WaitingApproval));
        assert_eq!(s.tab_status(&t), PaneStatus::WaitingInput);
    }

    // An idle report is not the agent arriving: a pane whose agent exited
    // reports idle, and must not end an expectation a fresh launch set.
    #[test]
    fn a_report_clears_the_expectation_unless_it_is_idle_and_ends_restored_quiet() {
        let mut s = Store::new();
        s.expecting_agent.insert("a".into());
        s.restored_quiet.insert("a".into());
        assert_eq!(s.note_status(status("a", PaneStatus::Idle)), None);
        assert!(s.expecting_agent.contains("a"));
        assert!(!s.restored_quiet.contains("a"));
        assert_eq!(s.note_status(status("a", PaneStatus::Working)), Some(PaneStatus::Idle));
        assert!(!s.expecting_agent.contains("a"));
    }

    #[test]
    fn status_notifications_are_drained_once() {
        let mut s = Store::new();
        s.notify_status("a");
        s.notify_status("b");
        s.notify_status("a");
        assert_eq!(s.take_status_notifications(), ["a", "b", "a"]);
        assert!(s.take_status_notifications().is_empty());
    }

    #[test]
    fn a_pending_command_runs_once() {
        let mut s = Store::new();
        s.pending_command.insert("a".into(), "claude".into());
        assert_eq!(s.take_pending_command("a").as_deref(), Some("claude"));
        assert_eq!(s.take_pending_command("a"), None);
    }

    #[test]
    fn forgetting_crew_signals_clears_every_map_for_that_pane_only() {
        let mut s = Store::new();
        for id in ["a", "b"] {
            s.last_output_at.insert(id.into(), 1);
            s.pane_last_line.insert(id.into(), "x".into());
            s.last_sent.insert(id.into(), LastSent { text: "hi".into(), at: 1, by: "@lead".into() });
            s.report_landed.insert(id.into());
            s.restored_quiet.insert(id.into());
        }
        s.forget_crew_signals("a");
        assert!(!s.last_output_at.contains_key("a"));
        assert!(!s.pane_last_line.contains_key("a"));
        assert!(!s.last_sent.contains_key("a"));
        assert!(!s.report_landed.contains("a"));
        assert!(!s.restored_quiet.contains("a"));
        assert!(s.last_output_at.contains_key("b"));
        assert!(s.last_sent.contains_key("b"));
        assert!(s.report_landed.contains("b"));
    }

    #[test]
    fn crew_settings_are_stored_only_while_true() {
        let mut s = Store::new();
        s.write_crew_setting("c_a", CrewSettingKey::Strict, true);
        assert!(s.crew_strict("c_a"));
        s.write_crew_setting("c_a", CrewSettingKey::Paused, true);
        assert!(s.crew_paused("c_a"));
        s.write_crew_setting("c_a", CrewSettingKey::Strict, false);
        assert_eq!(s.crew_settings("c_a").unwrap().strict, None);
        s.write_crew_setting("c_a", CrewSettingKey::Paused, false);
        assert!(s.crew_settings("c_a").is_none(), "a crew with no settings has no entry");
        s.write_crew_setting("c_b", CrewSettingKey::LeadMayApprove, false);
        assert!(s.state.crew_settings.is_empty());
        s.write_crew_setting("c_b", CrewSettingKey::LeadMayApprove, true);
        s.remove_crew_settings("c_b");
        assert!(s.state.crew_settings.is_empty());
    }

    // Somebody who never opened an orchestra gets the state file they always had.
    #[test]
    fn serialize_leaves_out_orchestra_fields_until_they_are_used() {
        let mut s = Store::new();
        let json = serde_json::to_string(&s.serialize()).unwrap();
        assert!(!json.contains("orchPanelOpen"));
        assert!(!json.contains("crewSettings"));
        assert!(json.contains(r#""gitAutoFetch":true"#));
        s.state.orch_panel_open = true;
        s.write_crew_setting("c_a", CrewSettingKey::Strict, true);
        let json = serde_json::to_string(&s.serialize()).unwrap();
        assert!(json.contains(r#""orchPanelOpen":true"#));
        assert!(json.contains(r#""crewSettings":{"c_a":{"strict":true}}"#));
    }

    #[test]
    fn state_survives_a_save_and_a_restore() {
        let mut s = Store::new();
        let mut lead = PaneNode::new("p1");
        lead.crew = Some(PaneNodeCrew { id: "c_a".into(), handle: "lead".into(), lead: true, strip_collapsed: false });
        s.state.tabs = vec![tab("t1", LayoutNode::Pane(lead))];
        s.state.active_tab_id = Some("t1".into());
        s.state.font_size = 18;
        s.state.git_panel_open = true;
        s.state.git_auto_fetch = false;
        s.state.orch_panel_open = true;
        s.write_crew_setting("c_a", CrewSettingKey::LeadMayApprove, true);
        let json = serde_json::to_string(&s.serialize()).unwrap();

        let back: PersistedState = serde_json::from_str(&json).unwrap();
        let mut r = Store::new();
        r.restore_settings(&back);
        assert_eq!(r.state.font_size, 18);
        assert!(r.state.git_panel_open);
        assert!(!r.state.git_auto_fetch);
        assert!(r.state.orch_panel_open);
        assert_eq!(r.state.crew_settings, s.state.crew_settings);
        assert_eq!(back.tabs, s.state.tabs);
        assert_eq!(back.active_tab_id.as_deref(), Some("t1"));
    }

    // Pre-0.3 and pre-0.5 state files lack these fields: the defaults apply.
    #[test]
    fn restore_fills_in_what_an_old_state_file_lacks() {
        let old: PersistedState = serde_json::from_str(r#"{"version":1,"activeTabId":null,"tabs":[]}"#).unwrap();
        let mut r = Store::new();
        r.state.git_auto_fetch = false;
        r.restore_settings(&old);
        assert_eq!(r.state.font_size, FONT_SIZE_DEFAULT);
        assert!(!r.state.git_panel_open);
        assert!(r.state.git_auto_fetch, "absent means on");
        assert!(!r.state.orch_panel_open);
        assert!(r.state.crew_settings.is_empty());
        let wild: PersistedState = serde_json::from_str(r#"{"version":1,"tabs":[],"fontSize":200}"#).unwrap();
        r.restore_settings(&wild);
        assert_eq!(r.state.font_size, FONT_SIZE_MAX);
    }

    #[test]
    fn persist_is_debounced_and_flush_is_immediate() {
        let mut s = Store::new();
        assert_eq!(s.take_due_save(10_000), None, "nothing changed");
        s.persist(1_000);
        s.persist(1_300);
        assert_eq!(s.save_due_at(), Some(1_300 + SAVE_DEBOUNCE_MS));
        assert_eq!(s.take_due_save(1_600), None);
        assert!(s.take_due_save(1_800).is_some());
        assert_eq!(s.take_due_save(5_000), None, "saved once");
        s.persist(6_000);
        assert_eq!(s.flush_persist().version, 1);
        assert_eq!(s.save_due_at(), None, "a flush cancels the pending save");
    }

    #[test]
    fn new_ids_carry_the_prefix_and_differ() {
        let a = new_id("p");
        let b = new_id("p");
        assert!(a.starts_with("p_"));
        assert_eq!(a.len(), 10);
        assert!(a[2..].chars().all(|c| c.is_ascii_digit() || c.is_ascii_lowercase()));
        assert_ne!(a, b);
    }
}
