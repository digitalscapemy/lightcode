//! Tails Claude Code session transcripts (`<config>/projects/<encoded-cwd>/`)
//! and reports real token usage and the status dot, PER PANE.
//!
//! Attribution: panes are bound to their live cwd (the shell integration
//! reports `cd`s via OSC 9;9). A session Claude Code names through its hooks
//! belongs to the pane that started it, as a fact. For a pane whose shell the
//! hooks cannot reach, a session file that starts changing in its project is
//! assigned to the pane that most recently had keyboard input. Sessions from
//! terminals outside the app never get a badge.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use notify::{RecursiveMode, Watcher};
use serde::Serialize;
use serde_json::Value;

use crate::agent_hooks::{HookEvent, status_for_event};
use crate::pty::{SessionLink, now_ms};
use crate::types::{PaneStatus, StatusUpdate};

const DEBOUNCE: Duration = Duration::from_millis(150);
const POLL: Duration = Duration::from_secs(3);
const READ_CHUNK: usize = 256 * 1024;
/// A NEW session file only binds to a pane that had input this recently.
const ASSIGN_WINDOW_MS: u64 = 60_000;
/// A pre-existing file (--resume) needs much fresher input to be claimed.
const RESUME_WINDOW_MS: u64 = 15_000;
/// A pane whose session updated this recently is mid-conversation: its badge
/// must not be stolen by other sessions changing in the same folder.
const SESSION_ACTIVE_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_create: i64,
}

impl UsageTotals {
    fn add(&mut self, t: &UsageTotals, sign: i64) {
        self.input += sign * t.input;
        self.output += sign * t.output;
        self.cache_read += sign * t.cache_read;
        self.cache_create += sign * t.cache_create;
    }
}

/// Live token usage of the Claude Code session assigned to one pane.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageUpdate {
    pub pane_id: String,
    pub session_id: String,
    pub model: Option<String>,
    pub totals: UsageTotals,
    /// Last main-thread assistant message: input + cache read + cache write.
    pub context_tokens: i64,
}

/// Where the main-thread conversation is.
///
/// Status used to be timing-based: "transcript silent for 4s ⇒ not working".
/// That is backwards: the transcript is silent *precisely while* work happens
/// (model thinking, tool running), so silence carries no information at all.
/// Replaying that rule over real transcripts put it wrong 30% of wall-clock.
/// A turn runs from the human prompt until a terminal stop_reason lands, and
/// only lines move it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TurnPhase {
    #[default]
    None,
    Active,
    Ended,
}

/// Incremental parse state for one session .jsonl.
#[derive(Clone, Debug, Default)]
pub struct FileState {
    pub offset: u64,
    /// The unfinished last line, as bytes: a '\n' never splits a UTF-8 char.
    remainder: Vec<u8>,
    /// Dedupe: `requestId|message.id`, since streaming rewrites the same message.
    seen: HashMap<String, UsageTotals>,
    pub totals: UsageTotals,
    pub context_tokens: i64,
    pub model: Option<String>,
    pub phase: TurnPhase,
    /// Name of the most recent tool_use block Claude emitted.
    pub last_tool: Option<String>,
    /// How many tool_result blocks have landed: what retires a permission
    /// prompt without consulting a clock.
    pub tool_results: u64,
}

/// Pending permission prompts on one pane, reported by the PermissionRequest
/// and Notification hooks.
///
/// Measured against Claude Code 2.1.226: PermissionRequest carries `tool_name`
/// but NOT `tool_use_id`, so a prompt cannot be tied to the call it guards.
/// What can be counted is answers: every prompt, approved or denied, produces
/// one tool_result. So a prompt is retired by arithmetic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    pub tool_name: Option<String>,
    /// `tool_results` when the first prompt of this batch appeared.
    pub results: u64,
    /// Unanswered PermissionRequests. Claude batches tool calls and raises one
    /// prompt per call; clearing on the first result would put the dot out
    /// while prompts are still on screen. Zero means the prompt came from a
    /// Notification alone (never counted: it fires alongside the request).
    pub outstanding: u64,
}

/// Have all the prompts raised on this pane been answered? No transcript yet
/// means no: a prompt is on screen and nothing can have answered it.
pub fn approval_resolved(pending: &Approval, state: Option<&FileState>) -> bool {
    state.is_some_and(|s| s.tool_results >= pending.results + pending.outstanding.max(1))
}

/// A pure function of parsed state: no clock, no tick.
pub fn derive_status(state: &FileState) -> PaneStatus {
    match state.phase {
        TurnPhase::Active => PaneStatus::Working,
        TurnPhase::Ended => PaneStatus::WaitingInput,
        TurnPhase::None => PaneStatus::Idle,
    }
}

/// Whether the hooks last said a turn was running or had ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookTurn {
    Working,
    Ended,
}

/// What a pane should show, given everything known about it:
///
///  1. An unanswered permission prompt. Nothing outranks it: it is the one
///     state the transcript provably cannot see.
///  2. A turn Claude Code said had ended. The transcript may not re-open it: a
///     turn whose tools were all rejected ends on a tool_result, which
///     inference reads as a turn *starting*.
///  3. Otherwise the transcript, which is right about everything else.
pub fn status_for(pending: Option<&Approval>, turn: Option<HookTurn>, state: &FileState) -> PaneStatus {
    if pending.is_some_and(|p| !approval_resolved(p, Some(state))) {
        return PaneStatus::WaitingApproval;
    }
    if turn == Some(HookTurn::Ended) {
        return PaneStatus::WaitingInput;
    }
    derive_status(state)
}

fn num(v: Option<&Value>) -> i64 {
    v.and_then(Value::as_f64).map_or(0, |n| n as i64)
}

/// Fold one transcript line into a session's state. Pure: this and
/// derive_status are the whole correctness story for the dot.
pub fn ingest(state: &mut FileState, line: &str) {
    // Cheap gate: only assistant and user lines carry signal; skip the bulky
    // metadata line types without parsing them.
    let is_assistant = line.contains(r#""type":"assistant""#);
    if !is_assistant && !line.contains(r#""type":"user""#) {
        return;
    }
    let Ok(obj) = serde_json::from_str::<Value>(line) else { return }; // partial/corrupt
    let ty = obj.get("type").and_then(Value::as_str);
    let flag = |k: &str| obj.get(k) == Some(&Value::Bool(true));
    let msg = obj.get("message");
    let content = msg.and_then(|m| m.get("content")).and_then(Value::as_array);

    // A user line feeds a tool_result back or opens a new human turn: either
    // way the turn is running. Sidechain (subagent) lines don't move the main
    // thread, and isMeta lines land *after* a turn completes.
    if ty == Some("user") {
        if flag("isSidechain") || flag("isMeta") {
            return;
        }
        state.phase = TurnPhase::Active;
        // A tool_result is proof its tool was answered for, approved or denied.
        if let Some(blocks) = content {
            state.tool_results += blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")).count() as u64;
        }
        return;
    }
    if ty != Some("assistant") {
        return;
    }
    let sidechain = flag("isSidechain");
    if !sidechain {
        // Deliberately no `waiting-approval`: a permission prompt and a long
        // build are byte-identical here (tool_use, then silence).
        match msg.and_then(|m| m.get("stop_reason")).and_then(Value::as_str) {
            Some("tool_use") => state.phase = TurnPhase::Active,
            Some("end_turn" | "stop_sequence" | "max_tokens") => state.phase = TurnPhase::Ended,
            _ => {}
        }
        if let Some(name) = content.and_then(|blocks| {
            blocks.iter().rev().find(|b| b.get("type").and_then(Value::as_str) == Some("tool_use")).and_then(|b| b.get("name")).and_then(Value::as_str)
        }) {
            state.last_tool = Some(name.into());
        }
    }
    let Some(usage) = msg.and_then(|m| m.get("usage")) else { return };
    let t = UsageTotals {
        input: num(usage.get("input_tokens")),
        output: num(usage.get("output_tokens")),
        cache_read: num(usage.get("cache_read_input_tokens")),
        cache_create: num(usage.get("cache_creation_input_tokens")),
    };
    // Last occurrence of a message wins: back out the old snapshot. Keyed on
    // message.id, since streaming splits one message across lines sharing it.
    // With no identity at all, count once: a shared fallback key would make
    // each such line cancel the last.
    let msg_id = msg.and_then(|m| m.get("id")).and_then(Value::as_str);
    let key = match (msg_id, obj.get("uuid").and_then(Value::as_str)) {
        (Some(id), _) => Some(format!("{}|{id}", obj.get("requestId").and_then(Value::as_str).unwrap_or(""))),
        (None, Some(uuid)) => Some(format!("u:{uuid}")),
        _ => None,
    };
    if let Some(key) = key
        && let Some(prev) = state.seen.insert(key, t)
    {
        state.totals.add(&prev, -1);
    }
    state.totals.add(&t, 1);
    // Context fill tracks the main thread only; synthetic error lines carry
    // model "<synthetic>" and zero usage.
    let context = t.input + t.cache_read + t.cache_create;
    let model = msg.and_then(|m| m.get("model")).and_then(Value::as_str);
    if !sidechain && model != Some("<synthetic>") && context > 0 {
        state.context_tokens = context;
        if let Some(m) = model {
            state.model = Some(m.into());
        }
    }
}

/// Read only the bytes appended since last time. Returns how many were read:
/// 0 means up to date, or a transient error the caller must not mistake for
/// activity.
pub fn tail(file: &Path, size: u64, state: &mut FileState) -> u64 {
    if size < state.offset {
        *state = FileState::default(); // truncated: start over
    }
    if size == state.offset {
        return 0;
    }
    let Ok(mut f) = File::open(file) else { return 0 };
    if f.seek(SeekFrom::Start(state.offset)).is_err() {
        return 0;
    }
    let mut read = 0u64;
    let mut buf = vec![0u8; READ_CHUNK];
    while state.offset < size {
        let want = ((size - state.offset) as usize).min(READ_CHUNK);
        let n = match f.read(&mut buf[..want]) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        state.offset += n as u64;
        read += n as u64;
        let mut text = std::mem::take(&mut state.remainder);
        text.extend_from_slice(&buf[..n]);
        let mut start = 0;
        for i in memchr_iter(&text) {
            ingest(state, &String::from_utf8_lossy(&text[start..i]));
            start = i + 1;
        }
        state.remainder = text[start..].to_vec();
    }
    read
}

fn memchr_iter(b: &[u8]) -> impl Iterator<Item = usize> + '_ {
    b.iter().enumerate().filter(|(_, c)| **c == b'\n').map(|(i, _)| i)
}

/// Claude Code's transcript folder for a project cwd under one config root.
/// Its own encoding: every UTF-16 unit outside [A-Za-z0-9] becomes '-'.
pub fn transcript_dir(config_root: &Path, project_path: &str) -> PathBuf {
    let enc: String = project_path.encode_utf16().map(|u| if u < 128 && (u as u8).is_ascii_alphanumeric() { u as u8 as char } else { '-' }).collect();
    config_root.join("projects").join(enc)
}

/// What the watcher reports.
pub trait UsageEvents: Send + Sync {
    fn usage(&self, update: UsageUpdate);
    fn status(&self, update: StatusUpdate);
}

type Shared<T> = Arc<Mutex<T>>;

struct ProjectWatch {
    dir: PathBuf,
    root: Option<PathBuf>,
    panes: HashSet<String>,
    watcher: Option<notify::RecommendedWatcher>,
    /// file -> last seen (mtime, size), to spot changed sessions on each pass.
    stats: HashMap<PathBuf, (std::time::SystemTime, u64)>,
    /// Parse state for ASSIGNED session files only.
    files: HashMap<PathBuf, Shared<FileState>>,
    /// The first scan only inventories pre-existing sessions.
    primed: bool,
}

#[derive(Default)]
struct Inner {
    projects: HashMap<String, ProjectWatch>, // key -> watch
    roots: Vec<PathBuf>,
    pane_project: HashMap<String, String>,
    pane_session: HashMap<String, PathBuf>,
    session_pane: HashMap<PathBuf, String>,
    last_input: HashMap<String, u64>,
    last_pushed: HashMap<String, String>,
    last_status: HashMap<String, String>,
    session_activity: HashMap<PathBuf, u64>,
    pane_approval: HashMap<String, Approval>,
    /// Panes whose Claude announces itself through the hooks. For these,
    /// attribution is a fact and guessing is harmful: pick_pane would hand a
    /// foreign session (a terminal outside the app, same folder) to whichever
    /// pane last had a keystroke. Sticky for the pane's lifetime.
    hook_panes: HashSet<String>,
    /// Where the turn is according to Claude Code itself. Only Ended overrides
    /// inference; while Working the transcript may still end the turn, so a
    /// lost envelope cannot freeze a pane.
    pane_turn: HashMap<String, HookTurn>,
    /// Events gathered under the lock, sent after it is released.
    outbox: Vec<Out>,
}

enum Out {
    Usage(UsageUpdate),
    Status(StatusUpdate),
}

fn watch_key(root: &Path, project: &str) -> String {
    format!("{}\u{0}{project}", root.to_string_lossy())
}

fn same_root(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

impl Inner {
    fn push_status(&mut self, pane: &str, status: PaneStatus, tool: Option<String>, at: u64) {
        let key = format!("{status:?}|{}", tool.as_deref().unwrap_or(""));
        if self.last_status.get(pane) == Some(&key) {
            return;
        }
        self.last_status.insert(pane.into(), key);
        self.outbox.push(Out::Status(StatusUpdate { pane_id: pane.into(), status, last_tool: tool, last_activity: at, source: None }));
    }

    fn push_usage(&mut self, pane: &str, file: &Path, state: &FileState) {
        let update = UsageUpdate {
            pane_id: pane.into(),
            session_id: file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            model: state.model.clone(),
            totals: state.totals,
            context_tokens: state.context_tokens,
        };
        let key = serde_json::to_string(&update).unwrap_or_default();
        if self.last_pushed.get(pane) == Some(&key) {
            return;
        }
        self.last_pushed.insert(pane.into(), key);
        self.outbox.push(Out::Usage(update));
    }

    fn find_watch_by_dir(&self, dir: &Path) -> Option<&ProjectWatch> {
        self.projects.values().find(|w| w.dir == dir)
    }

    fn state_for(&self, file: &Path) -> Option<Shared<FileState>> {
        self.find_watch_by_dir(file.parent()?)?.files.get(file).cloned()
    }

    fn still_needed(&self, w: &ProjectWatch) -> bool {
        !w.panes.is_empty() || w.files.keys().any(|f| self.session_pane.contains_key(f))
    }

    fn end_session(&mut self, pane: &str) {
        self.pane_turn.remove(pane);
        if let Some(session) = self.pane_session.remove(pane) {
            self.session_pane.remove(&session);
            self.session_activity.remove(&session);
        }
        self.push_status(pane, PaneStatus::Idle, None, now_ms());
        self.last_pushed.remove(pane);
    }

    fn leave_project(&mut self, pane: &str, project: &str) {
        for root in self.roots.clone() {
            let key = watch_key(&root, project);
            let Some(w) = self.projects.get_mut(&key) else { continue };
            w.panes.remove(pane);
            // Kept while a pane still has a session there (cd'ed away while
            // claude keeps running).
            let w = &self.projects[&key];
            if !self.still_needed(w) {
                self.projects.remove(&key);
            }
        }
    }

    fn leave_every_watch(&mut self, pane: &str) {
        let keys: Vec<String> = self.projects.keys().cloned().collect();
        for key in keys {
            let removed = self.projects.get_mut(&key).is_some_and(|w| w.panes.remove(pane));
            if removed && !self.still_needed(&self.projects[&key]) {
                self.projects.remove(&key);
            }
        }
    }

    /// Last resort for a session nobody claimed: the pane in this project with
    /// the most recent keystrokes. Only panes that cannot announce themselves.
    fn pick_pane(&self, panes: &HashSet<String>, is_new_file: bool, now: u64) -> Option<String> {
        let window = if is_new_file { ASSIGN_WINDOW_MS } else { RESUME_WINDOW_MS };
        let mut best: Option<(&String, u64)> = None;
        for pane in panes {
            if self.hook_panes.contains(pane) {
                continue; // its sessions arrive by name
            }
            let Some(&ts) = self.last_input.get(pane) else { continue };
            if now.saturating_sub(ts) > window || best.is_some_and(|(_, b)| ts <= b) {
                continue;
            }
            if let Some(s) = self.pane_session.get(pane)
                && now.saturating_sub(*self.session_activity.get(s).unwrap_or(&0)) < SESSION_ACTIVE_MS
            {
                continue;
            }
            best = Some((pane, ts));
        }
        best.map(|(p, _)| p.clone())
    }
}

enum Msg {
    Changed(PathBuf),
    Stop,
}

pub struct UsageWatcher {
    inner: Shared<Inner>,
    events: Arc<dyn UsageEvents>,
    tx: Sender<Msg>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl UsageWatcher {
    /// `default_root` is ~/.claude, always watched even with no accounts.
    pub fn start(default_root: PathBuf, events: Arc<dyn UsageEvents>) -> Arc<Self> {
        let (tx, rx) = mpsc::channel();
        let me = Arc::new(Self {
            inner: Arc::new(Mutex::new(Inner { roots: vec![default_root], ..Default::default() })),
            events,
            tx,
            worker: Mutex::new(None),
        });
        let weak = Arc::downgrade(&me);
        let worker = thread::spawn(move || {
            let mut dirty: HashSet<PathBuf> = HashSet::new();
            loop {
                match rx.recv_timeout(POLL) {
                    Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    Ok(Msg::Changed(dir)) => {
                        dirty.insert(dir);
                        // Coalesce the append bursts streaming produces.
                        thread::sleep(DEBOUNCE);
                        while let Ok(m) = rx.try_recv() {
                            match m {
                                Msg::Changed(d) => {
                                    dirty.insert(d);
                                }
                                Msg::Stop => return,
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let Some(me) = weak.upgrade() else { break };
                let poll = dirty.is_empty();
                me.rearm();
                let dirs: Vec<PathBuf> = if poll {
                    // The slow poll catches what a watcher missed or never saw.
                    me.inner.lock().unwrap().projects.values().map(|w| w.dir.clone()).collect()
                } else {
                    dirty.drain().collect()
                };
                for dir in dirs {
                    me.scan(&dir);
                }
            }
        });
        *me.worker.lock().unwrap() = Some(worker);
        me
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(w) = self.worker.lock().unwrap().take() {
            let _ = w.join();
        }
        self.inner.lock().unwrap().projects.clear();
    }

    fn flush(&self) {
        let out = std::mem::take(&mut self.inner.lock().unwrap().outbox);
        for o in out {
            match o {
                Out::Usage(u) => self.events.usage(u),
                Out::Status(s) => self.events.status(s),
            }
        }
    }

    fn changed(&self, dir: &Path) {
        let _ = self.tx.send(Msg::Changed(dir.to_path_buf()));
    }

    /// Give every watch without a live fs watcher another try (its folder may
    /// exist by now, or have been replaced).
    fn rearm(&self) {
        let mut inner = self.inner.lock().unwrap();
        for w in inner.projects.values_mut() {
            if w.watcher.is_some() && w.dir.is_dir() {
                continue;
            }
            let tx = self.tx.clone();
            let dir = w.dir.clone();
            w.watcher = notify::recommended_watcher(move |_: notify::Result<notify::Event>| {
                let _ = tx.send(Msg::Changed(dir.clone()));
            })
            .ok()
            .and_then(|mut n| n.watch(&w.dir, RecursiveMode::NonRecursive).ok().map(|_| n));
        }
    }

    fn create_watch(inner: &mut Inner, key: String, dir: PathBuf, root: Option<PathBuf>) {
        inner.projects.entry(key).or_insert_with(|| ProjectWatch {
            dir,
            root,
            panes: HashSet::new(),
            watcher: None,
            stats: HashMap::new(),
            files: HashMap::new(),
            primed: false,
        });
    }

    fn join_watch(&self, inner: &mut Inner, pane: &str, root: &Path, project: &str) {
        let key = watch_key(root, project);
        let dir = transcript_dir(root, project);
        Self::create_watch(inner, key.clone(), dir.clone(), Some(root.into()));
        inner.projects.get_mut(&key).unwrap().panes.insert(pane.into());
        self.changed(&dir);
    }

    /// Multi-account support: transcripts live under each account's
    /// CLAUDE_CONFIG_DIR. The default root is always included.
    pub fn set_config_roots(&self, account_dirs: &[String]) {
        let mut inner = self.inner.lock().unwrap();
        let default = inner.roots[0].clone();
        let mut next = vec![default];
        for d in account_dirs {
            let norm = PathBuf::from(d.trim().trim_end_matches(['\\', '/']));
            if norm.as_os_str().is_empty() || next.iter().any(|r| same_root(r, &norm)) {
                continue;
            }
            next.push(norm);
        }
        let removed: Vec<PathBuf> = inner.roots.iter().filter(|r| !next.iter().any(|n| same_root(n, r))).cloned().collect();
        let added: Vec<PathBuf> = next.iter().filter(|n| !inner.roots.iter().any(|r| same_root(r, n))).cloned().collect();
        inner.roots = next;
        inner.projects.retain(|_, w| !w.root.as_ref().is_some_and(|r| removed.iter().any(|x| same_root(x, r))));
        let panes: Vec<(String, String)> = inner.pane_project.iter().map(|(p, j)| (p.clone(), j.clone())).collect();
        for root in added {
            for (pane, project) in &panes {
                self.join_watch(&mut inner, pane, &root, project);
            }
        }
    }

    /// A lifecycle event straight from Claude Code. Hooks are additive, never
    /// a replacement for the transcript: they contribute the two facts it has
    /// no way to carry, which pane a session belongs to and whether a
    /// permission prompt is on screen.
    pub fn apply_hook(&self, ev: &HookEvent) {
        {
            let mut inner = self.inner.lock().unwrap();
            // A pane we are not running: a stale envelope, or a session in
            // someone else's terminal that inherited the variable.
            if !inner.pane_project.contains_key(&ev.pane_id) {
                return;
            }
            let pane = ev.pane_id.as_str();
            inner.hook_panes.insert(pane.into());
            match ev.event.as_str() {
                "SessionStart" => {
                    if let Some(t) = &ev.transcript_path {
                        self.bind_session(&mut inner, pane, PathBuf::from(t));
                    }
                }
                "SessionEnd" => {
                    inner.pane_approval.remove(pane);
                    inner.end_session(pane);
                }
                _ => match status_for_event(ev) {
                    None => {}
                    Some(PaneStatus::WaitingApproval) => {
                        let state = inner.pane_session.get(pane).cloned().and_then(|s| inner.state_for(&s));
                        let state = state.as_ref().map(|s| s.lock().unwrap().clone());
                        let open = inner.pane_approval.get(pane).cloned();
                        let prior = open.as_ref().map_or(0, |o| o.outstanding);
                        // Only PermissionRequest is counted: Notification fires
                        // alongside it for the same prompt.
                        let outstanding = if ev.event == "PermissionRequest" { prior + 1 } else { prior };
                        let pending = Approval {
                            tool_name: ev.tool_name.clone().or_else(|| open.as_ref().and_then(|o| o.tool_name.clone())),
                            // The snapshot belongs to the first prompt of the batch.
                            results: open.as_ref().map(|o| o.results).or(state.as_ref().map(|s| s.tool_results)).unwrap_or(0),
                            outstanding,
                        };
                        let tool = pending.tool_name.clone().or_else(|| state.and_then(|s| s.last_tool));
                        inner.pane_approval.insert(pane.into(), pending);
                        inner.push_status(pane, PaneStatus::WaitingApproval, tool, now_ms());
                    }
                    Some(status) => {
                        // A prompt submitted or a turn ended settles any pending prompt.
                        inner.pane_approval.remove(pane);
                        let turn = if status == PaneStatus::Working { HookTurn::Working } else { HookTurn::Ended };
                        inner.pane_turn.insert(pane.into(), turn);
                        let tool = inner.pane_session.get(pane).cloned().and_then(|s| inner.state_for(&s)).and_then(|s| s.lock().unwrap().last_tool.clone());
                        inner.push_status(pane, status, tool, now_ms());
                    }
                },
            }
        }
        self.flush();
    }

    /// Bind a pane to the transcript Claude Code named, rather than to whichever
    /// session started changing while that pane had the latest keystroke.
    fn bind_session(&self, inner: &mut Inner, pane: &str, file: PathBuf) {
        if inner.pane_session.get(pane) == Some(&file) {
            return;
        }
        if let Some(prev) = inner.pane_session.remove(pane) {
            inner.session_pane.remove(&prev);
            inner.session_activity.remove(&prev);
        }
        if let Some(holder) = inner.session_pane.get(&file).cloned()
            && holder != pane
        {
            inner.pane_session.remove(&holder);
        }
        inner.pane_session.insert(pane.into(), file.clone());
        inner.session_pane.insert(file.clone(), pane.into());
        inner.pane_approval.remove(pane);
        // Usually already watched (the pane's cwd resolves to this folder). Not
        // when the session lives under a config root nobody listed: the hook
        // tells us where to look, so watch it, keyed by the folder itself.
        let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
        let key = match inner.projects.iter().find(|(_, w)| w.dir == dir) {
            Some((k, _)) => k.clone(),
            None => {
                let key = dir.to_string_lossy().into_owned();
                Self::create_watch(inner, key.clone(), dir.clone(), None);
                key
            }
        };
        let w = inner.projects.get_mut(&key).unwrap();
        w.panes.insert(pane.into());
        // Registering the parse state makes the first scan read this transcript
        // from the top, primed or not.
        w.files.entry(file).or_default();
        self.changed(&dir);
    }

    /// The transcript of the session bound to this pane: what `lc result` reads.
    pub fn transcript_for(&self, pane: &str) -> Option<PathBuf> {
        self.inner.lock().unwrap().pane_session.get(pane).cloned()
    }

    /// One pass over a folder: find changed sessions, read what they appended,
    /// report usage and status. The global lock is never held while reading a
    /// transcript, so a big first read cannot stall keystrokes.
    fn scan(&self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else { return }; // missing: the poll keeps checking
        let now = now_ms();
        // Phase 1, locked: what changed, and whose is it.
        let mut work: Vec<(PathBuf, u64, String, Shared<FileState>)> = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(key) = inner.projects.iter().find(|(_, w)| w.dir == dir).map(|(k, _)| k.clone()) else { return };
            let primed = std::mem::replace(&mut inner.projects.get_mut(&key).unwrap().primed, true);
            for e in entries.flatten() {
                let file = e.path();
                if file.extension().is_none_or(|x| x != "jsonl") {
                    continue;
                }
                let Ok(meta) = e.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                let (mtime, size) = (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len());
                let w = inner.projects.get_mut(&key).unwrap();
                let prev = w.stats.insert(file.clone(), (mtime, size));
                // For a session already tailed, `offset` answers "have we read
                // this?" exactly. mtime only bootstraps files never claimed.
                let changed = match w.files.get(&file) {
                    Some(s) => size != s.lock().unwrap().offset,
                    None => prev != Some((mtime, size)),
                };
                if !changed {
                    continue;
                }
                // The first pass only inventories sessions nobody has claimed: a
                // folder's existing transcripts must not grab a badge the moment
                // it starts being watched. A session a hook named is exempt.
                if !primed && !inner.session_pane.contains_key(&file) {
                    continue;
                }
                let pane = match inner.session_pane.get(&file).cloned() {
                    Some(p) => p,
                    None => {
                        let panes = inner.projects[&key].panes.clone();
                        let Some(p) = inner.pick_pane(&panes, prev.is_none(), now) else { continue }; // outside activity
                        // The pane starts (or resumes) a session: it replaces any previous one.
                        if let Some(old) = inner.pane_session.insert(p.clone(), file.clone()) {
                            inner.session_pane.remove(&old);
                        }
                        inner.session_pane.insert(file.clone(), p.clone());
                        inner.projects.get_mut(&key).unwrap().files.insert(file.clone(), Arc::default());
                        p
                    }
                };
                let state = inner.projects.get_mut(&key).unwrap().files.entry(file.clone()).or_default().clone();
                work.push((file, size, pane, state));
            }
        }
        // Phase 2, unlocked: read.
        let mut read: Vec<(PathBuf, String, FileState)> = Vec::new();
        for (file, size, pane, state) in work {
            let mut s = state.lock().unwrap();
            // Only a real read counts as activity: a transient error leaves
            // size != offset true for ever.
            if tail(&file, size, &mut s) > 0 {
                read.push((file, pane, s.clone()));
            }
        }
        // Phase 3, locked: report.
        {
            let mut inner = self.inner.lock().unwrap();
            let now = now_ms();
            for (file, pane, state) in read {
                if inner.session_pane.get(&file) != Some(&pane) {
                    continue; // rebound while we were reading
                }
                inner.session_activity.insert(file.clone(), now);
                inner.push_usage(&pane, &file, &state);
                // A pending prompt holds until the guarded tool produces a result,
                // which proves it was answered, or a hook says the turn moved on.
                if inner.pane_approval.get(&pane).is_some_and(|a| approval_resolved(a, Some(&state))) {
                    inner.pane_approval.remove(&pane);
                }
                let pending = inner.pane_approval.get(&pane).cloned();
                let status = status_for(pending.as_ref(), inner.pane_turn.get(&pane).copied(), &state);
                let tool = if status == PaneStatus::WaitingApproval {
                    pending.and_then(|p| p.tool_name).or(state.last_tool.clone())
                } else {
                    state.last_tool.clone()
                };
                inner.push_status(&pane, status, tool, now);
            }
        }
        self.flush();
    }

    /// Forget every pane and watch (the window is closing).
    pub fn stop_all(&self) {
        let mut inner = self.inner.lock().unwrap();
        let roots = std::mem::take(&mut inner.roots);
        *inner = Inner { roots, ..Default::default() };
    }
}

impl SessionLink for UsageWatcher {
    fn note_input(&self, pane: &str) {
        self.inner.lock().unwrap().last_input.insert(pane.into(), now_ms());
    }

    /// A fresh spawn must not be deduped against the previous session's pushes.
    fn reset_pane(&self, pane: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.last_pushed.remove(pane);
        inner.last_status.remove(pane);
        inner.pane_approval.remove(pane);
        inner.pane_turn.remove(pane);
    }

    /// Point a pane at its current directory; called on spawn and every cd.
    fn bind_pane(&self, pane: &str, project: &str) {
        let mut inner = self.inner.lock().unwrap();
        if inner.pane_project.get(pane).map(String::as_str) == Some(project) {
            return;
        }
        if let Some(prev) = inner.pane_project.insert(pane.into(), project.into()) {
            inner.leave_project(pane, &prev);
        }
        for root in inner.roots.clone() {
            self.join_watch(&mut inner, pane, &root, project);
        }
    }

    fn unbind_pane(&self, pane: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.pane_approval.remove(pane);
            inner.pane_turn.remove(pane);
            // The final idle FIRST: the teardown erases what push_status needs,
            // and without it the last dot stays lit for ever after the CLI exits.
            if inner.pane_session.contains_key(pane) || inner.last_status.contains_key(pane) {
                inner.push_status(pane, PaneStatus::Idle, None, now_ms());
            }
            if let Some(session) = inner.pane_session.remove(pane) {
                inner.session_pane.remove(&session);
                inner.session_activity.remove(&session);
                if let Some(dir) = session.parent()
                    && let Some(w) = inner.projects.values_mut().find(|w| w.dir == dir)
                {
                    w.files.remove(&session);
                    w.stats.remove(&session);
                }
            }
            if let Some(project) = inner.pane_project.remove(pane) {
                inner.leave_project(pane, &project);
            }
            // Hook-opened watches are keyed by folder, not root + project.
            inner.leave_every_watch(pane);
            inner.hook_panes.remove(pane);
            inner.last_input.remove(pane);
            inner.last_pushed.remove(pane);
            inner.last_status.remove(pane);
        }
        self.flush();
    }

    /// The shell reached a prompt, so claude is provably not running in this
    /// pane: covers `/exit`, where the pty never dies.
    fn note_prompt(&self, pane: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.pane_session.get(pane).cloned() else { return };
            // A stray OSC mid-stream must not tear down a live conversation.
            if now_ms().saturating_sub(*inner.session_activity.get(&session).unwrap_or(&0)) < SESSION_ACTIVE_MS {
                return;
            }
            inner.pane_approval.remove(pane);
            inner.end_session(pane);
        }
        self.flush();
    }

    /// True while a Claude session is bound to this pane.
    fn has_session(&self, pane: &str) -> bool {
        self.inner.lock().unwrap().pane_session.contains_key(pane)
    }
}

impl Drop for UsageWatcher {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

#[cfg(test)]
mod tests;
