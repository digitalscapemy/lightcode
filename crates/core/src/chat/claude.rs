//! Claude Code's stream-json protocol, as `claude -p` speaks it.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::{ChatEvent, Decision, PermissionMode, Protocol, claude_tool, clip};

/// The arguments after `claude`.
pub fn args(mode: PermissionMode, resume: Option<&str>, model: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
        "--permission-mode",
        mode_name(mode),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(id) = resume.filter(|id| super::valid_session_id(id)) {
        a.push(format!("--resume={id}"));
    }
    if let Some(m) = model {
        a.push("--model".into());
        a.push(m.into());
    }
    a
}

fn mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "manual",
        PermissionMode::AcceptEdits => "acceptEdits",
        PermissionMode::Plan => "plan",
        PermissionMode::Bypass => "bypassPermissions",
    }
}

#[derive(Default)]
pub struct Claude {
    next: u64,
    /// Open approval requests: their input, which an "allow" sends back
    /// unchanged, and the narrow rules "allow for session" may remember.
    approvals: HashMap<String, (Value, Vec<Value>)>,
    /// Per message, the stream indices of its text blocks in order, so the
    /// whole message lines up with what streamed.
    text_blocks: HashMap<String, Vec<u64>>,
    finals: HashMap<String, usize>,
}

impl Claude {
    pub fn new() -> Self {
        Self::default()
    }

    fn request(&mut self, request: Value) -> String {
        self.next += 1;
        json!({"type": "control_request", "request_id": format!("lc-{}", self.next), "request": request}).to_string()
    }
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

impl Protocol for Claude {
    fn start(&mut self) -> Vec<String> {
        vec![self.request(json!({"subtype": "initialize"}))]
    }

    fn on_line(&mut self, line: &str) -> (Vec<ChatEvent>, Vec<String>) {
        let Ok(j) = serde_json::from_str::<Value>(line) else { return (vec![], vec![]) };
        let mut ev = Vec::new();
        let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        // A subagent's own steps stay inside its Task card.
        let nested = j.get("parent_tool_use_id").is_some_and(|p| !p.is_null());
        match j.get("type").and_then(Value::as_str).unwrap_or("") {
            "system" if str_of(&j, "subtype") == "init" => ev.push(ChatEvent::Started {
                session_id: str_of(&j, "session_id"),
                model: j.get("model").and_then(Value::as_str).map(str::to_string),
            }),
            "stream_event" if !nested => {
                let e = &j["event"];
                let msg = str_of(&j, "api_message_id");
                let index = e.get("index").and_then(Value::as_u64).unwrap_or(0);
                match e.get("type").and_then(Value::as_str).unwrap_or("") {
                    "content_block_start" if e["content_block"]["type"] == "text" => {
                        self.text_blocks.entry(msg).or_default().push(index);
                    }
                    "content_block_delta" if e["delta"]["type"] == "text_delta" => {
                        let text = str_of(&e["delta"], "text");
                        if !text.is_empty() {
                            ev.push(ChatEvent::TextDelta { id: format!("{msg}:{index}"), text });
                        }
                    }
                    _ => {}
                }
            }
            "assistant" if !nested => {
                let msg = str_of(&j["message"], "id");
                for c in j["message"]["content"].as_array().into_iter().flatten() {
                    match c.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            let n = self.finals.entry(msg.clone()).or_default();
                            let index = self.text_blocks.get(&msg).and_then(|v| v.get(*n)).copied();
                            let id = match index {
                                Some(i) => format!("{msg}:{i}"),
                                None => format!("{msg}:f{n}"),
                            };
                            *n += 1;
                            ev.push(ChatEvent::Text { id, text: str_of(c, "text") });
                        }
                        "thinking" => {
                            let text = str_of(c, "thinking");
                            if !text.trim().is_empty() {
                                ev.push(ChatEvent::Thinking { id: format!("{msg}:think"), text });
                            }
                        }
                        "tool_use" => {
                            let name = str_of(c, "name");
                            let input = c.get("input").cloned().unwrap_or(Value::Null);
                            let (kind, title) = claude_tool(&name, &input);
                            ev.push(ChatEvent::ToolStarted { id: str_of(c, "id"), name, kind, title, input });
                        }
                        _ => {}
                    }
                }
            }
            "user" if !nested => {
                for c in j["message"]["content"].as_array().into_iter().flatten() {
                    if c.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let ok = !c.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        let output = clip(&text_of(c.get("content").unwrap_or(&Value::Null)));
                        ev.push(ChatEvent::ToolFinished { id: str_of(c, "tool_use_id"), ok, output });
                    }
                }
            }
            "result" => {
                let ok = !j.get("is_error").and_then(Value::as_bool).unwrap_or(false) && str_of(&j, "subtype") == "success";
                let error = (!ok).then(|| {
                    let r = str_of(&j, "result");
                    if r.is_empty() { str_of(&j, "subtype") } else { r }
                });
                ev.push(ChatEvent::TurnFinished { ok, error, cost_usd: j.get("total_cost_usd").and_then(Value::as_f64) });
            }
            "control_request" => {
                let id = str_of(&j, "request_id");
                let r = &j["request"];
                if str_of(r, "subtype") == "can_use_tool" {
                    let tool = str_of(r, "tool_name");
                    let input = r.get("input").cloned().unwrap_or(Value::Null);
                    let (kind, title) = claude_tool(&tool, &input);
                    // Only the scoped rules Claude itself proposes (this exact
                    // command, this file), and only for this session: never a
                    // rule that allows a whole tool.
                    let rules: Vec<Value> = r["permission_suggestions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|s| s["type"] == "addRules" && s["behavior"] == "allow")
                        .filter(|s| {
                            s["rules"].as_array().is_some_and(|rs| {
                                !rs.is_empty() && rs.iter().all(|x| x.get("ruleContent").and_then(Value::as_str).is_some_and(|c| !c.trim().is_empty()))
                            })
                        })
                        .map(|s| {
                            let mut s = s.clone();
                            s["destination"] = json!("session");
                            s
                        })
                        .collect();
                    self.approvals.insert(id.clone(), (input.clone(), rules));
                    ev.push(ChatEvent::ApprovalNeeded { request: id, tool, kind, title, input });
                } else {
                    // A question this host has no answer for: say so rather
                    // than leave the agent waiting.
                    let reply = json!({"type": "control_response", "response": {
                        "subtype": "error", "request_id": id, "error": "Not supported by Light Code"}});
                    return (ev, vec![reply.to_string()]);
                }
            }
            "control_cancel_request" => {
                let id = str_of(&j, "request_id");
                if self.approvals.remove(&id).is_some() {
                    ev.push(ChatEvent::ApprovalResolved { request: id });
                }
            }
            "control_response" if j["response"]["subtype"] == "error" => {
                ev.push(ChatEvent::Error(str_of(&j["response"], "error")));
            }
            _ => {}
        }
        (ev, vec![])
    }

    fn send(&mut self, text: &str) -> Vec<String> {
        vec![json!({"type": "user", "message": {"role": "user", "content": text}}).to_string()]
    }

    fn decide(&mut self, request: &str, decision: Decision) -> (Vec<ChatEvent>, Vec<String>) {
        let Some((input, rules)) = self.approvals.remove(request) else { return (vec![], vec![]) };
        let answer = match decision {
            Decision::Allow => json!({"behavior": "allow", "updatedInput": input}),
            // With no scoped rule to remember, this is a plain allow.
            Decision::AllowSession if rules.is_empty() => json!({"behavior": "allow", "updatedInput": input}),
            Decision::AllowSession => json!({"behavior": "allow", "updatedInput": input, "updatedPermissions": rules}),
            Decision::Deny => json!({"behavior": "deny", "message": "The user declined this."}),
            Decision::DenyAndStop => json!({"behavior": "deny", "message": "The user declined this and stopped the turn.", "interrupt": true}),
        };
        let line = json!({"type": "control_response", "response": {"subtype": "success", "request_id": request, "response": answer}});
        (vec![ChatEvent::ApprovalResolved { request: request.to_string() }], vec![line.to_string()])
    }

    fn interrupt(&mut self) -> Vec<String> {
        vec![self.request(json!({"subtype": "interrupt"}))]
    }

    fn set_mode(&mut self, mode: PermissionMode) -> Vec<String> {
        vec![self.request(json!({"subtype": "set_permission_mode", "mode": mode_name(mode)}))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ToolKind;

    fn feed(p: &mut Claude, lines: &[Value]) -> Vec<ChatEvent> {
        lines.iter().flat_map(|l| p.on_line(&l.to_string()).0).collect()
    }

    #[test]
    fn a_turn_streams_text_then_settles_it_under_the_same_id() {
        let mut p = Claude::new();
        let ev = feed(&mut p, &[
            json!({"type":"system","subtype":"init","session_id":"s1","model":"m"}),
            json!({"type":"stream_event","api_message_id":"m1","event":{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}}),
            json!({"type":"stream_event","api_message_id":"m1","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hel"}}}),
            json!({"type":"stream_event","api_message_id":"m1","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"lo"}}}),
            json!({"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"Hello"}]}}),
            json!({"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.5}),
        ]);
        assert_eq!(ev, vec![
            ChatEvent::Started { session_id: "s1".into(), model: Some("m".into()) },
            ChatEvent::TextDelta { id: "m1:1".into(), text: "Hel".into() },
            ChatEvent::TextDelta { id: "m1:1".into(), text: "lo".into() },
            ChatEvent::Text { id: "m1:1".into(), text: "Hello".into() },
            ChatEvent::TurnFinished { ok: true, error: None, cost_usd: Some(0.5) },
        ]);
    }

    #[test]
    fn tool_calls_and_results_pair_up_by_id() {
        let mut p = Claude::new();
        let ev = feed(&mut p, &[
            json!({"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"a\nb"}],"is_error":false}]}}),
        ]);
        assert_eq!(ev[0], ChatEvent::ToolStarted {
            id: "t1".into(), name: "Bash".into(), kind: ToolKind::Command, title: "ls".into(), input: json!({"command":"ls"}) });
        assert_eq!(ev[1], ChatEvent::ToolFinished { id: "t1".into(), ok: true, output: "a\nb".into() });
    }

    #[test]
    fn a_subagents_own_steps_stay_out_of_the_main_conversation() {
        let mut p = Claude::new();
        let ev = feed(&mut p, &[json!({"type":"assistant","parent_tool_use_id":"task1",
            "message":{"id":"m3","content":[{"type":"text","text":"inner"}]}})]);
        assert!(ev.is_empty());
    }

    #[test]
    fn an_approval_is_asked_and_answered_with_the_input_it_came_with() {
        let mut p = Claude::new();
        let (ev, _) = p.on_line(&json!({"type":"control_request","request_id":"r1","request":{
            "subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm a.txt"}}}).to_string());
        assert!(matches!(&ev[0], ChatEvent::ApprovalNeeded { request, title, .. } if request == "r1" && title == "rm a.txt"));
        let (ev, out) = p.decide("r1", Decision::Allow);
        assert_eq!(ev, vec![ChatEvent::ApprovalResolved { request: "r1".into() }]);
        let reply: Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!(reply["response"]["request_id"], "r1");
        assert_eq!(reply["response"]["response"]["behavior"], "allow");
        assert_eq!(reply["response"]["response"]["updatedInput"]["command"], "rm a.txt");
        // Answered once only.
        assert!(p.decide("r1", Decision::Deny).1.is_empty());
    }

    #[test]
    fn allow_for_session_remembers_only_the_scoped_rule_claude_proposed() {
        let mut p = Claude::new();
        p.on_line(&json!({"type":"control_request","request_id":"r3","request":{"subtype":"can_use_tool","tool_name":"Bash",
            "input":{"command":"rm a.txt"},"permission_suggestions":[
                {"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"rm a.txt"}],"behavior":"allow","destination":"localSettings"},
                {"type":"addRules","rules":[{"toolName":"Bash"}],"behavior":"allow","destination":"localSettings"},
                {"type":"setMode","mode":"acceptEdits","destination":"session"}]}}).to_string());
        let (_, out) = p.decide("r3", Decision::AllowSession);
        let r: Value = serde_json::from_str(&out[0]).unwrap();
        let perms = r["response"]["response"]["updatedPermissions"].as_array().unwrap().clone();
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0]["rules"][0]["ruleContent"], "rm a.txt");
        assert_eq!(perms[0]["destination"], "session");

        // Nothing scoped on offer: a plain allow, no rule at all.
        p.on_line(&json!({"type":"control_request","request_id":"r4","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}).to_string());
        let (_, out) = p.decide("r4", Decision::AllowSession);
        let r: Value = serde_json::from_str(&out[0]).unwrap();
        assert!(r["response"]["response"].get("updatedPermissions").is_none());
    }

    #[test]
    fn a_denial_can_stop_the_turn() {
        let mut p = Claude::new();
        p.on_line(&json!({"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Write","input":{}}}).to_string());
        let (_, out) = p.decide("r2", Decision::DenyAndStop);
        let reply: Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!(reply["response"]["response"]["behavior"], "deny");
        assert_eq!(reply["response"]["response"]["interrupt"], true);
    }

    #[test]
    fn questions_it_cannot_answer_get_an_error_not_silence() {
        let mut p = Claude::new();
        let (_, out) = p.on_line(&json!({"type":"control_request","request_id":"x","request":{"subtype":"mcp_message"}}).to_string());
        let reply: Value = serde_json::from_str(&out[0]).unwrap();
        assert_eq!(reply["response"]["subtype"], "error");
    }

    #[test]
    fn a_failed_turn_reports_why() {
        let mut p = Claude::new();
        let (ev, _) = p.on_line(&json!({"type":"result","subtype":"error_max_turns","is_error":true}).to_string());
        assert_eq!(ev, vec![ChatEvent::TurnFinished { ok: false, error: Some("error_max_turns".into()), cost_usd: None }]);
    }

    #[test]
    fn resume_and_model_go_on_the_command_line() {
        let a = args(PermissionMode::Plan, Some("abc"), Some("haiku"));
        assert!(a.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(a.iter().any(|x| x == "--resume=abc"));
        assert!(!args(PermissionMode::Ask, Some("--settings=evil"), None).iter().any(|x| x.contains("evil")));
        assert!(a.windows(2).any(|w| w == ["--model", "haiku"]));
    }
}
