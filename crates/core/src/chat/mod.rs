//! Chat mode: an agent driven through its own structured protocol instead of
//! a terminal, so its turns can be drawn as a conversation with tool cards,
//! diffs and approval buttons.
//!
//! Claude Code speaks stream-json over stdin/stdout (`claude -p
//! --input-format stream-json --output-format stream-json
//! --permission-prompt-tool stdio`), and asks the host about each permission
//! with a `can_use_tool` control request. Codex speaks JSON-RPC through
//! `codex app-server`, and asks with `item/*/requestApproval` server requests.
//! Both run on the user's own login; nothing here holds an API key.
//!
//! Each protocol is a pure state machine ([`Protocol`]): lines in, events and
//! replies out. [`session::ChatSession`] owns the process and the threads.

pub mod claude;
pub mod codex;
pub mod session;

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatAgent {
    Claude,
    Codex,
}

impl ChatAgent {
    pub fn label(self) -> &'static str {
        match self {
            ChatAgent::Claude => "Claude",
            ChatAgent::Codex => "Codex",
        }
    }

    /// The command a terminal runs to carry this conversation on there, or
    /// None for an id that is not a plain session id: it is typed into a
    /// shell, so nothing else may get through.
    pub fn resume_command(self, session_id: &str) -> Option<String> {
        if !valid_session_id(session_id) {
            return None;
        }
        Some(match self {
            ChatAgent::Claude => format!("claude --resume {session_id}"),
            ChatAgent::Codex => format!("codex resume {session_id}"),
        })
    }
}

/// A conversation id as the agents make them (UUIDs and the like): letters,
/// digits, dashes and underscores, not starting with a dash. Ids come back
/// from the saved layout, so they are checked before reaching a command line
/// or a shell.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// How much the agent may do without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionMode {
    /// Ask before anything that changes something.
    #[default]
    Ask,
    /// File edits go ahead; commands still ask.
    AcceptEdits,
    /// Plan only: read and propose, change nothing.
    Plan,
    /// Never ask.
    Bypass,
}

impl PermissionMode {
    pub const ALL: [PermissionMode; 4] =
        [PermissionMode::Ask, PermissionMode::AcceptEdits, PermissionMode::Plan, PermissionMode::Bypass];

    pub fn label(self) -> &'static str {
        match self {
            PermissionMode::Ask => "Ask",
            PermissionMode::AcceptEdits => "Accept edits",
            PermissionMode::Plan => "Plan",
            PermissionMode::Bypass => "Full access",
        }
    }
}

/// What a tool call is, for its icon and how its card is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    Command,
    Edit,
    Read,
    Search,
    Web,
    Task,
    Other,
}

/// The answer to an approval request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allow, and do not ask again for this kind of thing in this session.
    AllowSession,
    Deny,
    /// Deny and stop the turn.
    DenyAndStop,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ChatEvent {
    /// The agent is up; `session_id` resumes this conversation later.
    Started { session_id: String, model: Option<String> },
    /// More of an assistant message while it streams.
    TextDelta { id: String, text: String },
    /// An assistant message, whole: replaces whatever streamed under `id`.
    Text { id: String, text: String },
    Thinking { id: String, text: String },
    ToolStarted { id: String, name: String, kind: ToolKind, title: String, input: Value },
    /// Output a running tool printed (commands stream theirs).
    ToolOutput { id: String, text: String },
    ToolFinished { id: String, ok: bool, output: String },
    /// The agent waits for a yes or no; answer with `ChatSession::decide`.
    ApprovalNeeded { request: String, tool: String, kind: ToolKind, title: String, input: Value },
    /// Answered, here or because the agent withdrew the question.
    ApprovalResolved { request: String },
    TurnFinished { ok: bool, error: Option<String>, cost_usd: Option<f64> },
    Error(String),
    Exited { code: Option<i32> },
}

/// One protocol: pure, so a captured conversation can be replayed in tests.
/// Every method returns lines to write to the agent's stdin.
pub trait Protocol: Send {
    fn start(&mut self) -> Vec<String>;
    fn on_line(&mut self, line: &str) -> (Vec<ChatEvent>, Vec<String>);
    fn send(&mut self, text: &str) -> Vec<String>;
    fn decide(&mut self, request: &str, decision: Decision) -> (Vec<ChatEvent>, Vec<String>);
    fn interrupt(&mut self) -> Vec<String>;
    fn set_mode(&mut self, mode: PermissionMode) -> Vec<String>;
}

/// Longest tool output kept on a card; the rest is cut with a note.
pub const MAX_TOOL_OUTPUT: usize = 64 * 1024;

pub(crate) fn clip(s: &str) -> String {
    if s.len() <= MAX_TOOL_OUTPUT {
        return s.to_string();
    }
    let mut end = MAX_TOOL_OUTPUT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[output cut at {} KB]", &s[..end], MAX_TOOL_OUTPUT / 1024)
}

/// Claude's tool names to a kind and a one-line title.
pub fn claude_tool(name: &str, input: &Value) -> (ToolKind, String) {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let kind = match name {
        "Bash" | "PowerShell" | "BashOutput" | "KillShell" => ToolKind::Command,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ToolKind::Edit,
        "Read" | "NotebookRead" => ToolKind::Read,
        "Grep" | "Glob" | "LS" => ToolKind::Search,
        "WebFetch" | "WebSearch" => ToolKind::Web,
        "Task" | "Agent" => ToolKind::Task,
        _ => ToolKind::Other,
    };
    let title = match name {
        "Bash" | "PowerShell" => s("command"),
        "Edit" | "Write" | "MultiEdit" | "Read" => s("file_path"),
        "NotebookEdit" | "NotebookRead" => s("notebook_path"),
        "Grep" | "Glob" => match s("path") {
            p if p.is_empty() => s("pattern"),
            p => format!("{} in {}", s("pattern"), p),
        },
        "WebFetch" => s("url"),
        "WebSearch" => s("query"),
        "Task" | "Agent" => s("description"),
        _ => String::new(),
    };
    (kind, if title.is_empty() { name.to_string() } else { title })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_session_ids_reach_a_command_line() {
        assert!(valid_session_id("4afedcd7-1b91-49f2-89c2-d56698f38175"));
        for bad in ["", "-x", "a b", "a;rm -rf /", "a`b`", "$(x)", "a\nb", "--settings=x"] {
            assert!(!valid_session_id(bad), "{bad}");
        }
        assert_eq!(ChatAgent::Claude.resume_command("abc-1").as_deref(), Some("claude --resume abc-1"));
        assert_eq!(ChatAgent::Codex.resume_command("x; calc"), None);
    }
}
