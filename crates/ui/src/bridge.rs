//! Where core's pane events meet the UI.
//!
//! Pty output is fed straight into the pane's terminal session on the reader
//! thread (parsing never waits for the UI). Everything else the UI has to act
//! on (exits, cwd changes, statuses, a pane's first output) is queued and
//! drained on the UI thread.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use core_lc::pty::PtyEvents;
use core_lc::types::StatusUpdate;
use core_lc::usage::{UsageEvents, UsageUpdate};
use futures::channel::mpsc;
use term::TermSession;

#[derive(Clone, Debug)]
pub enum UiMsg {
    FirstOutput(String),
    Exit(String, u32),
    Cwd(String, String),
    Status(StatusUpdate),
    Usage(UsageUpdate),
}

pub struct Bridge {
    sessions: Mutex<HashMap<String, Arc<TermSession>>>,
    seen: Mutex<HashSet<String>>,
    /// When each pane last printed anything (ms), for the crew cards' clocks.
    last_output: Mutex<HashMap<String, u64>>,
    tx: mpsc::UnboundedSender<UiMsg>,
}

impl Bridge {
    pub fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<UiMsg>) {
        let (tx, rx) = mpsc::unbounded();
        (Arc::new(Bridge { sessions: Mutex::default(), seen: Mutex::default(), last_output: Mutex::default(), tx }), rx)
    }

    pub fn register(&self, pane_id: &str, session: Arc<TermSession>) {
        if let Ok(mut m) = self.sessions.lock() {
            m.insert(pane_id.to_string(), session);
        }
    }

    pub fn forget(&self, pane_id: &str) {
        if let Ok(mut m) = self.sessions.lock() {
            m.remove(pane_id);
        }
        if let Ok(mut s) = self.seen.lock() {
            s.remove(pane_id);
        }
        if let Ok(mut m) = self.last_output.lock() {
            m.remove(pane_id);
        }
    }

    pub fn session(&self, pane_id: &str) -> Option<Arc<TermSession>> {
        self.sessions.lock().ok()?.get(pane_id).cloned()
    }

    /// Every pane's last output time, taken as a copy.
    pub fn last_outputs(&self) -> HashMap<String, u64> {
        self.last_output.lock().map(|m| m.clone()).unwrap_or_default()
    }

    /// For events the UI raises itself (a status from the lc handler, a test).
    pub fn send(&self, msg: UiMsg) {
        let _ = self.tx.unbounded_send(msg);
    }
}

impl PtyEvents for Bridge {
    fn data(&self, pane_id: &str, bytes: &[u8]) {
        let session = self.session(pane_id);
        if let Some(s) = session {
            s.feed(bytes);
        }
        if let Ok(mut m) = self.last_output.lock() {
            m.insert(pane_id.to_string(), core_lc::pty::now_ms());
        }
        let first = self.seen.lock().map(|mut s| s.insert(pane_id.to_string())).unwrap_or(false);
        if first {
            self.send(UiMsg::FirstOutput(pane_id.to_string()));
        }
    }

    fn exit(&self, pane_id: &str, code: u32) {
        self.send(UiMsg::Exit(pane_id.to_string(), code));
    }

    fn cwd(&self, pane_id: &str, cwd: &str) {
        self.send(UiMsg::Cwd(pane_id.to_string(), cwd.to_string()));
    }

    fn status(&self, update: StatusUpdate) {
        self.send(UiMsg::Status(update));
    }
}

/// The usage watcher's findings: token totals, and statuses it reads from
/// hooks and transcripts.
impl UsageEvents for Bridge {
    fn usage(&self, update: UsageUpdate) {
        self.send(UiMsg::Usage(update));
    }

    fn status(&self, update: StatusUpdate) {
        self.send(UiMsg::Status(update));
    }
}
