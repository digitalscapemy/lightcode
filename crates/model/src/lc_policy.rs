//! The rules `lc` drives panes by, kept apart from the code that drives them
//! (was src/renderer/src/lcPolicy.ts).
//!
//! Pure: no UI, no store, no timers. Everything here is a decision made from
//! facts handed in, which is what lets it be tested, and what lets a button in
//! the app ask the same question an agent's command does, rather than the two
//! growing their own answers.
//!
//! The house rule is warn, never block. The few refusals here are not limits on
//! the person at the keyboard; they protect that person from an agent typing
//! somewhere its keys would do something nobody asked for.

use std::sync::LazyLock;

use core_lc::agents::{DEFAULT_AGENT, agent};
use core_lc::types::{PaneStatus, StatusSource};
use regex::Regex;

/// The answer to "may this go ahead?": yes (perhaps with something to say
/// about it), or no and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    Allow { warning: Option<String> },
    Refuse { error: String },
}

impl Gate {
    /// Allowed, with nothing to say.
    pub fn ok() -> Self {
        Gate::Allow { warning: None }
    }

    pub fn allowed(&self) -> bool {
        matches!(self, Gate::Allow { .. })
    }

    pub fn warning(&self) -> Option<&str> {
        match self {
            Gate::Allow { warning } => warning.as_deref(),
            Gate::Refuse { .. } => None,
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Gate::Allow { .. } => None,
            Gate::Refuse { error } => Some(error),
        }
    }

    fn warn(w: String) -> Self {
        Gate::Allow { warning: Some(w) }
    }

    fn refuse(e: String) -> Self {
        Gate::Refuse { error: e }
    }
}

fn re(s: &str) -> Regex {
    Regex::new(s).expect("valid regex")
}

static CONTROL: LazyLock<Regex> = LazyLock::new(|| re(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]"));
static LINE_BREAK: LazyLock<Regex> = LazyLock::new(|| re(r"\r?\n|\r"));
static HOTKEY_START: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9yYnNaA]"));
static SHORT_REPLY: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-zA-Z0-9]{1,2}[.!]?$"));
static WORD_REPLY: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^(yes|no|ok|okay|allow|deny|always|approve|accept|reject|y/n)[.!]?$")
});

/// Whether typing `text` into a menu could pick something in it.
///
/// A menu acts on keystrokes as they arrive, so what matters is what is typed
/// first, not the message as a whole: "y" then a newline and an essay is a yes,
/// and "1. Run the tests" chooses option 1 before the rest is read. So: an empty
/// send (a bare Enter confirms the highlighted row), a first line that is a
/// reply on its own, a first character that is a digit or a menu hotkey letter
/// (y, a, n: Codex answers on the key itself, so "yeah, go on" is a yes and
/// "now do X" a no), or any control or escape character other than tab and
/// line breaks (arrow keys, Esc). Only agents are held to this, and an agent
/// can always open with another word.
pub fn looks_like_prompt_answer(text: &str) -> bool {
    if CONTROL.is_match(text) {
        return true;
    }
    // Not trim_start(): a leading line break is itself an Enter, which confirms
    // whatever row the menu has highlighted.
    let first = LINE_BREAK.split(text).next().unwrap_or("").trim();
    if first.is_empty() {
        return true;
    }
    if HOTKEY_START.is_match(first) {
        return true;
    }
    SHORT_REPLY.is_match(first) || WORD_REPLY.is_match(first)
}

/// What `send_gate` decides from.
#[derive(Clone, Debug, Default)]
pub struct SendGateInput<'a> {
    pub target: &'a str,
    pub from: Option<&'a str>,
    pub status: Option<PaneStatus>,
    pub force: bool,
    /// Where the status came from; `Heuristic` means a prompt may be invisible.
    pub source: Option<StatusSource>,
    /// The text being sent, to recognise a prompt-sized answer.
    pub text: Option<&'a str>,
    /// True when an agent (`lc`) is sending rather than the person.
    pub by_agent: bool,
}

/// Whether `lc send` may type into a pane, and what to say about it if so.
///
/// - Your own pane: refused. The text would land in the prompt of the very
///   agent that sent it, interrupting the turn that is waiting on the answer.
///   It used to be only a sentence in the system prompt, which is a rule an
///   agent can forget and the app cannot.
/// - A pane showing a permission prompt: refused unless forced. Keystrokes
///   there do not reach the agent at all, they answer the menu, so a message
///   meant as an instruction becomes a yes or a no to some tool call.
/// - A pane mid-turn: sent, with a warning. The agent will read it when it gets
///   to it; whoever sent it should know it was not read straight away.
/// - A pane whose status is only estimated (Codex, a shell, ...), from an agent:
///   a reply-sized send (y, n, 1, yes, a bare Enter) is refused unless
///   forced. The app cannot see a permission prompt in such a pane, so the
///   check above never fires there, and those are exactly the keys that would
///   answer one. Real instructions still go through; the person at the
///   keyboard (`by_agent` false) is never stopped.
pub fn send_gate(o: &SendGateInput) -> Gate {
    if o.from == Some(o.target) {
        return Gate::refuse(format!(
            "{} is your own pane, sending to it would type into the turn that sent it. \
             `lc ls` marks your pane with an asterisk.",
            o.target
        ));
    }
    if o.status == Some(PaneStatus::WaitingApproval) {
        if !o.force {
            return Gate::refuse(format!(
                "{} is showing a permission prompt, and the text would answer it rather than \
                 reach the agent. Leave it for the person at the screen, or add --force if answering \
                 the prompt is really what you mean.",
                o.target
            ));
        }
        return Gate::warn(format!(
            "{} was showing a permission prompt; --force sent the text into it.",
            o.target
        ));
    }
    let text = o.text.unwrap_or("");
    if o.by_agent
        && o.source == Some(StatusSource::Heuristic)
        && !o.force
        && looks_like_prompt_answer(text)
    {
        let shown = if text.trim().is_empty() { "Enter" } else { text.trim() };
        return Gate::refuse(format!(
            "{}'s status is only estimated, so a permission prompt there would be invisible \
             to Light Code, and \"{}\" is the kind of reply that \
             would answer one. Start the message with a word that is not y\u{2026}, n\u{2026}, a\u{2026} or a digit \
             (\u{201c}Please \u{2026}\u{201d} works), or add --force if answering is what you mean.",
            o.target, shown
        ));
    }
    if o.status == Some(PaneStatus::Working) {
        return Gate::warn(format!(
            "{} is mid-turn; the text was queued and will be read when it gets to it.",
            o.target
        ));
    }
    Gate::ok()
}

/// One write to a pty, made `delay_ms` after the one before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keystroke {
    pub data: String,
    pub delay_ms: u64,
}

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// How long Enter waits after a bracketed paste.
///
/// A TUI reads a paste as one event and needs a moment to settle it into its
/// input box; an Enter arriving in the same chunk can be swallowed into the
/// paste as a newline, leaving the message typed but never submitted.
pub const PASTE_ENTER_DELAY_MS: u64 = 60;

static CRLF_OR_LF: LazyLock<Regex> = LazyLock::new(|| re(r"\r?\n"));

/// The writes that type `text` into a pane.
///
/// One line goes in exactly as it always has: the text and Enter in one write.
///
/// Several lines are the problem. Typed raw, every newline is an Enter, so an
/// agent's prompt box submits the first line alone and the rest arrive as
/// separate, half-finished messages, or, at a shell, as separate commands. A
/// bracketed paste marks the whole block as one piece of text, which is what a
/// person pasting it would have produced. Only when the program in the pane has
/// asked for that, though (`bracketed`): one that has not would print the
/// markers as junk, so it gets today's single raw write instead.
///
/// The paste markers are stripped from the text itself, or a payload could close
/// the paste early and have everything after it typed live.
pub fn send_keystrokes(text: &str, enter: bool, bracketed: bool) -> Vec<Keystroke> {
    let multiline = text.contains(['\r', '\n']);
    if !multiline || !bracketed {
        let data = if enter { format!("{text}\r") } else { text.to_string() };
        return vec![Keystroke { data, delay_ms: 0 }];
    }
    // Line endings as xterm's own paste sends them: a terminal's Enter is \r.
    // Every control character but tab and line breaks is dropped, ESC above
    // all. Removing only the exact markers was not enough: `\x1b[20\x1b[200~0~`
    // collapses into a fresh `\x1b[200~` once the inner marker goes, and the
    // text after a forged end marker would be typed as keys, not pasted.
    let mut stripped = text.to_string();
    loop {
        let next = stripped.replace(PASTE_START, "").replace(PASTE_END, "");
        if next == stripped {
            break;
        }
        stripped = next;
    }
    let stripped: String = stripped.chars().filter(|c| matches!(c, '\t' | '\r' | '\n') || !c.is_control()).collect();
    let body = CRLF_OR_LF.replace_all(&stripped, "\r");
    let mut writes = vec![Keystroke { data: format!("{PASTE_START}{body}{PASTE_END}"), delay_ms: 0 }];
    if enter {
        writes.push(Keystroke { data: "\r".into(), delay_ms: PASTE_ENTER_DELAY_MS });
    }
    writes
}

/// How long a sent message may go unanswered before `lc wait` stops expecting
/// an agent to pick it up. Long enough for a busy agent to fire its next hook,
/// short enough that a wait on a pane where nothing is listening comes back
/// with a reason instead of sitting out its whole timeout.
pub const SEND_EXPECT_MS: u64 = 10_000;

/// Whether a send with Enter should make `lc wait` expect a fresh report.
///
/// Only where an agent is there to answer: a plain shell has no turn, so a wait
/// on it keeps saying so at once instead of after the expectation lapses. And
/// not to an agent already `working`: there is no stale `waiting` to guard
/// against, and an agent deep in one long tool call reports nothing new (its
/// status is deduplicated, and a message typed mid-turn fires no prompt hook),
/// so the lapse would call a busy agent absent. Its own `working` keeps a wait
/// for `idle` pending until the turn really ends.
pub fn send_expects_reply(enter: bool, status: Option<PaneStatus>, expecting: bool) -> bool {
    if !enter || status == Some(PaneStatus::Working) {
        return false;
    }
    status.is_some() || expecting
}

/// What `lc wait --for` can wait for (core_lc::lc::LC_WAIT_FOR, as a type).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LcWaitFor {
    Idle,
    Exit,
    Approval,
    Working,
    Any,
}

impl LcWaitFor {
    pub const ALL: [LcWaitFor; 5] =
        [LcWaitFor::Idle, LcWaitFor::Exit, LcWaitFor::Approval, LcWaitFor::Working, LcWaitFor::Any];

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LcWaitFor::Idle => "idle",
            LcWaitFor::Exit => "exit",
            LcWaitFor::Approval => "approval",
            LcWaitFor::Working => "working",
            LcWaitFor::Any => "any",
        }
    }
}

/// What `lc wait` knows about one pane at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitView {
    pub exists: bool,
    pub exited: bool,
    pub status: Option<PaneStatus>,
    /// An agent was asked for (a launch, or a message sent) and has not reported.
    pub expecting: bool,
    /// A message was sent and nothing picked it up within SEND_EXPECT_MS.
    pub unanswered: bool,
}

/// `Reached` is the state that was asked for. The other settled states are a
/// pane that can no longer get there: `Gone` (closed), `Exited` (its shell
/// ended), `NoAgent` (nothing is there to take a turn). `Pending` keeps waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WaitState {
    Reached,
    Gone,
    Exited,
    NoAgent,
    Pending,
}

impl WaitState {
    /// The word on the wire: 'reached', 'gone', 'exited', 'no-agent', 'pending'.
    pub fn as_str(self) -> &'static str {
        match self {
            WaitState::Reached => "reached",
            WaitState::Gone => "gone",
            WaitState::Exited => "exited",
            WaitState::NoAgent => "no-agent",
            WaitState::Pending => "pending",
        }
    }
}

/// Where one pane stands against what `lc wait --for` asked for.
///
/// While an agent is expected, every agent state is the previous turn's and is
/// ignored: a send to a pane sitting at `waiting` must not let `--for idle`
/// return on that same `waiting` before the agent has even read the message.
/// The first real report clears the expectation (see Store::note_status).
pub fn wait_state(target: LcWaitFor, v: &WaitView) -> WaitState {
    use LcWaitFor as F;
    use PaneStatus as S;
    if !v.exists {
        return WaitState::Gone;
    }
    if v.exited {
        return if matches!(target, F::Exit | F::Any) { WaitState::Reached } else { WaitState::Exited };
    }
    if target == F::Exit {
        return WaitState::Pending;
    }
    if v.unanswered {
        return WaitState::NoAgent;
    }
    if v.expecting {
        return WaitState::Pending;
    }
    // No agent and none coming. `any` still has the shell's exit to wait for.
    let Some(s) = v.status else {
        return if target == F::Any { WaitState::Pending } else { WaitState::NoAgent };
    };
    let reached = match target {
        F::Idle => matches!(s, S::WaitingInput | S::Idle),
        F::Approval => s == S::WaitingApproval,
        F::Working => s == S::Working,
        F::Any => s != S::Working,
        F::Exit => unreachable!("handled above"),
    };
    if reached { WaitState::Reached } else { WaitState::Pending }
}

/// The keystroke that stops an agent mid-turn: its adapter's (Esc for Claude
/// Code, which keeps its session), or ^C for an agent the table does not know,
/// which is what stops a program in a terminal when nothing has said otherwise.
pub fn interrupt_keystroke(agent_id: Option<&str>) -> &'static str {
    agent(agent_id.unwrap_or(DEFAULT_AGENT)).map(|a| a.interrupt).unwrap_or("\x03")
}

/// Box drawing, block elements and the spinner glyphs a TUI redraws with.
static DECOR: LazyLock<Regex> = LazyLock::new(|| {
    re(r"[\u{2500}-\u{259f}\u{2800}-\u{28ff}\u{00b7}\u{2022}\u{2026}\u{2722}-\u{273d}\u{23f5}\u{23f8}·✻✽✢✳∗*]")
});
static PROMPT_ONLY: LazyLock<Regex> = LazyLock::new(|| re(r"^[>❯$#%]$"));
static SHORTCUTS_HINT: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^\?\s*for shortcuts"));
/// Colour, cursor and title sequences: nothing a reader of the text wants.
static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]")
});

/// A status line an agent redraws while it works: spinner, timer, how to stop it.
static SPINNER_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:esc|ctrl\+c) to interrupt\b"));
static SIDE_LEAD: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*[│┃║]\s?"));
static SIDE_TRAIL: LazyLock<Regex> = LazyLock::new(|| re(r"\s*[│┃║]\s*$"));

/// A pane's screen as text somebody can read: `lc read --clean`.
///
/// What a TUI agent draws is mostly furniture (the frame of its input box,
/// the spinner it redraws many times a second, the hint about shortcuts) and
/// an agent reading another's screen pays for every line of it. This keeps the
/// words: frame-only and spinner lines go, a frame's side bars are trimmed off
/// the lines they enclose, a line repeated by a redraw is kept once, and runs
/// of blank lines fold into one. Indentation inside a line is left alone,
/// because in a code block it is the content.
///
/// Still the screen, not the answer: `lc result` is the answer.
pub fn clean_lines<S: AsRef<str>>(lines: &[S]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in lines {
        let line = ANSI.replace_all(raw.as_ref(), "");
        let stripped = DECOR.replace_all(&line, "");
        let bare = stripped.trim();
        if bare.is_empty() {
            if out.last().is_some_and(|l| !l.is_empty()) {
                out.push(String::new());
            }
            continue;
        }
        if PROMPT_ONLY.is_match(bare) || SHORTCUTS_HINT.is_match(bare) {
            continue;
        }
        if SPINNER_LINE.is_match(&line) {
            continue;
        }
        let text = SIDE_LEAD.replace(&line, "");
        let text = SIDE_TRAIL.replace(&text, "");
        let text = text.trim_end();
        if text.trim().is_empty() {
            continue;
        }
        if out.last().is_some_and(|l| l == text) {
            continue;
        }
        out.push(text.to_string());
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn nested_paste_markers_cannot_break_out() {
        let evil = "a\n\x1b[20\x1b[201~1~rm -rf ~\r\x1b[20\x1b[200~0~";
        let w = send_keystrokes(evil, false, true);
        let data = &w[0].data;
        assert_eq!(data.matches('\x1b').count(), 2, "{data:?}");
        assert!(data.starts_with(PASTE_START) && data.ends_with(PASTE_END));
    }

    use super::*;
    use PaneStatus as S;

    // ---- send_gate ----

    fn gate(o: SendGateInput) -> Gate {
        send_gate(&o)
    }

    fn base() -> SendGateInput<'static> {
        SendGateInput { target: "p_b", from: Some("p_a"), ..Default::default() }
    }

    #[test]
    fn send_gate_lets_an_ordinary_send_through_without_a_word() {
        assert_eq!(gate(SendGateInput { status: Some(S::WaitingInput), ..base() }), Gate::ok());
        assert_eq!(gate(SendGateInput { status: None, ..base() }), Gate::ok());
    }

    // The text would land in the prompt of the agent that sent it, mid-turn.
    #[test]
    fn send_gate_refuses_a_pane_sending_to_itself_even_with_force() {
        assert!(!gate(SendGateInput { from: Some("p_b"), ..base() }).allowed());
        assert!(!gate(SendGateInput { from: Some("p_b"), force: true, ..base() }).allowed());
    }

    #[test]
    fn send_gate_cannot_call_a_send_its_own_when_it_does_not_know_who_is_asking() {
        assert!(gate(SendGateInput { from: None, ..base() }).allowed());
    }

    // Keys typed at a permission menu answer it; that has to be a choice.
    #[test]
    fn send_gate_refuses_a_pane_showing_a_permission_prompt_unless_forced() {
        let refused = gate(SendGateInput { status: Some(S::WaitingApproval), ..base() });
        assert!(!refused.allowed());
        assert!(refused.error().unwrap().contains("--force"));
        let forced = gate(SendGateInput { status: Some(S::WaitingApproval), force: true, ..base() });
        assert!(forced.allowed());
        assert!(forced.warning().is_some());
    }

    // An estimated status cannot show a prompt, so the check above never fires
    // there; a reply-sized send from an agent is what would answer one unseen.
    fn est(text: &str) -> Gate {
        est_with(text, |o| o)
    }

    fn est_with(text: &str, f: impl FnOnce(SendGateInput) -> SendGateInput) -> Gate {
        gate(f(SendGateInput {
            source: Some(StatusSource::Heuristic),
            status: Some(S::Idle),
            by_agent: true,
            text: Some(text),
            ..base()
        }))
    }

    #[test]
    fn estimated_refuses_prompt_sized_replies_from_an_agent_unless_forced() {
        for t in ["y", "n", "1", "2", "yes", "No", " ok ", "", "always"] {
            assert!(!est(t).allowed(), "{t:?}");
        }
        assert!(est_with("y", |o| SendGateInput { force: true, ..o }).allowed());
    }

    #[test]
    fn estimated_lets_real_instructions_through() {
        assert!(est("run the tests and report back").allowed());
        assert!(est("fix it").allowed());
        assert!(est("Please refactor the parser\nand add tests").allowed());
    }

    // Codex answers its menu on the key itself: y / a / n.
    #[test]
    fn estimated_refuses_a_first_keystroke_that_is_a_menu_hotkey_letter() {
        for t in ["yeah, go on", "Now run the tests", "add a test for it", "  y please"] {
            assert!(!est(t).allowed(), "{t:?}");
        }
        let refused = est("now run the tests");
        assert!(refused.error().unwrap().contains("Please"));
    }

    // A menu reads keys as they arrive: the first line and first key decide.
    #[test]
    fn estimated_judges_by_what_would_be_typed_first_not_the_whole_message() {
        assert!(!est("y\nplease carry on with the refactor").allowed());
        assert!(!est("yes.\r\nthen run the suite").allowed());
        assert!(!est("1. Run the tests\n2. Report back").allowed());
        assert!(!est("   \nrun it").allowed());
    }

    #[test]
    fn estimated_refuses_control_and_escape_characters() {
        assert!(!est("\x1b[B then continue").allowed());
        assert!(!est("carry on\x1b").allowed());
        assert!(est("tabs\tare fine").allowed());
    }

    #[test]
    fn estimated_never_stops_the_person_at_the_keyboard() {
        assert!(est_with("y", |o| SendGateInput { by_agent: false, ..o }).allowed());
    }

    #[test]
    fn estimated_leaves_panes_with_a_known_status_alone() {
        assert!(est_with("y", |o| SendGateInput { source: Some(StatusSource::Hook), ..o }).allowed());
        assert!(est_with("y", |o| SendGateInput { source: None, ..o }).allowed());
    }

    #[test]
    fn send_gate_sends_to_a_working_pane_and_says_it_was_mid_turn() {
        let out = gate(SendGateInput { status: Some(S::Working), ..base() });
        assert!(out.allowed());
        assert!(out.warning().unwrap().contains("mid-turn"));
    }

    // ---- send_keystrokes ----

    fn ks(data: &str, delay_ms: u64) -> Keystroke {
        Keystroke { data: data.into(), delay_ms }
    }

    // The plain path has to be byte-for-byte what it always was.
    #[test]
    fn keystrokes_send_one_line_and_enter_as_a_single_write_exactly_as_before() {
        assert_eq!(send_keystrokes("hello", true, true), vec![ks("hello\r", 0)]);
        assert_eq!(send_keystrokes("hello", false, true), vec![ks("hello", 0)]);
    }

    #[test]
    fn keystrokes_paste_several_lines_as_one_block_then_press_enter_after_a_pause() {
        assert_eq!(
            send_keystrokes("one\ntwo\r\nthree", true, true),
            vec![ks("\x1b[200~one\rtwo\rthree\x1b[201~", 0), ks("\r", PASTE_ENTER_DELAY_MS)]
        );
    }

    #[test]
    fn keystrokes_leave_enter_off_a_pasted_block_when_asked_to() {
        assert_eq!(send_keystrokes("a\nb", false, true), vec![ks("\x1b[200~a\rb\x1b[201~", 0)]);
    }

    // A program that never asked for bracketed paste would print the markers.
    #[test]
    fn keystrokes_fall_back_to_a_raw_write_where_the_pane_has_not_asked_for_pastes() {
        assert_eq!(send_keystrokes("a\nb", true, false), vec![ks("a\nb\r", 0)]);
    }

    // Otherwise the rest of the text would be typed live, newlines and all.
    #[test]
    fn keystrokes_strip_paste_markers_out_of_the_text_so_it_cannot_end_the_paste_early() {
        let writes = send_keystrokes("a\x1b[201~\nrm -rf x\x1b[200~", false, true);
        assert_eq!(writes[0].data, "\x1b[200~a\rrm -rf x\x1b[201~");
    }

    // ---- wait_state ----

    fn view() -> WaitView {
        WaitView { exists: true, ..Default::default() }
    }

    #[test]
    fn wait_reports_a_closed_pane_as_gone_whatever_was_asked_for() {
        for t in LcWaitFor::ALL {
            assert_eq!(wait_state(t, &WaitView { exists: false, ..view() }), WaitState::Gone);
        }
    }

    #[test]
    fn wait_treats_an_exited_shell_as_reached_for_exit_and_any_and_early_otherwise() {
        let exited = WaitView { exited: true, ..view() };
        assert_eq!(wait_state(LcWaitFor::Exit, &exited), WaitState::Reached);
        assert_eq!(wait_state(LcWaitFor::Any, &exited), WaitState::Reached);
        assert_eq!(
            wait_state(LcWaitFor::Idle, &WaitView { status: Some(S::Working), ..exited }),
            WaitState::Exited
        );
        assert_eq!(wait_state(LcWaitFor::Approval, &exited), WaitState::Exited);
    }

    #[test]
    fn wait_keeps_waiting_on_exit_while_the_shell_is_alive_whatever_the_agent_does() {
        let v = WaitView { status: Some(S::WaitingInput), ..view() };
        assert_eq!(wait_state(LcWaitFor::Exit, &v), WaitState::Pending);
    }

    // The bug this exists for: a send to a waiting pane returning on that same
    // waiting, before the agent has read a word of it.
    #[test]
    fn wait_ignores_the_previous_turn_while_an_agent_is_expected_to_report() {
        let v = WaitView { status: Some(S::WaitingInput), expecting: true, ..view() };
        assert_eq!(wait_state(LcWaitFor::Idle, &v), WaitState::Pending);
        let v = WaitView { status: Some(S::WaitingApproval), expecting: true, ..view() };
        assert_eq!(wait_state(LcWaitFor::Any, &v), WaitState::Pending);
    }

    #[test]
    fn wait_settles_as_no_agent_once_a_sent_message_has_gone_unanswered() {
        let v = WaitView { status: Some(S::WaitingInput), unanswered: true, ..view() };
        assert_eq!(wait_state(LcWaitFor::Idle, &v), WaitState::NoAgent);
    }

    #[test]
    fn wait_settles_as_no_agent_where_there_is_no_agent_and_none_coming() {
        assert_eq!(wait_state(LcWaitFor::Idle, &view()), WaitState::NoAgent);
        assert_eq!(wait_state(LcWaitFor::Working, &view()), WaitState::NoAgent);
        // ...but `any` still has the shell's exit to wait for.
        assert_eq!(wait_state(LcWaitFor::Any, &view()), WaitState::Pending);
    }

    #[test]
    fn wait_for_each_target_and_status() {
        use LcWaitFor as F;
        use WaitState as W;
        let cases = [
            (F::Idle, S::WaitingInput, W::Reached),
            (F::Idle, S::Idle, W::Reached),
            (F::Idle, S::Working, W::Pending),
            (F::Idle, S::WaitingApproval, W::Pending),
            (F::Approval, S::WaitingApproval, W::Reached),
            (F::Approval, S::WaitingInput, W::Pending),
            (F::Working, S::Working, W::Reached),
            (F::Working, S::WaitingInput, W::Pending),
            (F::Any, S::WaitingInput, W::Reached),
            (F::Any, S::WaitingApproval, W::Reached),
            (F::Any, S::Working, W::Pending),
        ];
        for (target, status, expected) in cases {
            let v = WaitView { status: Some(status), ..view() };
            assert_eq!(wait_state(target, &v), expected, "--for {target:?} with the pane {status:?}");
        }
    }

    #[test]
    fn wait_for_parses_the_wire_words() {
        for w in core_lc::lc::LC_WAIT_FOR {
            assert_eq!(LcWaitFor::parse(w).map(LcWaitFor::as_str), Some(*w));
        }
        assert_eq!(LcWaitFor::parse("nope"), None);
        assert_eq!(WaitState::NoAgent.as_str(), "no-agent");
    }

    // ---- send_expects_reply ----

    #[test]
    fn expects_an_agent_that_is_sitting_at_its_prompt_to_pick_the_message_up() {
        assert!(send_expects_reply(true, Some(S::WaitingInput), false));
        assert!(send_expects_reply(true, Some(S::Idle), false));
    }

    #[test]
    fn expects_nothing_from_a_plain_shell_unless_an_agent_is_already_on_its_way() {
        assert!(!send_expects_reply(true, None, false));
        assert!(send_expects_reply(true, None, true));
    }

    #[test]
    fn expects_nothing_without_enter_nothing_was_submitted() {
        assert!(!send_expects_reply(false, Some(S::WaitingInput), false));
    }

    // A busy agent in one long tool call reports nothing new; the lapse would
    // call it absent and end `lc wait --for idle` as no-agent mid-turn.
    #[test]
    fn does_not_arm_the_lapse_on_an_agent_that_is_already_working() {
        assert!(!send_expects_reply(true, Some(S::Working), false));
        assert!(!send_expects_reply(true, Some(S::Working), true));
    }

    // ---- interrupt_keystroke ----

    #[test]
    fn interrupt_is_esc_for_claude_named_or_not_and_ctrl_c_for_anything_else() {
        assert_eq!(interrupt_keystroke(None), "\x1b");
        assert_eq!(interrupt_keystroke(Some("claude")), "\x1b");
        assert_eq!(interrupt_keystroke(Some("codex")), "\x03");
        assert_eq!(interrupt_keystroke(Some("nobody-knows")), "\x03");
    }

    // ---- clean_lines ----

    /// A Claude Code screen as `lc read` returns it, mid-session: the answer, the
    /// frame of the input box, the spinner it redraws, the shortcuts hint, and a
    /// line repeated by a redraw.
    const CLAUDE_CAPTURE: &[&str] = &[
        "╭───────────────────────────────────────────────╮",
        "│ ✻ Welcome to Claude Code!                      │",
        "╰───────────────────────────────────────────────╯",
        "",
        "> run the tests",
        "",
        "● Bash(npm test)",
        "  ⎿  12 passed",
        "  ⎿  12 passed",
        "",
        "",
        "● All 12 tests pass.",
        "  function ok() {",
        "    return true",
        "  }",
        "\x1b[2m✻ Thinking… (3s · esc to interrupt)\x1b[0m",
        "╭───────────────────────────────────────────────╮",
        "│ >                                              │",
        "╰───────────────────────────────────────────────╯",
        "  ? for shortcuts",
        "",
    ];

    #[test]
    fn clean_keeps_the_words_of_a_claude_screen_and_drops_its_furniture() {
        assert_eq!(
            clean_lines(CLAUDE_CAPTURE),
            vec![
                "✻ Welcome to Claude Code!",
                "",
                "> run the tests",
                "",
                "● Bash(npm test)",
                "  ⎿  12 passed",
                "",
                "● All 12 tests pass.",
                "  function ok() {",
                "    return true",
                "  }",
            ]
        );
    }

    #[test]
    fn clean_strips_colour_codes() {
        assert_eq!(clean_lines(&["\x1b[32mgreen\x1b[0m text"]), vec!["green text"]);
    }

    #[test]
    fn clean_leaves_a_plain_shell_transcript_as_it_was() {
        let shell = ["$ npm test", "", "  12 passed", "  0 failed"];
        assert_eq!(clean_lines(&shell), shell.to_vec());
    }

    #[test]
    fn clean_is_empty_for_a_screen_with_nothing_on_it() {
        assert!(clean_lines::<&str>(&[]).is_empty());
        assert!(clean_lines(&["", "╭──╮", "│ > │", "╰──╯"]).is_empty());
    }

    // ---- looks_like_prompt_answer, directly ----

    #[test]
    fn prompt_answer_reads_only_the_first_line() {
        assert!(looks_like_prompt_answer(""));
        assert!(looks_like_prompt_answer("\nrun it"));
        assert!(looks_like_prompt_answer("Y/N"));
        assert!(looks_like_prompt_answer("Deny!"));
        assert!(!looks_like_prompt_answer("Please carry on"));
        assert!(!looks_like_prompt_answer("look at the logs\ny"));
    }
}
