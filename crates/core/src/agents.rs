//! Agents: what it takes to start one in a pane, and to answer and stop it.
//!
//! One entry per agent the app knows how to drive. Everything that differs
//! between agents lives here and nowhere else: how its command line is built,
//! which keys answer its permission prompt, which key stops a turn. A caller
//! asks the table rather than growing an `if claude`.
//!
//! Claude Code is the one agent whose status the app reads exactly (its hooks),
//! and the one whose prompt keys have been looked at. Codex and Gemini are
//! started, stopped and watched (their status is a guess from the terminal,
//! quiet_status, shown as ≈) but never approved for: nobody has read their
//! menus. A plain shell is listed too, so a picker can open a worker that runs
//! nothing at all.

pub struct LaunchOptions<'a> {
    /// Start in a mode that proposes rather than edits.
    pub plan: bool,
    /// One prompt as one shell argument, for the pane's shell.
    pub quote: &'a dyn Fn(&str) -> String,
    /// The squad role's full prompt, for an agent that takes it as its first
    /// message. Ignored by one whose wrapper applies it (Claude).
    pub role_prompt: Option<&'a str>,
}

/// How the app learns what the agent is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusVia {
    Hooks,
    Heuristic,
    /// A shell has no turns.
    None,
}

/// How a squad role reaches the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RolePromptVia {
    /// The generated wrapper re-applies it at every launch.
    Wrapper,
    /// It rides in front of the first message.
    FirstMessage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Approve {
    pub yes: &'static str,
    pub no: &'static str,
}

pub struct AgentAdapter {
    pub id: &'static str,
    pub label: &'static str,
    /// The executable the launch line starts with.
    pub bin: &'static str,
    /// The command typed at the pane's first prompt. A None prompt starts the
    /// agent empty, waiting to be told what to do. An empty string types
    /// nothing: the pane is left at its shell.
    pub launch: fn(Option<&str>, &LaunchOptions) -> String,
    pub status: StatusVia,
    pub role_prompt_via: RolePromptVia,
    /// The key that stops the turn it is in the middle of.
    pub interrupt: &'static str,
    /// The keys that answer its permission prompt. None means nobody has read
    /// that menu, and approving through the app is refused rather than guessed:
    /// a wrong guess picks some row nobody has read, and it could be "yes, and
    /// don't ask again".
    pub approve: Option<Approve>,
    /// Written from the agent's documentation and never run here.
    pub untested: bool,
}

/// The prompt an agent without the wrapper is started on: the role first, then
/// the task. With a role and no task, the role alone: the agent takes it as a
/// turn and then waits, which is the closest it can come to a system prompt.
pub fn first_message(prompt: Option<&str>, role_prompt: Option<&str>) -> Option<String> {
    match (role_prompt.filter(|r| !r.is_empty()), prompt) {
        (None, p) => p.map(String::from),
        (Some(role), None) => Some(format!("{role}\n\nWait for your first task.")),
        (Some(role), Some(p)) => Some(format!("{role}\n\nYour task: {p}")),
    }
}

/// Claude Code. Its permission menu numbers its rows (1 is "Yes") and takes
/// Esc as "No, and tell Claude what to do differently". Esc also stops a turn
/// without ending the session.
pub static CLAUDE: AgentAdapter = AgentAdapter {
    id: "claude",
    label: "Claude Code",
    bin: "claude",
    launch: |prompt, o| {
        let mode = if o.plan { "--permission-mode plan " } else { "" };
        match prompt {
            None => format!("claude {mode}").trim_end().to_string(),
            Some(p) => format!("claude {mode}{}", (o.quote)(p)),
        }
    },
    status: StatusVia::Hooks,
    role_prompt_via: RolePromptVia::Wrapper,
    interrupt: "\x1b",
    approve: Some(Approve { yes: "1", no: "\x1b" }),
    untested: false,
};

/// OpenAI's Codex CLI (checked against codex-cli 0.139): `codex [PROMPT]` opens
/// its TUI on that prompt. Plan mode is its read-only sandbox; either way it
/// asks before acting (`-a on-request`), so its prompts reach the person.
pub static CODEX: AgentAdapter = AgentAdapter {
    id: "codex",
    label: "Codex",
    bin: "codex",
    launch: |prompt, o| {
        let mode = if o.plan { "-s read-only -a on-request" } else { "-a on-request" };
        match first_message(prompt, o.role_prompt) {
            None => format!("codex {mode}"),
            Some(first) => format!("codex {mode} {}", (o.quote)(&first)),
        }
    },
    status: StatusVia::Heuristic,
    role_prompt_via: RolePromptVia::FirstMessage,
    interrupt: "\x03",
    approve: None,
    untested: false,
};

/// Google's Gemini CLI, written from its documentation only. `-i` opens the
/// interactive session on a prompt (a bare prompt would answer once and exit);
/// `--approval-mode plan` is its read-only mode.
pub static GEMINI: AgentAdapter = AgentAdapter {
    id: "gemini",
    label: "Gemini",
    bin: "gemini",
    launch: |prompt, o| {
        let mode = if o.plan { " --approval-mode plan" } else { "" };
        match first_message(prompt, o.role_prompt) {
            None => format!("gemini{mode}"),
            Some(first) => format!("gemini{mode} -i {}", (o.quote)(&first)),
        }
    },
    status: StatusVia::Heuristic,
    role_prompt_via: RolePromptVia::FirstMessage,
    interrupt: "\x03",
    approve: None,
    untested: true,
};

/// A plain shell: a worker that runs nothing until somebody types into it.
pub static SHELL: AgentAdapter = AgentAdapter {
    id: "shell",
    label: "Shell",
    bin: "",
    launch: |_, _| String::new(),
    status: StatusVia::None,
    role_prompt_via: RolePromptVia::FirstMessage,
    interrupt: "\x03",
    approve: None,
    untested: false,
};

/// Every agent the app can start, in picker order.
pub static AGENTS: [&AgentAdapter; 4] = [&CLAUDE, &CODEX, &GEMINI, &SHELL];

/// The default agent: what a pane that names none is running, if anything.
pub const DEFAULT_AGENT: &str = "claude";

/// The adapter for an id, exactly. Use this for anything that types an answer
/// into a prompt: falling back there would be guessing at a menu.
pub fn agent(id: &str) -> Option<&'static AgentAdapter> {
    AGENTS.iter().copied().find(|a| a.id == id)
}

/// The adapter for an id, falling back to Claude for an id nobody knows: a
/// state file from a later version may name one, and a pane that names none is
/// a Claude pane as far as anything here can tell.
pub fn agent_for(id: Option<&str>) -> &'static AgentAdapter {
    id.and_then(agent).unwrap_or(&CLAUDE)
}

/// The ids, for a usage message or a picker.
pub fn agent_ids() -> impl Iterator<Item = &'static str> {
    AGENTS.iter().map(|a| a.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posix(p: &str) -> String {
        format!("'{}'", p.replace('\'', "'\\''"))
    }
    fn windows(p: &str) -> String {
        format!("'{}'", p.replace('\'', "''"))
    }
    fn opts<'a>(plan: bool, quote: &'a dyn Fn(&str) -> String, role: Option<&'a str>) -> LaunchOptions<'a> {
        LaunchOptions { plan, quote, role_prompt: role }
    }
    fn run(a: &AgentAdapter, p: Option<&str>, o: LaunchOptions) -> String {
        (a.launch)(p, &o)
    }

    #[test]
    fn claude_launches_with_the_prompt_as_one_argument() {
        assert_eq!(run(&CLAUDE, Some("do it"), opts(false, &posix, None)), "claude 'do it'");
        assert_eq!(run(&CLAUDE, Some("don't"), opts(false, &posix, None)), "claude 'don'\\''t'");
        assert_eq!(run(&CLAUDE, Some("don't"), opts(false, &windows, None)), "claude 'don''t'");
    }

    #[test]
    fn claude_plan_mode_and_empty_start() {
        assert_eq!(run(&CLAUDE, Some("do it"), opts(true, &posix, None)), "claude --permission-mode plan 'do it'");
        assert_eq!(run(&CLAUDE, None, opts(false, &posix, None)), "claude");
        assert_eq!(run(&CLAUDE, None, opts(true, &posix, None)), "claude --permission-mode plan");
    }

    #[test]
    fn claude_role_status_and_keys() {
        assert_eq!(CLAUDE.role_prompt_via, RolePromptVia::Wrapper);
        assert_eq!(CLAUDE.status, StatusVia::Hooks);
        assert_eq!(CLAUDE.approve, Some(Approve { yes: "1", no: "\x1b" }));
        assert_eq!(CLAUDE.interrupt, "\x1b");
    }

    #[test]
    fn codex_asks_before_acting_and_is_read_only_in_plan_mode() {
        assert_eq!(run(&CODEX, Some("do it"), opts(false, &posix, None)), "codex -a on-request 'do it'");
        assert_eq!(run(&CODEX, Some("do it"), opts(true, &posix, None)), "codex -s read-only -a on-request 'do it'");
        assert_eq!(run(&CODEX, None, opts(false, &posix, None)), "codex -a on-request");
        assert_eq!(run(&CODEX, Some("don't"), opts(false, &windows, None)), "codex -a on-request 'don''t'");
        assert_eq!(run(&CODEX, Some("don't"), opts(false, &posix, None)), "codex -a on-request 'don'\\''t'");
    }

    #[test]
    fn codex_takes_the_role_in_front_of_its_first_message() {
        assert_eq!(
            run(&CODEX, Some("fix it"), opts(false, &posix, Some("You review."))),
            "codex -a on-request 'You review.\n\nYour task: fix it'"
        );
        assert_eq!(
            run(&CODEX, None, opts(false, &posix, Some("You review."))),
            "codex -a on-request 'You review.\n\nWait for your first task.'"
        );
        assert_eq!(CODEX.status, StatusVia::Heuristic);
        assert_eq!(CODEX.interrupt, "\x03");
        assert!(CODEX.approve.is_none());
    }

    #[test]
    fn gemini_opens_its_interactive_session_on_the_prompt() {
        assert_eq!(run(&GEMINI, Some("do it"), opts(false, &posix, None)), "gemini -i 'do it'");
        assert_eq!(run(&GEMINI, Some("do it"), opts(true, &windows, None)), "gemini --approval-mode plan -i 'do it'");
        assert_eq!(run(&GEMINI, None, opts(false, &posix, None)), "gemini");
        assert!(GEMINI.untested);
        assert!(GEMINI.approve.is_none());
    }

    #[test]
    fn shell_launches_nothing_and_reports_nothing() {
        assert_eq!(run(&SHELL, Some("npm test"), opts(false, &posix, None)), "");
        assert_eq!(run(&SHELL, None, opts(true, &posix, Some("x"))), "");
        assert_eq!(SHELL.status, StatusVia::None);
        assert_eq!(SHELL.bin, "");
    }

    #[test]
    fn the_role_goes_first_only_for_an_agent_that_takes_it_as_a_first_message() {
        assert_eq!(run(&CLAUDE, Some("task"), opts(false, &posix, Some("Role."))), "claude 'task'");
        for a in AGENTS {
            let line = run(a, Some("task"), opts(false, &posix, Some("Role.")));
            if a.role_prompt_via == RolePromptVia::FirstMessage && !line.is_empty() {
                assert!(line.contains("Role."), "{}", a.id);
            } else {
                assert!(!line.contains("Role."), "{}", a.id);
            }
        }
        assert_eq!(first_message(Some("task"), None).as_deref(), Some("task"));
        assert_eq!(first_message(None, None), None);
    }

    #[test]
    fn agent_for_falls_back_to_claude_and_knows_no_prototype_names() {
        assert_eq!(agent_for(Some("claude")).id, "claude");
        for id in [None, Some(""), Some("some-future-agent"), Some("constructor"), Some("__proto__")] {
            assert_eq!(agent_for(id).id, DEFAULT_AGENT);
        }
        assert!(agent("constructor").is_none());
    }

    #[test]
    fn lists_every_id_it_knows() {
        assert_eq!(agent_ids().collect::<Vec<_>>(), ["claude", "codex", "gemini", "shell"]);
    }
}
