//! Answering `lc` (was src/renderer/src/lcHandlers.ts, plus the typing half
//! of steer.ts).
//!
//! core_lc::lc_server owns the socket; every actual answer is here, because
//! this is the side that knows what a pane is doing. Nothing in this file
//! computes anything new: the status, the token counts, the branches and the
//! scrollback are all already on screen, and this hands the same values out in
//! text. What is allowed is decided in model::lc_policy, so the rules can be
//! read and tested on their own. The typing itself is `Workspace::steer`.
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

use core_lc::lc::{LcErrorKind, fail, ok as lc_ok};
use core_lc::lc_server::LcHandler;
use core_lc::pty::now_ms;
use core_lc::types::{PaneStatus, StatusSource, StatusUpdate};
use core_lc::usage::UsageUpdate;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{App, AsyncWindowContext, Context, Global, WeakEntity, Window};
use model::lc_policy::{self, LcWaitFor, SEND_EXPECT_MS, SendGateInput, WaitState, WaitView};
use model::split_tree;
use model::types::PaneNode;
use serde_json::{Map, Value, json};
use term::TermSession;

use crate::usage_badge::context_window_for;
use crate::workspace::Workspace;

/// Lines of screen a result falls back to, before cleaning.
pub const RESULT_SCREEN_LINES: usize = 120;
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

/// What `lc` remembers between requests: the send expectations. A global
/// because the workspace has no field for it.
#[derive(Default)]
struct LcState {
    expect: Expectations,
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

/// A request, read. Timeouts are as asked; the handlers clamp them.
#[derive(Clone, Debug, PartialEq)]
pub enum LcCmd {
    Ls,
    Read { pane: String, tail: i64, clean: bool },
    Send { pane: String, text: String, enter: bool, force: bool },
    Close { pane: String },
    Wait { panes: Vec<String>, target: LcWaitFor, timeout_ms: f64 },
    Ask { pane: String, text: String, timeout_ms: f64 },
    Result { pane: String },
    Interrupt { pane: String },
}

impl LcCmd {
    pub fn name(&self) -> &'static str {
        match self {
            LcCmd::Ls => "ls",
            LcCmd::Read { .. } => "read",
            LcCmd::Send { .. } => "send",
            LcCmd::Close { .. } => "close",
            LcCmd::Wait { .. } => "wait",
            LcCmd::Ask { .. } => "ask",
            LcCmd::Result { .. } => "result",
            LcCmd::Interrupt { .. } => "interrupt",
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
        "ls" => LcCmd::Ls,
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
        "ask" => LcCmd::Ask { pane: pane()?, text: text()?, timeout_ms: num_of(m, "timeoutMs", LONGEST_WAIT_MS as f64) },
        "result" => LcCmd::Result { pane: pane()? },
        "interrupt" => LcCmd::Interrupt { pane: pane()? },
        other => return Err(format!("Unknown command \"{other}\".")),
    };
    Ok(LcRequest { caller, cmd })
}

// ---------- `lc ls` ----------

/// The word `lc` uses for a status, on the wire and in `lc ls`.
pub fn status_word(status: PaneStatus) -> &'static str {
    match status {
        PaneStatus::Working => "working",
        PaneStatus::WaitingInput => "waiting",
        PaneStatus::WaitingApproval => "approval",
        PaneStatus::Idle => "idle",
    }
}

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

/// A pane's row, field for field what v1.0.3 answered for a plain pane, less
/// the `role` the removed squads filled in. `agent` and `statusSource` only on
/// a pane that has them, so an ordinary window grows no keys it does not use.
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
    o.insert("self".into(), json!(me == Some(r.node.id.as_str())));
    if let Some(a) = &r.node.agent {
        o.insert("agent".into(), json!(a));
    }
    if r.status.and_then(|s| s.source) == Some(StatusSource::Heuristic) {
        o.insert("statusSource".into(), json!("heuristic"));
    }
    Value::Object(o)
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
/// A send sets an expectation (an agent is about to report) so `lc wait --for
/// idle` cannot return on the `waiting` left over from the turn before. A
/// message to an agent that is already there should be picked up within
/// seconds, and if it is not, there is most likely nothing there to pick it
/// up. Then the expectation lapses and the pane lands in `unanswered`,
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

// ---------- the workspace side ----------

type Ws = WeakEntity<Workspace>;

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

    fn pane_exited(&self, id: &str, cx: &App) -> bool {
        self.panes.get(id).is_some_and(|p| p.read(cx).is_exited())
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
            // A pane `lc send` has just typed into may have no status yet but
            // be about to; only a pane with neither a status nor an
            // expectation genuinely has no turn coming.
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
    /// of it, are steer()'s, so this adds only what is `lc`'s own: what `lc
    /// wait` expects.
    fn lc_send(&mut self, caller: &Caller, pane: &str, text: &str, enter: bool, force: bool, cx: &mut Context<Self>) -> Value {
        if !self.panes.contains_key(pane) {
            return no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage);
        }
        let status = self.store.pane_status.get(pane).map(|s| s.status);
        let action = SteerAction::Send { text: text.to_string(), enter, force };
        let warning = match self.steer(pane, action, caller.from.as_deref(), cx) {
            Ok(w) => w,
            Err(e) => return no(e, LcErrorKind::Refused),
        };
        let expecting = self.store.expecting_agent.contains(pane);
        if lc_policy::send_expects_reply(enter, status, expecting) {
            self.expect_reply(pane, cx);
        }
        reply_ok(json!({}), warning)
    }

    fn lc_interrupt(&mut self, caller: &Caller, pane: &str, cx: &mut Context<Self>) -> Value {
        if !self.panes.contains_key(pane) {
            return no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage);
        }
        // The same mistake the send gate refuses: the turn it would stop is this one.
        if caller.from.as_deref() == Some(pane) {
            return no(format!("{pane} is your own pane, interrupting it would stop the turn that asked."), LcErrorKind::Refused);
        }
        let idle = self.store.pane_status.get(pane).map(|s| s.status) != Some(PaneStatus::Working);
        if let Err(e) = self.steer(pane, SteerAction::Interrupt, caller.from.as_deref(), cx) {
            return no(e, LcErrorKind::Refused);
        }
        let note = idle.then(|| format!("{pane} was not mid-turn as far as the app knows; the key was sent anyway."));
        reply_ok(json!({}), note)
    }

    fn lc_close(&mut self, pane: &str, window: &mut Window, cx: &mut Context<Self>) -> Value {
        if !self.panes.contains_key(pane) {
            return no(format!("No such pane: {pane}"), LcErrorKind::Usage);
        }
        // Deliberately close_pane, not the flow that offers to remove
        // worktrees: discarding a checkout is a decision for a person looking
        // at it, not something an agent should be able to ask for down a socket.
        self.close_pane(pane, window, cx);
        reply_ok(json!({}), None)
    }

    fn lc_read(&self, pane: &str, tail: i64, clean: bool) -> Value {
        let session = self.panes.contains_key(pane).then(|| self.bridge.session(pane)).flatten();
        let Some(session) = session else {
            return no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage);
        };
        reply_ok(json!({ "lines": read_lines(&session, tail, clean) }), None)
    }

}

// ---------- steering ----------

/// What `lc` asks to do to a pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteerAction {
    Send { text: String, enter: bool, force: bool },
    Interrupt,
}

impl Workspace {
    /// Steering a pane from outside it, for `lc`. What is allowed is decided in
    /// lc_policy; this only acts on it. `from` is the calling pane, which the
    /// self-send rule needs.
    ///
    /// Ok carries the gate's warning, if it had one.
    pub fn steer(&mut self, pane_id: &str, action: SteerAction, from: Option<&str>, cx: &mut Context<Self>) -> Result<Option<String>, String> {
        let Some(pane) = self.panes.get(pane_id).cloned() else {
            return Err(format!("No such pane: {pane_id}. Try: lc ls"));
        };
        if pane.read(cx).is_exited() {
            return Err(format!("{pane_id} has exited; there is nothing to type into."));
        }
        let status = self.store.pane_status.get(pane_id).cloned();
        let warning = match action {
            SteerAction::Send { text, enter, force } => {
                let gate = lc_policy::send_gate(&SendGateInput {
                    target: pane_id,
                    from,
                    status: status.as_ref().map(|s| s.status),
                    force,
                    source: status.as_ref().and_then(|s| s.source),
                    text: Some(&text),
                    by_agent: true,
                });
                if let Some(e) = gate.error() {
                    return Err(e.to_string());
                }
                // Exactly the path a keystroke takes. The terminal cannot tell
                // the difference, which is the point, and why a pane `lc`
                // drove is marked.
                self.type_into(pane_id, &text, enter, cx);
                gate.warning().map(str::to_string)
            }
            SteerAction::Interrupt => {
                let agent_id = self.node_of(pane_id).and_then(|n| n.agent);
                self.ptys.write(pane_id, lc_policy::interrupt_keystroke(agent_id.as_deref()).as_bytes());
                None
            }
        };
        pane.update(cx, |p, cx| p.mark_driven(cx));
        cx.notify();
        Ok(warning)
    }

    /// Writes made in order, each after its own delay, stopping if the pane goes.
    fn type_into(&mut self, pane_id: &str, text: &str, enter: bool, cx: &mut Context<Self>) {
        let bracketed = self.bridge.session(pane_id).is_some_and(|s| s.modes().bracketed_paste);
        let keys = lc_policy::send_keystrokes(text, enter, bracketed);
        let id = pane_id.to_string();
        let task = cx.spawn(async move |this, cx| {
            for k in keys {
                if k.delay_ms > 0 {
                    cx.background_executor().timer(Duration::from_millis(k.delay_ms)).await;
                }
                let alive = this
                    .update(cx, |w, _| {
                        if !w.panes.contains_key(&id) {
                            return false;
                        }
                        w.ptys.write(&id, k.data.as_bytes());
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        });
        task.detach();
    }
}

// ---------- the dispatcher ----------

async fn handle_lc_request(ws: Ws, raw: Map<String, Value>, cx: &mut AsyncWindowContext) -> Value {
    let req = match parse_lc_request(&raw) {
        Ok(r) => r,
        Err(e) => return no(e, LcErrorKind::Usage),
    };
    let caller = req.caller.clone();
    let answer = match req.cmd {
        LcCmd::Ls => ls(&ws, &caller, cx).await,
        LcCmd::Read { pane, tail, clean } => ui(&ws, cx, |w, _, _| w.lc_read(&pane, tail, clean)),
        LcCmd::Ask { pane, text, timeout_ms } => ask(&ws, &caller, &pane, &text, timeout_ms, cx).await,
        LcCmd::Result { pane } => {
            let exists = ui(&ws, cx, |w, _, _| w.panes.contains_key(&pane));
            match exists {
                None => None,
                Some(false) => Some(no(format!("No such pane: {pane}. Try: lc ls"), LcErrorKind::Usage)),
                Some(true) => result_of(&ws, &pane, cx).await.map(|(r, w)| reply_ok(json!({ "result": r }), w)),
            }
        }
        LcCmd::Interrupt { pane } => ui(&ws, cx, |w, _, cx| w.lc_interrupt(&caller, &pane, cx)),
        LcCmd::Send { pane, text, enter, force } => ui(&ws, cx, |w, _, cx| w.lc_send(&caller, &pane, &text, enter, force, cx)),
        LcCmd::Close { pane } => ui(&ws, cx, |w, window, cx| w.lc_close(&pane, window, cx)),
        LcCmd::Wait { panes, target, timeout_ms } => wait_for(&ws, &panes, target, clamp_timeout(timeout_ms), cx).await,
    };
    answer.unwrap_or_else(gone)
}

/// Every pane, as `lc ls` reports it.
async fn ls(ws: &Ws, caller: &Caller, cx: &mut AsyncWindowContext) -> Option<Value> {
    let (mut rows, cwds) = ui(ws, cx, |w, _, _| {
        // The claim is good for starring a row, and for nothing else.
        let me = caller.from.as_deref().or(caller.claimed_from.as_deref());
        let mut rows: Vec<(Value, String)> = Vec::new();
        for tab in &w.store.state.tabs {
            for node in split_tree::pane_nodes(&tab.layout) {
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
        (rows, cwds)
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
    Some(reply_ok(json!({ "panes": panes }), None))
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
        let status = w.store.pane_status.get(pane).map(|s| s.status);
        let expecting = w.store.expecting_agent.contains(pane);
        if status.is_none() && !expecting && !w.ptys.has_session(pane) {
            return Err(no(
                format!(
                    "No agent is running in {pane}, so there is nobody to ask. \
                     Start an agent in it first."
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

#[cfg(test)]
mod tests {
    use super::*;

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn st(pane: &str, s: PaneStatus, at: u64) -> StatusUpdate {
        StatusUpdate { pane_id: pane.into(), status: s, last_tool: None, last_activity: at, source: None }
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

    // ---- parsing ----

    #[test]
    fn reads_what_the_client_sends_and_the_caller_beside_it() {
        let r = parse_lc_request(&map(json!({"cmd":"send","pane":"p_a","text":"hi","enter":false,"force":true,"from":"p_me"}))).unwrap();
        assert_eq!(r.caller, Caller { from: Some("p_me".into()), claimed_from: None, unverified: false });
        assert_eq!(r.cmd, LcCmd::Send { pane: "p_a".into(), text: "hi".into(), enter: false, force: true });
        let r = parse_lc_request(&map(json!({"cmd":"ls","claimedFrom":"p_x","unverified":true}))).unwrap();
        assert_eq!(r.caller, Caller { from: None, claimed_from: Some("p_x".into()), unverified: true });
        assert_eq!(r.cmd, LcCmd::Ls);
        let r = parse_lc_request(&map(json!({"cmd":"wait","panes":["p_a","p_b"],"for":"any","timeoutMs":5000}))).unwrap();
        assert_eq!(r.cmd, LcCmd::Wait { panes: vec!["p_a".into(), "p_b".into()], target: LcWaitFor::Any, timeout_ms: 5000.0 });
        let r = parse_lc_request(&map(json!({"cmd":"interrupt","pane":"p_a"}))).unwrap();
        assert_eq!((r.cmd.name(), r.cmd), ("interrupt", LcCmd::Interrupt { pane: "p_a".into() }));
    }

    #[test]
    fn a_request_missing_what_it_cannot_do_without_is_a_usage_error() {
        assert!(parse_lc_request(&map(json!({"cmd":"read"}))).unwrap_err().contains("needs a pane"));
        assert!(parse_lc_request(&map(json!({"cmd":"send","pane":"p_a"}))).unwrap_err().contains("text"));
        assert!(parse_lc_request(&map(json!({"cmd":"wait","panes":["p_a"],"for":"lunch"}))).unwrap_err().starts_with("--for takes"));
        let r = parse_lc_request(&map(json!({"cmd":"read","pane":"p_a"}))).unwrap();
        assert_eq!(r.cmd, LcCmd::Read { pane: "p_a".into(), tail: 50, clean: false });
        // Gone with the orchestra, should an old client still ask.
        for gone in ["fan", "spawn", "events", "approve"] {
            assert!(parse_lc_request(&map(json!({"cmd":gone,"pane":"p_a"}))).unwrap_err().starts_with("Unknown command"), "{gone}");
        }
    }

    // ---- describe ----

    #[test]
    fn a_plain_pane_is_described_as_v1_0_3_did_less_the_role() {
        let node = PaneNode::new("p_a");
        let row = PaneRow { tab: "t", node: &node, cwd: "/repo".into(), status: None, usage: None, branch: Some("main".into()), worktree: false };
        let v = pane_json(&row, Some("p_a"));
        assert_eq!(
            v,
            json!({"pane":"p_a","tab":"t","status":"idle","tool":null,"contextTokens":0,"contextWindow":200000,"cwd":"/repo","branch":"main","worktree":false,"self":true})
        );
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["pane", "tab", "status", "tool", "contextTokens", "contextWindow", "cwd", "branch", "worktree", "self"]);
    }

    #[test]
    fn agent_and_estimate_fields_appear_only_where_they_apply() {
        let mut node = PaneNode::new("p_l");
        node.agent = Some("codex".into());
        let mut s = st("p_l", PaneStatus::Working, 1);
        s.last_tool = Some("Bash".into());
        s.source = Some(StatusSource::Heuristic);
        let row = PaneRow { tab: "t", node: &node, cwd: "/r".into(), status: Some(&s), usage: None, branch: None, worktree: true };
        let v = pane_json(&row, Some("p_other"));
        assert_eq!(v["status"], "working");
        assert_eq!(v["tool"], "Bash");
        assert_eq!(v["self"], false);
        assert_eq!((v["agent"].clone(), v["statusSource"].clone()), (json!("codex"), json!("heuristic")));
        for gone in ["role", "crew", "handle", "lead"] {
            assert!(v.get(gone).is_none(), "{gone}");
        }
    }

    #[test]
    fn status_words_are_the_ones_wait_takes() {
        for st in [PaneStatus::Working, PaneStatus::WaitingApproval, PaneStatus::Idle] {
            assert!(core_lc::lc::LC_WAIT_FOR.contains(&status_word(st)), "{st:?}");
        }
        assert_eq!(status_word(PaneStatus::WaitingInput), "waiting");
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
}
