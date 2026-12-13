//! A guess at what an agent without hooks is doing, from its terminal alone.
//!
//! Claude Code says what it is doing (agent_hooks, the transcript). Codex and
//! Gemini say nothing the app can hear, so for them the dot is an estimate, and
//! is shown as one (≈). The estimate is the one a person makes glancing at a
//! terminal:
//!
//!  - Output after Enter means it is `working`. Enter rather than any key: the
//!    echo of somebody typing is output after input too, and is not a turn.
//!  - Quiet for a few seconds with something prompt-like on its last line means
//!    the turn ended: `waiting-input`. A TUI agent mid-turn redraws a timer or a
//!    spinner every second, so quiet is most of the signal; the tail only moves
//!    the line: sooner under a prompt, later under "esc to interrupt".
//!  - The shell's own prompt coming back means the agent has gone: `idle`.
//!
//! It never says `waiting-approval`. A permission menu and a finished turn look
//! the same from here, and an answer typed on a guess could be "yes, always",
//! so the app never offers to approve on this estimate, and the babysitter
//! never acts on it.
//!
//! The rules are pure functions of a small state. `QuietWatcher` adds the
//! per-pane bookkeeping and deadlines; the caller owns the clock and calls
//! `poll` (the TS version used setTimeout, which is what made it hard to test).

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::types::PaneStatus;

/// Quiet long enough, with a prompt on the last line, to call the turn over.
pub const PROMPT_QUIET_MS: u64 = 2_500;
/// Quiet long enough to call it over on quiet alone, when nothing looks busy.
pub const QUIET_MS: u64 = 3_000;
/// Quiet while the screen still says it is busy. A working TUI redraws its
/// timer every second, so this much silence under "esc to interrupt" is a turn
/// that ended without wiping the line, or a frozen screen, not a turn running.
pub const BUSY_QUIET_MS: u64 = 8_000;
/// How much of the recent output is kept to judge the tail by, in chars.
const TAIL_CHARS: usize = 600;

// CSI, OSC (BEL or ST terminated), the lone two-byte escapes, and C0 controls but \t \n.
static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]|[\x00-\x08\x0b-\x1f\x7f]").unwrap()
});
/// A line that ends where something is waiting to be typed into.
static PROMPT_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[>›❯»$#%:?▌│]\s*$").unwrap());
/// Footer hints TUI agents draw under an empty input box.
static PROMPT_HINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:send|for shortcuts|type your message|ask codex|to quit|newline)\b").unwrap()
});
/// What TUI agents draw while a turn is under way.
static BUSY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)esc to (?:interrupt|cancel)|ctrl\+c to (?:interrupt|cancel)").unwrap());

#[derive(Clone, Debug)]
pub struct QuietState {
    pub status: PaneStatus,
    /// Enter was pressed and nothing has answered it yet.
    pub armed: bool,
    /// When the pane last printed, in ms.
    pub last_output: u64,
    /// The recent output with escapes removed.
    pub tail: String,
}

impl Default for QuietState {
    fn default() -> Self {
        Self { status: PaneStatus::Idle, armed: false, last_output: 0, tail: String::new() }
    }
}

/// The last `n` chars of `s`.
fn last_chars(s: &str, n: usize) -> &str {
    match s.char_indices().rev().nth(n.saturating_sub(1)) {
        Some((i, _)) if n > 0 => &s[i..],
        _ if n == 0 => "",
        _ => s,
    }
}

/// Terminal output as text: escapes stripped, carriage returns made line breaks.
pub fn plain_text(data: &str) -> String {
    ANSI.replace_all(data, |c: &regex::Captures| if &c[0] == "\r" { "\n" } else { "" })
        .replace('\r', "\n")
}

/// The last line with anything on it.
fn last_line(tail: &str) -> &str {
    tail.split('\n').rev().map(str::trim_end).find(|l| !l.trim().is_empty()).unwrap_or("")
}

/// The tail reads like an agent waiting to be typed into.
pub fn prompt_like(tail: &str) -> bool {
    let line = last_line(tail);
    PROMPT_END.is_match(line) || PROMPT_HINT.is_match(line) || PROMPT_HINT.is_match(last_chars(tail, 200))
}

/// The tail says a turn is still running.
pub fn busy_tail(tail: &str) -> bool {
    BUSY.is_match(last_chars(tail, 300))
}

/// How long quiet has to last before the turn counts as over: shorter with a
/// prompt in view, a little longer on quiet alone, and longest while the screen
/// still says it is busy.
pub fn settle_delay(tail: &str) -> u64 {
    if busy_tail(tail) {
        BUSY_QUIET_MS
    } else if prompt_like(tail) {
        PROMPT_QUIET_MS
    } else {
        QUIET_MS
    }
}

/// Something was typed. Only Enter starts a turn.
pub fn note_input(s: &mut QuietState, data: &str) {
    if data.contains(['\r', '\n']) {
        s.armed = true;
    }
}

/// The pane printed. Returns the new status when this changes it. Output with
/// nothing typed before it (a redraw on resize, a clock) changes nothing.
pub fn note_output(s: &mut QuietState, data: &str, now: u64) -> Option<PaneStatus> {
    s.last_output = now;
    let text = plain_text(data);
    if !text.is_empty() {
        s.tail.push_str(&text);
        s.tail = last_chars(&s.tail, TAIL_CHARS).to_string();
    }
    if !s.armed {
        return None;
    }
    s.armed = false;
    if s.status == PaneStatus::Working {
        return None;
    }
    s.status = PaneStatus::Working;
    Some(PaneStatus::Working)
}

/// Whether the turn has gone quiet enough to be over. Returns the new status.
pub fn settle(s: &mut QuietState, now: u64) -> Option<PaneStatus> {
    if s.status != PaneStatus::Working || now.saturating_sub(s.last_output) < settle_delay(&s.tail) {
        return None;
    }
    s.status = PaneStatus::WaitingInput;
    Some(PaneStatus::WaitingInput)
}

/// The shell's prompt is back, so the agent has exited.
pub fn note_prompt(s: &mut QuietState) -> Option<PaneStatus> {
    s.armed = false;
    s.tail.clear();
    if s.status == PaneStatus::Idle {
        return None;
    }
    s.status = PaneStatus::Idle;
    Some(PaneStatus::Idle)
}

struct Pane {
    state: QuietState,
    /// When `settle` is next worth asking; restarted by every bit of output.
    deadline: Option<u64>,
}

/// The panes. The pty layer feeds it only the panes opened for an agent whose
/// adapter says `heuristic`. Every method returns the changes it caused.
#[derive(Default)]
pub struct QuietWatcher {
    panes: HashMap<String, Pane>,
}

impl QuietWatcher {
    pub fn watch(&mut self, pane_id: &str) {
        self.panes.insert(pane_id.to_string(), Pane { state: QuietState::default(), deadline: None });
    }

    pub fn watching(&self, pane_id: &str) -> bool {
        self.panes.contains_key(pane_id)
    }

    pub fn input(&mut self, pane_id: &str, data: &str) {
        if let Some(p) = self.panes.get_mut(pane_id) {
            note_input(&mut p.state, data);
        }
    }

    pub fn output(&mut self, pane_id: &str, data: &str, now: u64) -> Option<PaneStatus> {
        let p = self.panes.get_mut(pane_id)?;
        let changed = note_output(&mut p.state, data, now);
        if p.state.status == PaneStatus::Working {
            p.deadline = Some(now + settle_delay(&p.state.tail));
        }
        changed
    }

    pub fn prompt(&mut self, pane_id: &str) -> Option<PaneStatus> {
        let p = self.panes.get_mut(pane_id)?;
        p.deadline = None;
        note_prompt(&mut p.state)
    }

    pub fn forget(&mut self, pane_id: &str) {
        self.panes.remove(pane_id);
    }

    pub fn stop_all(&mut self) {
        self.panes.clear();
    }

    /// The earliest moment `poll` could report something, for the caller's timer.
    pub fn next_deadline(&self) -> Option<u64> {
        self.panes.values().filter_map(|p| p.deadline).min()
    }

    /// Settle every pane whose quiet has lasted long enough.
    pub fn poll(&mut self, now: u64) -> Vec<(String, PaneStatus)> {
        let mut out = Vec::new();
        for (id, p) in &mut self.panes {
            if p.deadline.is_some_and(|d| d <= now) {
                p.deadline = None;
                if let Some(s) = settle(&mut p.state, now) {
                    out.push((id.clone(), s));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PaneStatus::*;

    fn armed() -> QuietState {
        let mut s = QuietState::default();
        note_input(&mut s, "\r");
        s
    }

    #[test]
    fn ignores_output_nobody_asked_for() {
        let mut s = QuietState::default();
        assert_eq!(note_output(&mut s, "redraw", 0), None);
        assert_eq!(s.status, Idle);
    }

    #[test]
    fn ignores_typing_until_enter() {
        let mut s = QuietState::default();
        note_input(&mut s, "h");
        assert_eq!(note_output(&mut s, "h", 0), None);
        note_input(&mut s, "\r");
        assert_eq!(note_output(&mut s, "thinking…", 10), Some(Working));
    }

    #[test]
    fn reports_working_once_however_much_it_prints() {
        let mut s = QuietState::default();
        note_input(&mut s, "go\r");
        assert_eq!(note_output(&mut s, "a", 0), Some(Working));
        note_input(&mut s, "\r");
        assert_eq!(note_output(&mut s, "b", 5), None);
    }

    #[test]
    fn calls_the_turn_over_after_quiet_under_a_prompt() {
        let mut s = armed();
        note_output(&mut s, "Done.\n› ", 1000);
        assert_eq!(settle(&mut s, 1000 + PROMPT_QUIET_MS - 1), None);
        assert_eq!(settle(&mut s, 1000 + PROMPT_QUIET_MS), Some(WaitingInput));
        assert_eq!(settle(&mut s, 1000 + PROMPT_QUIET_MS + 50), None);
    }

    #[test]
    fn waits_longer_on_quiet_alone() {
        let mut s = armed();
        note_output(&mut s, "compiling module 3 of 9", 0);
        assert_eq!(settle(&mut s, PROMPT_QUIET_MS), None);
        assert_eq!(settle(&mut s, QUIET_MS), Some(WaitingInput));
    }

    #[test]
    fn waits_longest_while_the_screen_says_it_is_busy() {
        let mut s = armed();
        note_output(&mut s, "Working (4s • esc to interrupt)", 0);
        assert_eq!(settle(&mut s, QUIET_MS), None);
        assert_eq!(settle(&mut s, BUSY_QUIET_MS), Some(WaitingInput));
    }

    #[test]
    fn starts_the_next_turn_on_the_next_enter() {
        let mut s = armed();
        note_output(&mut s, "> ", 0);
        settle(&mut s, PROMPT_QUIET_MS);
        assert_eq!(note_output(&mut s, "cursor blink redraw", PROMPT_QUIET_MS + 10), None);
        note_input(&mut s, "next\r");
        assert_eq!(note_output(&mut s, "ok", PROMPT_QUIET_MS + 20), Some(Working));
    }

    #[test]
    fn goes_idle_when_the_shell_prompt_comes_back_and_only_once() {
        let mut s = armed();
        note_output(&mut s, "x", 0);
        assert_eq!(note_prompt(&mut s), Some(Idle));
        assert_eq!(note_prompt(&mut s), None);
        assert!(!s.armed);
    }

    #[test]
    fn never_says_waiting_approval() {
        let mut s = armed();
        note_output(&mut s, "Allow command? (y/n) ", 0);
        assert_eq!(settle(&mut s, BUSY_QUIET_MS), Some(WaitingInput));
    }

    #[test]
    fn strips_escapes_and_turns_carriage_returns_into_line_breaks() {
        assert_eq!(plain_text("\x1b[1;32mok\x1b[0m\r\n\x1b]0;title\x07> "), "ok\n\n> ");
    }

    #[test]
    fn reads_prompts() {
        for tail in ["› ", "> ", "❯", "user@host:~$ ", "PS C:\\repo> ", "⏎ send   ⌃J newline", "? for shortcuts", "Type your message or @path/to/file"] {
            assert!(prompt_like(&format!("some answer\n{tail}")), "{tail:?}");
        }
        for tail in ["compiling module 3 of 9", "Running tests", ""] {
            assert!(!prompt_like(&format!("header\n{tail}")), "{tail:?}");
        }
        assert!(prompt_like("> \n\n   \n"));
    }

    #[test]
    fn knows_a_busy_footer() {
        assert!(busy_tail("Working (12s • esc to interrupt)"));
        assert!(busy_tail("⠋ Thinking (esc to cancel, 3s)"));
        assert!(!busy_tail("all done"));
        assert_eq!(settle_delay("esc to interrupt"), BUSY_QUIET_MS);
    }

    #[test]
    fn tail_keeps_only_the_last_chars_on_a_char_boundary() {
        let mut s = QuietState::default();
        note_output(&mut s, &"é".repeat(TAIL_CHARS + 10), 0);
        assert_eq!(s.tail.chars().count(), TAIL_CHARS);
    }

    #[test]
    fn watcher_reports_a_turn_start_and_its_end_on_the_clock() {
        let mut w = QuietWatcher::default();
        w.watch("p1");
        w.input("p1", "go\r");
        assert_eq!(w.output("p1", "answer\n> ", 0), Some(Working));
        assert_eq!(w.next_deadline(), Some(PROMPT_QUIET_MS));
        assert!(w.poll(PROMPT_QUIET_MS - 1).is_empty());
        assert_eq!(w.poll(PROMPT_QUIET_MS), [("p1".to_string(), WaitingInput)]);
    }

    #[test]
    fn watcher_restarts_the_clock_on_every_bit_of_output() {
        let mut w = QuietWatcher::default();
        w.watch("p1");
        w.input("p1", "\r");
        w.output("p1", "tick", 0);
        w.output("p1", "tock", QUIET_MS - 100);
        assert!(w.poll(2 * QUIET_MS - 200).is_empty());
        assert_eq!(w.poll(2 * QUIET_MS - 100), [("p1".to_string(), WaitingInput)]);
    }

    #[test]
    fn watcher_ignores_panes_it_is_not_watching_and_forgets_ones_it_was() {
        let mut w = QuietWatcher::default();
        w.input("p2", "\r");
        assert_eq!(w.output("p2", "x", 0), None);
        w.watch("p1");
        w.input("p1", "\r");
        assert_eq!(w.output("p1", "x", 0), Some(Working));
        w.forget("p1");
        assert!(w.poll(BUSY_QUIET_MS).is_empty());
        assert!(!w.watching("p1"));
    }

    #[test]
    fn watcher_goes_idle_at_the_shell_prompt_and_cancels_the_clock() {
        let mut w = QuietWatcher::default();
        w.watch("p1");
        w.input("p1", "\r");
        w.output("p1", "x", 0);
        assert_eq!(w.prompt("p1"), Some(Idle));
        assert!(w.poll(BUSY_QUIET_MS).is_empty());
        assert_eq!(w.next_deadline(), None);
    }
}
