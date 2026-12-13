//! The `lc` wire protocol: what the CLI may ask the app, and what it gets back.
//!
//! One line of JSON in, one line of JSON out, over a socket the app owns. The
//! CLI is a thin client with no knowledge of its own: every answer is
//! something the app already tracks for the badges and the status dots.
//!
//! Requests are kept as JSON values here. The server only checks the command,
//! swaps the caller's token for its pane, and forwards; the handler that
//! answers each command is the one that reads its fields.

use serde_json::{Map, Value, json};

/// Bumped when a field changes meaning. The CLI refuses a server it cannot read.
///
/// 3: every request carries the caller's token, errors say what kind of no they
/// are (and so which exit code), and a reply may carry a warning.
pub const LC_PROTOCOL: u32 = 3;

/// Every command the app answers.
pub const LC_COMMANDS: &[&str] =
    &["ls", "read", "send", "close", "wait", "fan", "spawn", "ask", "result", "events", "approve", "interrupt"];

/// How a refusal is told apart from a broken pipe, which is what an agent
/// branching on `$?` actually needs. 1 is everything that never reached a
/// decision; 2 a request the app could not make sense of; 3 the app
/// understanding perfectly and saying no; 4 a wait that ran out of time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LcErrorKind {
    Transport,
    Usage,
    Refused,
    Timeout,
}

impl LcErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::Usage => "usage",
            Self::Refused => "refused",
            Self::Timeout => "timeout",
        }
    }

    pub fn exit_code(self) -> i32 {
        match self {
            Self::Transport => 1,
            Self::Usage => 2,
            Self::Refused => 3,
            Self::Timeout => 4,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "transport" => Self::Transport,
            "usage" => Self::Usage,
            "refused" => Self::Refused,
            "timeout" => Self::Timeout,
            _ => return None,
        })
    }
}

/// Socket filename inside the data folder: `lc-<pid>.sock`, one per instance.
/// Never a network port.
pub const LC_SOCKET_PREFIX: &str = "lc-";
pub const LC_SOCKET_SUFFIX: &str = ".sock";
/// Windows has no unix sockets; named pipes live under this prefix.
pub const LC_PIPE_PREFIX: &str = r"\\.\pipe\lightcode-lc-";

/// What `lc wait` can wait for.
pub const LC_WAIT_FOR: &[&str] = &["idle", "exit", "approval", "working", "any"];
/// Where `lc spawn --split` may put a worker.
pub const LC_SPLIT: &[&str] = &["right", "down"];

/// Why a request was refused while the switch is off. Read by agents, so
/// unambiguous rather than merely polite.
pub const LC_OFF_MESSAGE: &str =
    "The agent CLI is switched off. Turn it on in Mission Control to let agents drive panes.";

/// A failure reply.
pub fn fail(error: &str, kind: LcErrorKind) -> Value {
    json!({ "ok": false, "protocol": LC_PROTOCOL, "error": error, "kind": kind.as_str() })
}

/// A success reply carrying `fields`.
pub fn ok(fields: Value) -> Value {
    let mut out = Map::new();
    out.insert("ok".into(), Value::Bool(true));
    out.insert("protocol".into(), LC_PROTOCOL.into());
    if let Value::Object(f) = fields {
        out.extend(f);
    }
    Value::Object(out)
}

/// Parse one line into a request, or say why it is not one.
///
/// Hostile-input safe: anything at all can be written to the socket, so a
/// malformed line has to be answerable rather than fatal.
pub fn parse_request(line: &str) -> Result<Map<String, Value>, String> {
    let raw: Value = serde_json::from_str(line).map_err(|_| "Request was not JSON.".to_string())?;
    let Value::Object(obj) = raw else { return Err("Request was not an object.".into()) };
    let Some(cmd) = obj.get("cmd").and_then(Value::as_str) else { return Err("Request had no cmd.".into()) };
    if !LC_COMMANDS.contains(&cmd) {
        return Err(format!("Unknown command \"{cmd}\". Known: {}.", LC_COMMANDS.join(", ")));
    }
    Ok(obj)
}

/// Who is really asking.
///
/// The client says which pane it is in, but anything that can reach the
/// socket can say anything, and every rule about who may drive whom hangs off
/// that answer. The token cannot be claimed: the app put it in one pane's
/// environment and nowhere else, so a token it recognises names the caller.
///
/// Fail closed: `from` is set ONLY from a recognised token. A request without
/// one keeps the pane it claims as `claimedFrom`, marked `unverified`, for
/// display only (which `lc ls` row to star). Nothing may grant anything on
/// `claimedFrom`: not a lead's rights, not crew membership, not approving.
///
/// The TS version kept an unproven `from` as `from` for older clients, and a
/// non-strict crew took it at its word, so any process that could reach the
/// socket could act as a crew's lead. The client now ships with the app and
/// every pane is issued a token whether or not the switch was on when it
/// opened, so a caller with a real claim can always prove it.
///
/// The token never goes further than this: a secret that is not passed along
/// cannot leak from anywhere else.
pub fn resolve_caller(mut req: Map<String, Value>, pane_of_token: impl Fn(&str) -> Option<String>) -> Map<String, Value> {
    let token = req.remove("token");
    let from = req.remove("from");
    // The client cannot vouch for itself, either way.
    req.remove("unverified");
    req.remove("claimedFrom");
    if let Some(pane) = token.as_ref().and_then(Value::as_str).and_then(&pane_of_token) {
        req.insert("from".into(), Value::String(pane));
    } else if let Some(Value::String(claimed)) = from {
        req.insert("claimedFrom".into(), Value::String(claimed));
        req.insert("unverified".into(), Value::Bool(true));
    }
    req
}

/// A handler that never answers must not hang the caller for ever.
pub const HANDLER_TIMEOUT_MS: u64 = 15_000;
/// Long enough for `wait --for idle` on a real agent turn to come back.
pub const LONG_TIMEOUT_MS: u64 = 15 * 60_000;

/// How long the server holds the line for a request.
pub fn timeout_for(req: &Map<String, Value>) -> u64 {
    match req.get("cmd").and_then(Value::as_str) {
        Some("wait" | "events") => {
            let asked = req.get("timeoutMs").and_then(Value::as_u64).unwrap_or(0);
            asked.saturating_add(5_000).min(LONG_TIMEOUT_MS)
        }
        // Worktrees to create and agents to start, or a whole turn to sit through.
        Some("fan" | "spawn" | "ask") => LONG_TIMEOUT_MS,
        _ => HANDLER_TIMEOUT_MS,
    }
}

/// What an agent is told about `lc`, appended to its system prompt. One
/// sentence pointing at `--help`: the full surface changes, a pointer does not.
pub use crate::shell::LC_SYSTEM_HINT;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_known_command_and_explains_anything_else() {
        assert_eq!(parse_request(r#"{"cmd":"ls"}"#).unwrap()["cmd"], "ls");
        assert_eq!(parse_request("nope").unwrap_err(), "Request was not JSON.");
        assert_eq!(parse_request("[1]").unwrap_err(), "Request was not an object.");
        assert_eq!(parse_request(r#"{"x":1}"#).unwrap_err(), "Request had no cmd.");
        assert!(parse_request(r#"{"cmd":"rm"}"#).unwrap_err().starts_with("Unknown command \"rm\""));
        // A prototype name is not a command.
        assert!(parse_request(r#"{"cmd":"constructor"}"#).is_err());
    }

    fn req(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn a_known_token_names_the_caller_whatever_from_says() {
        let r = resolve_caller(req(json!({"cmd":"ls","token":"t1","from":"p_evil"})), |t| (t == "t1").then(|| "p_real".into()));
        assert_eq!(r.get("from"), Some(&json!("p_real")));
        assert!(!r.contains_key("token"));
        assert!(!r.contains_key("unverified"));
    }

    #[test]
    fn without_a_known_token_there_is_no_from_only_a_marked_claim() {
        let r = resolve_caller(req(json!({"cmd":"approve","token":"stale","from":"p_lead","unverified":false})), |_| None);
        assert!(!r.contains_key("from"), "an unproven pane is never the caller");
        assert_eq!(r.get("claimedFrom"), Some(&json!("p_lead")));
        assert_eq!(r.get("unverified"), Some(&json!(true)));
        assert!(!r.contains_key("token"));
        // A client cannot plant a claim of its own beside a real token.
        let v = resolve_caller(req(json!({"cmd":"ls","token":"t1","claimedFrom":"p_x"})), |_| Some("p_real".into()));
        assert_eq!(v.get("from"), Some(&json!("p_real")));
        assert!(!v.contains_key("claimedFrom"));
        let anon = resolve_caller(req(json!({"cmd":"ls","unverified":true})), |_| None);
        assert!(!anon.contains_key("from") && !anon.contains_key("unverified") && !anon.contains_key("claimedFrom"));
    }

    #[test]
    fn long_commands_hold_the_line_longer() {
        assert_eq!(timeout_for(&req(json!({"cmd":"ls"}))), HANDLER_TIMEOUT_MS);
        assert_eq!(timeout_for(&req(json!({"cmd":"wait","timeoutMs":60000}))), 65_000);
        assert_eq!(timeout_for(&req(json!({"cmd":"events","timeoutMs":u64::MAX}))), LONG_TIMEOUT_MS);
        assert_eq!(timeout_for(&req(json!({"cmd":"ask"}))), LONG_TIMEOUT_MS);
    }

    #[test]
    fn replies_carry_the_protocol() {
        assert_eq!(fail("no", LcErrorKind::Refused), json!({"ok":false,"protocol":3,"error":"no","kind":"refused"}));
        assert_eq!(ok(json!({"lines":["a"]})), json!({"ok":true,"protocol":3,"lines":["a"]}));
        assert_eq!(LcErrorKind::parse("timeout").unwrap().exit_code(), 4);
    }
}
