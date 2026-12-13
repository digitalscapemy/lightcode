//! Auto-continue "babysitter" (was src/renderer/src/babysitter.ts): when
//! enabled on a pane, it nudges Claude to keep going after it finishes a turn,
//! so long autonomous runs don't stall while the user is away.
//!
//! Safety, by design:
//!  - Opt-in per pane; off by default.
//!  - Only fires on `waiting-input` (the turn genuinely ended). It NEVER acts on
//!    `waiting-approval` (permission prompts always need a human) nor on a
//!    status estimated from an agent's terminal (source `heuristic`, the ≈):
//!    quiet is not proof the turn ended, and a guess must not type.
//!  - Caps at MAX_NUDGES consecutive auto-nudges, then stands down until the
//!    user intervenes (types in the pane) or re-toggles it.
//!
//! No timers in here: the TS armed a `setTimeout`; this records when the nudge
//! falls due, and the UI calls `tick` with the time and each pane's current
//! status. What a nudge would type comes back as a `Nudge` for the UI to write.

use std::collections::HashMap;

use core_lc::types::{PaneStatus, StatusSource, StatusUpdate};

/// Consecutive nudges before the sitter stands down.
pub const MAX_NUDGES: u32 = 5;

/// Grace period after a turn ends before nudging. This is the whole wait: main
/// now reports `waiting-input` the moment the stop_reason lands, where it used
/// to sit on a ~4s timer first.
pub const IDLE_THRESHOLD_MS: u64 = 12_000;

pub const DEFAULT_NUDGE: &str = "continue";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Sitter {
    on: bool,
    nudge: String,
    count: u32,
    /// When the armed nudge falls due (ms); None when not armed.
    due_at: Option<u64>,
}

impl Default for Sitter {
    fn default() -> Self {
        Sitter { on: false, nudge: DEFAULT_NUDGE.to_string(), count: 0, due_at: None }
    }
}

/// A write the babysitter wants made: `data` typed into `pane_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nudge {
    pub pane_id: String,
    pub data: String,
}

/// Claude says its turn ended. An estimate (≈) never counts.
fn settled_turn(status: Option<&StatusUpdate>) -> bool {
    status.is_some_and(|u| {
        u.status == PaneStatus::WaitingInput && u.source != Some(StatusSource::Heuristic)
    })
}

#[derive(Debug, Default)]
pub struct Babysitter {
    sitters: HashMap<String, Sitter>,
    /// Several things care when a sitter changes: Mission Control repaints its
    /// nudge counts, and the shared-folder warning has to be recomputed because
    /// arming a pane changes the answer without any directory having changed.
    /// The TS kept a list of listeners; here it is a flag the UI takes.
    changed: bool,
}

impl Babysitter {
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&mut self, pane_id: &str) -> &mut Sitter {
        self.sitters.entry(pane_id.to_string()).or_default()
    }

    pub fn is_on(&self, pane_id: &str) -> bool {
        self.sitters.get(pane_id).is_some_and(|s| s.on)
    }

    pub fn count(&self, pane_id: &str) -> u32 {
        self.sitters.get(pane_id).map_or(0, |s| s.count)
    }

    pub const MAX: u32 = MAX_NUDGES;

    /// True when the pane hit its nudge cap and is waiting for the user.
    pub fn capped(&self, pane_id: &str) -> bool {
        self.sitters.get(pane_id).is_some_and(|s| s.on && s.count >= MAX_NUDGES)
    }

    /// The text a nudge types (Enter follows it).
    pub fn nudge_text(&self, pane_id: &str) -> &str {
        self.sitters.get(pane_id).map_or(DEFAULT_NUDGE, |s| s.nudge.as_str())
    }

    /// When the pane's armed nudge falls due, if it is armed.
    pub fn due_at(&self, pane_id: &str) -> Option<u64> {
        self.sitters.get(pane_id).and_then(|s| s.due_at)
    }

    /// The soonest nudge due on any pane, for the UI to schedule its next tick.
    pub fn next_due(&self) -> Option<u64> {
        self.sitters.values().filter_map(|s| s.due_at).min()
    }

    /// Whether any sitter changed since the last call (the TS listeners' cue).
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// Toggle (or set, with `on`) babysitter for a pane. Returns the new on/off
    /// state. `status` is the pane's current status: a pane already sitting at
    /// a settled turn is armed straight away.
    pub fn toggle(
        &mut self,
        pane_id: &str,
        on: Option<bool>,
        status: Option<&StatusUpdate>,
        now_ms: u64,
    ) -> bool {
        let s = self.get(pane_id);
        s.on = on.unwrap_or(!s.on);
        s.count = 0;
        s.due_at = None;
        if s.on && settled_turn(status) {
            arm(s, now_ms);
        }
        let on = s.on;
        self.changed = true;
        on
    }

    /// Human typed in the pane: reset the consecutive-nudge counter.
    pub fn note_manual_input(&mut self, pane_id: &str) {
        let Some(s) = self.sitters.get_mut(pane_id) else { return };
        if !s.on || s.count == 0 {
            return;
        }
        s.count = 0;
        self.changed = true;
    }

    /// Drop all state for a pane that no longer exists.
    pub fn forget_pane(&mut self, pane_id: &str) {
        self.sitters.remove(pane_id);
    }

    /// Status sink hook: called by the app on every status transition.
    pub fn handle_status_change(&mut self, pane_id: &str, next: PaneStatus, estimated: bool, now_ms: u64) {
        let Some(s) = self.sitters.get_mut(pane_id) else { return };
        if !s.on {
            return;
        }
        if next == PaneStatus::WaitingInput && !estimated {
            arm(s, now_ms);
        } else {
            // working / waiting-approval / idle: stand down.
            s.due_at = None;
        }
    }

    /// Fire every nudge that has fallen due by `now_ms`. `status_of` gives each
    /// pane's status as it is now: re-checked here, so a nudge goes in only if
    /// the pane is still genuinely waiting for input.
    pub fn tick<'a>(
        &mut self,
        now_ms: u64,
        status_of: impl Fn(&str) -> Option<&'a StatusUpdate>,
    ) -> Vec<Nudge> {
        let mut out = Vec::new();
        let mut ids: Vec<&String> = self
            .sitters
            .iter()
            .filter(|(_, s)| s.due_at.is_some_and(|at| at <= now_ms))
            .map(|(id, _)| id)
            .collect();
        ids.sort();
        let ids: Vec<String> = ids.into_iter().cloned().collect();
        for id in ids {
            let s = self.sitters.get_mut(&id).expect("listed above");
            s.due_at = None;
            if !s.on || s.count >= MAX_NUDGES {
                continue;
            }
            // Re-check: only nudge if still genuinely waiting for input.
            if !settled_turn(status_of(&id)) {
                continue;
            }
            out.push(Nudge { pane_id: id.clone(), data: format!("{}\r", s.nudge) });
            s.count += 1;
            self.changed = true;
        }
        out
    }
}

fn arm(s: &mut Sitter, now_ms: u64) {
    s.due_at = None;
    if s.count >= MAX_NUDGES {
        return; // capped: wait for manual reset
    }
    s.due_at = Some(now_ms + IDLE_THRESHOLD_MS);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(status: PaneStatus, source: Option<StatusSource>) -> StatusUpdate {
        StatusUpdate { pane_id: "p".into(), status, last_tool: None, last_activity: 0, source }
    }

    fn waiting() -> StatusUpdate {
        st(PaneStatus::WaitingInput, Some(StatusSource::Hook))
    }

    /// One full turn: the agent ends it at `t`, the grace period runs out.
    fn turn(b: &mut Babysitter, t: u64, now: &StatusUpdate) -> Vec<Nudge> {
        b.handle_status_change("p", now.status, now.source == Some(StatusSource::Heuristic), t);
        b.tick(t + IDLE_THRESHOLD_MS, |_| Some(now))
    }

    #[test]
    fn off_by_default_and_never_nudges_an_unarmed_pane() {
        let mut b = Babysitter::new();
        let w = waiting();
        assert!(!b.is_on("p"));
        assert_eq!(b.count("p"), 0);
        assert!(!b.capped("p"));
        b.handle_status_change("p", PaneStatus::WaitingInput, false, 0);
        assert!(b.tick(1_000_000, |_| Some(&w)).is_empty());
    }

    #[test]
    fn toggle_flips_or_sets_and_reports_a_change() {
        let mut b = Babysitter::new();
        assert!(b.toggle("p", None, None, 0));
        assert!(b.take_changed());
        assert!(!b.take_changed());
        assert!(!b.toggle("p", None, None, 0));
        assert!(b.toggle("p", Some(true), None, 0));
        assert!(b.toggle("p", Some(true), None, 0));
        assert!(!b.toggle("p", Some(false), None, 0));
    }

    #[test]
    fn nudges_after_the_grace_period_once_a_turn_has_ended() {
        let mut b = Babysitter::new();
        b.toggle("p", Some(true), None, 0);
        let w = waiting();
        b.handle_status_change("p", PaneStatus::WaitingInput, false, 1_000);
        assert_eq!(b.due_at("p"), Some(1_000 + IDLE_THRESHOLD_MS));
        assert_eq!(b.next_due(), Some(1_000 + IDLE_THRESHOLD_MS));
        assert!(b.tick(1_000 + IDLE_THRESHOLD_MS - 1, |_| Some(&w)).is_empty(), "too soon");
        let fired = b.tick(1_000 + IDLE_THRESHOLD_MS, |_| Some(&w));
        assert_eq!(fired, vec![Nudge { pane_id: "p".into(), data: "continue\r".into() }]);
        assert_eq!(b.count("p"), 1);
        assert!(b.tick(1_000_000, |_| Some(&w)).is_empty(), "fires once per turn");
    }

    #[test]
    fn arms_at_once_when_switched_on_at_a_settled_turn() {
        let mut b = Babysitter::new();
        b.toggle("p", Some(true), Some(&waiting()), 500);
        assert_eq!(b.due_at("p"), Some(500 + IDLE_THRESHOLD_MS));
        let est = st(PaneStatus::WaitingInput, Some(StatusSource::Heuristic));
        b.toggle("q", Some(true), Some(&est), 500);
        assert_eq!(b.due_at("q"), None, "an estimate is not a settled turn");
    }

    // Permission prompts always need a human.
    #[test]
    fn stands_down_when_the_agent_works_again_or_asks_for_approval() {
        let mut b = Babysitter::new();
        b.toggle("p", Some(true), None, 0);
        for next in [PaneStatus::Working, PaneStatus::WaitingApproval, PaneStatus::Idle] {
            b.handle_status_change("p", PaneStatus::WaitingInput, false, 0);
            b.handle_status_change("p", next, false, 1);
            assert_eq!(b.due_at("p"), None, "{next:?}");
        }
    }

    // Quiet is not proof the turn ended, and a guess must not type.
    #[test]
    fn never_arms_on_an_estimated_status() {
        let mut b = Babysitter::new();
        b.toggle("p", Some(true), None, 0);
        b.handle_status_change("p", PaneStatus::WaitingInput, true, 0);
        assert_eq!(b.due_at("p"), None);
    }

    // Between arming and firing the pane may have moved on, or its status may
    // now be only a guess: the check is made again when the time comes.
    #[test]
    fn rechecks_the_status_before_typing() {
        let mut b = Babysitter::new();
        b.toggle("p", Some(true), None, 0);
        b.handle_status_change("p", PaneStatus::WaitingInput, false, 0);
        let working = st(PaneStatus::Working, None);
        assert!(b.tick(IDLE_THRESHOLD_MS, |_| Some(&working)).is_empty());
        b.handle_status_change("p", PaneStatus::WaitingInput, false, 0);
        let est = st(PaneStatus::WaitingInput, Some(StatusSource::Heuristic));
        assert!(b.tick(IDLE_THRESHOLD_MS, |_| Some(&est)).is_empty());
        b.handle_status_change("p", PaneStatus::WaitingInput, false, 0);
        assert!(b.tick(IDLE_THRESHOLD_MS, |_| None).is_empty());
        assert_eq!(b.count("p"), 0);
    }

    #[test]
    fn caps_at_max_nudges_until_the_user_types_or_re_toggles() {
        let mut b = Babysitter::new();
        b.toggle("p", Some(true), None, 0);
        let w = waiting();
        for i in 0..MAX_NUDGES {
            assert_eq!(turn(&mut b, i as u64 * 100_000, &w).len(), 1);
        }
        assert!(b.capped("p"));
        assert!(turn(&mut b, 10_000_000, &w).is_empty(), "capped");
        assert_eq!(b.due_at("p"), None, "a capped sitter does not even arm");

        b.note_manual_input("p");
        assert_eq!(b.count("p"), 0);
        assert!(!b.capped("p"));
        assert_eq!(turn(&mut b, 20_000_000, &w).len(), 1);

        for i in 0..MAX_NUDGES {
            turn(&mut b, 30_000_000 + i as u64 * 100_000, &w);
        }
        assert!(b.capped("p"));
        b.toggle("p", Some(true), None, 0);
        assert_eq!(b.count("p"), 0, "re-toggling resets the count");
    }

    #[test]
    fn manual_input_only_reports_a_change_when_there_was_a_count() {
        let mut b = Babysitter::new();
        b.note_manual_input("p");
        b.toggle("p", Some(true), None, 0);
        b.take_changed();
        b.note_manual_input("p");
        assert!(!b.take_changed());
        turn(&mut b, 0, &waiting());
        b.take_changed();
        b.note_manual_input("p");
        assert!(b.take_changed());
    }

    #[test]
    fn switching_off_disarms_and_forgetting_drops_the_pane() {
        let mut b = Babysitter::new();
        let w = waiting();
        b.toggle("p", Some(true), Some(&waiting()), 0);
        b.toggle("p", Some(false), Some(&waiting()), 0);
        assert_eq!(b.due_at("p"), None);
        assert!(b.tick(1_000_000, |_| Some(&w)).is_empty());
        b.toggle("p", Some(true), Some(&waiting()), 0);
        b.forget_pane("p");
        assert!(!b.is_on("p"));
        assert_eq!(b.next_due(), None);
        assert!(b.tick(1_000_000, |_| Some(&w)).is_empty());
    }

    #[test]
    fn each_pane_is_its_own_sitter() {
        let mut b = Babysitter::new();
        b.toggle("a", Some(true), None, 0);
        b.toggle("b", Some(true), None, 0);
        b.handle_status_change("a", PaneStatus::WaitingInput, false, 0);
        b.handle_status_change("b", PaneStatus::WaitingInput, false, 5_000);
        let w = waiting();
        let fired = b.tick(IDLE_THRESHOLD_MS, |_| Some(&w));
        assert_eq!(fired.iter().map(|n| n.pane_id.as_str()).collect::<Vec<_>>(), ["a"]);
        let fired = b.tick(IDLE_THRESHOLD_MS + 5_000, |_| Some(&w));
        assert_eq!(fired.iter().map(|n| n.pane_id.as_str()).collect::<Vec<_>>(), ["b"]);
        assert_eq!((b.count("a"), b.count("b")), (1, 1));
    }
}
