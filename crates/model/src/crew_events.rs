//! The crew event stream behind `lc events`: what a lead waits on instead of
//! polling every worker in turn (was src/renderer/src/crewEvents.ts).
//!
//! A ring of the last few hundred events, each numbered, and the callers
//! currently waiting for the next one. A lead asks "anything since #41?"; if
//! there is, it is answered at once, and if not the question is held until an
//! event it may see arrives or its time runs out. Nothing here knows about
//! panes or the DOM: what an event says is decided by whoever pushes it.
//!
//! Only crew members produce events, so a window with no orchestra pushes
//! nothing and holds nothing.
//!
//! Unlike the TS, this owns no clock and no timers, so it stays deterministic:
//! the caller passes `at` to push, and a held wait is ended by the caller's own
//! timer calling [`CrewEventLog::expire`]. The TS kept one global log
//! (`crewEvents`); here the app owns its instance.

use crate::crew::{CrewEvent, CrewEventKind};
use core_lc::types::PaneStatus;
use std::collections::VecDeque;

/// A status in the word `lc ls` shows it as, and `lc events` with it.
pub fn status_word(status: PaneStatus) -> &'static str {
    match status {
        PaneStatus::Working => "working",
        PaneStatus::WaitingInput => "waiting",
        PaneStatus::WaitingApproval => "approval",
        PaneStatus::Idle => "idle",
    }
}

/// How long first_words cuts text to unless told otherwise.
pub const FIRST_WORDS_MAX: usize = 80;

/// The start of some text, on one line, for an event that mentions it. At most
/// `max` characters, the last of them an ellipsis when it was cut.
pub fn first_words(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        flat
    }
}

/// An event in a few words, for the Orchestra panel's timeline: "waiting",
/// "sent by @lead: run the tests", "filed developer.md".
pub fn event_text(kind: CrewEventKind, state: Option<&str>, by: Option<&str>, detail: Option<&str>) -> String {
    let by = by.filter(|b| !b.is_empty()).map(|b| format!(" by {b}")).unwrap_or_default();
    let detail_part = detail.filter(|d| !d.is_empty()).map(|d| format!(": {d}")).unwrap_or_default();
    match kind {
        CrewEventKind::Status => format!("{}{detail_part}", state.unwrap_or("status")),
        CrewEventKind::Reported => format!("filed {}", detail.unwrap_or("a report")),
        _ => format!("{}{by}{detail_part}", kind.as_str()),
    }
}

impl CrewEvent {
    /// event_text for this event.
    pub fn text(&self) -> String {
        event_text(self.kind, self.state.as_deref(), self.by.as_deref(), self.detail.as_deref())
    }
}

/// How many events are kept. A lead further behind than this is told so.
pub const CREW_EVENT_CAP: usize = 500;

/// An event before the log numbers and stamps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrewEventInput {
    pub crew: String,
    pub pane: String,
    pub handle: String,
    pub kind: CrewEventKind,
    pub state: Option<String>,
    pub by: Option<String>,
    pub detail: Option<String>,
}

/// What a read hands back: the events, the newest seq, and whether some were lost.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrewEventPage {
    pub events: Vec<CrewEvent>,
    /// The newest seq in the log, whether or not this page shows it. Pass it back as `since`.
    pub seq: u64,
    /// Events after `since` that fell off the ring before they were asked for.
    pub dropped: u64,
}

/// Which events a caller may see.
pub type SeeFn = Box<dyn Fn(&CrewEvent) -> bool + Send>;
/// How a held wait is answered, exactly once.
pub type SettleFn = Box<dyn FnOnce(CrewEventPage) + Send>;
/// Hears every event as it is pushed.
pub type ListenFn = Box<dyn FnMut(&CrewEvent) + Send>;

/// A held wait, to pass to expire when its time runs out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WaiterId(u64);

/// A listener, to pass to unlisten.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ListenerId(u64);

struct Waiter {
    id: WaiterId,
    since: u64,
    see: SeeFn,
    settle: SettleFn,
}

pub struct CrewEventLog {
    ring: VecDeque<CrewEvent>,
    last: u64,
    cap: usize,
    next_id: u64,
    waiters: Vec<Waiter>,
    listeners: Vec<(ListenerId, ListenFn)>,
}

impl Default for CrewEventLog {
    fn default() -> Self {
        Self::new()
    }
}

impl CrewEventLog {
    pub fn new() -> Self {
        Self::with_cap(CREW_EVENT_CAP)
    }

    pub fn with_cap(cap: usize) -> Self {
        CrewEventLog { ring: VecDeque::new(), last: 0, cap, next_id: 0, waiters: Vec::new(), listeners: Vec::new() }
    }

    /// The newest seq handed out; 0 before the first event.
    pub fn latest(&self) -> u64 {
        self.last
    }

    /// Number the event, keep it, wake every waiter that may see it, then tell
    /// the listeners. `at` is the time in ms.
    pub fn push(&mut self, input: CrewEventInput, at: u64) -> CrewEvent {
        self.last += 1;
        let CrewEventInput { crew, pane, handle, kind, state, by, detail } = input;
        let event = CrewEvent { seq: self.last, at, crew, pane, handle, kind, state, by, detail };
        self.ring.push_back(event.clone());
        while self.ring.len() > self.cap {
            self.ring.pop_front();
        }
        let (woken, held): (Vec<Waiter>, Vec<Waiter>) =
            std::mem::take(&mut self.waiters).into_iter().partition(|w| event.seq > w.since && (w.see)(&event));
        self.waiters = held;
        for w in woken {
            let page = self.since_where(w.since, &w.see);
            (w.settle)(page);
        }
        for (_, listener) in &mut self.listeners {
            listener(&event);
        }
        event
    }

    /// Hear every event as it is pushed: the Orchestra panel's timeline, while
    /// the panel is open. Pass the id to unlisten to stop.
    pub fn listen(&mut self, listener: ListenFn) -> ListenerId {
        let id = ListenerId(self.fresh_id());
        self.listeners.push((id, listener));
        id
    }

    pub fn unlisten(&mut self, id: ListenerId) {
        self.listeners.retain(|(l, _)| *l != id);
    }

    /// The newest `n` events, oldest first.
    pub fn recent(&self, n: usize) -> Vec<CrewEvent> {
        self.ring.iter().skip(self.ring.len().saturating_sub(n)).cloned().collect()
    }

    /// Every kept event after `since`, oldest first.
    pub fn since(&self, since: u64) -> CrewEventPage {
        self.since_where(since, |_| true)
    }

    /// Every kept event after `since` that `see` lets through, oldest first.
    pub fn since_where(&self, since: u64, see: impl Fn(&CrewEvent) -> bool) -> CrewEventPage {
        let oldest = self.ring.front().map_or(self.last + 1, |e| e.seq);
        // Seqs since+1 .. oldest-1 existed and are gone. Not filtered by `see`:
        // nobody can say any more whose they were, so this is an upper bound.
        let dropped = (oldest - 1).saturating_sub(since);
        let events = self.ring.iter().filter(|e| e.seq > since && see(e)).cloned().collect();
        CrewEventPage { events, seq: self.last, dropped }
    }

    /// Events after `since`, now if there are any, otherwise as soon as one that
    /// `see` lets through is pushed, or an empty page once the caller's timer
    /// calls expire. `settle` is called exactly once with the answer.
    ///
    /// Returns None when it was answered at once, else the id to expire.
    /// A wait that runs out is not a failure: nothing happened, and saying so
    /// is the answer.
    pub fn wait(&mut self, since: u64, see: SeeFn, settle: SettleFn) -> Option<WaiterId> {
        let now = self.since_where(since, &see);
        if !now.events.is_empty() || now.dropped > 0 {
            settle(now);
            return None;
        }
        let id = WaiterId(self.fresh_id());
        self.waiters.push(Waiter { id, since, see, settle });
        Some(id)
    }

    /// A held wait's time has run out: answer it with what there is now (an
    /// empty page, unless it was woken already, in which case nothing happens).
    pub fn expire(&mut self, id: WaiterId) {
        let Some(at) = self.waiters.iter().position(|w| w.id == id) else { return };
        let w = self.waiters.remove(at);
        let page = self.since_where(w.since, &w.see);
        (w.settle)(page);
    }

    /// How many callers are waiting right now. For tests, and for nothing else.
    pub fn waiting(&self) -> usize {
        self.waiters.len()
    }

    fn fresh_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};
    use std::sync::{Arc, Mutex};

    fn ev(pane: &str, crew: &str) -> CrewEventInput {
        CrewEventInput {
            crew: crew.into(),
            pane: pane.into(),
            handle: pane.strip_prefix("p_").unwrap_or(pane).into(),
            kind: CrewEventKind::Status,
            state: Some("idle".into()),
            by: None,
            detail: None,
        }
    }

    fn evp(pane: &str) -> CrewEventInput {
        ev(pane, "c_a")
    }

    fn all() -> SeeFn {
        Box::new(|_| true)
    }

    /// A settle that posts the page to a channel, so a test can see whether
    /// and when it was answered.
    fn settle() -> (SettleFn, Receiver<CrewEventPage>) {
        let (tx, rx) = channel();
        (Box::new(move |p| tx.send(p).unwrap()), rx)
    }

    fn panes(page: &CrewEventPage) -> Vec<String> {
        page.events.iter().map(|e| e.pane.clone()).collect()
    }

    #[test]
    fn numbers_events_from_1_in_order() {
        let mut log = CrewEventLog::new();
        assert_eq!(log.latest(), 0);
        assert_eq!(log.push(evp("p_a"), 0).seq, 1);
        assert_eq!(log.push(evp("p_b"), 0).seq, 2);
        assert_eq!(log.latest(), 2);
    }

    #[test]
    fn hands_back_only_what_came_after_since() {
        let mut log = CrewEventLog::new();
        log.push(evp("p_a"), 0);
        log.push(evp("p_b"), 0);
        log.push(evp("p_c"), 0);
        let page = log.since(1);
        assert_eq!(panes(&page), ["p_b", "p_c"]);
        assert_eq!(page.seq, 3);
        assert_eq!(page.dropped, 0);
    }

    #[test]
    fn filters_to_what_the_caller_may_see() {
        let mut log = CrewEventLog::new();
        log.push(ev("p_a", "c_a"), 0);
        log.push(ev("p_b", "c_b"), 0);
        assert_eq!(panes(&log.since_where(0, |e| e.crew == "c_b")), ["p_b"]);
    }

    #[test]
    fn keeps_only_the_newest_events_and_says_how_many_a_late_reader_missed() {
        let mut log = CrewEventLog::with_cap(3);
        for i in 1..=5 {
            log.push(evp(&format!("p_{i}")), 0);
        }
        let page = log.since(0);
        assert_eq!(page.events.iter().map(|e| e.seq).collect::<Vec<_>>(), [3, 4, 5]);
        assert_eq!(page.dropped, 2);
        assert_eq!(log.since(2).dropped, 0);
        assert_eq!(log.since(1).dropped, 1);
    }

    #[test]
    fn answers_a_wait_at_once_when_something_is_already_there() {
        let mut log = CrewEventLog::new();
        log.push(evp("p_a"), 0);
        let (s, rx) = settle();
        assert_eq!(log.wait(0, all(), s), None);
        assert_eq!(rx.try_recv().unwrap().events.len(), 1);
        assert_eq!(log.waiting(), 0);
    }

    #[test]
    fn holds_a_wait_until_the_next_event_then_wakes_it() {
        let mut log = CrewEventLog::new();
        log.push(evp("p_a"), 0);
        let (s, rx) = settle();
        assert!(log.wait(1, all(), s).is_some());
        assert_eq!(log.waiting(), 1);
        assert!(rx.try_recv().is_err());
        log.push(evp("p_b"), 0);
        assert_eq!(panes(&rx.try_recv().unwrap()), ["p_b"]);
        assert_eq!(log.waiting(), 0);
    }

    #[test]
    fn is_not_woken_by_an_event_it_may_not_see() {
        let mut log = CrewEventLog::new();
        let (s, rx) = settle();
        log.wait(0, Box::new(|e| e.crew == "c_mine"), s);
        log.push(ev("p_other", "c_other"), 0);
        assert!(rx.try_recv().is_err());
        log.push(ev("p_mine", "c_mine"), 0);
        assert_eq!(panes(&rx.try_recv().unwrap()), ["p_mine"]);
    }

    // Nothing happening is an answer, not an error.
    #[test]
    fn comes_back_empty_when_the_time_runs_out() {
        let mut log = CrewEventLog::new();
        let (s, rx) = settle();
        let id = log.wait(0, all(), s).unwrap();
        // The caller's timer firing.
        log.expire(id);
        let page = rx.try_recv().unwrap();
        assert_eq!(page.events, vec![]);
        assert_eq!(page.seq, 0);
        assert_eq!(log.waiting(), 0);
        // A second expiry (a timer racing a wake) does nothing.
        log.expire(id);
    }

    // listeners and recent

    #[test]
    fn tells_a_listener_about_every_push_until_it_unsubscribes() {
        let mut log = CrewEventLog::new();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let sink = heard.clone();
        let stop = log.listen(Box::new(move |e| sink.lock().unwrap().push(e.seq)));
        log.push(evp("p_a"), 0);
        log.push(evp("p_b"), 0);
        log.unlisten(stop);
        log.push(evp("p_c"), 0);
        assert_eq!(*heard.lock().unwrap(), [1, 2]);
    }

    // The panel's timeline: the last few, oldest first, never more than kept.
    #[test]
    fn recent_gives_the_newest_n_oldest_first() {
        let mut log = CrewEventLog::with_cap(3);
        for p in ["p_a", "p_b", "p_c", "p_d"] {
            log.push(evp(p), 0);
        }
        let names = |v: Vec<CrewEvent>| v.into_iter().map(|e| e.pane).collect::<Vec<_>>();
        assert_eq!(names(log.recent(2)), ["p_c", "p_d"]);
        assert_eq!(names(log.recent(20)), ["p_b", "p_c", "p_d"]);
        assert_eq!(log.recent(0), vec![]);
    }

    // first_words

    #[test]
    fn first_words_flattens_whitespace_and_shortens_long_text() {
        assert_eq!(first_words("one\n  two\tthree", FIRST_WORDS_MAX), "one two three");
        let long = first_words(&"x".repeat(200), FIRST_WORDS_MAX);
        assert_eq!(long.chars().count(), 80);
        assert!(long.ends_with('…'));
    }

    // event_text

    #[test]
    fn event_text_says_a_status_as_its_word_with_the_tool_asked_about() {
        assert_eq!(event_text(CrewEventKind::Status, Some("approval"), None, Some("Bash")), "approval: Bash");
        assert_eq!(event_text(CrewEventKind::Status, Some("idle"), None, None), "idle");
    }

    #[test]
    fn event_text_says_who_did_it_and_what() {
        assert_eq!(
            event_text(CrewEventKind::Sent, None, Some("@lead"), Some("run the tests")),
            "sent by @lead: run the tests"
        );
        assert_eq!(event_text(CrewEventKind::Paused, None, Some("you"), None), "paused by you");
        assert_eq!(event_text(CrewEventKind::Reported, None, None, Some("developer.md")), "filed developer.md");
    }

    #[test]
    fn status_words_are_the_ones_lc_ls_shows() {
        assert_eq!(status_word(PaneStatus::WaitingInput), "waiting");
        assert_eq!(status_word(PaneStatus::WaitingApproval), "approval");
    }
}
