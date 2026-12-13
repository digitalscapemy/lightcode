//! Closing a tab, with an offer to take its worktrees with it.
//!
//! Wired to the tab's ×, because × is what people reach for and a close that
//! quietly leaves sixteen checkouts on disk is a trap. A tab with no worktrees
//! closes exactly as it always did: no dialog appears where there is nothing
//! to decide.
//!
//! Removal never forces. Bulk-deleting sixteen checkouts is exactly the shape
//! of action that loses work, so a worktree holding edits is kept and named.
//! Forcing one is still possible from that pane's own menu, one at a time.

use std::path::{Path, PathBuf};

use gpui::{Context, Window};
use model::split_tree;

use crate::orch_panel::{ChoiceOption, DialogAnswer, open_choice};
use crate::toast::Tone;
use crate::workspace::Workspace;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub main_root: PathBuf,
}

/// The question, as v1.0.3 worded it.
pub fn ask_text(found: &[Worktree]) -> String {
    let many = found.len() != 1;
    let names: Vec<String> = found.iter().map(|c| c.branch.clone().unwrap_or_else(|| c.path.display().to_string())).collect();
    format!(
        "{} using {} worktree{}: {}. Removing {} keeps every branch that holds commits, and keeps any worktree still holding edits or untracked files.",
        if many { "These panes are" } else { "This pane is" },
        found.len(),
        if many { "s" } else { "" },
        names.join(", "),
        if many { "them" } else { "it" },
    )
}

/// What was kept, said plainly afterwards.
pub fn kept_notes(kept_worktree: &[String], kept_branch: &[String]) -> Vec<String> {
    let mut notes = Vec::new();
    if !kept_worktree.is_empty() {
        notes.push(format!(
            "Kept {} worktree{} still holding edits or untracked files: {}. Remove one from its own pane menu if you meant to discard it, that is where it names what it deletes.",
            kept_worktree.len(),
            if kept_worktree.len() == 1 { "" } else { "s" },
            kept_worktree.join(", ")
        ));
    }
    if !kept_branch.is_empty() {
        notes.push(format!(
            "Kept {} branch{} holding commits: {}. The worktrees are gone; the work is not.",
            kept_branch.len(),
            if kept_branch.len() == 1 { "" } else { "es" },
            kept_branch.join(", ")
        ));
    }
    notes
}

/// Blocking: the worktrees the given folders sit in, asked of git, not remembered.
fn worktrees_at(cwds: Vec<String>) -> Vec<Worktree> {
    let mut out: Vec<Worktree> = Vec::new();
    for cwd in cwds {
        let info = core_lc::git::git_info(Path::new(&cwd));
        if let (true, true, Some(root), Some(main)) = (info.repo, info.worktree, info.root, info.main_root)
            && !out.iter().any(|w| w.path == root)
        {
            out.push(Worktree { path: root, branch: info.branch, main_root: main });
        }
    }
    out
}

/// Blocking: remove each, never forcing; delete branches only when empty.
fn remove_all(found: &[Worktree]) -> Vec<String> {
    let Some(repo) = found.first().map(|w| w.main_root.clone()) else { return Vec::new() };
    let (mut kept_worktree, mut kept_branch) = (Vec::new(), Vec::new());
    for c in found {
        let removed = core_lc::git::remove_worktree(&c.path, &c.path, false);
        if !removed.ok {
            kept_worktree.push(c.branch.clone().unwrap_or_else(|| c.path.display().to_string()));
            continue;
        }
        let Some(branch) = &c.branch else { continue };
        // Lowercase -d: a branch holding commits survives and says so. An
        // empty one is litter, and while it exists the task name it came from
        // can never be fanned out again.
        if !core_lc::git::delete_branch(&repo, branch).ok {
            kept_branch.push(branch.clone());
        }
    }
    // A folder deleted outside git leaves its record behind, and that record
    // keeps the branch looking checked out. Touches no files.
    core_lc::git::prune_worktrees(&repo);
    kept_notes(&kept_worktree, &kept_branch)
}

impl Workspace {
    pub fn close_tab_with_worktrees(&mut self, tab_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.store.state.tabs.iter().find(|t| t.id == tab_id) else { return };
        let cwds: Vec<String> = split_tree::pane_nodes(&tab.layout).iter().filter_map(|n| n.cwd.clone()).collect();
        let tab = tab_id.to_string();
        let task = cx.spawn_in(window, async move |this, cx| {
            let found = cx.background_executor().spawn(async move { worktrees_at(cwds) }).await;
            let _ = this.update_in(cx, |w, window, cx| {
                if found.is_empty() {
                    w.close_tab(&tab, window, cx);
                    return;
                }
                let n = found.len();
                let options = vec![
                    ChoiceOption { label: "Close only".into(), note: None },
                    ChoiceOption { label: format!("Close and remove {n}"), note: None },
                ];
                let me = cx.entity().downgrade();
                let tab2 = tab.clone();
                // Dismissing cancels the close entirely: the safe answer is
                // never the accidental one.
                open_choice(
                    w,
                    ask_text(&found),
                    options,
                    move |answer, window, cx| {
                        let remove = matches!(answer, DialogAnswer::Pick(1));
                        let _ = me.update(cx, |w, cx| {
                            if !remove {
                                w.close_tab(&tab2, window, cx);
                                return;
                            }
                            w.close_tab(&tab2, window, cx);
                            let task = cx.spawn(async move |this, cx| {
                                let notes = cx.background_executor().spawn(async move { remove_all(&found) }).await;
                                if !notes.is_empty() {
                                    let _ = this.update(cx, |w, cx| {
                                        w.toast(Tone::Warning, "Some work was kept", Some(notes.join("\n\n")), cx);
                                    });
                                }
                            });
                            task.detach();
                        });
                    },
                    window,
                    cx,
                );
            });
        });
        task.detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wt(b: &str) -> Worktree {
        Worktree { path: PathBuf::from(format!("/r-wt/{b}")), branch: Some(b.into()), main_root: PathBuf::from("/r") }
    }

    #[test]
    fn question_names_them() {
        assert!(ask_text(&[wt("a-1")]).starts_with("This pane is using 1 worktree: a-1. Removing it keeps"));
        assert!(ask_text(&[wt("a-1"), wt("a-2")]).starts_with("These panes are using 2 worktrees: a-1, a-2. Removing them"));
    }

    #[test]
    fn notes_say_what_was_kept() {
        assert!(kept_notes(&[], &[]).is_empty());
        let n = kept_notes(&["a-1".into()], &["a-2".into(), "a-3".into()]);
        assert!(n[0].starts_with("Kept 1 worktree still holding"));
        assert!(n[1].starts_with("Kept 2 branches holding commits: a-2, a-3."));
    }
}
