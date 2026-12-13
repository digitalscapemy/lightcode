//! Two agents, one working tree: say so, and never do more than say so.
//! Ported from `coexist.ts`.
//!
//! Worktrees exist because several agents editing one checkout overwrite each
//! other. Nothing connected that to auto mode, though, and auto mode is exactly
//! when nobody is watching: four babysat panes in one folder will happily undo
//! each other's edits for an hour, and the first sign of it is a file that
//! looks nothing like what either agent thought it wrote.
//!
//! What this module does NOT do is prevent it. Working four panes in one
//! folder by hand is a legitimate way to work, often the right one, when the
//! agents are reading rather than writing, or when you are watching them. A
//! tool that refuses that has decided it knows the user's job better than they
//! do. So this is a sentence in a header, dismissible, and nothing else: no
//! confirmation, no refusal, no dialog between someone and the thing they
//! asked for.
//!
//! Pure on purpose (no UI, no IPC) so the rule can be tested directly.

use std::collections::{BTreeMap, HashMap, HashSet};

/// What the warning needs to know about one pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneGit {
    pub pane_id: String,
    /// The pane's git root, or None when it is not in a repository.
    pub root: Option<String>,
    /// The babysitter is armed on this pane.
    pub auto: bool,
}

/// Panes that share a working tree with another pane, at least one of which
/// is running unattended, mapped to what to tell them.
///
/// The rule is deliberately narrow, because a warning that appears when it
/// does not have to is a warning nobody reads by the time it matters:
///
///  - Fewer than two panes in a root: nothing to collide with.
///  - Nobody in the group is on auto: a human is driving, and two people
///    editing one checkout is just a normal day.
///  - Panes in different roots never warn about each other, which is precisely
///    what makes a worktree the answer: moving one pane out clears it.
///
/// Every pane in an offending group is told, not only the automated ones. The
/// pane about to be overwritten has as much reason to know as the pane doing
/// it.
pub fn shared_root_warnings(panes: &[PaneGit]) -> BTreeMap<String, String> {
    let mut by_root: HashMap<&str, Vec<&PaneGit>> = HashMap::new();
    for pane in panes {
        if let Some(root) = pane.root.as_deref() {
            by_root.entry(root).or_default().push(pane);
        }
    }

    let mut warnings = BTreeMap::new();
    for group in by_root.values() {
        if group.len() < 2 {
            continue;
        }
        let automated = group.iter().filter(|p| p.auto).count();
        if automated == 0 {
            continue;
        }
        let text = warning_text(group.len(), automated);
        for pane in group {
            warnings.insert(pane.pane_id.clone(), text.clone());
        }
    }
    warnings
}

/// The sentence itself, carrying the fix rather than only the fact.
///
/// "2 agents share this folder" states a problem and leaves the reader to work
/// out what to do about it; the second half is the whole value of saying
/// anything. The menu path is named because that is where the answer lives
/// and it is not otherwise discoverable from a warning.
fn warning_text(total: usize, automated: usize) -> String {
    let subject = if automated == total {
        format!("{total} auto-mode panes share this folder")
    } else {
        format!("{total} panes share this folder, {automated} on auto")
    };
    format!("{subject}: they can overwrite each other. Give one its own worktree (⋮ → Open Worktree…).")
}

/// Panes that have been told once and do not want telling again.
///
/// Not persisted. A pane is a shell someone opened for a reason, and the
/// reason ends when the pane does; carrying a dismissal into a new pane would
/// mean the one time it mattered was the time it stayed quiet.
#[derive(Clone, Debug, Default)]
pub struct CoexistDismissals {
    dismissed: HashSet<String>,
}

impl CoexistDismissals {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn dismiss(&mut self, pane_id: &str) {
        self.dismissed.insert(pane_id.to_string());
    }

    pub fn is_dismissed(&self, pane_id: &str) -> bool {
        self.dismissed.contains(pane_id)
    }

    /// Call when the pane goes away, so a reused id starts fresh.
    pub fn forget(&mut self, pane_id: &str) {
        self.dismissed.remove(pane_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: &str, root: Option<&str>, auto: bool) -> PaneGit {
        PaneGit { pane_id: id.into(), root: root.map(Into::into), auto }
    }

    fn keys(w: &BTreeMap<String, String>) -> Vec<&str> {
        w.keys().map(String::as_str).collect()
    }

    #[test]
    fn says_nothing_about_a_pane_on_its_own() {
        assert!(shared_root_warnings(&[pane("a", Some("/repo"), true)]).is_empty());
    }

    #[test]
    fn says_nothing_when_nobody_is_on_auto() {
        // Two people working one checkout is a normal day, not a problem to report.
        let w = shared_root_warnings(&[pane("a", Some("/repo"), false), pane("b", Some("/repo"), false)]);
        assert!(w.is_empty());
    }

    #[test]
    fn warns_every_pane_in_the_group_not_only_the_automated_one() {
        // The pane about to be overwritten has as much reason to know as the
        // one doing the overwriting.
        let w = shared_root_warnings(&[pane("a", Some("/repo"), true), pane("b", Some("/repo"), false)]);
        assert_eq!(keys(&w), ["a", "b"]);
    }

    #[test]
    fn keeps_panes_in_different_roots_apart() {
        // This is what makes a worktree the answer: moving one pane out clears it.
        let w = shared_root_warnings(&[pane("a", Some("/repo"), true), pane("b", Some("/repo-worktrees/x"), true)]);
        assert!(w.is_empty());
    }

    #[test]
    fn ignores_panes_that_are_not_in_a_repository() {
        let w = shared_root_warnings(&[pane("a", None, true), pane("b", None, true)]);
        assert!(w.is_empty());
    }

    #[test]
    fn warns_only_the_group_that_has_an_automated_pane() {
        let w = shared_root_warnings(&[
            pane("a", Some("/one"), true),
            pane("b", Some("/one"), false),
            pane("c", Some("/two"), false),
            pane("d", Some("/two"), false),
        ]);
        assert_eq!(keys(&w), ["a", "b"]);
    }

    #[test]
    fn names_the_counts_and_the_fix_in_the_sentence() {
        let all = shared_root_warnings(&[pane("a", Some("/repo"), true), pane("b", Some("/repo"), true)]);
        let all = &all["a"];
        assert!(all.contains("2 auto-mode panes"));
        assert!(all.contains("Open Worktree"));

        let some = shared_root_warnings(&[
            pane("a", Some("/repo"), true),
            pane("b", Some("/repo"), false),
            pane("c", Some("/repo"), false),
        ]);
        assert!(some["a"].contains("3 panes share this folder, 1 on auto"));
    }

    #[test]
    fn remembers_a_pane_that_has_been_told_once() {
        let mut d = CoexistDismissals::new();
        assert!(!d.is_dismissed("a"));
        d.dismiss("a");
        assert!(d.is_dismissed("a"));
    }

    #[test]
    fn forgets_when_the_pane_goes_away_so_a_reused_id_starts_fresh() {
        let mut d = CoexistDismissals::new();
        d.dismiss("a");
        d.forget("a");
        assert!(!d.is_dismissed("a"));
    }
}
