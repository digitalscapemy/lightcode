//! Codex's app-server protocol: JSON-RPC 2.0, one message per line, over the
//! stdio of `codex app-server`.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::{ChatEvent, Decision, PermissionMode, Protocol, ToolKind, clip};

/// The command inside Codex's shell wrapper (`"...powershell.exe" -Command
/// "X"`, `/bin/bash -lc 'X'`), for a tool card's title. Only the exact shape
/// `<known shell> <flag> <one quoted argument>` is unwrapped; anything else is
/// shown whole. An approval never uses this: it shows the raw command.
pub fn unwrap_shell(cmd: &str) -> String {
    const SHELLS: [&str; 9] = ["powershell.exe", "powershell", "pwsh.exe", "pwsh", "bash", "bash.exe", "sh", "zsh", "cmd.exe"];
    let c = cmd.trim();
    for flag in [" -Command ", " -lc ", " -c "] {
        let Some(i) = c.find(flag) else { continue };
        let exe = c[..i].trim().trim_matches('"');
        let base = exe.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
        if !SHELLS.contains(&base.as_str()) {
            continue;
        }
        let rest = c[i + flag.len()..].trim();
        for q in ['"', '\''] {
            if let Some(inner) = rest.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
                // Another bare quote inside means more than one argument.
                if inner.replace("\\\"", "").contains(q) {
                    return c.to_string();
                }
                return inner.replace("\\\\", "\\").replace("\\\"", "\"");
            }
        }
    }
    c.to_string()
}

/// The per-turn form of the sandbox, so a mode change moves it together with
/// the approval policy instead of leaving the thread's first sandbox.
fn sandbox_policy(mode: PermissionMode) -> Value {
    match policy(mode).1 {
        "read-only" => json!({"type": "readOnly"}),
        "danger-full-access" => json!({"type": "dangerFullAccess"}),
        _ => json!({"type": "workspaceWrite"}),
    }
}

pub fn args() -> Vec<String> {
    vec!["app-server".into()]
}

fn policy(mode: PermissionMode) -> (&'static str, &'static str) {
    match mode {
        PermissionMode::Ask => ("on-request", "workspace-write"),
        PermissionMode::AcceptEdits => ("on-request", "workspace-write"),
        PermissionMode::Plan => ("untrusted", "read-only"),
        PermissionMode::Bypass => ("never", "danger-full-access"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pending {
    Initialize,
    Thread,
    Turn,
    Other,
}

pub struct Codex {
    cwd: String,
    model: Option<String>,
    mode: PermissionMode,
    resume: Option<String>,
    next: u64,
    pending: HashMap<u64, Pending>,
    thread: Option<String>,
    turn: Option<String>,
    /// Messages typed before the thread existed.
    queued: Vec<String>,
    /// Open approvals: our key to the server's JSON-RPC request id.
    approvals: HashMap<String, Value>,
    /// What each started item is, so a file-change approval (which names only
    /// the item) can show the files.
    items: HashMap<String, (ToolKind, String, Value)>,
}

impl Codex {
    pub fn new(cwd: &str, mode: PermissionMode, resume: Option<&str>, model: Option<&str>) -> Self {
        Codex {
            cwd: cwd.into(),
            model: model.map(str::to_string),
            mode,
            resume: resume.filter(|id| super::valid_session_id(id)).map(str::to_string),
            next: 0,
            pending: HashMap::new(),
            thread: None,
            turn: None,
            queued: Vec::new(),
            approvals: HashMap::new(),
            items: HashMap::new(),
        }
    }

    fn call(&mut self, method: &str, params: Value, kind: Pending) -> String {
        self.next += 1;
        self.pending.insert(self.next, kind);
        json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}).to_string()
    }

    fn turn_start(&mut self, text: &str) -> String {
        let thread = self.thread.clone().unwrap_or_default();
        // The policy rides on every turn, so a mode changed mid-conversation
        // applies from the next message on.
        let params = json!({"threadId": thread, "input": [{"type": "text", "text": text}],
            "approvalPolicy": policy(self.mode).0, "sandboxPolicy": sandbox_policy(self.mode)});
        self.call("turn/start", params, Pending::Turn)
    }

    /// An item's kind, title and what to show of it.
    fn describe(item: &Value) -> Option<(ToolKind, String, String, Value)> {
        let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match item.get("type").and_then(Value::as_str)? {
            "commandExecution" => {
                let cmd = unwrap_shell(&s("command"));
                Some((ToolKind::Command, "shell".into(), cmd.clone(), json!({"command": cmd})))
            }
            "fileChange" => {
                let changes = item.get("changes").cloned().unwrap_or(Value::Array(vec![]));
                let paths: Vec<String> = changes
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c.get("path").and_then(Value::as_str).map(str::to_string))
                    .collect();
                Some((ToolKind::Edit, "edit".into(), paths.join(", "), json!({"changes": changes})))
            }
            "mcpToolCall" => {
                let name = format!("{}.{}", s("server"), s("tool"));
                Some((ToolKind::Other, name.clone(), name, item.get("arguments").cloned().unwrap_or(Value::Null)))
            }
            "webSearch" => Some((ToolKind::Web, "web search".into(), s("query"), json!({"query": s("query")}))),
            _ => None,
        }
    }
}

impl Protocol for Codex {
    fn start(&mut self) -> Vec<String> {
        let init = self.call(
            "initialize",
            json!({"clientInfo": {"name": "lightcode", "title": "Light Code", "version": env!("CARGO_PKG_VERSION")}}),
            Pending::Initialize,
        );
        let initialized = json!({"jsonrpc": "2.0", "method": "initialized"}).to_string();
        let (approval, sandbox) = policy(self.mode);
        let mut params = json!({"cwd": self.cwd, "approvalPolicy": approval, "sandbox": sandbox});
        if let Some(m) = &self.model {
            params["model"] = json!(m);
        }
        let thread = match self.resume.clone() {
            Some(id) => {
                params["threadId"] = json!(id);
                self.call("thread/resume", params, Pending::Thread)
            }
            None => self.call("thread/start", params, Pending::Thread),
        };
        vec![init, initialized, thread]
    }

    fn on_line(&mut self, line: &str) -> (Vec<ChatEvent>, Vec<String>) {
        let Ok(j) = serde_json::from_str::<Value>(line) else { return (vec![], vec![]) };
        let mut ev = Vec::new();
        let mut out = Vec::new();
        let method = j.get("method").and_then(Value::as_str);
        let p = j.get("params").cloned().unwrap_or(Value::Null);
        let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();

        // A response to one of ours.
        if method.is_none() {
            let id = j.get("id").and_then(Value::as_u64).unwrap_or(0);
            let kind = self.pending.remove(&id).unwrap_or(Pending::Other);
            if let Some(e) = j.get("error") {
                ev.push(ChatEvent::Error(str_of(e, "message")));
                return (ev, out);
            }
            let r = &j["result"];
            match kind {
                Pending::Thread => {
                    let thread = str_of(&r["thread"], "id");
                    self.thread = Some(thread.clone());
                    ev.push(ChatEvent::Started { session_id: thread, model: r.get("model").and_then(Value::as_str).map(str::to_string) });
                    for text in std::mem::take(&mut self.queued) {
                        out.push(self.turn_start(&text));
                    }
                }
                Pending::Turn => {
                    let t = str_of(&r["turn"], "id");
                    if !t.is_empty() {
                        self.turn = Some(t);
                    }
                }
                _ => {}
            }
            return (ev, out);
        }
        let method = method.unwrap_or("");

        // A question for us.
        if let Some(id) = j.get("id").cloned() {
            match method {
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" | "execCommandApproval" | "applyPatchApproval" => {
                    let key = format!("codex-{id}");
                    let item = str_of(&p, "itemId");
                    let (kind, title, input) = if method.contains("fileChange") || method == "applyPatchApproval" {
                        let known = self.items.get(&item).cloned();
                        known.unwrap_or((ToolKind::Edit, str_of(&p, "reason"), Value::Null))
                    } else {
                        // An approval shows exactly what will run, wrapper and all.
                        let raw = str_of(&p, "command");
                        (ToolKind::Command, raw.clone(), json!({"command": raw, "reason": p.get("reason")}))
                    };
                    self.approvals.insert(key.clone(), id);
                    let tool = if kind == ToolKind::Edit { "edit" } else { "shell" };
                    ev.push(ChatEvent::ApprovalNeeded { request: key, tool: tool.into(), kind, title, input });
                }
                _ => out.push(
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Not supported by Light Code"}}).to_string(),
                ),
            }
            return (ev, out);
        }

        match method {
            "turn/started" => self.turn = Some(str_of(&p["turn"], "id")),
            "turn/completed" => {
                self.turn = None;
                let status = str_of(&p["turn"], "status");
                let ok = status == "completed";
                let error = p["turn"]["error"].get("message").and_then(Value::as_str).map(str::to_string);
                let error = if ok { None } else { error.or(Some(status)) };
                ev.push(ChatEvent::TurnFinished { ok, error, cost_usd: None });
            }
            "item/agentMessage/delta" => {
                ev.push(ChatEvent::TextDelta { id: str_of(&p, "itemId"), text: str_of(&p, "delta") });
            }
            "item/commandExecution/outputDelta" => {
                ev.push(ChatEvent::ToolOutput { id: str_of(&p, "itemId"), text: str_of(&p, "delta") });
            }
            "item/started" => {
                let item = &p["item"];
                if let Some((kind, name, title, input)) = Self::describe(item) {
                    let id = str_of(item, "id");
                    self.items.insert(id.clone(), (kind, title.clone(), input.clone()));
                    ev.push(ChatEvent::ToolStarted { id, name, kind, title, input });
                }
            }
            "item/completed" => {
                let item = &p["item"];
                let id = str_of(item, "id");
                match item.get("type").and_then(Value::as_str).unwrap_or("") {
                    "agentMessage" => ev.push(ChatEvent::Text { id, text: str_of(item, "text") }),
                    "reasoning" => {
                        let text = item["summary"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|s| s.as_str().map(str::to_string).or_else(|| s.get("text").and_then(Value::as_str).map(str::to_string)))
                            .collect::<Vec<_>>()
                            .join("\n");
                        if !text.trim().is_empty() {
                            ev.push(ChatEvent::Thinking { id, text });
                        }
                    }
                    "commandExecution" | "fileChange" | "mcpToolCall" | "webSearch" => {
                        self.items.remove(&id);
                        let status = str_of(item, "status");
                        let ok = status.is_empty() || status == "completed";
                        let output = clip(item.get("aggregatedOutput").and_then(Value::as_str).unwrap_or(""));
                        ev.push(ChatEvent::ToolFinished { id, ok, output });
                    }
                    _ => {}
                }
            }
            "error" => {
                if !p.get("willRetry").and_then(Value::as_bool).unwrap_or(false) {
                    ev.push(ChatEvent::Error(str_of(&p["error"], "message")));
                }
            }
            "serverRequest/resolved" => {
                let key = format!("codex-{}", p.get("requestId").cloned().unwrap_or(Value::Null));
                if self.approvals.remove(&key).is_some() {
                    ev.push(ChatEvent::ApprovalResolved { request: key });
                }
            }
            _ => {}
        }
        (ev, out)
    }

    fn send(&mut self, text: &str) -> Vec<String> {
        if self.thread.is_none() {
            self.queued.push(text.to_string());
            return vec![];
        }
        vec![self.turn_start(text)]
    }

    fn decide(&mut self, request: &str, decision: Decision) -> (Vec<ChatEvent>, Vec<String>) {
        let Some(id) = self.approvals.remove(request) else { return (vec![], vec![]) };
        let word = match decision {
            Decision::Allow => "accept",
            Decision::AllowSession => "acceptForSession",
            Decision::Deny => "decline",
            Decision::DenyAndStop => "cancel",
        };
        let line = json!({"jsonrpc": "2.0", "id": id, "result": {"decision": word}}).to_string();
        (vec![ChatEvent::ApprovalResolved { request: request.to_string() }], vec![line])
    }

    fn interrupt(&mut self) -> Vec<String> {
        match (self.thread.clone(), self.turn.clone()) {
            (Some(thread), Some(turn)) => vec![self.call("turn/interrupt", json!({"threadId": thread, "turnId": turn}), Pending::Other)],
            _ => vec![],
        }
    }

    fn set_mode(&mut self, mode: PermissionMode) -> Vec<String> {
        // Codex takes the policy with the next turn; remembered until then.
        self.mode = mode;
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc(line: &str) -> Value {
        serde_json::from_str(line).unwrap()
    }

    fn started() -> Codex {
        let mut c = Codex::new("C:/p", PermissionMode::Ask, None, None);
        let out = c.start();
        assert_eq!(rpc(&out[0])["method"], "initialize");
        assert_eq!(rpc(&out[2])["method"], "thread/start");
        assert_eq!(rpc(&out[2])["params"]["approvalPolicy"], "on-request");
        c.on_line(&json!({"jsonrpc":"2.0","id":1,"result":{}}).to_string());
        let (ev, _) = c.on_line(&json!({"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"th1"},"model":"gpt"}}).to_string());
        assert_eq!(ev, vec![ChatEvent::Started { session_id: "th1".into(), model: Some("gpt".into()) }]);
        c
    }

    #[test]
    fn a_message_typed_before_the_thread_exists_is_sent_once_it_does() {
        let mut c = Codex::new("C:/p", PermissionMode::Ask, None, None);
        c.start();
        assert!(c.send("hi").is_empty());
        let (_, out) = c.on_line(&json!({"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"th1"}}}).to_string());
        let m = rpc(&out[0]);
        assert_eq!(m["method"], "turn/start");
        assert_eq!(m["params"]["threadId"], "th1");
        assert_eq!(m["params"]["input"][0]["text"], "hi");
    }

    #[test]
    fn resuming_asks_for_the_old_thread() {
        let mut c = Codex::new("C:/p", PermissionMode::Bypass, Some("old"), Some("o3"));
        let out = c.start();
        let m = rpc(&out[2]);
        assert_eq!(m["method"], "thread/resume");
        assert_eq!(m["params"]["threadId"], "old");
        assert_eq!(m["params"]["sandbox"], "danger-full-access");
        assert_eq!(m["params"]["model"], "o3");
    }

    #[test]
    fn a_turn_streams_text_and_commands() {
        let mut c = started();
        let n = |m: &str, p: Value| json!({"jsonrpc":"2.0","method":m,"params":p}).to_string();
        let mut ev = Vec::new();
        for l in [
            n("turn/started", json!({"turn":{"id":"tu1"}})),
            n("item/started", json!({"item":{"type":"commandExecution","id":"c1","command":"ls","status":"inProgress"}})),
            n("item/commandExecution/outputDelta", json!({"itemId":"c1","delta":"a\n"})),
            n("item/completed", json!({"item":{"type":"commandExecution","id":"c1","command":"ls","status":"completed","aggregatedOutput":"a\n","exitCode":0}})),
            n("item/agentMessage/delta", json!({"itemId":"m1","delta":"Do"})),
            n("item/completed", json!({"item":{"type":"agentMessage","id":"m1","text":"Done"}})),
            n("turn/completed", json!({"turn":{"id":"tu1","status":"completed"}})),
        ] {
            ev.extend(c.on_line(&l).0);
        }
        assert!(matches!(&ev[0], ChatEvent::ToolStarted { id, kind: ToolKind::Command, title, .. } if id == "c1" && title == "ls"));
        assert_eq!(ev[1], ChatEvent::ToolOutput { id: "c1".into(), text: "a\n".into() });
        assert_eq!(ev[2], ChatEvent::ToolFinished { id: "c1".into(), ok: true, output: "a\n".into() });
        assert_eq!(ev[3], ChatEvent::TextDelta { id: "m1".into(), text: "Do".into() });
        assert_eq!(ev[4], ChatEvent::Text { id: "m1".into(), text: "Done".into() });
        assert_eq!(ev[5], ChatEvent::TurnFinished { ok: true, error: None, cost_usd: None });
    }

    #[test]
    fn approvals_are_answered_with_codexs_own_words() {
        let mut c = started();
        c.on_line(&json!({"jsonrpc":"2.0","method":"item/started","params":{"item":{"type":"fileChange","id":"f1",
            "changes":[{"path":"a.rs","kind":"update","diff":"-x\n+y"}]}}}).to_string());
        let (ev, _) = c.on_line(&json!({"jsonrpc":"2.0","id":7,"method":"item/fileChange/requestApproval","params":{"itemId":"f1"}}).to_string());
        assert!(matches!(&ev[0], ChatEvent::ApprovalNeeded { request, kind: ToolKind::Edit, title, .. } if request == "codex-7" && title == "a.rs"));
        let (_, out) = c.decide("codex-7", Decision::AllowSession);
        let r = rpc(&out[0]);
        assert_eq!(r["id"], 7);
        assert_eq!(r["result"]["decision"], "acceptForSession");
    }

    #[test]
    fn the_card_shows_the_command_not_the_shell_around_it() {
        assert_eq!(
            unwrap_shell(r#""C:\\WINDOWS\\System32\\WindowsPowerShell\\v1.0\\powershell.exe" -Command "Remove-Item -LiteralPath .\\c.txt""#),
            r"Remove-Item -LiteralPath .\c.txt"
        );
        assert_eq!(unwrap_shell("/bin/bash -lc 'ls -la'"), "ls -la");
        assert_eq!(unwrap_shell("cargo test"), "cargo test");
        // Not a known shell, or more than one argument: shown whole.
        assert_eq!(unwrap_shell(r#"evil.exe -c "ls""#), r#"evil.exe -c "ls""#);
        assert_eq!(unwrap_shell(r#"bash -c "ls" "; rm -rf x""#), r#"bash -c "ls" "; rm -rf x""#);
    }

    #[test]
    fn a_mode_change_moves_the_sandbox_with_the_next_turn() {
        let mut c = started();
        c.set_mode(PermissionMode::Plan);
        let m = rpc(&c.send("hi")[0]);
        assert_eq!(m["params"]["approvalPolicy"], "untrusted");
        assert_eq!(m["params"]["sandboxPolicy"]["type"], "readOnly");
    }

    #[test]
    fn interrupt_names_the_running_turn() {
        let mut c = started();
        assert!(c.interrupt().is_empty());
        c.on_line(&json!({"jsonrpc":"2.0","method":"turn/started","params":{"turn":{"id":"tu9"}}}).to_string());
        let m = rpc(&c.interrupt()[0]);
        assert_eq!(m["method"], "turn/interrupt");
        assert_eq!(m["params"]["turnId"], "tu9");
    }

    #[test]
    fn unknown_server_questions_get_an_error_reply() {
        let mut c = started();
        let (_, out) = c.on_line(&json!({"jsonrpc":"2.0","id":3,"method":"item/tool/requestUserInput","params":{}}).to_string());
        assert_eq!(rpc(&out[0])["error"]["code"], -32601);
    }

    #[test]
    fn a_failed_turn_says_why() {
        let mut c = started();
        let (ev, _) = c.on_line(&json!({"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"id":"t","status":"failed","error":{"message":"quota"}}}}).to_string());
        assert_eq!(ev, vec![ChatEvent::TurnFinished { ok: false, error: Some("quota".into()), cost_usd: None }]);
    }
}
