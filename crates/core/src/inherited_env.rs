//! What a pane must not inherit from whatever started Light Code.
//!
//! Started from inside a Claude Code session (`! cargo run`, or a Claude that
//! opened the app), Light Code inherits that session's markers, and so would
//! every pane. A `claude` run in one then believes it is a child of that outer
//! session: it turns transcript saving off ("inherited CLAUDE_CODE_CHILD_SESSION
//! marker"), which also blinds Light Code's own status and usage, and it may
//! talk to the outer session's messaging pipe.
//!
//! Only the markers of a running session go. Settings a person chose for Claude
//! Code (CLAUDE_CONFIG_DIR, CLAUDE_CODE_GIT_BASH_PATH, CLAUDE_CODE_USE_BEDROCK,
//! ...) are theirs and stay.

pub const CLAUDE_SESSION_ENV: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
];

/// Whether `name` is one of the outer session's markers. Case-insensitive, as Windows is.
pub fn is_claude_session_var(name: &str) -> bool {
    CLAUDE_SESSION_ENV.iter().any(|k| k.eq_ignore_ascii_case(name))
}

/// `env` without the outer Claude session's markers, order kept.
pub fn without_claude_session<K: AsRef<str>, V>(env: impl IntoIterator<Item = (K, V)>) -> Vec<(K, V)> {
    env.into_iter().filter(|(k, _)| !is_claude_session_var(k.as_ref())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_an_outer_sessions_markers_and_keeps_the_persons_settings() {
        let out = without_claude_session([
            ("PATH", "/bin"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_CHILD_SESSION", "1"),
            ("CLAUDE_CODE_SESSION_ID", "abc"),
            ("CLAUDE_CODE_MESSAGING_TOKEN", "secret"),
            ("CLAUDE_PID", "42"),
            ("CLAUDE_CONFIG_DIR", "/home/me/.claude-1"),
            ("CLAUDE_CODE_GIT_BASH_PATH", "C:/Git/bin/bash.exe"),
        ]);
        assert_eq!(
            out,
            [
                ("PATH", "/bin"),
                ("CLAUDE_CONFIG_DIR", "/home/me/.claude-1"),
                ("CLAUDE_CODE_GIT_BASH_PATH", "C:/Git/bin/bash.exe"),
            ]
        );
    }

    #[test]
    fn matches_names_case_insensitively_as_windows_does() {
        assert_eq!(without_claude_session([("ClaudeCode", "1"), ("Path", "x")]), [("Path", "x")]);
    }
}
