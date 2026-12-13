//! Answering `lc` (was src/renderer/src/lcHandlers.ts, plus the parts of
//! steer.ts that crew_strip.rs does not already hold).
//!
//! core_lc::lc_server owns the socket; every actual answer is here, because
//! this is the side that knows what a pane is doing. Nothing in this file
//! computes anything new: the status, the token counts, the branches and the
//! scrollback are all already on screen, and this hands the same values out in
//! text. What is allowed is decided in model::lc_policy and model::crew, so the
//! rules can be read and tested on their own. The typing itself is
//! `Workspace::steer` (crew_strip.rs), the same path a worker card's send box
//! takes.
//!
//! Entry points (wired in crates/app/src/main.rs):
//! - `lc_bridge() -> (Arc<LcBridge>, LcReceiver)`: the `LcHandler` handed to
//!   `LcServer::new`, and the receiver `start_lc` drains.
//! - `start_lc(ws, rx, window, cx)`: once the workspace exists; answers every
//!   request on the UI thread.
//! - `set_lc_transcripts(cx, lookup)`: where `lc result` finds a pane's
//!   transcript (`UsageWatcher::transcript_for`). Without it, results fall back
//!   to the pane's screen.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_lc::agents::{DEFAULT_AGENT, LaunchOptions, RolePromptVia, agent, agent_ids};
use core_lc::lc::{LC_SPLIT, LcErrorKind, fail, ok as lc_ok};
use core_lc::lc_server::LcHandler;
use core_lc::pty::now_ms;
use core_lc::types::{PaneStatus, StatusSource, StatusUpdate};
use core_lc::usage::UsageUpdate;
use futures::StreamExt;
use futures::channel::{mpsc, oneshot};
use gpui::{App, AsyncWindowContext, Context, Global, WeakEntity, Window};
use model::crew::{
    CrewEventKind, CrewPane, CrewRect, DriveRequest, DriveVerdict, can_drive, crew_members, handle_error, next_handle,
    resolve_target, worker_slot,
};
use model::crew_events::{FIRST_WORDS_MAX, first_words, status_word};
use model::fan_out::{AGENT_COUNTS, FanOutRequest};
use model::lc_policy::{
    self, Gate, LcWaitFor, SEND_EXPECT_MS, SPAWN_BRANCH_TRIES, SPAWN_WINDOW_MS, WaitState, WaitView, spawn_branch,
    spawn_gate,
};
use model::types::{Orientation, PaneNode, PaneNodeCrew, PaneNodeRole};
use model::{pane_nav, split_tree, store};
use serde_json::{Map, Value, json};
use term::TermSession;

use crate::crew_strip::{SteerAction, SteerVia};
use crate::fan_out_ui::{create_worktrees_serially, run_fan_out};
use crate::orch_panel::{CrewEvents, EventExtra};
use crate::usage_badge::context_window_for;
use crate::workspace::Workspace;

/// Lines of screen a result falls back to, before cleaning.
pub const RESULT_SCREEN_LINES: usize = 120;
/// How many past events a first `lc events`, with no --since, hands back.
pub const EVENTS_BACKLOG: usize = 50;
/// The longest any one command may hold the line.
pub const LONGEST_WAIT_MS: u64 = 15 * 60_000;
/// The most lines `lc read` hands back.
pub const READ_MAX: usize = 2000;
/// How often a wait looks again. The TS woke on every status report and kept
/// a one-second poll as a net; the workspace has no status listeners, so this
/// polls, often enough that nobody waiting on a turn can tell.
const POLL_MS: u64 = 200;

// ---------- the bridge from the socket thread ----------

/// How a request is answered: once, from any thread.
pub type LcReply = Box<dyn FnOnce(Value) + Send>;
/// One request on its way to the UI thread.
pub type LcMsg = (Map<String, Value>, LcReply);
pub type LcReceiver = mpsc::UnboundedReceiver<LcMsg>;

/// The `LcHandler` the server calls on its own thread: it only forwards the
/// request to the UI thread, which is the side that can answer it.
pub struct LcBridge {
    tx: mpsc::UnboundedSender<LcMsg>,
}

impl LcHandler for LcBridge {
    fn handle(&self, req: Map<String, Value>, reply: Box<dyn FnOnce(Value) + Send>) {
        if let Err(e) = self.tx.unbounded_send((req, reply)) {
            let (_, reply) = e.into_inner();
            reply(fail("The app is closing and cannot answer.", LcErrorKind::Transport));
        }
    }
}

/// The handler for `LcServer::new`, and the receiver for `start_lc`.
pub fn lc_bridge() -> (Arc<LcBridge>, LcReceiver) {
    let (tx, rx) = mpsc::unbounded();
    (Arc::new(LcBridge { tx }), rx)
}

/// Where a pane's agent transcript is, for `lc result`.
pub type TranscriptLookup = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

struct LcTranscripts(TranscriptLookup);
impl Global for LcTranscripts {}

/// Tell `lc result` where transcripts are: `UsageWatcher::transcript_for`.
pub fn set_lc_transcripts(cx: &mut App, lookup: TranscriptLookup) {
    cx.set_global(LcTranscripts(lookup));
}

/// What `lc` remembers between requests: the send expectations and the spawn
/// limits. A global because the workspace has no field for it.
#[derive(Default)]
struct LcState {
    expect: Expectations,
    spawns: SpawnBook,
}
impl Global for LcState {}

/// Start answering `lc`: every request that comes through `rx` is answered by
/// `Workspace::handle_lc`, and a ticker lapses sends nobody picked up.
pub fn start_lc(ws: &mut Workspace, mut rx: LcReceiver, window: &mut Window, cx: &mut Context<Workspace>) {
    cx.default_global::<LcState>();
    let pump = cx.spawn_in(window, async move |this, cx| {
        while let Some((req, reply)) = rx.next().await {
            if this.upgrade().is_none() {
                reply(fail("The app is closing and cannot answer.", LcErrorKind::Transport));
                break;
            }
            let _ = this.update_in(cx, |ws, window, cx| ws.handle_lc(req, reply, window, cx));
        }
    });
    let ticker = cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(Duration::from_millis(POLL_MS)).await;
            if this.update(cx, |ws, cx| ws.tick_lc(cx)).is_err() {
                break;
            }
        }
    });
    ws._tasks.push(pump);
    ws._tasks.push(ticker);
}

// ---------- replies ----------

/// A success reply carrying `fields`, and a warning when there is one.
pub fn reply_ok(fields: Value, warning: Option<String>) -> Value {
    let mut v = lc_ok(fields);
    if let (Some(w), Value::Object(m)) = (warning, &mut v) {
        m.insert("warning".into(), Value::String(w));
    }
    v
}

fn no(error: impl AsRef<str>, kind: LcErrorKind) -> Value {
    fail(error.as_ref(), kind)
}

fn gone() -> Value {
    fail("The app window closed before it could answer.", LcErrorKind::Transport)
}

fn is_ok(v: &Value) -> bool {
    v.get("ok") == Some(&Value::Bool(true))
}

fn warning_of(v: &Value) -> Option<String> {
    v.get("warning").and_then(Value::as_str).map(str::to_string)
}

/// Two warnings, or one, or none; never an empty string.
pub fn join_warnings(parts: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    let text = parts.into_iter().flatten().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// A timeout as `lc` honours it: at least a second, at most LONGEST_WAIT_MS.
pub fn clamp_timeout(ms: f64) -> u64 {
    if ms.is_nan() {
        return 1000;
    }
    ms.clamp(1000.0, LONGEST_WAIT_MS as f64) as u64
}

/// A folder path that means the same thing from any pane: absolute, either platform.
pub fn is_absolute_path(p: &str) -> bool {
    let b = p.as_bytes();
    match b {
        [b'/' | b'\\', ..] => true,
        [d, b':', b'/' | b'\\', ..] => d.is_ascii_alphabetic(),
        _ => false,
    }
}

// ---------- requests ----------

/// Who is asking, as core_lc::lc::resolve_caller left it. `from` is set only
/// from a recognised token; `claimed_from` is a claim, good for nothing but
/// starring a row in `lc ls`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Caller {
    pub from: Option<String>,
    pub claimed_from: Option<String>,
    pub unverified: bool,
}

/// What `lc spawn` asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpawnReq {
    pub agent: Option<String>,
    pub role: Option<String>,
    pub handle: Option<String>,
    pub cwd: Option<String>,
    pub worktree: bool,
    pub branch: Option<String>,
    pub plan: bool,
    pub split: Option<String>,
    pub prompt: Option<String>,
}

/// A request, read. Timeouts are as asked; the handlers clamp them.
#[derive(Clone, Debug, PartialEq)]
pub enum LcCmd {
    Ls { crew: bool },
    Read { pane: String, tail: i64, clean: bool },
    Send { pane: String, text: String, enter: bool, force: bool },
    Close { pane: String },
    Wait { panes: Vec<String>, target: LcWaitFor, timeout_ms: f64 },
    Fan { task: String, count: f64, prompt: String, plan: bool },
    Spawn(SpawnReq),
    Ask { pane: String, text: String, timeout_ms: f64 },
    Result { pane: String },
    Events { since: Option<u64>, timeout_ms: f64 },
    Approve { pane: String, answer: String },
    Interrupt { pane: String },
}

impl LcCmd {
    pub fn name(&self) -> &'static str {
        match self {
            LcCmd::Ls { .. } => "ls",
            LcCmd::Read { .. } => "read",
            LcCmd::Send { .. } => "send",
            LcCmd::Close { .. } => "close",
            LcCmd::Wait { .. } => "wait",
            LcCmd::Fan { .. } => "fan",
            LcCmd::Spawn(_) => "spawn",
            LcCmd::Ask { .. } => "ask",
            LcCmd::Result { .. } => "result",
            LcCmd::Events { .. } => "events",
            LcCmd::Approve { .. } => "approve",
            LcCmd::Interrupt { .. } => "interrupt",
        }
    }

    /// The one pane a single-pane command names, to resolve `@names` in.
    fn pane_mut(&mut self) -> Option<&mut String> {
        match self {
            LcCmd::Read { pane, .. }
            | LcCmd::Send { pane, .. }
            | LcCmd::Close { pane }
            | LcCmd::Ask { pane, .. }
            | LcCmd::Result { pane }
            | LcCmd::Approve { pane, .. }
            | LcCmd::Interrupt { pane } => Some(pane),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LcRequest {
    pub caller: Caller,
    pub cmd: LcCmd,
}

fn str_of(m: &Map<String, Value>, k: &str) -> Option<String> {
    m.get(k).and_then(Value::as_str).map(str::to_string)
}

fn bool_of(m: &Map<String, Value>, k: &str, default: bool) -> bool {
    m.get(k).and_then(Value::as_bool).unwrap_or(default)
}

fn num_of(m: &Map<String, Value>, k: &str, default: f64) -> f64 {
    m.get(k).and_then(Value::as_f64).unwrap_or(default)
}

/// Read a request the server has already checked the command of. A field a
/// command cannot do without is a usage error; anything optional takes the
/// default the `lc` client would have sent.
pub fn parse_lc_request(m: &Map<String, Value>) -> Result<LcRequest, String> {
    let caller = Caller {
        from: str_of(m, "from"),
        claimed_from: str_of(m, "claimedFrom"),
        unverified: bool_of(m, "unverified", false),
    };
    let cmd = str_of(m, "cmd").unwrap_or_default();
    let pane = || str_of(m, "pane").ok_or_else(|| format!("lc {cmd} needs a pane. Try: lc ls"));
    let text = || str_of(m, "text").ok_or_else(|| format!("lc {cmd} needs the text to send."));
    let cmd = match cmd.as_str() {
        "ls" => LcCmd::Ls { crew: bool_of(m, "crew", false) },
        "read" => LcCmd::Read { pane: pane()?, tail: num_of(m, "tail", 50.0) as i64, clean: bool_of(m, "clean", false) },
        "send" => LcCmd::Send { pane: pane()?, text: text()?, enter: bool_of(m, "enter", true), force: bool_of(m, "force", false) },
        "close" => LcCmd::Close { pane: pane()? },
        "wait" => {
            let panes: Vec<String> = match m.get("panes") {
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                Some(Value::String(s)) => vec![s.clone()],
                _ => return Err("lc wait needs at least one pane. Try: lc ls".into()),
            };
            let target = match m.get("for").and_then(Value::as_str) {
                None => LcWaitFor::Idle,
                Some(f) => LcWaitFor::parse(f).ok_or_else(|| {
                    format!("--for takes {}.", LcWaitFor::ALL.map(LcWaitFor::as_str).join(", "))
                })?,
            };
            LcCmd::Wait { panes, target, timeout_ms: num_of(m, "timeoutMs", LONGEST_WAIT_MS as f64) }
        }
        "fan" => LcCmd::Fan {
            task: str_of(m, "task").unwrap_or_default(),
            count: num_of(m, "count", 0.0),
            prompt: str_of(m, "prompt").unwrap_or_default(),
            plan: bool_of(m, "plan", false),
        },
        "spawn" => LcCmd::Spawn(SpawnReq {
            agent: str_of(m, "agent"),
            role: str_of(m, "role"),
            handle: str_of(m, "handle"),
            cwd: str_of(m, "cwd"),
            worktree: bool_of(m, "worktree", false),
            branch: str_of(m, "branch"),
            plan: bool_of(m, "plan", false),
            split: str_of(m, "split"),
            prompt: str_of(m, "prompt"),
        }),
        "ask" => LcCmd::Ask { pane: pane()?, text: text()?, timeout_ms: num_of(m, "timeoutMs", LONGEST_WAIT_MS as f64) },
        "result" => LcCmd::Result { pane: pane()? },
        "events" => LcCmd::Events {
            since: m.get("since").and_then(Value::as_f64).map(|n| n.max(0.0) as u64),
            timeout_ms: num_of(m, "timeoutMs", 60_000.0),
        },
        "approve" => LcCmd::Approve { pane: pane()?, answer: str_of(m, "answer").unwrap_or_default() },
        "interrupt" => LcCmd::Interrupt { pane: pane()? },
        other => return Err(format!("Unknown command \"{other}\".")),
    };
    Ok(LcRequest { caller, cmd })
}

/// Swap every `@name` in a request for the pane it means, before anything
/// else reads it. A pane id passes straight through, so a request that names
/// panes the old way is the same request afterwards. See crew::resolve_target.
///
/// Commands that act on one pane refuse a name that means several; `wait`
/// takes as many as it is given.
pub fn resolve_targets(mut req: LcRequest, all: &[CrewPane]) -> Result<LcRequest, String> {
    let from = req.caller.from.clone();
    let name = req.cmd.name();
    if let LcCmd::Wait { panes, .. } = &mut req.cmd {
        let mut out: Vec<String> = Vec::new();
        for target in panes.iter() {
            for id in resolve_target(target, from.as_deref(), all)? {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        *panes = out;
    } else if let Some(pane) = req.cmd.pane_mut() {
        let found = resolve_target(pane, from.as_deref(), all)?;
        if found.len() != 1 {
            return Err(format!(
                "{pane} means {} panes ({}); {name} takes one. Name it by handle or pane id.",
                found.len(),
                found.join(", ")
            ));
        }
        *pane = found[0].clone();
    }
    Ok(req)
}

// ---------- `lc ls` ----------

/// One pane as `lc ls` describes it, before git has been asked about it.
pub struct PaneRow<'a> {
    pub tab: &'a str,
    pub node: &'a PaneNode,
    pub cwd: String,
    pub status: Option<&'a StatusUpdate>,
    pub usage: Option<&'a UsageUpdate>,
    pub branch: Option<String>,
    pub worktree: bool,
}

/// A pane's row, field for field what v1.0.3 answered. The crew fields only
/// on a pane that has them, so a window without crews lists every pane exactly
/// as it always did: no new keys, no columns of dashes.
pub fn pane_json(r: &PaneRow, me: Option<&str>) -> Value {
    let mut o = Map::new();
    o.insert("pane".into(), json!(r.node.id));
    o.insert("tab".into(), json!(r.tab));
    o.insert("status".into(), json!(r.status.map_or("idle", |s| status_word(s.status))));
    o.insert("tool".into(), json!(r.status.and_then(|s| s.last_tool.clone())));
    o.insert("contextTokens".into(), json!(r.usage.map_or(0, |u| u.context_tokens)));
    o.insert("contextWindow".into(), json!(context_window_for(r.usage.and_then(|u| u.model.as_deref()))));
    o.insert("cwd".into(), json!(r.cwd));
    o.insert("branch".into(), json!(r.branch));
    o.insert("worktree".into(), json!(r.worktree));
    o.insert("role".into(), json!(r.node.role.as_ref().map(|x| x.id.clone())));
    o.insert("self".into(), json!(me == Some(r.node.id.as_str())));
    if let Some(c) = &r.node.crew {
        o.insert("crew".into(), json!(c.id));
        o.insert("handle".into(), json!(c.handle));
        if c.lead {
            o.insert("lead".into(), json!(true));
        }
    }
    if let Some(a) = &r.node.agent {
        o.insert("agent".into(), json!(a));
    }
    if r.status.and_then(|s| s.source) == Some(StatusSource::Heuristic) {
        o.insert("statusSource".into(), json!("heuristic"));
    }
    Value::Object(o)
}

/// Whether `lc ls` lists a pane: everything, or with --crew only the caller's
/// own crew, or for a caller in none every pane that is in one.
pub fn listed(crew: Option<&PaneNodeCrew>, own: Option<&str>, crew_only: bool) -> bool {
    if !crew_only {
        return true;
    }
    match crew {
        None => false,
        Some(c) => own.is_none_or(|o| c.id == o),
    }
}

/// What `lc ls --crew` says beside the list.
pub fn ls_warning(crew_only: bool, in_crew: bool, empty: bool) -> Option<String> {
    if !crew_only || in_crew {
        return None;
    }
    Some(if empty {
        "No pane in this window is in an orchestra.".into()
    } else {
        "This pane is in no orchestra, so every crew is listed.".into()
    })
}

// ---------- `lc read` ----------

/// Trailing blanks trimmed off each line, and the blank lines above the first
/// that says anything dropped: a screen is mostly empty below the prompt, and
/// leading blanks are noise.
pub fn tidy_lines(raw: Vec<String>) -> Vec<String> {
    let lines: Vec<String> = raw.into_iter().map(|l| l.trim_end().to_string()).collect();
    let first = lines.iter().position(|l| !l.is_empty()).unwrap_or(lines.len());
    lines[first..].to_vec()
}

/// The last `count` lines of a pane, scrollback included, oldest first.
pub fn recent_lines(session: &TermSession, count: usize) -> Vec<String> {
    let Some(end) = session.last_content_line() else { return Vec::new() };
    tidy_lines((0..count).rev().map(|k| session.line_text(end - k).0).collect())
}

/// `lc read`: `tail` lines, or with `clean` the words among them.
fn read_lines(session: &TermSession, tail: i64, clean: bool) -> Vec<String> {
    let tail = tail.clamp(1, READ_MAX as i64) as usize;
    if !clean {
        return recent_lines(session, tail);
    }
    // Read deeper than asked: cleaning drops most of a TUI's rows, and the
    // caller asked for N lines of words, not N rows of which a few are words.
    let cleaned = lc_policy::clean_lines(&recent_lines(session, (tail * 3).min(READ_MAX)));
    cleaned[cleaned.len().saturating_sub(tail)..].to_vec()
}

// ---------- `lc wait` ----------

/// The word a settled pane is reported with in `done`.
pub fn settled_word(s: WaitState, exited: bool, status: Option<PaneStatus>) -> String {
    if s != WaitState::Reached {
        return s.as_str().into();
    }
    if exited {
        return "exited".into();
    }
    status_word(status.unwrap_or(PaneStatus::Idle)).into()
}

fn early_why(s: WaitState) -> &'static str {
    match s {
        WaitState::Gone => "was closed",
        WaitState::Exited => "exited",
        WaitState::NoAgent => "has no agent to take a turn (nothing picked up what was sent)",
        WaitState::Reached | WaitState::Pending => "",
    }
}

/// One pane, looked at once, for a wait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitSnap {
    pub pane: String,
    pub state: WaitState,
    pub word: String,
}

/// The answer to a wait, or None while any pane is still pending.
///
/// A pane that can no longer get there (closed, exited, or with nobody
/// answering) ends the wait too, with the reason in a warning, instead of
/// holding the line open until the timeout says something less useful. A
/// closed pane has, in every sense that matters, stopped: for `exit` that is
/// the answer and not an early one.
pub fn wait_outcome(target: LcWaitFor, snaps: &[WaitSnap]) -> Option<Value> {
    if snaps.iter().any(|s| s.state == WaitState::Pending) {
        return None;
    }
    let early: Vec<String> = snaps
        .iter()
        .filter(|s| s.state != WaitState::Reached && !(target == LcWaitFor::Exit && s.state == WaitState::Gone))
        .map(|s| format!("{} {}", s.pane, early_why(s.state)))
        .collect();
    let done: Vec<Value> = snaps.iter().map(|s| json!({ "pane": s.pane, "state": s.word })).collect();
    let warning = (!early.is_empty()).then(|| format!("Stopped before reaching {}: {}.", target.as_str(), early.join("; ")));
    Some(reply_ok(json!({ "done": done }), warning))
}

// ---------- send expectations ----------

/// Panes `lc send` typed a message into that nothing has picked up yet, and
/// when each one's wait for a pickup runs out.
///
/// A send sets the same expectation a fan-out does (an agent is about to
/// report) so `lc wait --for idle` cannot return on the `waiting` left over
/// from the turn before. A fan-out's agent is still starting and gets as long
/// as it needs; a message to an agent that is already there should be picked
/// up within seconds, and if it is not, there is most likely nothing there to
/// pick it up. Then the expectation lapses and the pane lands in `unanswered`,
/// which ends a wait on it as `no-agent` rather than letting it sit out its
/// whole timeout.
///
/// It stays unanswered until the pane reports anything at all, and that is
/// told by the report itself: the one held here still being the one in
/// pane_status means nothing has been heard since. Asking what the status *is*
/// would not do: the stale `waiting` from the turn before is exactly what an
/// unanswered pane is still showing. (The TS compared object identity; a
/// fresh report carries a fresh last_activity, so equality does the same.)
#[derive(Clone, Debug, Default)]
pub struct Expectations {
    unanswered: HashMap<String, Option<StatusUpdate>>,
    expiry: HashMap<String, u64>,
}

impl Expectations {
    pub fn is_unanswered(&self, pane: &str, current: Option<&StatusUpdate>) -> bool {
        self.unanswered.get(pane).is_some_and(|held| held.as_ref() == current)
    }

    /// A message went in with Enter: expect a report within SEND_EXPECT_MS.
    pub fn expect_reply(&mut self, pane: &str, now: u64, expecting: &mut HashSet<String>) {
        self.unanswered.remove(pane);
        // An expectation somebody else set (a launch still starting) is theirs
        // to keep; timing it out here would cut a slow agent start short.
        if expecting.contains(pane) && !self.expiry.contains_key(pane) {
            return;
        }
        expecting.insert(pane.to_string());
        self.expiry.insert(pane.to_string(), now + SEND_EXPECT_MS);
    }

    /// Lapse every expectation whose time is up, and forget closed panes.
    /// Returns the panes that just became unanswered.
    pub fn tick(
        &mut self,
        now: u64,
        exists: impl Fn(&str) -> bool,
        expecting: &mut HashSet<String>,
        status_of: impl Fn(&str) -> Option<StatusUpdate>,
    ) -> Vec<String> {
        let mut due: Vec<String> = self.expiry.iter().filter(|(_, at)| **at <= now).map(|(p, _)| p.clone()).collect();
        due.sort();
        let mut lapsed = Vec::new();
        for p in due {
            self.expiry.remove(&p);
            if !exists(&p) || !expecting.contains(&p) {
                continue;
            }
            expecting.remove(&p);
            self.unanswered.insert(p.clone(), status_of(&p));
            lapsed.push(p);
        }
        // A closed pane takes its send bookkeeping with it.
        self.unanswered.retain(|p, _| exists(p));
        self.expiry.retain(|p, _| exists(p));
        lapsed
    }
}

// ---------- spawn limits ----------

/// Each caller's recent spawns (ms), for lc_policy::spawn_gate, and the
/// spawns past the gate whose pane is not open yet: caller to the crew each
/// one will join. Those are counted against the crew's limit, because a lead's
/// parallel Bash calls arrive together and would otherwise all read the same
/// worker count; and a caller in no crew hands its first one's crew id to the
/// rest, so they all end up in the one orchestra its first spawn makes.
#[derive(Clone, Debug, Default)]
pub struct SpawnBook {
    history: HashMap<String, Vec<u64>>,
    spawning: HashMap<String, Vec<String>>,
}

impl SpawnBook {
    /// Drop the history of panes that are gone, and of spawns too old to count.
    pub fn forget_old(&mut self, now: u64, exists: impl Fn(&str) -> bool) {
        self.history.retain(|id, times| {
            times.retain(|t| now.saturating_sub(*t) < SPAWN_WINDOW_MS);
            !times.is_empty() && exists(id)
        });
    }

    pub fn recent(&self, from: &str) -> Vec<u64> {
        self.history.get(from).cloned().unwrap_or_default()
    }

    /// The crew a spawn of this caller's still on its way will make, if any.
    pub fn borrowed_crew(&self, from: &str) -> Option<String> {
        self.spawning.get(from).and_then(|l| l.first().cloned())
    }

    pub fn in_flight(&self, crew: &str) -> usize {
        self.spawning.values().flatten().filter(|c| *c == crew).count()
    }

    /// Hold a place under the limits before the first await.
    pub fn reserve(&mut self, from: &str, crew: &str, now: u64) {
        self.history.entry(from.into()).or_default().push(now);
        self.spawning.entry(from.into()).or_default().push(crew.into());
    }

    /// The spawn is over: its crew place goes back, and its history entry too
    /// when it opened nothing.
    pub fn release(&mut self, from: &str, crew: &str, now: u64, opened: bool) {
        remove_one(&mut self.spawning, from, &crew.to_string());
        if !opened {
            remove_one(&mut self.history, from, &now);
        }
    }
}

/// Take back one entry a refused spawn had reserved.
fn remove_one<T: PartialEq>(map: &mut HashMap<String, Vec<T>>, key: &str, value: &T) {
    let Some(list) = map.get_mut(key) else { return };
    if let Some(i) = list.iter().position(|v| v == value) {
        list.remove(i);
    }
    if list.is_empty() {
        map.remove(key);
    }
}

// ---------- the workspace side ----------

type Ws = WeakEntity<Workspace>;

fn gate_result(g: Gate) -> Result<Option<String>, String> {
    match g {
        Gate::Allow { warning } => Ok(warning),
        Gate::Refuse { error } => Err(error),
    }
}

/// Run `f` on the workspace, or None once it is gone.
fn ui<R>(ws: &Ws, cx: &mut AsyncWindowContext, f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R) -> Option<R> {
    ws.update_in(cx, f).ok()
}

async fn sleep(cx: &mut AsyncWindowContext, ms: u64) {
    cx.background_executor().timer(Duration::from_millis(ms)).await;
}

impl Workspace {
    /// Answer one `lc` request; `reply` is called once with the answer.
    pub fn handle_lc(&mut self, req: Map<String, Value>, reply: LcReply, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let res = handle_lc_request(this, req, cx).await;
            reply(res);
        })
        .detach();
    }

    /// Every ~200ms: lapse sends nobody picked up.
    fn tick_lc(&mut self, cx: &mut Context<Self>) {
        let exists: HashSet<String> = self.panes.keys().cloned().collect();
        let statuses = &self.store.pane_status;
        let expecting = &mut self.store.expecting_agent;
        let st = cx.default_global::<LcState>();
        st.expect.tick(now_ms(), |p| exists.contains(p), expecting, |p| statuses.get(p).cloned());
    }

    fn crew_panes(&self) -> Vec<CrewPane> {
        self.all_nodes()
            .into_iter()
            .map(|n| CrewPane { pane: n.id.clone(), crew: n.crew.clone(), role: n.role.map(|r| r.id) })
            .collect()
    }

    fn crew_of(&self, pane: Option<&str>) -> Option<PaneNodeCrew> {
        pane.and_then(|p| self.node_of(p)).and_then(|n| n.crew)
    }

    /// The pane's folder and its tab's name.
    fn find_pane(&self, id: &str) -> Option<(String, String)> {
        let tab = self.store.tab_of_pane(id)?;
        let node = split_tree::pane_nodes(&tab.layout).into_iter().find(|n| n.id == id)?;
        Some((tab.name.clone(), node.cwd.clone().unwrap_or_else(|| tab.project_path.clone())))
    }

    fn pane_exited(&self, id: &str, cx: &App) -> bool {
        self.panes.get(id).is_some_and(|p| p.read(cx).is_exited())
    }

    /// Whether the caller may drive this pane, judged by crew. Warn, never
    /// block, unless a crew involved is strict: see crew::can_drive.
    fn drive_check(&self, caller: &Caller, target: &str) -> Result<Option<String>, String> {
        let from_crew = self.crew_of(caller.from.as_deref());
        let target_crew = self.crew_of(Some(target));
        let strict = |c: &Option<PaneNodeCrew>| c.as_ref().is_some_and(|c| self.store.crew_strict(&c.id));
        let verdict = can_drive(&DriveRequest {
            from: caller.from.as_deref(),
            from_crew: from_crew.as_ref(),
            target,
            target_crew: target_crew.as_ref(),
            strict: strict(&from_crew) || strict(&target_crew),
            unverified: caller.unverified,
        });
        match verdict {
            DriveVerdict::Allow { warning } => Ok(warning),
            DriveVerdict::Refuse { error } => Err(error),
        }
    }

    /// Whether an agent may act on this pane at all right now: not while either
    /// crew is paused (lc_policy::pause_gate), and then by crew (drive_check).
    /// Only for commands that change something; looking is always allowed.
    fn may_act(&self, caller: &Caller, target: &str) -> Result<Option<String>, String> {
        let from_crew = self.crew_of(caller.from.as_deref());
        let target_crew = self.crew_of(Some(target));
        gate_result(lc_policy::pause_gate(from_crew.as_ref(), target_crew.as_ref(), &self.store.state.crew_settings))?;
        self.drive_check(caller, target)
    }

    /// Who a crew event says did something: a handle, or a bare pane id.
    fn caller_label(&self, from: Option<&str>) -> String {
        match from {
            None => "lc".into(),
            Some(f) => match self.crew_of(Some(f)) {
                Some(c) => format!("@{}", c.handle),
                None => f.to_string(),
            },
        }
    }

    fn steer_via(caller: &Caller, off_scope: Option<String>) -> SteerVia {
        SteerVia::Lc { from: caller.from.clone(), off_scope }
    }

    fn wait_snap(&self, id: &str, target: LcWaitFor, cx: &App) -> WaitSnap {
        let status = self.store.pane_status.get(id);
        let exited = self.pane_exited(id, cx);
        let unanswered = cx.try_global::<LcState>().is_some_and(|s| s.expect.is_unanswered(id, status));
        let view = WaitView {
            exists: self.panes.contains_key(id),
            exited,
            status: status.map(|s| s.status),
            expecting: self.store.expecting_agent.contains(id),
            unanswered,
        };
        let state = lc_policy::wait_state(target, &view);
        WaitSnap { pane: id.to_string(), state, word: settled_word(state, exited, status.map(|s| s.status)) }
    }

    /// The checks a wait makes before it starts holding the line.
    ///
    /// `idle` means an agent's turn ended, and leans on the hooks rather than
    /// on silence. It therefore only answers for panes running an agent: a
    /// shell running `npm test` has no turn to end, and waiting on one would
    /// hang for the whole timeout and then lie about why. Those panes are
    /// refused up front, which is a worse answer to receive and a much better
    /// one to receive quickly. The same goes for `approval` and `working`.
    fn wait_precheck(&self, ids: &[String], target: LcWaitFor, cx: &App) -> Option<Value> {
        let missing: Vec<&str> = ids.iter().filter(|id| !self.panes.contains_key(*id)).map(String::as_str).collect();
        if !missing.is_empty() {
            return Some(no(format!("No such pane: {}", missing.join(", ")), LcErrorKind::Usage));
        }
        if !matches!(target, LcWaitFor::Exit | LcWaitFor::Any) {
            // A pane a fan-out has just queued `claude` into has no status yet
            // but is about to; refusing it here broke the documented
            // fan-then-wait sequence for anyone quick enough to run the two back
            // to back. Only a pane with neither a status nor an expectation
            // genuinely has no turn coming.
            let agentless: Vec<&str> = ids
                .iter()
                .filter(|id| {
                    !self.store.pane_status.contains_key(*id)
                        && !self.store.expecting_agent.contains(*id)
                        && !self.pane_exited(id, cx)
                })
                .map(String::as_str)
                .collect();
            if !agentless.is_empty() {
                return Some(no(
                    format!(
                        "No agent is running in {}, so there is no turn to wait for. \
                         Use --for exit to wait for the shell to end, or start an agent first.",
                        agentless.join(", ")
                    ),
                    LcErrorKind::Refused,
                ));
            }
        }
        None
    }

    fn expect_reply(&mut self, pane: &str, cx: &mut Context<Self>) {
        let expecting = &mut self.store.expecting_agent;
        cx.default_global::<LcState>().expect.expect_reply(pane, now_ms(), expecting);
    }

    /// Type into a pane for an agent. The typing itself, and the gate in front
    /// of it, are steer()'s (the same path a worker card's send box takes), so
    /// this adds only what is `lc`'s own: the crew check and what `lc wait`
    /// expects.
    fn lc_send(&mut self, caller: &Caller, pane: &str, text: &str, enter: bool, force: bool, cx: &mut Context<Self>) -> Value {
        if !self.panes.contains_key(pane) {
            return no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage);
        }
        let status = self.store.pane_status.get(pane).map(|s| s.status);
        let scope = match self.may_act(caller, pane) {
            Ok(w) => w,
            Err(e) => return no(e, LcErrorKind::Refused),
        };
        // Forcing keystrokes into a crew worker's permission prompt answers it,
        // so it is held to exactly what lc approve is; otherwise --force would
        // be a way round the "Let lead approve worker tools" box. A plain pane
        // keeps --force.
        let target_crew = self.crew_of(Some(pane));
        if status == Some(PaneStatus::WaitingApproval) && force && let Some(tc) = &target_crew {
            if caller.unverified {
                return no("Forcing a send into a permission prompt needs the token the app put in your pane.", LcErrorKind::Refused);
            }
            let from_crew = self.crew_of(caller.from.as_deref());
            let gate = lc_policy::approve_gate(
                caller.from.as_deref(),
                from_crew.as_ref(),
                pane,
                Some(tc),
                self.store.crew_settings(&tc.id),
            );
            if let Err(e) = gate_result(gate) {
                return no(e, LcErrorKind::Refused);
            }
        }
        let action = SteerAction::Send { text: text.to_string(), enter, force };
        let warning = match self.steer(pane, action, Self::steer_via(caller, scope.clone()), cx) {
            Ok(w) => w,
            Err(e) => return no(e, LcErrorKind::Refused),
        };
        let expecting = self.store.expecting_agent.contains(pane);
        if lc_policy::send_expects_reply(enter, status, expecting) {
            self.expect_reply(pane, cx);
        }
        reply_ok(json!({}), join_warnings([warning, scope]))
    }

    /// Answer a worker's permission prompt on the person's behalf. Off unless
    /// they turned it on for this crew, and only ever from the crew's own lead
    /// (see lc_policy::approve_gate). A caller that only claims to be the lead,
    /// with no token to prove it, is refused: this is the one command where a
    /// forged `from` would say yes to something for somebody else.
    fn lc_approve(&mut self, caller: &Caller, pane: &str, answer: &str, cx: &mut Context<Self>) -> Value {
        if !self.panes.contains_key(pane) {
            return no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage);
        }
        if answer != "yes" && answer != "no" {
            return no("lc approve takes yes or no.", LcErrorKind::Usage);
        }
        let from_crew = self.crew_of(caller.from.as_deref());
        let target_crew = self.crew_of(Some(pane));
        let pause = lc_policy::pause_gate(from_crew.as_ref(), target_crew.as_ref(), &self.store.state.crew_settings);
        if let Err(e) = gate_result(pause) {
            return no(e, LcErrorKind::Refused);
        }
        if caller.unverified {
            return no("lc approve needs the token the app put in your pane, and this request came without one.", LcErrorKind::Refused);
        }
        let settings = target_crew.as_ref().and_then(|c| self.store.crew_settings(&c.id));
        let gate = lc_policy::approve_gate(caller.from.as_deref(), from_crew.as_ref(), pane, target_crew.as_ref(), settings);
        if let Err(e) = gate_result(gate) {
            return no(e, LcErrorKind::Refused);
        }
        let action = if answer == "yes" { SteerAction::Approve } else { SteerAction::Deny };
        match self.steer(pane, action, Self::steer_via(caller, None), cx) {
            Ok(_) => reply_ok(json!({}), None),
            Err(e) => no(e, LcErrorKind::Refused),
        }
    }

    fn lc_interrupt(&mut self, caller: &Caller, pane: &str, cx: &mut Context<Self>) -> Value {
        if !self.panes.contains_key(pane) {
            return no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage);
        }
        // The same mistake the send gate refuses: the turn it would stop is this one.
        if caller.from.as_deref() == Some(pane) {
            return no(format!("{pane} is your own pane, interrupting it would stop the turn that asked."), LcErrorKind::Refused);
        }
        let scope = match self.may_act(caller, pane) {
            Ok(w) => w,
            Err(e) => return no(e, LcErrorKind::Refused),
        };
        let idle = self.store.pane_status.get(pane).map(|s| s.status) != Some(PaneStatus::Working);
        if let Err(e) = self.steer(pane, SteerAction::Interrupt, Self::steer_via(caller, scope.clone()), cx) {
            return no(e, LcErrorKind::Refused);
        }
        let note = idle.then(|| format!("{pane} was not mid-turn as far as the app knows; the key was sent anyway."));
        reply_ok(json!({}), join_warnings([note, scope]))
    }

    fn lc_close(&mut self, caller: &Caller, pane: &str, window: &mut Window, cx: &mut Context<Self>) -> Value {
        if !self.panes.contains_key(pane) {
            return no(format!("No such pane: {pane}"), LcErrorKind::Usage);
        }
        let scope = match self.may_act(caller, pane) {
            Ok(w) => w,
            Err(e) => return no(e, LcErrorKind::Refused),
        };
        // Deliberately close_pane, not the flow that offers to remove
        // worktrees: discarding a checkout is a decision for a person looking
        // at it, not something an agent should be able to ask for down a socket.
        self.close_pane(pane, window, cx);
        reply_ok(json!({}), scope)
    }

    fn lc_read(&self, pane: &str, tail: i64, clean: bool) -> Value {
        let session = self.panes.contains_key(pane).then(|| self.bridge.session(pane)).flatten();
        let Some(session) = session else {
            return no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage);
        };
        reply_ok(json!({ "lines": read_lines(&session, tail, clean) }), None)
    }

    /// Make a pane in no crew the lead of a crew with this id: what conduct()
    /// does, but with the id `lc spawn` minted before it awaited anything, so
    /// the squad folder it may have made is named for the crew it lands in.
    fn conduct_as(&mut self, pane_id: &str, crew_id: &str, cx: &mut Context<Self>) -> Option<PaneNodeCrew> {
        let node = self.node_of(pane_id)?;
        if node.crew.is_some() {
            return None;
        }
        let base = node.role.as_ref().map(|r| r.id.clone()).unwrap_or_else(|| "lead".into());
        let crew = PaneNodeCrew {
            id: crew_id.to_string(),
            handle: next_handle(&base, std::iter::empty::<&str>(), true),
            lead: true,
            strip_collapsed: false,
        };
        self.with_node_mut(pane_id, |n| n.crew = Some(crew));
        self.settle_crews(cx);
        self.persist();
        self.crew_of(Some(pane_id))
    }

    fn crew_handles_of(&self, crew_id: &str) -> Vec<String> {
        let nodes = self.all_nodes();
        crew_members(&nodes, crew_id).iter().filter_map(|n| n.crew.as_ref().map(|c| c.handle.clone())).collect()
    }

    /// open_worker, carrying a squad role on the node so the shell is spawned
    /// with it, and without its expectation: whether a turn is coming is
    /// `lc spawn`'s to say.
    #[allow(clippy::too_many_arguments)]
    fn open_lc_worker(
        &mut self,
        near: &str,
        crew_id: &str,
        handle: &str,
        cwd: &str,
        command: String,
        agent_id: &str,
        role: Option<PaneNodeRole>,
        orientation: Option<Orientation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let tab = self.store.tab_of_pane(near)?.clone();
        let here: HashSet<String> = split_tree::pane_ids(&tab.layout).into_iter().collect();
        let nodes = self.all_nodes();
        let members: Vec<&PaneNode> = crew_members(&nodes, crew_id).into_iter().filter(|n| here.contains(&n.id)).collect();
        let workers: Vec<String> =
            members.iter().filter(|n| n.crew.as_ref().is_some_and(|c| !c.lead)).map(|n| n.id.clone()).collect();
        let lead = members
            .iter()
            .find(|n| n.crew.as_ref().is_some_and(|c| c.lead))
            .map(|n| n.id.clone())
            .unwrap_or_else(|| near.to_string());
        let rects: Vec<CrewRect> = pane_nav::pane_rects(&tab.layout)
            .into_iter()
            .map(|r| CrewRect { id: r.id, x: r.x, y: r.y, w: r.w, h: r.h })
            .collect();
        let slot = worker_slot(&rects, &lead, &workers);
        let taken = self.crew_handles_of(crew_id);
        let mut node = PaneNode::new("");
        node.crew = Some(PaneNodeCrew {
            id: crew_id.to_string(),
            handle: next_handle(handle, &taken, false),
            lead: false,
            strip_collapsed: false,
        });
        node.agent = Some(agent_id.to_string());
        node.role = role;
        let id = self.split_with_node(&slot.target, orientation.unwrap_or(slot.orientation), cwd, node, false, window, cx)?;
        if !command.is_empty() {
            self.store.pending_command.insert(id.clone(), command);
        }
        self.settle_crews(cx);
        self.persist();
        Some(id)
    }
}

// ---------- the dispatcher ----------

async fn handle_lc_request(ws: Ws, raw: Map<String, Value>, cx: &mut AsyncWindowContext) -> Value {
    let req = match parse_lc_request(&raw) {
        Ok(r) => r,
        Err(e) => return no(e, LcErrorKind::Usage),
    };
    let Some(resolved) = ui(&ws, cx, |w, _, _| resolve_targets(req, &w.crew_panes())) else { return gone() };
    let req = match resolved {
        Ok(r) => r,
        Err(e) => return no(e, LcErrorKind::Usage),
    };
    let caller = req.caller.clone();
    let answer = match req.cmd {
        LcCmd::Ls { crew } => ls(&ws, &caller, crew, cx).await,
        LcCmd::Read { pane, tail, clean } => ui(&ws, cx, |w, _, _| w.lc_read(&pane, tail, clean)),
        LcCmd::Spawn(s) => spawn(&ws, &caller, s, cx).await,
        LcCmd::Ask { pane, text, timeout_ms } => ask(&ws, &caller, &pane, &text, timeout_ms, cx).await,
        LcCmd::Events { since, timeout_ms } => events(&ws, &caller, since, timeout_ms, cx).await,
        LcCmd::Result { pane } => {
            let exists = ui(&ws, cx, |w, _, _| w.panes.contains_key(&pane));
            match exists {
                None => None,
                Some(false) => Some(no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage)),
                Some(true) => result_of(&ws, &pane, cx).await.map(|(r, w)| reply_ok(json!({ "result": r }), w)),
            }
        }
        LcCmd::Interrupt { pane } => ui(&ws, cx, |w, _, cx| w.lc_interrupt(&caller, &pane, cx)),
        LcCmd::Approve { pane, answer } => ui(&ws, cx, |w, _, cx| w.lc_approve(&caller, &pane, &answer, cx)),
        LcCmd::Send { pane, text, enter, force } => ui(&ws, cx, |w, _, cx| w.lc_send(&caller, &pane, &text, enter, force, cx)),
        LcCmd::Close { pane } => ui(&ws, cx, |w, window, cx| w.lc_close(&caller, &pane, window, cx)),
        LcCmd::Wait { panes, target, timeout_ms } => wait_for(&ws, &panes, target, clamp_timeout(timeout_ms), cx).await,
        LcCmd::Fan { task, count, prompt, plan } => fan(&ws, &caller, task, count, prompt, plan, cx).await,
    };
    answer.unwrap_or_else(gone)
}

/// Every pane, as `lc ls` reports it. `crew` narrows it to the caller's crew,
/// or, for a caller in none, to every pane that is in one.
async fn ls(ws: &Ws, caller: &Caller, crew_only: bool, cx: &mut AsyncWindowContext) -> Option<Value> {
    let (mut rows, cwds, warning) = ui(ws, cx, |w, _, _| {
        let own = w.crew_of(caller.from.as_deref()).map(|c| c.id);
        // The claim is good for starring a row, and for nothing else.
        let me = caller.from.as_deref().or(caller.claimed_from.as_deref());
        let mut rows: Vec<(Value, String)> = Vec::new();
        for tab in &w.store.state.tabs {
            for node in split_tree::pane_nodes(&tab.layout) {
                if !listed(node.crew.as_ref(), own.as_deref(), crew_only) {
                    continue;
                }
                let cwd = node.cwd.clone().unwrap_or_else(|| tab.project_path.clone());
                let row = PaneRow {
                    tab: &tab.name,
                    node,
                    cwd: cwd.clone(),
                    status: w.store.pane_status.get(&node.id),
                    usage: w.store.pane_usage.get(&node.id),
                    branch: None,
                    worktree: false,
                };
                rows.push((pane_json(&row, me), cwd));
            }
        }
        let mut cwds: Vec<String> = rows.iter().map(|(_, c)| c.clone()).filter(|c| !c.is_empty()).collect();
        cwds.sort();
        cwds.dedup();
        let warning = ls_warning(crew_only, own.is_some(), rows.is_empty());
        (rows, cwds, warning)
    })?;
    // The branch badges, read off the UI thread: git can be slow on a big
    // repository or a network drive. One read per folder, all at once.
    let bg = cx.background_executor().clone();
    let reads = cwds.into_iter().map(|c| {
        bg.spawn(async move {
            let info = core_lc::git::git_info(Path::new(&c));
            (c, info.branch, info.repo && info.worktree)
        })
    });
    let git: HashMap<String, (Option<String>, bool)> =
        futures::future::join_all(reads).await.into_iter().map(|(c, b, wt)| (c, (b, wt))).collect();
    for (row, cwd) in &mut rows {
        if let (Some((branch, wt)), Value::Object(o)) = (git.get(cwd.as_str()), row) {
            o.insert("branch".into(), json!(branch));
            o.insert("worktree".into(), json!(wt));
        }
    }
    let panes: Vec<Value> = rows.into_iter().map(|(v, _)| v).collect();
    Some(reply_ok(json!({ "panes": panes }), warning))
}

/// Wait for panes to reach a state.
///
/// `exit` is the shell process itself ending, which is what a pane closing
/// looks like from outside. `any` is whichever comes first of a finished turn,
/// a permission prompt or the shell ending. Panes already in the target state
/// return at once, so a caller that races the app does not wait for a
/// transition that has been and gone. See wait_outcome for what ends it early.
async fn wait_for(ws: &Ws, ids: &[String], target: LcWaitFor, timeout_ms: u64, cx: &mut AsyncWindowContext) -> Option<Value> {
    if let Some(refused) = ui(ws, cx, |w, _, cx| w.wait_precheck(ids, target, cx))? {
        return Some(refused);
    }
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let snaps = ui(ws, cx, |w, _, cx| ids.iter().map(|id| w.wait_snap(id, target, cx)).collect::<Vec<_>>())?;
        if let Some(done) = wait_outcome(target, &snaps) {
            return Some(done);
        }
        let now = Instant::now();
        if now >= deadline {
            let late: Vec<&str> =
                snaps.iter().filter(|s| s.state == WaitState::Pending).map(|s| s.pane.as_str()).collect();
            return Some(no(format!("Timed out after {timeout_ms}ms waiting for {}", late.join(", ")), LcErrorKind::Timeout));
        }
        let left = (deadline - now).as_millis() as u64;
        sleep(cx, left.clamp(1, POLL_MS)).await;
    }
}

/// A pane's last answer: the agent's own final message from its transcript,
/// or failing that its screen, cleaned, with a warning saying which, because
/// the screen is the interface and not necessarily the answer.
async fn result_of(ws: &Ws, pane: &str, cx: &mut AsyncWindowContext) -> Option<(Value, Option<String>)> {
    let (busy, session, lookup) = ui(ws, cx, |w, _, cx| {
        let working = w.store.pane_status.get(pane).map(|s| s.status) == Some(PaneStatus::Working);
        (working, w.bridge.session(pane), cx.try_global::<LcTranscripts>().map(|t| t.0.clone()))
    })?;
    let busy = busy.then(|| format!("{pane} is mid-turn; this is the last answer it gave, not the one it is working on."));
    let text = match lookup {
        Some(find) => {
            let id = pane.to_string();
            cx.background_executor()
                .spawn(async move { find(&id).and_then(|file| core_lc::agent_result::last_assistant_text(&file)) })
                .await
        }
        None => None,
    };
    if let Some(text) = text {
        return Some((json!({ "pane": pane, "text": text, "source": "transcript" }), busy));
    }
    let lines = session.map(|s| lc_policy::clean_lines(&recent_lines(&s, RESULT_SCREEN_LINES))).unwrap_or_default();
    let warning = join_warnings([
        Some(format!(
            "{pane} has no agent transcript to read, so this is its screen, cleaned: \
             what it drew, which is not necessarily its answer."
        )),
        busy,
    ]);
    Some((json!({ "pane": pane, "text": lines.join("\n"), "source": "screen" }), warning))
}

/// Send, wait for the turn to end, return the answer.
///
/// A pane mid-turn is let finish first: typed into now, the question would sit
/// in its queue while the turn it is in ends, and the wait would come back
/// with the answer to whatever it was doing before. One deadline covers the lot.
async fn ask(ws: &Ws, caller: &Caller, pane: &str, text: &str, timeout_ms: f64, cx: &mut AsyncWindowContext) -> Option<Value> {
    let deadline = Instant::now() + Duration::from_millis(clamp_timeout(timeout_ms));
    let left = || deadline.saturating_duration_since(Instant::now()).as_millis().max(1000) as u64;
    let pre = ui(ws, cx, |w, _, _| {
        if !w.panes.contains_key(pane) {
            return Err(no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage));
        }
        // The send gate refuses this too, but only after the wait below, and
        // the turn that wait is for is the one running this command, so it
        // never ends.
        if caller.from.as_deref() == Some(pane) {
            return Err(no(format!("{pane} is your own pane, asking it would wait on the turn that asked."), LcErrorKind::Refused));
        }
        if let Err(e) = w.may_act(caller, pane) {
            return Err(no(e, LcErrorKind::Refused));
        }
        let status = w.store.pane_status.get(pane).map(|s| s.status);
        let expecting = w.store.expecting_agent.contains(pane);
        if status.is_none() && !expecting && !w.ptys.has_session(pane) {
            return Err(no(
                format!(
                    "No agent is running in {pane}, so there is nobody to ask. \
                     Open one with lc spawn and give it the task as its prompt."
                ),
                LcErrorKind::Refused,
            ));
        }
        Ok(status == Some(PaneStatus::Working) || (status.is_none() && expecting))
    })?;
    let mid_turn = match pre {
        Ok(m) => m,
        Err(refused) => return Some(refused),
    };

    // The crew check's warning, if any, comes back with the send below.
    let ids = [pane.to_string()];
    let mut warnings: Vec<Option<String>> = Vec::new();
    if mid_turn {
        let first = wait_for(ws, &ids, LcWaitFor::Idle, left(), cx).await?;
        if !is_ok(&first) {
            return Some(first);
        }
        if let Some(w) = warning_of(&first) {
            return Some(no(format!("Nothing was asked: {w}"), LcErrorKind::Refused));
        }
        warnings.push(Some(format!("{pane} was mid-turn; lc ask waited for that turn to end before asking.")));
    }

    // lc_send runs the same checks again, deliberately: the wait above may have
    // taken minutes, and a permission prompt may have appeared in that time.
    let sent = ui(ws, cx, |w, _, cx| {
        let sent = w.lc_send(caller, pane, text, true, false, cx);
        // Whatever the send decided, this caller is about to wait for a
        // reply, and a message nobody picks up should end that wait in
        // seconds, not at the deadline.
        if is_ok(&sent) && !w.store.expecting_agent.contains(pane) {
            w.expect_reply(pane, cx);
        }
        sent
    })?;
    if !is_ok(&sent) {
        return Some(sent);
    }
    warnings.push(warning_of(&sent));

    let done = wait_for(ws, &ids, LcWaitFor::Idle, left(), cx).await?;
    if !is_ok(&done) {
        return Some(done);
    }
    if let Some(w) = warning_of(&done) {
        return Some(no(format!("No answer came back: {w}"), LcErrorKind::Refused));
    }
    let (result, warning) = result_of(ws, pane, cx).await?;
    warnings.push(warning);
    Some(reply_ok(json!({ "result": result }), join_warnings(warnings)))
}

/// The caller's crew's events: what is there now, or, given `since`, the
/// next ones, held open until something happens. A caller in no crew sees
/// every crew's, and is told so.
async fn events(ws: &Ws, caller: &Caller, since: Option<u64>, timeout_ms: f64, cx: &mut AsyncWindowContext) -> Option<Value> {
    let own = ui(ws, cx, |w, _, _| w.crew_of(caller.from.as_deref()).map(|c| c.id))?;
    let scope = own.is_none().then(|| "This pane is in no orchestra, so events from every crew are listed.".to_string());
    let see = {
        let own = own.clone();
        move |e: &model::crew::CrewEvent| own.as_deref().is_none_or(|o| e.crew == o)
    };
    let backlog = |cx: &mut App, warning: Option<String>| {
        let page = cx.default_global::<CrewEvents>().0.since_where(0, &see);
        let skip = page.events.len().saturating_sub(EVENTS_BACKLOG);
        let events = serde_json::to_value(&page.events[skip..]).unwrap_or(Value::Array(Vec::new()));
        reply_ok(json!({ "events": events, "seq": page.seq }), join_warnings([warning, scope.clone()]))
    };
    let Some(since) = since else {
        return ui(ws, cx, |_, _, cx| backlog(cx, None));
    };
    let (tx, rx) = oneshot::channel();
    let see_held = see.clone();
    let held = ui(ws, cx, |_, _, cx| {
        let log = &mut cx.default_global::<CrewEvents>().0;
        // A seq from before the app last started means nothing to this log;
        // waiting for it to be passed would hold the line until long after it
        // mattered.
        if since > log.latest() {
            return Err(backlog(cx, Some(format!("#{since} is from before the app restarted; this is the stream as it stands."))));
        }
        Ok(log.wait(
            since,
            Box::new(see_held),
            Box::new(move |page| {
                let _ = tx.send(page);
            }),
        ))
    })?;
    let waiter = match held {
        Ok(w) => w,
        Err(now) => return Some(now),
    };
    let page = match waiter {
        None => rx.await.ok()?,
        Some(id) => {
            let timer = Box::pin(cx.background_executor().timer(Duration::from_millis(clamp_timeout(timeout_ms))));
            match futures::future::select(rx, timer).await {
                futures::future::Either::Left((page, _)) => page.ok()?,
                futures::future::Either::Right((_, rx)) => {
                    // Its time ran out: answered with what there is now.
                    ui(ws, cx, |_, _, cx| cx.default_global::<CrewEvents>().0.expire(id))?;
                    rx.await.ok()?
                }
            }
        }
    };
    let dropped = (page.dropped > 0).then(|| {
        format!(
            "{} events after #{since} were dropped before you asked; lc ls --crew shows where everyone stands now.",
            page.dropped
        )
    });
    let events = serde_json::to_value(&page.events).unwrap_or(Value::Array(Vec::new()));
    Some(reply_ok(json!({ "events": events, "seq": page.seq }), join_warnings([dropped, scope])))
}

async fn fan(
    ws: &Ws,
    caller: &Caller,
    task: String,
    count: f64,
    prompt: String,
    plan: bool,
    cx: &mut AsyncWindowContext,
) -> Option<Value> {
    if count.fract() != 0.0 || count < 0.0 || !AGENT_COUNTS.contains(&(count as usize)) {
        let counts: Vec<String> = AGENT_COUNTS.iter().map(usize::to_string).collect();
        return Some(no(format!("count must be one of {}", counts.join(", ")), LcErrorKind::Usage));
    }
    let (tx, rx) = oneshot::channel();
    let started = ui(ws, cx, |w, window, cx| {
        // The caller's own pane decides the repository. Falling back to the
        // focused pane (wherever the human last clicked) meant an agent fanning
        // out while its user looked at another project branched the wrong one.
        let here = caller.from.as_deref().map(|f| w.find_pane(f));
        if let (Some(f), Some(None)) = (caller.from.as_deref(), &here) {
            return Err(no(format!("No such pane: {f}"), LcErrorKind::Usage));
        }
        let cwd = here
            .flatten()
            .or_else(|| w.focused_pane.clone().and_then(|p| w.find_pane(&p)))
            .map(|(_, cwd)| cwd)
            .or_else(|| w.store.state.tabs.first().map(|t| t.project_path.clone()));
        let Some(cwd) = cwd else { return Err(no("No pane to branch from.", LcErrorKind::Refused)) };
        let req = FanOutRequest { task, count: count as usize, prompt, plan };
        run_fan_out(
            cwd,
            req,
            Some(Box::new(move |created, _, _| {
                let _ = tx.send(created);
            })),
            window,
            cx,
        );
        Ok(())
    })?;
    if let Err(refused) = started {
        return Some(refused);
    }
    let Some(created) = rx.await.ok().flatten() else {
        return Some(no("Fan-out failed, see the app for the reason.", LcErrorKind::Refused));
    };
    let created: Vec<Value> = created.into_iter().map(|p| json!({ "pane": p.pane, "branch": p.branch })).collect();
    Some(reply_ok(json!({ "created": created }), None))
}

/// Open a worker beside the caller, in the caller's orchestra.
///
/// Everything that can be refused is checked before anything is made (the
/// agent, the folder, the handle, the role, the limits) so a bad request
/// leaves no branch and no half-made crew behind. Only then is the caller made
/// a lead if it was conducting nothing (said in the warning, never silently),
/// the worktree created, and the pane split off without taking the keyboard.
///
/// The limits are reserved before the first await and handed back if the
/// spawn is refused after it, so spawns arriving together cannot all slip
/// under them.
async fn spawn(ws: &Ws, caller: &Caller, req: SpawnReq, cx: &mut AsyncWindowContext) -> Option<Value> {
    let Some(from) = caller.from.clone() else {
        return Some(no(
            "lc spawn opens the worker beside the pane asking, so it has to know which that is. \
             Run it from a pane in the app.",
            LcErrorKind::Usage,
        ));
    };
    let checked = ui(ws, cx, |w, _, cx| {
        let (Some(caller_node), Some((_, here))) = (w.node_of(&from), w.find_pane(&from)) else {
            return Err(no(format!("No such pane: {from}"), LcErrorKind::Usage));
        };
        let agent_id = req.agent.clone().unwrap_or_else(|| DEFAULT_AGENT.to_string());
        let Some(adapter) = agent(&agent_id) else {
            let known: Vec<&str> = agent_ids().collect();
            return Err(no(format!("Unknown agent \"{agent_id}\". Known: {}.", known.join(", ")), LcErrorKind::Usage));
        };
        if req.prompt.is_some() && starts_nothing(adapter.id) {
            return Err(no(
                format!(
                    "A {} worker starts nothing, so it takes no prompt. Spawn it without one, then `lc send` it a command.",
                    adapter.label.to_lowercase()
                ),
                LcErrorKind::Usage,
            ));
        }
        if let Some(c) = &req.cwd
            && !is_absolute_path(c)
        {
            return Err(no(format!("--cwd takes an absolute path; \"{c}\" would mean a different folder in every pane."), LcErrorKind::Usage));
        }
        if let Some(s) = &req.split
            && !LC_SPLIT.contains(&s.as_str())
        {
            return Err(no(format!("--split takes {}.", LC_SPLIT.join(" or ")), LcErrorKind::Usage));
        }
        let pause = lc_policy::pause_gate(caller_node.crew.as_ref(), None, &w.store.state.crew_settings);
        if let Err(e) = gate_result(pause) {
            return Err(no(e, LcErrorKind::Refused));
        }

        let crew_id = caller_node.crew.as_ref().map(|c| c.id.clone());
        let nodes = w.all_nodes();
        let workers = crew_id
            .as_deref()
            .map(|id| crew_members(&nodes, id).iter().filter(|n| n.crew.as_ref().is_some_and(|c| !c.lead)).count())
            .unwrap_or(0);
        let exists: HashSet<String> = w.panes.keys().cloned().collect();
        let book = &mut cx.default_global::<LcState>().spawns;
        // Minted now rather than by conduct, so a squad folder can be named
        // for it, or borrowed from a spawn of this caller's still on its way.
        let new_crew_id = crew_id.or_else(|| book.borrowed_crew(&from)).unwrap_or_else(|| store::new_id("c"));
        let now = now_ms();
        book.forget_old(now, |p| exists.contains(p));
        let limit = spawn_gate(&book.recent(&from), now, workers + book.in_flight(&new_crew_id));
        if let Err(e) = gate_result(limit) {
            return Err(no(e, LcErrorKind::Refused));
        }
        book.reserve(&from, &new_crew_id, now);
        Ok((caller_node, here, adapter.id, new_crew_id, now))
    })?;
    let (caller_node, here, agent_id, new_crew_id, now) = match checked {
        Ok(c) => c,
        Err(refused) => return Some(refused),
    };
    let res = spawn_reserved(ws, &req, &from, &caller_node, &here, agent_id, &new_crew_id, cx).await;
    let opened = res.as_ref().is_some_and(is_ok);
    ui(ws, cx, |_, _, cx| cx.default_global::<LcState>().spawns.release(&from, &new_crew_id, now, opened));
    res
}

/// An agent whose launch line is empty leaves the pane at its shell.
fn starts_nothing(agent_id: &str) -> bool {
    agent(agent_id).is_some_and(|a| (a.launch)(None, &LaunchOptions { plan: false, windows: cfg!(windows), role_prompt: None }).is_empty())
}

/// The rest of spawn, once the limits are holding a place for it.
#[allow(clippy::too_many_arguments)]
async fn spawn_reserved(
    ws: &Ws,
    req: &SpawnReq,
    from: &str,
    caller: &PaneNode,
    here: &str,
    picked: &'static str,
    new_crew_id: &str,
    cx: &mut AsyncWindowContext,
) -> Option<Value> {
    let mut agent_id = picked;
    // A caller about to become a lead takes its handle first, so the new
    // worker cannot be handed the same one.
    let taken = ui(ws, cx, |w, _, _| match &caller.crew {
        Some(c) => w.crew_handles_of(&c.id),
        None => vec![next_handle(caller.role.as_ref().map_or("lead", |r| r.id.as_str()), std::iter::empty::<&str>(), true)],
    })?;
    let mut handle = match &req.handle {
        Some(h) => {
            if let Some(issue) = handle_error(h, &taken, false) {
                return Some(no(format!("--handle {h}: {issue}"), LcErrorKind::Usage));
            }
            h.clone()
        }
        None => {
            let base = req.role.clone().unwrap_or_else(|| if agent_id == DEFAULT_AGENT { "worker".into() } else { agent_id.to_string() });
            next_handle(&base, &taken, false)
        }
    };

    let mut cwd = req.cwd.clone().unwrap_or_else(|| here.to_string());
    let mut role_node: Option<PaneNodeRole> = None;
    let mut role_text: Option<String> = None;
    // A role the squad starts in plan mode starts in it here too.
    let mut plan = req.plan;
    if let Some(role_id) = &req.role {
        let data_dir = ui(ws, cx, |w, _, _| w.data_dir.clone())?;
        let dir = PathBuf::from(&cwd);
        let roles = cx.background_executor().spawn(async move { core_lc::roles::load_roles(&dir, &data_dir).roles }).await;
        let Some(found) = core_lc::roles::role_by_id(&roles, Some(role_id.as_str())).cloned() else {
            let known: Vec<&str> = roles.iter().map(|r| r.id.as_str()).collect();
            return Some(no(format!("No role \"{role_id}\" in this project. Known: {}.", known.join(", ")), LcErrorKind::Usage));
        };
        if found.is_orchestrator() {
            return Some(no(format!("\"{}\" is the role that conducts; a worker takes one of the others.", found.id), LcErrorKind::Usage));
        }
        // The crew's squad folder when it has one, so every report lands together.
        let squad_dir = match caller.role.as_ref().map(|r| r.squad_dir.clone()) {
            Some(d) => Some(d),
            None => {
                let (dir, task) = (PathBuf::from(&cwd), new_crew_id.to_string());
                cx.background_executor()
                    .spawn(async move { core_lc::git::prepare_squad(&dir, &task).map(|p| p.to_string_lossy().into_owned()) })
                    .await
            }
        };
        let Some(squad_dir) = squad_dir else {
            return Some(no(
                "A role reports into a squad folder beside the repository, and this folder is not in one.",
                LcErrorKind::Refused,
            ));
        };
        role_node = Some(PaneNodeRole { id: found.id.clone(), squad_dir });
        plan = plan || found.plan == Some(true);
        // The role's own agent, from roles.json, when --agent did not name one.
        if req.agent.is_none()
            && let Some(a) = found.agent.as_deref().and_then(agent)
        {
            agent_id = a.id;
            if req.prompt.is_some() && starts_nothing(agent_id) {
                return Some(no(
                    format!("The \"{}\" role is played by a {}, which takes no prompt.", found.id, a.label.to_lowercase()),
                    LcErrorKind::Usage,
                ));
            }
        }
        // An agent with no wrapper is told its role in its first message.
        if agent(agent_id).is_some_and(|a| a.role_prompt_via == RolePromptVia::FirstMessage) {
            role_text = Some(core_lc::roles::role_prompt(&found));
        }
    }

    let mut branch: Option<String> = None;
    if req.worktree || req.branch.is_some() {
        // A --branch is tried as given. Without one the name is made up here,
        // and stepped past one a closed worker or another orchestra left behind.
        let names: Vec<String> = match &req.branch {
            Some(b) => vec![b.clone()],
            None => (1..=SPAWN_BRANCH_TRIES).map(|i| spawn_branch(&handle, new_crew_id, i)).collect(),
        };
        let mut problems: Vec<String> = Vec::new();
        for name in &names {
            let (dir, list) = (PathBuf::from(&cwd), vec![name.clone()]);
            let made = cx.background_executor().spawn(async move { create_worktrees_serially(&dir, &list) }).await;
            match made {
                Ok(paths) if !paths.is_empty() => {
                    branch = Some(name.clone());
                    cwd = paths[0].to_string_lossy().into_owned();
                    break;
                }
                Ok(_) => {}
                Err(message) => problems.push(message),
            }
        }
        if branch.is_none() {
            let last = problems.pop().unwrap_or_else(|| format!("Could not create {}.", names[0]));
            return Some(no(format!("{last} Name another with --branch."), LcErrorKind::Refused));
        }
    }

    ui(ws, cx, |w, window, cx| {
        // Everything above awaited: the caller may have been closed, or have
        // joined or left a crew, in the meantime.
        let Some(current) = w.node_of(from) else {
            return no(format!("{from} was closed before the worker could be opened."), LcErrorKind::Refused);
        };
        let mut warning: Option<String> = None;
        let crew = match current.crew {
            Some(c) => {
                if !c.lead {
                    warning = Some(format!(
                        "{from} is a worker, not its orchestra's lead; the new pane joins the crew under that lead."
                    ));
                }
                c
            }
            None => {
                let Some(c) = w.conduct_as(from, new_crew_id, cx) else {
                    return no(format!("Could not make {from} a lead."), LcErrorKind::Refused);
                };
                warning = Some(format!(
                    "{from} was conducting no orchestra, so it now leads one ({}, as @{}). \
                     \"Stop Conducting\" in its pane menu undoes that.",
                    c.id, c.handle
                ));
                c
            }
        };
        handle = next_handle(&handle, w.crew_handles_of(&crew.id), false);

        let opts = LaunchOptions { plan, windows: cfg!(windows), role_prompt: role_text.as_deref() };
        let command = agent(agent_id).map(|a| (a.launch)(req.prompt.as_deref(), &opts)).unwrap_or_default();
        let orientation = req.split.as_deref().map(|s| if s == "down" { Orientation::Column } else { Orientation::Row });
        let has_command = !command.is_empty();
        let Some(pane) =
            w.open_lc_worker(from, &crew.id, &handle, &cwd, command, agent_id, role_node.clone(), orientation, window, cx)
        else {
            return no(format!("Could not open a pane beside {from}."), LcErrorKind::Refused);
        };
        // The handle open_lc_worker settled on, in case the crew changed under it.
        let handle = w.crew_of(Some(&pane)).map(|c| c.handle).unwrap_or(handle.clone());
        // A turn is coming only when there is a prompt to take one: the task,
        // or a role told in the first message. An agent started empty waits to
        // be told, and `lc wait` on it should say so rather than hang.
        if req.prompt.is_some() || (role_text.is_some() && has_command) {
            w.store.expecting_agent.insert(pane.clone());
        }
        let extra = EventExtra {
            by: Some(w.caller_label(Some(from))),
            detail: req.prompt.as_deref().filter(|p| !p.is_empty()).map(|p| first_words(p, FIRST_WORDS_MAX)),
            state: None,
        };
        w.crew_event(&pane, CrewEventKind::Spawned, extra, cx);
        let mut spawned = json!({ "pane": pane, "handle": handle, "crew": crew.id, "cwd": cwd, "agent": agent_id });
        if let (Some(b), Value::Object(o)) = (&branch, &mut spawned) {
            o.insert("branch".into(), json!(b));
        }
        reply_ok(json!({ "spawned": spawned }), warning)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::types::{CrewSettings, PaneNodeRole};

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn st(pane: &str, s: PaneStatus, at: u64) -> StatusUpdate {
        StatusUpdate { pane_id: pane.into(), status: s, last_tool: None, last_activity: at, source: None }
    }

    fn crew(id: &str, handle: &str, lead: bool) -> PaneNodeCrew {
        PaneNodeCrew { id: id.into(), handle: handle.into(), lead, strip_collapsed: false }
    }

    fn cp(pane: &str, c: Option<PaneNodeCrew>, role: Option<&str>) -> CrewPane {
        CrewPane { pane: pane.into(), crew: c, role: role.map(str::to_string) }
    }

    // ---- replies ----

    #[test]
    fn replies_carry_the_warning_only_when_there_is_one() {
        assert_eq!(reply_ok(json!({}), None), json!({"ok":true,"protocol":3}));
        let v = reply_ok(json!({"lines":["a"]}), Some("careful".into()));
        assert_eq!(v, json!({"ok":true,"protocol":3,"lines":["a"],"warning":"careful"}));
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["ok", "protocol", "lines", "warning"]);
    }

    #[test]
    fn warnings_join_and_never_come_back_empty() {
        assert_eq!(join_warnings([None, None]), None);
        assert_eq!(join_warnings([Some(String::new())]), None);
        assert_eq!(join_warnings([Some("a.".into()), None, Some("b.".into())]).as_deref(), Some("a. b."));
    }

    #[test]
    fn timeouts_are_kept_between_a_second_and_fifteen_minutes() {
        assert_eq!(clamp_timeout(5.0), 1000);
        assert_eq!(clamp_timeout(-3.0), 1000);
        assert_eq!(clamp_timeout(f64::NAN), 1000);
        assert_eq!(clamp_timeout(60_000.0), 60_000);
        assert_eq!(clamp_timeout(1e12), LONGEST_WAIT_MS);
    }

    #[test]
    fn only_absolute_paths_mean_the_same_folder_from_every_pane() {
        for p in ["/repo", "\\\\server\\share", "C:\\repo", "c:/repo"] {
            assert!(is_absolute_path(p), "{p}");
        }
        for p in ["repo", "./repo", "C:repo", "", "~/repo", "1:/x"] {
            assert!(!is_absolute_path(p), "{p}");
        }
    }

    // ---- parsing ----

    #[test]
    fn reads_what_the_client_sends_and_the_caller_beside_it() {
        let r = parse_lc_request(&map(json!({"cmd":"send","pane":"p_a","text":"hi","enter":false,"force":true,"from":"p_me"}))).unwrap();
        assert_eq!(r.caller, Caller { from: Some("p_me".into()), claimed_from: None, unverified: false });
        assert_eq!(r.cmd, LcCmd::Send { pane: "p_a".into(), text: "hi".into(), enter: false, force: true });
        let r = parse_lc_request(&map(json!({"cmd":"ls","claimedFrom":"p_x","unverified":true}))).unwrap();
        assert_eq!(r.caller, Caller { from: None, claimed_from: Some("p_x".into()), unverified: true });
        assert_eq!(r.cmd, LcCmd::Ls { crew: false });
        let r = parse_lc_request(&map(json!({"cmd":"wait","panes":["p_a","@dev"],"for":"any","timeoutMs":5000}))).unwrap();
        assert_eq!(r.cmd, LcCmd::Wait { panes: vec!["p_a".into(), "@dev".into()], target: LcWaitFor::Any, timeout_ms: 5000.0 });
        let r = parse_lc_request(&map(json!({"cmd":"spawn","plan":false,"prompt":null,"worktree":true}))).unwrap();
        assert_eq!(r.cmd, LcCmd::Spawn(SpawnReq { worktree: true, ..Default::default() }));
        let r = parse_lc_request(&map(json!({"cmd":"events","since":12,"timeoutMs":1000}))).unwrap();
        assert_eq!(r.cmd, LcCmd::Events { since: Some(12), timeout_ms: 1000.0 });
    }

    #[test]
    fn a_request_missing_what_it_cannot_do_without_is_a_usage_error() {
        assert!(parse_lc_request(&map(json!({"cmd":"read"}))).unwrap_err().contains("needs a pane"));
        assert!(parse_lc_request(&map(json!({"cmd":"send","pane":"p_a"}))).unwrap_err().contains("text"));
        assert!(parse_lc_request(&map(json!({"cmd":"wait","panes":["p_a"],"for":"lunch"}))).unwrap_err().starts_with("--for takes"));
        let r = parse_lc_request(&map(json!({"cmd":"read","pane":"p_a"}))).unwrap();
        assert_eq!(r.cmd, LcCmd::Read { pane: "p_a".into(), tail: 50, clean: false });
    }

    // ---- target resolution ----

    fn window() -> Vec<CrewPane> {
        vec![
            cp("p_lead", Some(crew("c_a", "lead", true)), None),
            cp("p_dev", Some(crew("c_a", "dev", false)), Some("developer")),
            cp("p_rev", Some(crew("c_a", "rev", false)), None),
            cp("p_plain", None, None),
        ]
    }

    fn req(cmd: LcCmd, from: Option<&str>) -> LcRequest {
        LcRequest { caller: Caller { from: from.map(str::to_string), ..Default::default() }, cmd }
    }

    #[test]
    fn names_become_pane_ids_and_ids_pass_through() {
        let r = resolve_targets(req(LcCmd::Send { pane: "@dev".into(), text: "x".into(), enter: true, force: false }, Some("p_lead")), &window()).unwrap();
        assert_eq!(r.cmd, LcCmd::Send { pane: "p_dev".into(), text: "x".into(), enter: true, force: false });
        let r = resolve_targets(req(LcCmd::Read { pane: "p_plain".into(), tail: 5, clean: false }, None), &window()).unwrap();
        assert_eq!(r.cmd, LcCmd::Read { pane: "p_plain".into(), tail: 5, clean: false });
        // A role answers when no handle does.
        let r = resolve_targets(req(LcCmd::Result { pane: "@developer".into() }, Some("p_lead")), &window()).unwrap();
        assert_eq!(r.cmd, LcCmd::Result { pane: "p_dev".into() });
    }

    #[test]
    fn one_pane_commands_refuse_a_name_meaning_several() {
        let e = resolve_targets(req(LcCmd::Close { pane: "@*".into() }, Some("p_lead")), &window()).unwrap_err();
        assert_eq!(e, "@* means 2 panes (p_dev, p_rev); close takes one. Name it by handle or pane id.");
    }

    #[test]
    fn wait_takes_every_pane_a_name_means_once_each() {
        let w = LcCmd::Wait { panes: vec!["@*".into(), "p_dev".into()], target: LcWaitFor::Idle, timeout_ms: 1.0 };
        let r = resolve_targets(req(w, Some("p_lead")), &window()).unwrap();
        assert_eq!(r.cmd, LcCmd::Wait { panes: vec!["p_dev".into(), "p_rev".into()], target: LcWaitFor::Idle, timeout_ms: 1.0 });
        let w = LcCmd::Wait { panes: vec!["@nobody".into()], target: LcWaitFor::Idle, timeout_ms: 1.0 };
        assert!(resolve_targets(req(w, Some("p_lead")), &window()).unwrap_err().starts_with("Nobody answers to @nobody"));
    }

    #[test]
    fn ls_and_spawn_have_nothing_to_resolve() {
        let r = resolve_targets(req(LcCmd::Ls { crew: true }, None), &window()).unwrap();
        assert_eq!(r.cmd, LcCmd::Ls { crew: true });
    }

    // ---- describe ----

    #[test]
    fn a_plain_pane_is_described_exactly_as_v1_0_3_did() {
        let node = PaneNode::new("p_a");
        let row = PaneRow { tab: "t", node: &node, cwd: "/repo".into(), status: None, usage: None, branch: Some("main".into()), worktree: false };
        let v = pane_json(&row, Some("p_a"));
        assert_eq!(
            v,
            json!({"pane":"p_a","tab":"t","status":"idle","tool":null,"contextTokens":0,"contextWindow":200000,"cwd":"/repo","branch":"main","worktree":false,"role":null,"self":true})
        );
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["pane", "tab", "status", "tool", "contextTokens", "contextWindow", "cwd", "branch", "worktree", "role", "self"]);
    }

    #[test]
    fn crew_agent_and_estimate_fields_appear_only_where_they_apply() {
        let mut node = PaneNode::new("p_l");
        node.crew = Some(crew("c_x", "orchestrator", true));
        node.agent = Some("codex".into());
        node.role = Some(PaneNodeRole { id: "orchestrator".into(), squad_dir: "/sq".into() });
        let mut s = st("p_l", PaneStatus::Working, 1);
        s.last_tool = Some("Bash".into());
        s.source = Some(StatusSource::Heuristic);
        let row = PaneRow { tab: "t", node: &node, cwd: "/r".into(), status: Some(&s), usage: None, branch: None, worktree: true };
        let v = pane_json(&row, Some("p_other"));
        assert_eq!(v["status"], "working");
        assert_eq!(v["tool"], "Bash");
        assert_eq!(v["role"], "orchestrator");
        assert_eq!(v["self"], false);
        assert_eq!((v["crew"].clone(), v["handle"].clone(), v["lead"].clone()), (json!("c_x"), json!("orchestrator"), json!(true)));
        assert_eq!((v["agent"].clone(), v["statusSource"].clone()), (json!("codex"), json!("heuristic")));
        // A worker carries no `lead` at all, not lead:false.
        node.crew = Some(crew("c_x", "dev", false));
        let row = PaneRow { tab: "t", node: &node, cwd: "/r".into(), status: None, usage: None, branch: None, worktree: false };
        assert!(pane_json(&row, None).get("lead").is_none());
    }

    #[test]
    fn the_crew_listing_is_the_callers_crew_or_every_crew() {
        let a = crew("c_a", "dev", false);
        assert!(listed(None, None, false));
        assert!(!listed(None, Some("c_a"), true));
        assert!(listed(Some(&a), Some("c_a"), true));
        assert!(!listed(Some(&a), Some("c_b"), true));
        assert!(listed(Some(&a), None, true));
        assert_eq!(ls_warning(false, false, true), None);
        assert_eq!(ls_warning(true, true, false), None);
        assert_eq!(ls_warning(true, false, true).as_deref(), Some("No pane in this window is in an orchestra."));
        assert_eq!(ls_warning(true, false, false).as_deref(), Some("This pane is in no orchestra, so every crew is listed."));
    }

    #[test]
    fn screen_lines_lose_trailing_blanks_and_the_empty_rows_above() {
        let raw = vec!["".into(), "   ".into(), "$ ls   ".into(), "".into(), "a b".into()];
        assert_eq!(tidy_lines(raw), vec!["$ ls", "", "a b"]);
        assert!(tidy_lines(vec!["  ".into()]).is_empty());
    }

    #[test]
    fn read_takes_the_last_lines_of_a_real_screen() {
        let s = TermSession::new(20, 5, Arc::new(|_: &[u8]| {}), Arc::new(|| {}));
        s.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\r\nseven");
        assert_eq!(read_lines(&s, 3, false), vec!["five", "six", "seven"]);
        // Scrollback counts: more than a screen's worth comes back.
        assert_eq!(read_lines(&s, 50, false).first().map(String::as_str), Some("one"));
        assert_eq!(read_lines(&s, 0, false), vec!["seven"]);
    }

    // ---- wait ----

    fn snap(pane: &str, state: WaitState, word: &str) -> WaitSnap {
        WaitSnap { pane: pane.into(), state, word: word.into() }
    }

    #[test]
    fn settled_words_say_where_each_pane_ended_up() {
        assert_eq!(settled_word(WaitState::Reached, false, Some(PaneStatus::WaitingInput)), "waiting");
        assert_eq!(settled_word(WaitState::Reached, false, None), "idle");
        assert_eq!(settled_word(WaitState::Reached, true, Some(PaneStatus::Working)), "exited");
        assert_eq!(settled_word(WaitState::NoAgent, false, None), "no-agent");
        assert_eq!(settled_word(WaitState::Gone, false, None), "gone");
    }

    #[test]
    fn a_wait_holds_while_anything_is_pending() {
        assert_eq!(wait_outcome(LcWaitFor::Idle, &[snap("p_a", WaitState::Reached, "idle"), snap("p_b", WaitState::Pending, "pending")]), None);
    }

    #[test]
    fn a_wait_comes_back_with_every_pane_and_why_some_stopped_early() {
        let done = wait_outcome(LcWaitFor::Idle, &[snap("p_a", WaitState::Reached, "waiting")]).unwrap();
        assert_eq!(done, json!({"ok":true,"protocol":3,"done":[{"pane":"p_a","state":"waiting"}]}));
        let early = wait_outcome(
            LcWaitFor::Idle,
            &[snap("p_a", WaitState::Reached, "idle"), snap("p_b", WaitState::Gone, "gone"), snap("p_c", WaitState::NoAgent, "no-agent")],
        )
        .unwrap();
        assert_eq!(
            early["warning"],
            "Stopped before reaching idle: p_b was closed; p_c has no agent to take a turn (nothing picked up what was sent)."
        );
        assert_eq!(early["done"][2], json!({"pane":"p_c","state":"no-agent"}));
    }

    #[test]
    fn a_closed_pane_is_the_answer_to_exit_not_an_early_stop() {
        let v = wait_outcome(LcWaitFor::Exit, &[snap("p_a", WaitState::Gone, "gone")]).unwrap();
        assert!(v.get("warning").is_none());
        let v = wait_outcome(LcWaitFor::Exit, &[snap("p_a", WaitState::Exited, "exited")]).unwrap();
        assert_eq!(v["warning"], "Stopped before reaching exit: p_a exited.");
    }

    // ---- expectations ----

    #[test]
    fn a_send_expects_a_report_and_lapses_to_unanswered_without_one() {
        let mut e = Expectations::default();
        let mut expecting = HashSet::new();
        let old = st("p_a", PaneStatus::WaitingInput, 1);
        e.expect_reply("p_a", 1000, &mut expecting);
        assert!(expecting.contains("p_a"));
        // Not yet.
        assert!(e.tick(1000 + SEND_EXPECT_MS - 1, |_| true, &mut expecting, |_| Some(old.clone())).is_empty());
        assert!(!e.is_unanswered("p_a", Some(&old)));
        // Time is up, and nothing has reported since.
        assert_eq!(e.tick(1000 + SEND_EXPECT_MS, |_| true, &mut expecting, |_| Some(old.clone())), vec!["p_a".to_string()]);
        assert!(!expecting.contains("p_a"));
        assert!(e.is_unanswered("p_a", Some(&old)), "the stale waiting is exactly what an unanswered pane shows");
        // Any fresh report at all ends it, even the same status.
        let fresh = st("p_a", PaneStatus::WaitingInput, 2);
        assert!(!e.is_unanswered("p_a", Some(&fresh)));
    }

    #[test]
    fn a_report_before_the_lapse_means_nothing_lapses() {
        let mut e = Expectations::default();
        let mut expecting = HashSet::new();
        e.expect_reply("p_a", 0, &mut expecting);
        // The pane reported: Store::note_status cleared the expectation.
        expecting.remove("p_a");
        assert!(e.tick(SEND_EXPECT_MS, |_| true, &mut expecting, |_| None).is_empty());
        assert!(!e.is_unanswered("p_a", None));
    }

    #[test]
    fn an_expectation_somebody_else_set_is_left_alone() {
        let mut e = Expectations::default();
        let mut expecting: HashSet<String> = ["p_a".to_string()].into();
        e.expect_reply("p_a", 0, &mut expecting);
        // A launch still starting is not cut short by the send's lapse.
        assert!(e.tick(SEND_EXPECT_MS * 5, |_| true, &mut expecting, |_| None).is_empty());
        assert!(expecting.contains("p_a"));
    }

    #[test]
    fn a_second_send_restarts_the_clock_and_clears_unanswered() {
        let mut e = Expectations::default();
        let mut expecting = HashSet::new();
        e.expect_reply("p_a", 0, &mut expecting);
        e.tick(SEND_EXPECT_MS, |_| true, &mut expecting, |_| None);
        assert!(e.is_unanswered("p_a", None));
        e.expect_reply("p_a", 20_000, &mut expecting);
        assert!(!e.is_unanswered("p_a", None));
        assert!(e.tick(20_000 + SEND_EXPECT_MS - 1, |_| true, &mut expecting, |_| None).is_empty());
        assert_eq!(e.tick(20_000 + SEND_EXPECT_MS, |_| true, &mut expecting, |_| None).len(), 1);
    }

    #[test]
    fn a_closed_pane_takes_its_bookkeeping_with_it() {
        let mut e = Expectations::default();
        let mut expecting = HashSet::new();
        e.expect_reply("p_a", 0, &mut expecting);
        e.tick(SEND_EXPECT_MS, |_| true, &mut expecting, |_| None);
        e.tick(SEND_EXPECT_MS + 1, |_| false, &mut expecting, |_| None);
        assert!(!e.is_unanswered("p_a", None));
    }

    // ---- spawn limits ----

    #[test]
    fn spawns_in_flight_count_against_the_crew_and_share_its_id() {
        let mut b = SpawnBook::default();
        assert_eq!(b.borrowed_crew("p_l"), None);
        b.reserve("p_l", "c_new", 100);
        b.reserve("p_l", "c_new", 110);
        assert_eq!(b.borrowed_crew("p_l").as_deref(), Some("c_new"));
        assert_eq!(b.in_flight("c_new"), 2);
        assert_eq!(b.recent("p_l"), vec![100, 110]);
        // One opened, one refused: the refused one's history goes back.
        b.release("p_l", "c_new", 100, true);
        b.release("p_l", "c_new", 110, false);
        assert_eq!(b.in_flight("c_new"), 0);
        assert_eq!(b.borrowed_crew("p_l"), None);
        assert_eq!(b.recent("p_l"), vec![100]);
    }

    #[test]
    fn old_spawns_and_closed_callers_are_forgotten() {
        let mut b = SpawnBook::default();
        b.reserve("p_a", "c", 0);
        b.reserve("p_b", "c", SPAWN_WINDOW_MS);
        b.forget_old(SPAWN_WINDOW_MS + 1, |p| p != "p_b");
        assert!(b.recent("p_a").is_empty(), "outside the window");
        assert!(b.recent("p_b").is_empty(), "its pane is gone");
        // The gate reads what is left.
        b.reserve("p_c", "c", 5);
        assert!(spawn_gate(&b.recent("p_c"), 6, 0).allowed());
    }

    #[test]
    fn a_strict_crew_and_a_paused_one_are_read_from_settings() {
        // The gates themselves are model's; this only checks the settings
        // shape the handlers hand them.
        let mut settings = std::collections::BTreeMap::new();
        settings.insert("c_a".to_string(), CrewSettings { paused: Some(true), ..Default::default() });
        let c = crew("c_a", "dev", false);
        assert!(!lc_policy::pause_gate(None, Some(&c), &settings).allowed());
        assert!(lc_policy::pause_gate(None, None, &settings).allowed());
    }
}
