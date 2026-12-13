//! The `lc` command: arguments in, one request out, one reply printed.
//!
//! Deliberately thin: connect, write one line, read one line, print it, exit.
//! Every decision (whether the switch is on, what a pane is doing, what is
//! allowed) belongs to the app, which is the only side that knows.
//!
//! The TS client was a script generated into the data folder and run under
//! the app's Electron in node mode; nothing checked that the generated text
//! even parsed. Here it is ordinary code, and `run` takes its environment,
//! stdin and transport as arguments so every path is tested.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::agents::agent_ids;
use crate::lc::{LC_PROTOCOL, LC_SPLIT, LC_WAIT_FOR, LcErrorKind};

pub fn usage() -> String {
    let wait_for = LC_WAIT_FOR.join("|");
    let agents = agent_ids().collect::<Vec<_>>().join("|");
    format!(
        "lc: drive Light Code panes from a terminal

  lc ls [--crew]                         every pane, with status, role and branch;
                                         --crew: only your orchestra
  lc read <pane> [--tail N] [--clean]    recent output, oldest line first;
                                         --clean: the words, without the TUI around them
  lc send <pane> <text|-> [--no-enter] [--force]
                                         type into a pane; - reads the text from stdin
  lc close <pane>                        close a pane (worktrees are kept)
  lc wait <pane...> [--for {wait_for}] [--timeout-ms N]
  lc fan <task> <count> <prompt> [--plan]   worktrees + agents in one call

Conducting an orchestra:
  lc spawn [--agent {agents}] [--role R] [--handle H] [--plan]
           [--cwd DIR | --worktree [--branch B]] [--split right|down] [prompt|-]
                                         open a worker beside you, without taking
                                         the keyboard; from a pane in no orchestra,
                                         that pane becomes its lead; codex and
                                         gemini report no status of their own, so
                                         lc ls shows a guess, marked ~
  lc ask <pane> <text|-> [--timeout-ms N]
                                         send, wait for the turn to end, print the answer
  lc result <pane>                       its last answer (transcript, else its screen)
  lc events [--since N] [--timeout-ms N] what happened in your crew; with --since,
                                         waits for the next thing after #N
  lc interrupt <pane>                    stop the turn it is in; the session keeps running
  lc approve <pane> yes|no               answer its permission prompt, only if the
                                         person let the lead of this crew approve

A <pane> is a pane id from lc ls, or in an orchestra: @lead, @<handle>, or
@* (the rest of your crew, for wait). Quote them in PowerShell, where a bare
@name is splatting: lc send \"@developer\" hi

  --json    print the raw reply instead of a table
  --force   send even to a pane showing a permission prompt, which the keys
            would answer

Exit codes: 0 ok, 1 app not reachable, 2 bad usage, 3 refused, 4 timed out.
Warnings go to stderr and do not change the exit code.

Every command needs the app running with the agent CLI switched on."
    )
}

/// What the arguments asked for.
#[derive(Debug, PartialEq)]
pub enum Built {
    Usage,
    Error(String),
    Request { json: bool, crew: bool, req: Map<String, Value> },
}

/// `--name value`, removed from `args`. Some("") for a flag with nothing after it.
fn flag(args: &mut Vec<String>, name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    args.remove(i);
    Some(if i < args.len() { args.remove(i) } else { String::new() })
}

fn has(args: &mut Vec<String>, name: &str) -> bool {
    match args.iter().position(|a| a == name) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    }
}

/// A number the way the TS client read one: anything unreadable (or absent)
/// is the default.
fn number(v: Option<String>, default: f64) -> Value {
    let n = v.filter(|s| !s.is_empty()).and_then(|s| s.trim().parse::<f64>().ok()).filter(|n| n.is_finite()).unwrap_or(default);
    if n.fract() == 0.0 && n.abs() < 9.0e15 { json!(n as i64) } else { json!(n) }
}

/// The rest of the arguments as one piece of text. A lone `-` is the text
/// arriving on stdin, the only sane way to hand over several lines without
/// fighting the shell's quoting. The final newline a heredoc always ends with
/// is dropped: Enter is --no-enter's job.
fn text_of(args: &[String], cmd: &str, stdin: &mut dyn FnMut() -> Option<String>) -> Result<String, String> {
    let text = args.join(" ");
    if text != "-" {
        return Ok(text);
    }
    stdin().map(|s| s.trim_end_matches(['\r', '\n']).to_string()).ok_or_else(|| format!("{cmd} - could not read stdin."))
}

fn req(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

pub fn build(mut args: Vec<String>, stdin: &mut dyn FnMut() -> Option<String>) -> Built {
    let json = has(&mut args, "--json");
    let request = |r: Value| Built::Request { json, crew: false, req: req(r) };
    let err = |s: &str| Built::Error(s.to_string());
    if args.is_empty() {
        return Built::Usage;
    }
    let cmd = args.remove(0);
    match cmd.as_str() {
        "help" | "--help" | "-h" => Built::Usage,
        "ls" => {
            // Only asked for when wanted, so a plain ls is the request it always was.
            if has(&mut args, "--crew") {
                Built::Request { json, crew: true, req: req(json!({"cmd":"ls","crew":true})) }
            } else {
                request(json!({"cmd":"ls"}))
            }
        }
        "read" => {
            if args.is_empty() {
                return err("read needs a pane id. Try: lc ls");
            }
            let pane = args.remove(0);
            let clean = has(&mut args, "--clean");
            let mut r = json!({"cmd":"read","pane":pane,"tail":number(flag(&mut args, "--tail"), 50.0)});
            if clean {
                r["clean"] = json!(true);
            }
            request(r)
        }
        "send" => {
            let pane = (!args.is_empty()).then(|| args.remove(0));
            let no_enter = has(&mut args, "--no-enter");
            let force = has(&mut args, "--force");
            let text = match text_of(&args, "send", stdin) {
                Ok(t) => t,
                Err(e) => return Built::Error(e),
            };
            match pane {
                Some(pane) if !text.is_empty() => {
                    request(json!({"cmd":"send","pane":pane,"text":text,"enter":!no_enter,"force":force}))
                }
                _ => err("send needs a pane id and some text."),
            }
        }
        "spawn" => {
            let plan = has(&mut args, "--plan");
            let worktree = has(&mut args, "--worktree");
            let mut opts = Map::new();
            for name in ["agent", "role", "handle", "cwd", "branch", "split"] {
                match flag(&mut args, &format!("--{name}")) {
                    Some(v) if v.is_empty() => return Built::Error(format!("--{name} needs a value.")),
                    Some(v) => {
                        opts.insert(name.into(), json!(v));
                    }
                    None => {}
                }
            }
            if let Some(split) = opts.get("split").and_then(Value::as_str)
                && !LC_SPLIT.contains(&split)
            {
                return Built::Error(format!("--split takes {}.", LC_SPLIT.join(" or ")));
            }
            if opts.contains_key("cwd") && (worktree || opts.contains_key("branch")) {
                return err("--cwd and --worktree both choose the folder; give one of them.");
            }
            let text = match text_of(&args, "spawn", stdin) {
                Ok(t) => t,
                Err(e) => return Built::Error(e),
            };
            // No prompt starts the agent empty, waiting to be told what to do.
            let mut r = req(json!({"cmd":"spawn","plan":plan,"prompt": if text.is_empty() { Value::Null } else { json!(text) }}));
            r.extend(opts);
            if worktree {
                r.insert("worktree".into(), json!(true));
            }
            Built::Request { json, crew: false, req: r }
        }
        "ask" => {
            let timeout = number(flag(&mut args, "--timeout-ms"), 600_000.0);
            let pane = (!args.is_empty()).then(|| args.remove(0));
            let text = match text_of(&args, "ask", stdin) {
                Ok(t) => t,
                Err(e) => return Built::Error(e),
            };
            match pane {
                Some(pane) if !text.is_empty() => request(json!({"cmd":"ask","pane":pane,"text":text,"timeoutMs":timeout})),
                _ => err("ask needs a pane id and a question."),
            }
        }
        "result" | "interrupt" | "close" => {
            if args.is_empty() {
                return Built::Error(format!("{cmd} needs a pane id."));
            }
            request(json!({"cmd":cmd,"pane":args.remove(0)}))
        }
        "approve" => {
            let pane = (!args.is_empty()).then(|| args.remove(0));
            let answer = (!args.is_empty()).then(|| args.remove(0));
            match (pane, answer.as_deref()) {
                (Some(pane), Some(a @ ("yes" | "no"))) => request(json!({"cmd":"approve","pane":pane,"answer":a})),
                _ => err("approve needs a pane id and yes or no."),
            }
        }
        "events" => {
            let since = flag(&mut args, "--since");
            let mut r = json!({"cmd":"events","timeoutMs":number(flag(&mut args, "--timeout-ms"), 60_000.0)});
            if let Some(since) = since {
                let digits = since.strip_prefix('#').unwrap_or(&since);
                let n = if digits.is_empty() { Some(0) } else { digits.parse::<u64>().ok() };
                match n {
                    Some(n) => r["since"] = json!(n),
                    None => return err("--since takes an event number, as events prints it."),
                }
            }
            request(r)
        }
        "wait" => {
            let for_what = flag(&mut args, "--for").filter(|s| !s.is_empty()).unwrap_or_else(|| "idle".into());
            if !LC_WAIT_FOR.contains(&for_what.as_str()) {
                return Built::Error(format!("--for takes {}.", LC_WAIT_FOR.join(", ")));
            }
            let timeout = number(flag(&mut args, "--timeout-ms"), 600_000.0);
            let panes: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
            if panes.is_empty() {
                return err("wait needs at least one pane id.");
            }
            request(json!({"cmd":"wait","panes":panes,"for":for_what,"timeoutMs":timeout}))
        }
        "fan" => {
            let plan = has(&mut args, "--plan");
            let task = (!args.is_empty()).then(|| args.remove(0));
            let count = (!args.is_empty()).then(|| args.remove(0)).and_then(|c| c.trim().parse::<f64>().ok()).filter(|c| c.is_finite());
            let prompt = args.join(" ");
            match (task, count) {
                (Some(task), Some(count)) if !task.is_empty() && !prompt.is_empty() => {
                    request(json!({"cmd":"fan","task":task,"count":number(Some(count.to_string()), 0.0),"prompt":prompt,"plan":plan}))
                }
                _ => err("fan needs a task name, a count, and a prompt."),
            }
        }
        other => Built::Error(format!("Unknown command: {other}\n\n{}", usage())),
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn truthy(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    }
}

fn pad(s: &str, width: usize) -> String {
    format!("{s:<width$}")
}

fn local_hms(at_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    Local.timestamp_millis_opt(at_ms).single().map_or_else(|| "--:--:--".into(), |t| t.format("%H:%M:%S").to_string())
}

fn event_line(e: &Value) -> String {
    let mut line = format!(
        "#{}  {}  @{} ({})  {}",
        e.get("seq").and_then(Value::as_u64).unwrap_or(0),
        local_hms(e.get("at").and_then(Value::as_i64).unwrap_or(0)),
        s(e, "handle"),
        s(e, "pane"),
        s(e, "kind")
    );
    if truthy(e, "state") {
        line += &format!(" {}", s(e, "state"));
    }
    if truthy(e, "by") {
        line += &format!(" by {}", s(e, "by"));
    }
    if truthy(e, "detail") {
        line += &format!(": {}", s(e, "detail"));
    }
    line
}

/// A reply as a person or an agent reads it.
pub fn render(res: &Value, crew: bool) -> String {
    if let Some(panes) = res.get("panes").and_then(Value::as_array) {
        if panes.is_empty() {
            return if crew { "No crew panes." } else { "No panes." }.into();
        }
        // Silence here is the dangerous answer. Agents are told the asterisk is
        // how they identify themselves, so a listing with no asterisk reads as
        // "none of these is me, all are safe to drive". Say so out loud. A crew
        // listing from a pane in no crew leaves the caller out by design.
        let warning = if panes.iter().any(|p| truthy(p, "self")) || crew {
            ""
        } else {
            "WARNING: could not identify which pane you are in, so no row is marked. \
             Do not send commands to any of these without checking which is yours.\n\n"
        };
        // Optional columns earn their width only when some pane uses them: an
        // ordinary window does not grow columns of dashes for unused features.
        let any_role = panes.iter().any(|p| truthy(p, "role"));
        let any_crew = panes.iter().any(|p| truthy(p, "handle"));
        let any_agent = panes.iter().any(|p| truthy(p, "agent"));
        let k = |p: &Value, key: &str| (p.get(key).and_then(Value::as_f64).unwrap_or(0.0) / 1000.0).round() as i64;
        let rows: Vec<String> = panes
            .iter()
            .map(|p| {
                let ctx = format!("{}k/{}k", k(p, "contextTokens"), k(p, "contextWindow"));
                let branch = if truthy(p, "branch") {
                    if truthy(p, "worktree") { format!("{} (worktree)", s(p, "branch")) } else { s(p, "branch").into() }
                } else {
                    "-".into()
                };
                let who = if truthy(p, "self") { "* " } else { "  " };
                // An estimate from the terminal going quiet, not the agent's own word.
                let status = if s(p, "statusSource") == "heuristic" { format!("~{}", s(p, "status")) } else { s(p, "status").into() };
                let mut cols = vec![s(p, "pane").to_string(), pad(&status, 8)];
                if any_crew {
                    let handle = if truthy(p, "handle") {
                        format!("@{}{}", s(p, "handle"), if truthy(p, "lead") { " (lead)" } else { "" })
                    } else {
                        "-".into()
                    };
                    cols.push(pad(&handle, 22));
                    cols.push(pad(if truthy(p, "crew") { s(p, "crew") } else { "-" }, 10));
                }
                if any_role {
                    cols.push(pad(if truthy(p, "role") { s(p, "role") } else { "-" }, 13));
                }
                if any_agent {
                    cols.push(pad(if truthy(p, "agent") { s(p, "agent") } else { "-" }, 7));
                }
                cols.push(pad(&ctx, 11));
                cols.push(pad(&branch, 24));
                cols.push(s(p, "cwd").into());
                format!("{who}{}", cols.join("  "))
            })
            .collect();
        return format!("{warning}{}", rows.join("\n"));
    }
    let strs = |key: &str| res.get(key).and_then(Value::as_array);
    if let Some(lines) = strs("lines") {
        return lines.iter().map(|l| l.as_str().unwrap_or("")).collect::<Vec<_>>().join("\n");
    }
    if let Some(done) = strs("done") {
        return done.iter().map(|d| format!("{} {}", s(d, "pane"), s(d, "state"))).collect::<Vec<_>>().join("\n");
    }
    if let Some(created) = strs("created") {
        return created.iter().map(|c| format!("{} {}", s(c, "pane"), s(c, "branch"))).collect::<Vec<_>>().join("\n");
    }
    if let Some(sp) = res.get("spawned").filter(|v| v.is_object()) {
        let mut parts = vec![s(sp, "pane").to_string(), format!("@{}", s(sp, "handle")), s(sp, "crew").into(), s(sp, "agent").into()];
        if truthy(sp, "branch") {
            parts.push(s(sp, "branch").into());
        }
        parts.push(s(sp, "cwd").into());
        return parts.join("  ");
    }
    if let Some(r) = res.get("result").filter(|v| v.is_object()) {
        return s(r, "text").into();
    }
    if let Some(events) = strs("events") {
        // The seq leads every line, so the next --since is always on screen.
        if events.is_empty() {
            return format!("(nothing new; still at #{})", res.get("seq").and_then(Value::as_u64).unwrap_or(0));
        }
        return events.iter().map(event_line).collect::<Vec<_>>().join("\n");
    }
    "ok".into()
}

/// What one run of `lc` did.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub code: i32,
    pub out: String,
    pub err: String,
    /// The request that went down the socket, if one did.
    pub sent: Option<Value>,
}

/// Sends one request to the socket at a path and returns the reply.
pub type Transport<'a> = &'a dyn Fn(&str, &Value) -> std::io::Result<Value>;

/// One `lc` invocation, start to finish.
pub fn run(args: Vec<String>, env: &dyn Fn(&str) -> Option<String>, stdin: &mut dyn FnMut() -> Option<String>, send: Transport) -> Outcome {
    let (json_out, crew, mut req) = match build(args, stdin) {
        Built::Usage => return Outcome { out: usage(), ..Default::default() },
        Built::Error(e) => return Outcome { code: LcErrorKind::Usage.exit_code(), err: e, ..Default::default() },
        Built::Request { json, crew, req } => (json, crew, req),
    };
    // Who is asking, on every request. The token is what the app trusts: it put
    // it in this pane's environment and nowhere else. The pane id rides along
    // for an app too old to know about tokens.
    if let Some(t) = env("LIGHTCODE_LC_TOKEN") {
        req.insert("token".into(), json!(t));
    }
    if let Some(p) = env("LIGHTCODE_PANE") {
        req.insert("from".into(), json!(p));
    }
    // Refused rather than guessed at: picking some other window's socket is how
    // an agent ends up typing into panes in a repository it has never seen.
    let Some(socket) = env("LIGHTCODE_LC_SOCKET").filter(|s| !s.is_empty()) else {
        return Outcome {
            code: LcErrorKind::Transport.exit_code(),
            err: "lc cannot tell which Light Code window this is. Run it from a pane inside the app.".into(),
            ..Default::default()
        };
    };
    let sent = Value::Object(req);
    let res = match send(&socket, &sent) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return Outcome { code: 1, err: "The app sent something unreadable.".into(), sent: Some(sent), ..Default::default() };
        }
        Err(_) => {
            return Outcome {
                code: 1,
                err: "Light Code is not listening. Is the app running with the agent CLI switched on?".into(),
                sent: Some(sent),
                ..Default::default()
            };
        }
    };
    if res.get("ok") != Some(&Value::Bool(true)) {
        // An app that names no kind predates them; every no it ever gave was a
        // decision about the request, so refused is the honest code for it.
        let code = res.get("kind").and_then(Value::as_str).and_then(LcErrorKind::parse).unwrap_or(LcErrorKind::Refused).exit_code();
        let err = res.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()).unwrap_or("Refused.").to_string();
        return Outcome { code, err, sent: Some(sent), ..Default::default() };
    }
    if res.get("protocol").and_then(Value::as_u64) != Some(LC_PROTOCOL as u64) {
        let theirs = res.get("protocol").map_or("?".into(), Value::to_string);
        return Outcome {
            code: 1,
            err: format!("This lc is version {LC_PROTOCOL}; the app speaks {theirs}. Restart the app."),
            sent: Some(sent),
            ..Default::default()
        };
    }
    // stderr, so a script reading stdout gets the same answer it always did.
    let err = res.get("warning").and_then(Value::as_str).map(|w| format!("warning: {w}")).unwrap_or_default();
    let out = if json_out { res.to_string() } else { render(&res, crew) };
    Outcome { code: 0, out, err, sent: Some(sent) }
}

/// The real transport: the app's socket, with a generous ceiling so a dead
/// app can never hold the agent's shell for ever.
pub fn socket_transport(path: &str, req: &Value) -> std::io::Result<Value> {
    crate::lc_server::request(std::path::Path::new(path), req, Duration::from_secs(16 * 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: fn() -> Value = || json!({"ok":true,"protocol":LC_PROTOCOL});

    #[derive(Default)]
    struct Run<'a> {
        env: Vec<(&'a str, &'a str)>,
        stdin: Option<&'a str>,
        reply: Option<Value>,
        connect_error: bool,
    }

    fn lc(args: &[&str], r: Run) -> Outcome {
        let mut env: Vec<(&str, &str)> = vec![("LIGHTCODE_LC_SOCKET", "/tmp/lc.sock")];
        env.extend(r.env);
        let env_fn = |k: &str| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        let stdin_text = r.stdin.map(String::from);
        let mut stdin = || stdin_text.clone();
        let reply = r.reply.unwrap_or_else(OK);
        let connect_error = r.connect_error;
        let send = move |_: &str, _: &Value| -> std::io::Result<Value> {
            if connect_error { Err(std::io::Error::from(std::io::ErrorKind::NotFound)) } else { Ok(reply.clone()) }
        };
        run(args.iter().map(|s| s.to_string()).collect(), &env_fn, &mut stdin, &send)
    }

    fn sent(o: &Outcome) -> &Value {
        o.sent.as_ref().expect("a request was sent")
    }

    #[test]
    fn sends_the_token_and_the_pane_with_every_command() {
        let pane_env = vec![("LIGHTCODE_LC_TOKEN", "secret"), ("LIGHTCODE_PANE", "p_me")];
        for args in [
            &["ls"][..],
            &["read", "p_a"],
            &["send", "p_a", "hi"],
            &["close", "p_a"],
            &["wait", "p_a"],
            &["fan", "task", "2", "do it"],
            &["spawn", "do it"],
            &["ask", "p_a", "why?"],
            &["result", "p_a"],
            &["events"],
            &["approve", "p_a", "yes"],
            &["interrupt", "p_a"],
        ] {
            let o = lc(args, Run { env: pane_env.clone(), ..Default::default() });
            assert_eq!(o.code, 0, "{args:?}: {}", o.err);
            assert_eq!(sent(&o)["token"], "secret");
            assert_eq!(sent(&o)["from"], "p_me");
        }
    }

    #[test]
    fn reads_send_text_from_stdin_without_the_final_newline() {
        let o = lc(&["send", "p_a", "-"], Run { stdin: Some("line one\nline two\n"), ..Default::default() });
        assert_eq!(sent(&o)["text"], "line one\nline two");
        assert_eq!(sent(&o)["enter"], true);
    }

    #[test]
    fn passes_force_and_no_enter_through() {
        let o = lc(&["send", "p_a", "y", "--force", "--no-enter"], Run::default());
        assert_eq!((sent(&o)["force"].clone(), sent(&o)["enter"].clone(), sent(&o)["text"].clone()), (json!(true), json!(false), json!("y")));
    }

    #[test]
    fn spawns_with_every_option_and_no_prompt_when_there_is_none() {
        let o = lc(&["spawn", "--agent", "claude", "--role", "developer", "--handle", "dev", "--plan", "--split", "down", "fix", "it"], Run::default());
        let r = sent(&o);
        for (k, v) in [("cmd", json!("spawn")), ("agent", json!("claude")), ("role", json!("developer")), ("handle", json!("dev")), ("plan", json!(true)), ("split", json!("down")), ("prompt", json!("fix it"))] {
            assert_eq!(r[k], v, "{k}");
        }
        let bare = lc(&["spawn"], Run::default());
        assert_eq!(sent(&bare)["prompt"], Value::Null);
        assert_eq!(sent(&bare)["plan"], false);
        assert!(sent(&bare).get("worktree").is_none() && sent(&bare).get("agent").is_none());
        let stdin = lc(&["spawn", "--worktree", "-"], Run { stdin: Some("step one\nstep two\n"), ..Default::default() });
        assert_eq!((sent(&stdin)["worktree"].clone(), sent(&stdin)["prompt"].clone()), (json!(true), json!("step one\nstep two")));
    }

    #[test]
    fn refuses_what_it_cannot_make_sense_of_before_connecting() {
        for args in [
            &["spawn", "--split", "sideways"][..],
            &["spawn", "--cwd", "/x", "--worktree"],
            &["spawn", "--handle"],
            &["ask", "p_a"],
            &["events", "--since", "soon"],
            &["approve", "p_a", "maybe"],
            &["wait", "p_a", "--for", "lunch"],
            &["send"],
            &["send", "p_a", "-"], // stdin unreadable
            &["frobnicate"],
        ] {
            let o = lc(args, Run::default());
            assert_eq!(o.code, 2, "{args:?}");
            assert_eq!(o.sent, None, "{args:?}");
        }
    }

    #[test]
    fn asks_with_a_question_from_stdin_and_a_timeout() {
        let o = lc(&["ask", "@developer", "-", "--timeout-ms", "5000"], Run { stdin: Some("what changed?\n"), ..Default::default() });
        let r = sent(&o);
        assert_eq!((r["pane"].clone(), r["text"].clone(), r["timeoutMs"].clone()), (json!("@developer"), json!("what changed?"), json!(5000)));
    }

    #[test]
    fn prints_the_answer_ask_and_result_bring_back_and_nothing_else() {
        let reply = || {
            let mut r = OK();
            r["result"] = json!({"pane":"p_a","text":"All 12 tests pass.","source":"transcript"});
            r
        };
        assert_eq!(lc(&["result", "p_a"], Run { reply: Some(reply()), ..Default::default() }).out, "All 12 tests pass.");
        assert_eq!(lc(&["ask", "p_a", "how?"], Run { reply: Some(reply()), ..Default::default() }).out, "All 12 tests pass.");
    }

    #[test]
    fn clean_read_and_event_numbers() {
        assert!(sent(&lc(&["read", "p_a"], Run::default())).get("clean").is_none());
        assert_eq!(sent(&lc(&["read", "p_a", "--clean"], Run::default()))["clean"], true);
        assert_eq!(sent(&lc(&["read", "p_a", "--tail", "abc"], Run::default()))["tail"], 50);
        assert!(sent(&lc(&["events"], Run::default())).get("since").is_none());
        assert_eq!(sent(&lc(&["events", "--since", "12"], Run::default()))["since"], 12);
        assert_eq!(sent(&lc(&["events", "--since", "#12"], Run::default()))["since"], 12);
    }

    #[test]
    fn prints_events_with_their_number_first() {
        let mut reply = OK();
        reply["events"] = json!([{"seq":7,"at":0,"crew":"c_a","pane":"p_b","handle":"dev","kind":"status","state":"idle"}]);
        reply["seq"] = json!(7);
        let out = lc(&["events"], Run { reply: Some(reply.clone()), ..Default::default() }).out;
        let re = regex::Regex::new(r"^#7  \d\d:\d\d:\d\d  @dev \(p_b\)  status idle$").unwrap();
        assert!(re.is_match(&out), "{out}");
        reply["events"] = json!([]);
        assert_eq!(lc(&["events"], Run { reply: Some(reply), ..Default::default() }).out, "(nothing new; still at #7)");
    }

    #[test]
    fn prints_what_spawn_opened() {
        let mut reply = OK();
        reply["spawned"] = json!({"pane":"p_n","handle":"dev","crew":"c_a","agent":"claude","cwd":"/repo"});
        assert_eq!(lc(&["spawn"], Run { reply: Some(reply), ..Default::default() }).out, "p_n  @dev  c_a  claude  /repo");
    }

    #[test]
    fn help_lists_every_verb_flag_and_exit_code() {
        let o = lc(&["--help"], Run::default());
        assert_eq!(o.code, 0);
        for s in ["lc spawn", "lc ask", "lc result", "lc events", "lc approve", "lc interrupt", "--clean", "--force", "idle|exit|approval|working|any", "Exit codes", "<text|->", "--crew", "@lead"] {
            assert!(o.out.contains(s), "{s}");
        }
        assert_eq!(lc(&[], Run::default()).out, usage());
    }

    #[test]
    fn accepts_every_wait_target() {
        for f in LC_WAIT_FOR {
            let o = lc(&["wait", "p_a", "--for", f], Run::default());
            assert_eq!((sent(&o)["for"].clone(), sent(&o)["panes"].clone()), (json!(f), json!(["p_a"])));
        }
    }

    #[test]
    fn exit_codes() {
        let mut empty = OK();
        empty["panes"] = json!([]);
        assert_eq!(lc(&["ls"], Run { reply: Some(empty), ..Default::default() }).code, 0);
        assert_eq!(lc(&["ls"], Run { connect_error: true, ..Default::default() }).code, 1);
        let no_socket = run(vec!["ls".into()], &|_| None, &mut || None, &|_, _| unreachable!());
        assert_eq!(no_socket.code, 1);
        for (kind, code) in [("refused", 3), ("timeout", 4), ("usage", 2), ("transport", 1)] {
            let o = lc(&["ls"], Run { reply: Some(json!({"ok":false,"protocol":3,"error":"no","kind":kind})), ..Default::default() });
            assert_eq!((o.code, o.err.as_str()), (code, "no"));
        }
        // An app that names no kind: refused.
        assert_eq!(lc(&["ls"], Run { reply: Some(json!({"ok":false,"protocol":3})), ..Default::default() }).code, 3);
        // A protocol it cannot read.
        assert_eq!(lc(&["ls"], Run { reply: Some(json!({"ok":true,"protocol":99})), ..Default::default() }).code, 1);
    }

    #[test]
    fn prints_a_warning_to_stderr_and_still_succeeds() {
        let mut reply = OK();
        reply["warning"] = json!("p_a is mid-turn");
        let o = lc(&["send", "p_a", "hi"], Run { reply: Some(reply), ..Default::default() });
        assert_eq!((o.code, o.err.as_str(), o.out.as_str()), (0, "warning: p_a is mid-turn", "ok"));
    }

    #[test]
    fn json_prints_the_raw_reply_in_its_order() {
        let o = lc(&["ls", "--json"], Run { reply: Some(json!({"ok":true,"protocol":3,"panes":[]})), ..Default::default() });
        assert_eq!(o.out, r#"{"ok":true,"protocol":3,"panes":[]}"#);
    }

    fn pane() -> Value {
        json!({"pane":"p_a","tab":"t","status":"idle","tool":null,"contextTokens":0,"contextWindow":200000,"cwd":"/repo","branch":"main","worktree":false,"role":null,"self":true})
    }

    fn ls(panes: Value, args: &[&str]) -> String {
        let mut reply = OK();
        reply["panes"] = panes;
        let mut all = vec!["ls"];
        all.extend(args);
        lc(&all, Run { reply: Some(reply), ..Default::default() }).out
    }

    #[test]
    fn ls_adds_no_columns_to_a_window_without_crews_or_agents() {
        assert_eq!(ls(json!([pane()]), &[]), "* p_a  idle      0k/200k      main                      /repo");
    }

    #[test]
    fn ls_shows_handle_lead_and_crew_once_a_pane_has_them() {
        let mut lead = pane();
        lead["crew"] = json!("c_x");
        lead["handle"] = json!("orchestrator");
        lead["lead"] = json!(true);
        let mut dev = pane();
        dev["pane"] = json!("p_b");
        dev["self"] = json!(false);
        dev["crew"] = json!("c_x");
        dev["handle"] = json!("developer");
        let mut plain = pane();
        plain["pane"] = json!("p_c");
        plain["self"] = json!(false);
        let out = ls(json!([lead, dev, plain]), &[]);
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[0].contains("@orchestrator (lead)") && lines[0].contains("c_x"));
        assert!(lines[1].contains("@developer") && !lines[1].contains("(lead)"));
        assert!(regex::Regex::new(r"p_c  idle {6}- ").unwrap().is_match(lines[2]), "{}", lines[2]);
    }

    #[test]
    fn ls_marks_only_an_estimated_status_and_shows_agents_when_named() {
        let mut codex = pane();
        codex["agent"] = json!("codex");
        codex["status"] = json!("working");
        codex["statusSource"] = json!("heuristic");
        let mut claude = pane();
        claude["pane"] = json!("p_b");
        claude["self"] = json!(false);
        claude["status"] = json!("working");
        let out = ls(json!([codex, claude]), &[]);
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[0].contains("~working") && lines[0].contains("codex"));
        assert!(!lines[1].contains('~'));
        assert!(!ls(json!([pane()]), &[]).contains("codex"));
    }

    #[test]
    fn ls_does_not_cry_wolf_about_a_missing_self_row_in_a_crew_listing() {
        let mut other = pane();
        other["self"] = json!(false);
        other["crew"] = json!("c_x");
        other["handle"] = json!("dev");
        assert!(ls(json!([other.clone()]), &[]).contains("WARNING"));
        assert!(!ls(json!([other]), &["--crew"]).contains("WARNING"));
        assert_eq!(ls(json!([]), &["--crew"]), "No crew panes.");
    }
}
