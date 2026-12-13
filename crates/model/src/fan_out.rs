//! Fan one task across several agents, each in its own worktree.
//!
//! The move this app exists for. One prompt, four Claudes, four checkouts of
//! the same repository: they cannot overwrite each other, so you can leave and
//! come back to four independent answers and keep whichever is best.
//!
//! Everything after that is `git`: read the branches, merge the one you want.
//! There is no comparison view here for the same reason there is no diff viewer
//! anywhere else in this app.

use core_lc::agents::{LaunchOptions, CLAUDE};
use core_lc::git::branch_name_error;
use serde::{Deserialize, Serialize};

/// Each of these has a real grid in the layout presets, so nobody ends up with
/// more agents than panes. They climb steeply on purpose: the cost climbs with
/// them, and sixteen agents is a decision, not the next notch after eight.
pub const AGENT_COUNTS: [usize; 6] = [2, 3, 4, 6, 8, 16];

/// One branch per agent, numbered so the panes read left to right.
pub fn branch_names_for(task: &str, count: usize) -> Vec<String> {
    (1..=count).map(|i| format!("{task}-{i}")).collect()
}

/// Why this task name cannot be used, or None. Checks the generated branch
/// rather than the name itself: `x.lock` is fine as a task, `x.lock-1` is fine
/// as a ref, but the rule that matters is whatever git will be handed.
pub fn task_name_error(task: &str) -> Option<&'static str> {
    if task.trim().is_empty() {
        return Some("Give the task a name.");
    }
    branch_name_error(&format!("{task}-1"))
}

/// The grid these agents go in: one entry per count, checked by its test.
/// None for a count that is not in AGENT_COUNTS (the TypeScript type ruled
/// those out at compile time).
pub fn layout_id_for(count: usize) -> Option<&'static str> {
    match count {
        2 => Some("2-cols"),
        3 => Some("3-cols"),
        4 => Some("4-grid"),
        6 => Some("6-grid"),
        8 => Some("8-grid"),
        16 => Some("16-grid"),
        _ => None,
    }
}

/// A prompt as a single shell argument.
///
/// Not paths' shell_arg: that one rejects a double quote outright, because in
/// a *path* a quote means something is spoofing one. In a prompt it is
/// ordinary punctuation and has to survive. PowerShell escapes a single quote
/// by doubling it; POSIX shells end the quoted run and splice one in.
///
/// A newline would submit the command line early, splitting the prompt in two,
/// so newlines are flattened. On PowerShell, ps_single_quote also escapes the
/// curly quotes it treats as ', and ps_native_arg_safe stops 5.1 from splitting
/// the prompt into extra arguments when it hands it to the agent binary.
///
/// This is core's agents::quote_prompt, the one quoting every launch line gets,
/// so it also carries the Rust port's fix: a prompt starting with `-` would
/// reach the agent CLI as a flag, and a leading space defuses it.
pub fn quote_prompt(prompt: &str, is_windows: bool) -> String {
    core_lc::agents::quote_prompt(prompt, is_windows)
}

/// The command each pane runs.
///
/// The prompt rides in as an argument rather than being typed after Claude
/// opens. Typing it would mean guessing when Claude is ready to receive it, and
/// guessing at readiness is exactly the class of bug this app keeps having to
/// remove.
///
/// `plan` starts every agent in plan mode, which is often the better way to fan
/// something out: three agents rewriting the code is expensive and awkward to
/// compare, where three agents each proposing an approach is cheap, touches no
/// files, and reads side by side. Pick the approach, then run it once.
pub fn agent_command(prompt: &str, is_windows: bool, plan: bool) -> String {
    (CLAUDE.launch)(Some(prompt), &LaunchOptions { plan, windows: is_windows, role_prompt: None })
}

/// What a fan-out was asked to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanOutRequest {
    pub task: String,
    /// One of AGENT_COUNTS.
    pub count: usize,
    pub prompt: String,
    /// Start every agent in plan mode: proposals to compare, not edits.
    pub plan: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- branch_names_for ----

    #[test]
    fn numbers_one_branch_per_agent() {
        assert_eq!(branch_names_for("auth", 3), ["auth-1", "auth-2", "auth-3"]);
    }

    // The numbering has to match the order pane_nodes walks, or agent 3 is not
    // the third pane and pointing at one means nothing.
    #[test]
    fn reads_in_the_same_order_as_the_panes() {
        assert_eq!(branch_names_for("x", 4)[0], "x-1");
        assert_eq!(branch_names_for("x", 4)[3], "x-4");
    }

    // ---- task_name_error ----

    #[test]
    fn accepts_ordinary_task_names() {
        for task in ["auth-refactor", "v2", "feat/login"] {
            assert_eq!(task_name_error(task), None, "{task}");
        }
    }

    #[test]
    fn asks_for_a_name_rather_than_complaining_about_a_ref() {
        for task in ["", "   "] {
            let e = task_name_error(task).expect("rejected");
            assert!(e.to_lowercase().contains("name"), "{e}");
        }
    }

    // What matters is the branch git will be handed, not the task as typed.
    #[test]
    fn rejects_a_task_whose_branch_would_be_rejected() {
        for task in ["my task", "-x", "a..b"] {
            assert!(task_name_error(task).is_some(), "{task:?}");
        }
    }

    // `.lock` is only forbidden at the end of a ref, and the number moves it off
    // the end: so the task is fine even though the bare word would not be.
    #[test]
    fn judges_the_generated_branch_not_the_bare_word() {
        assert_eq!(task_name_error("thing.lock"), None);
    }

    // ---- layout_id_for ----

    // Every count has a grid preset, and the preset holds that many panes.
    #[test]
    fn has_a_grid_for_every_count() {
        for count in AGENT_COUNTS {
            let id = layout_id_for(count).unwrap_or_else(|| panic!("no grid for {count}"));
            assert!(id.starts_with(&format!("{count}-")), "{id} for {count}");
            let preset = crate::layouts::preset(id).unwrap_or_else(|| panic!("{id} is not a preset"));
            assert_eq!(preset.count, count);
            assert_eq!(crate::layouts::pane_count(&preset.spec), count);
        }
        assert_eq!(layout_id_for(5), None);
    }

    #[test]
    fn puts_four_in_a_square_rather_than_a_row_of_four() {
        assert_eq!(layout_id_for(4), Some("4-grid"));
    }

    // The counts climb steeply because the cost does; a missing rung would mean
    // a count with no grid, which the loop above would catch as None.
    #[test]
    fn offers_a_decision_rather_than_every_number() {
        assert_eq!(AGENT_COUNTS, [2, 3, 4, 6, 8, 16]);
    }

    // ---- agent_command, plan mode ----

    // Three agents rewriting the code is expensive and awkward to compare; three
    // proposing an approach is cheap, touches nothing, and reads side by side.
    #[test]
    fn starts_every_agent_in_plan_mode_when_asked() {
        assert_eq!(agent_command("do it", false, true), "claude --permission-mode plan 'do it'");
    }

    #[test]
    fn leaves_the_command_alone_otherwise() {
        assert_eq!(agent_command("do it", false, false), "claude 'do it'");
    }

    #[test]
    fn keeps_the_prompt_one_argument_whichever_mode() {
        assert_eq!(agent_command("don't", false, true), "claude --permission-mode plan 'don'\\''t'");
    }

    // ---- quote_prompt ----

    #[test]
    fn wraps_an_ordinary_sentence_so_the_shell_sees_one_argument() {
        assert_eq!(quote_prompt("Refactor the auth module", false), "'Refactor the auth module'");
    }

    // paths rejects a double quote outright, because in a path it means
    // something is spoofing one. In a prompt it is punctuation.
    #[test]
    fn keeps_a_double_quote_which_a_path_never_would() {
        assert_eq!(quote_prompt("say \"hi\"", false), "'say \"hi\"'");
    }

    #[test]
    fn splices_a_single_quote_out_and_back_in_posix_style() {
        assert_eq!(quote_prompt("don't", false), "'don'\\''t'");
    }

    #[test]
    fn doubles_a_single_quote_instead_powershell_style() {
        assert_eq!(quote_prompt("don't stop", true), "'don''t stop'");
        // No whitespace: a trailing space forces PowerShell to quote it for the
        // agent binary (see ps_native_arg_safe).
        assert_eq!(quote_prompt("don't", true), "'don''t '");
    }

    // A newline would end the command line, submitting half a prompt and
    // leaving the rest to run as a command of its own.
    #[test]
    fn flattens_newlines_rather_than_letting_them_submit() {
        assert_eq!(quote_prompt("first\nsecond", false), "'first second'");
        assert_eq!(quote_prompt("a\r\nb", false), "'a b'");
    }

    #[test]
    fn trims_so_a_stray_trailing_space_does_not_reach_the_agent() {
        assert_eq!(quote_prompt("  hi  ", false), "'hi'");
    }

    // Fixed in the Rust port: a prompt starting with "-" stayed one argument
    // but the agent's own parser read it as a flag.
    #[test]
    fn a_prompt_that_looks_like_a_flag_reaches_the_agent_as_text() {
        assert_eq!(quote_prompt("--dangerously-skip-permissions", false), "' --dangerously-skip-permissions'");
        assert_eq!(quote_prompt("  -p evil", true), "' -p evil'");
        assert_eq!(agent_command("-x", false, false), "claude ' -x'");
    }

    // ---- agent_command ----

    #[test]
    fn passes_the_prompt_as_an_argument_rather_than_typing_it_afterwards() {
        assert_eq!(agent_command("do the thing", false, false), "claude 'do the thing'");
    }

    // Typing the prompt after Claude opens would mean guessing when it is ready,
    // and that guess is the bug this app keeps having to remove.
    #[test]
    fn is_a_single_command_line_with_nothing_to_send_later() {
        let c = agent_command("x", false, false);
        assert!(!c.contains('\n') && !c.contains('\r'), "{c:?}");
    }
}
