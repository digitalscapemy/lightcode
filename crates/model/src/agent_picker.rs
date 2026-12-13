//! The agent pickers' rows: the squad dialog's per-role select, "Add Worker…"
//! and "Agent ▸". Ported from `agentPicker.ts`.
//!
//! An agent whose command main could not find on PATH is dimmed and says so,
//! and can still be picked: the PATH the app started with is not always the
//! one a pane's login shell ends up with, and a picker that refuses what the
//! shell would have found is the feature getting in the way. An adapter
//! written from documentation alone says that too.

use std::collections::HashMap;

use core_lc::agents::AGENTS;

/// One row of an agent picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentOption {
    pub id: &'static str,
    /// What the row reads: the agent's name, with its caveat when it has one.
    pub label: String,
    /// Why it is dimmed, or None when it is not.
    pub note: Option<String>,
}

/// Every agent, in the table's order. Pure. `available` maps an agent id to
/// whether its command was found on PATH; an id it does not mention counts as
/// found, since nothing says otherwise.
pub fn agent_options(available: &HashMap<String, bool>) -> Vec<AgentOption> {
    AGENTS
        .iter()
        .map(|a| {
            let missing = !a.bin.is_empty() && available.get(a.id) == Some(&false);
            let mut notes: Vec<String> = Vec::new();
            if missing {
                notes.push(format!("`{}` was not found on PATH", a.bin));
            }
            if a.untested {
                notes.push("not yet tried with Light Code".to_string());
            }
            let suffix = if missing {
                " (not found)"
            } else if a.untested {
                " (untested)"
            } else {
                ""
            };
            AgentOption {
                id: a.id,
                label: format!("{}{}", a.label, suffix),
                note: if notes.is_empty() { None } else { Some(notes.join("; ")) },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn avail(pairs: &[(&str, bool)]) -> HashMap<String, bool> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    fn row(rows: &[AgentOption], id: &str) -> AgentOption {
        rows.iter().find(|r| r.id == id).cloned().unwrap()
    }

    #[test]
    fn lists_every_agent_plainly_when_it_was_found() {
        let rows = agent_options(&avail(&[("claude", true), ("codex", true), ("gemini", true), ("shell", true)]));
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), ["claude", "codex", "gemini", "shell"]);
        assert_eq!(
            row(&rows, "claude"),
            AgentOption { id: "claude", label: "Claude Code".into(), note: None }
        );
    }

    #[test]
    fn dims_an_agent_whose_command_was_not_found_but_keeps_it() {
        let codex = row(&agent_options(&avail(&[("codex", false)])), "codex");
        assert_eq!(codex.label, "Codex (not found)");
        let note = codex.note.unwrap();
        assert!(note.contains("codex") && note.contains("not found on PATH"), "{note}");
    }

    #[test]
    fn says_an_adapter_has_not_been_tried() {
        let gemini = row(&agent_options(&avail(&[("gemini", true)])), "gemini");
        assert_eq!(gemini.label, "Gemini (untested)");
        assert!(gemini.note.unwrap().contains("not yet tried"));
    }

    #[test]
    fn never_calls_the_shell_missing() {
        assert_eq!(row(&agent_options(&avail(&[("shell", false)])), "shell").note, None);
    }

    #[test]
    fn does_not_dim_what_it_was_not_told_about() {
        assert_eq!(row(&agent_options(&HashMap::new()), "codex").note, None);
    }
}
