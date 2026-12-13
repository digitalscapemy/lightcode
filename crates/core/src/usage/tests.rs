use super::*;
use serde_json::json;

// The dot is exactly `derive_status(fold(ingest, lines))`: no timers, no clock.

fn prompt(text: &str) -> String {
    json!({"type":"user","message":{"role":"user","content":text}}).to_string()
}

fn tool_result(id: Option<&str>) -> String {
    let mut block = json!({"type":"tool_result","content":"ok"});
    if let Some(id) = id {
        block["tool_use_id"] = json!(id);
    }
    json!({"type":"user","message":{"role":"user","content":[block]}}).to_string()
}

#[derive(Default)]
struct A<'a> {
    stop: Option<&'a str>,
    tool: Option<&'a str>,
    usage: Option<Value>,
    id: Option<&'a str>,
    request_id: Option<&'a str>,
    model: Option<&'a str>,
    sidechain: bool,
}

fn assistant(o: A) -> String {
    let mut v = json!({
        "type": "assistant",
        "uuid": format!("u-{}", rand_tag()),
        "requestId": o.request_id.unwrap_or("req-1"),
        "message": {
            "id": o.id.unwrap_or("msg-1"),
            "model": o.model.unwrap_or("claude-opus-4-8"),
            "stop_reason": o.stop.unwrap_or("end_turn"),
            "content": match o.tool { Some(t) => json!([{"type":"tool_use","name":t}]), None => json!([{"type":"text","text":"hi"}]) },
        }
    });
    if o.sidechain {
        v["isSidechain"] = json!(true);
    }
    if let Some(u) = o.usage {
        v["message"]["usage"] = u;
    }
    v.to_string()
}

fn rand_tag() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

fn play(lines: &[String]) -> (FileState, PaneStatus) {
    let mut state = FileState::default();
    for l in lines {
        ingest(&mut state, l);
    }
    let status = derive_status(&state);
    (state, status)
}

fn status(lines: &[String]) -> PaneStatus {
    play(lines).1
}

use PaneStatus::*;

#[test]
fn idle_before_anything_working_on_a_prompt_waiting_once_the_turn_ends() {
    assert_eq!(status(&[]), Idle);
    assert_eq!(status(&[prompt("hi")]), Working);
    for stop in ["end_turn", "stop_sequence", "max_tokens"] {
        assert_eq!(status(&[prompt("hi"), assistant(A { stop: Some(stop), ..Default::default() })]), WaitingInput, "{stop}");
    }
}

#[test]
fn stays_working_across_a_long_tool_call_and_after_its_result() {
    let tool = || assistant(A { stop: Some("tool_use"), tool: Some("PowerShell"), ..Default::default() });
    assert_eq!(status(&[prompt("hi"), tool()]), Working);
    assert_eq!(status(&[prompt("hi"), tool(), tool_result(None)]), Working);
}

#[test]
fn never_reports_waiting_approval_the_transcript_cannot_know() {
    let tool = || assistant(A { stop: Some("tool_use"), tool: Some("Bash"), ..Default::default() });
    for lines in [vec![prompt("hi")], vec![prompt("hi"), tool()], vec![prompt("hi"), tool(), tool_result(None)], vec![prompt("hi"), assistant(A::default())]] {
        assert_ne!(status(&lines), WaitingApproval);
    }
}

#[test]
fn reopens_a_turn_on_reply_and_ignores_meta_and_sidechain() {
    assert_eq!(status(&[prompt("hi"), assistant(A::default()), prompt("again")]), Working);
    let meta = json!({"type":"user","isMeta":true,"message":{"content":"x"}}).to_string();
    assert_eq!(status(&[prompt("hi"), assistant(A::default()), meta]), WaitingInput);
    let side_user = json!({"type":"user","isSidechain":true,"message":{"content":"x"}}).to_string();
    let side = assistant(A { sidechain: true, stop: Some("tool_use"), tool: Some("Grep"), ..Default::default() });
    assert_eq!(status(&[prompt("hi"), assistant(A::default()), side_user, side]), WaitingInput);
}

#[test]
fn survives_corrupt_lines_and_tracks_the_last_tool() {
    assert_eq!(status(&[prompt("hi"), "{not json".into(), String::new(), json!({"type":"mode"}).to_string()]), Working);
    let (state, _) = play(&[prompt("hi"), assistant(A { stop: Some("tool_use"), tool: Some("Edit"), ..Default::default() })]);
    assert_eq!(state.last_tool.as_deref(), Some("Edit"));
}

#[test]
fn counts_tool_results_for_retiring_a_prompt() {
    let tool = assistant(A { stop: Some("tool_use"), tool: Some("Bash"), ..Default::default() });
    assert_eq!(play(&[prompt("hi"), tool.clone()]).0.tool_results, 0);
    assert_eq!(play(&[prompt("hi"), tool, tool_result(Some("toolu_1")), tool_result(Some("toolu_2"))]).0.tool_results, 2);
    assert_eq!(play(&[prompt("hi"), tool_result(None)]).0.tool_results, 1);
    let batch = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"},{"type":"tool_result","tool_use_id":"b"},{"type":"tool_result","tool_use_id":"c"}]}}).to_string();
    assert_eq!(play(&[prompt("hi"), batch]).0.tool_results, 3);
    let side = json!({"type":"user","isSidechain":true,"message":{"content":[{"type":"tool_result","tool_use_id":"x"}]}}).to_string();
    assert_eq!(play(&[prompt("hi"), side]).0.tool_results, 0);
    let mut many = vec![prompt("hi")];
    many.extend((0..200).map(|i| tool_result(Some(&format!("toolu_{i}")))));
    assert_eq!(play(&many).0.tool_results, 200);
}

fn pending(results: u64, outstanding: u64) -> Approval {
    Approval { tool_name: Some("Write".into()), results, outstanding }
}

fn with_results(n: u64) -> FileState {
    FileState { tool_results: n, ..Default::default() }
}

#[test]
fn retires_the_red_dot_by_arithmetic() {
    assert!(!approval_resolved(&pending(0, 1), Some(&with_results(0))));
    assert!(approval_resolved(&pending(0, 1), Some(&with_results(1))));
    // Counts from where the prompt appeared, not from zero.
    assert!(!approval_resolved(&pending(7, 1), Some(&with_results(7))));
    assert!(approval_resolved(&pending(7, 1), Some(&with_results(8))));
    // Waits for every prompt in a batch.
    assert!(!approval_resolved(&pending(0, 3), Some(&with_results(2))));
    assert!(approval_resolved(&pending(0, 3), Some(&with_results(3))));
    // A Notification-only prompt needs one answer.
    assert!(!approval_resolved(&pending(0, 0), Some(&with_results(0))));
    assert!(approval_resolved(&pending(0, 0), Some(&with_results(1))));
    // No transcript yet: it holds.
    assert!(!approval_resolved(&pending(0, 1), None));
    assert!(approval_resolved(&pending(0, 2), Some(&with_results(9))));
}

fn mid_turn() -> FileState {
    let mut s = FileState::default();
    ingest(&mut s, &prompt("go"));
    s
}

#[test]
fn hooks_outrank_inference_in_the_right_places() {
    let prompting = pending(0, 1);
    assert_eq!(status_for(None, None, &mid_turn()), Working);
    assert_eq!(status_for(Some(&prompting), Some(HookTurn::Working), &mid_turn()), WaitingApproval);
    // A trailing tool_result must not re-open a turn the hook ended.
    let mut s = mid_turn();
    ingest(&mut s, &json!({"type":"user","message":{"content":[{"type":"tool_result"}]}}).to_string());
    assert_eq!(derive_status(&s), Working);
    assert_eq!(status_for(None, Some(HookTurn::Ended), &s), WaitingInput);
    // An answered prompt falls through to the ended turn.
    let mut answered = mid_turn();
    answered.tool_results = 1;
    assert_eq!(status_for(Some(&prompting), Some(HookTurn::Ended), &answered), WaitingInput);
    // The transcript may still end a turn the hook thinks is running.
    let mut ended = mid_turn();
    ingest(&mut ended, &json!({"type":"assistant","message":{"id":"m","stop_reason":"end_turn"}}).to_string());
    assert_eq!(status_for(None, Some(HookTurn::Working), &ended), WaitingInput);
}

#[test]
fn token_accounting() {
    let usage = json!({"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":100});
    let mut with_create = usage.clone();
    with_create["cache_creation_input_tokens"] = json!(7);
    let (s, _) = play(&[assistant(A { id: Some("a"), usage: Some(with_create), ..Default::default() })]);
    assert_eq!(s.totals, UsageTotals { input: 10, output: 5, cache_read: 100, cache_create: 7 });

    let (s, _) = play(&[
        assistant(A { id: Some("a"), request_id: Some("r1"), usage: Some(usage.clone()), ..Default::default() }),
        assistant(A { id: Some("b"), request_id: Some("r2"), usage: Some(usage), ..Default::default() }),
    ]);
    assert_eq!(s.totals.output, 10);

    // Streaming: the last copy of a message wins.
    let (s, _) = play(&[
        assistant(A { id: Some("a"), request_id: Some("r1"), usage: Some(json!({"output_tokens":5})), ..Default::default() }),
        assistant(A { id: Some("a"), request_id: Some("r1"), usage: Some(json!({"output_tokens":40})), ..Default::default() }),
    ]);
    assert_eq!(s.totals.output, 40);

    // Identity-less lines count once each instead of cancelling.
    let line = |out: i64| json!({"type":"assistant","message":{"stop_reason":"end_turn","usage":{"output_tokens":out}}}).to_string();
    assert_eq!(play(&[line(5), line(9)]).0.totals.output, 14);
}

#[test]
fn context_from_the_main_thread_only_and_never_synthetic_lines() {
    let (s, _) = play(&[
        assistant(A { id: Some("a"), usage: Some(json!({"input_tokens":10,"cache_read_input_tokens":90})), ..Default::default() }),
        assistant(A { sidechain: true, id: Some("b"), usage: Some(json!({"input_tokens":5000})), ..Default::default() }),
    ]);
    assert_eq!(s.context_tokens, 100);
    let (s, _) = play(&[
        assistant(A { id: Some("a"), usage: Some(json!({"input_tokens":100})), ..Default::default() }),
        assistant(A { id: Some("b"), model: Some("<synthetic>"), usage: Some(json!({"input_tokens":1})), ..Default::default() }),
    ]);
    assert_eq!((s.context_tokens, s.model.as_deref()), (100, Some("claude-opus-4-8")));
    // Sidechain usage is still billed.
    let (s, _) = play(&[assistant(A { sidechain: true, id: Some("b"), usage: Some(json!({"output_tokens":30})), ..Default::default() })]);
    assert_eq!(s.totals.output, 30);
}

#[test]
fn tail_reads_only_what_was_appended_and_keeps_a_split_line() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("s.jsonl");
    let full = format!("{}\n{}\n", prompt("é first"), assistant(A { tool: Some("Edit"), stop: Some("tool_use"), ..Default::default() }));
    let cut = full.find("Edit").unwrap(); // mid-line
    std::fs::write(&f, &full[..cut]).unwrap();
    let mut s = FileState::default();
    assert!(tail(&f, cut as u64, &mut s) > 0);
    assert_eq!((s.phase, s.last_tool.clone()), (TurnPhase::Active, None));
    std::fs::write(&f, &full).unwrap();
    tail(&f, full.len() as u64, &mut s);
    assert_eq!(s.last_tool.as_deref(), Some("Edit"));
    assert_eq!(tail(&f, full.len() as u64, &mut s), 0, "up to date");
    // Truncated: start over.
    std::fs::write(&f, format!("{}\n", prompt("new"))).unwrap();
    tail(&f, std::fs::metadata(&f).unwrap().len(), &mut s);
    assert_eq!(s.last_tool, None);
}

#[test]
fn transcript_folders_use_claude_codes_encoding() {
    let dir = transcript_dir(Path::new("/h/.claude"), r"C:\Projects\Café");
    assert!(dir.ends_with("C--Projects-Caf-"));
}

// ---------- the watcher, on a real folder ----------

#[derive(Default)]
struct Seen {
    usage: Mutex<Vec<UsageUpdate>>,
    status: Mutex<Vec<StatusUpdate>>,
}

impl UsageEvents for Seen {
    fn usage(&self, u: UsageUpdate) {
        self.usage.lock().unwrap().push(u);
    }
    fn status(&self, s: StatusUpdate) {
        self.status.lock().unwrap().push(s);
    }
}

impl Seen {
    fn last_status(&self, pane: &str) -> Option<PaneStatus> {
        self.status.lock().unwrap().iter().rev().find(|s| s.pane_id == pane).map(|s| s.status)
    }
    fn wait_for(&self, pane: &str, want: PaneStatus) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if self.last_status(pane) == Some(want) {
                return true;
            }
            thread::sleep(Duration::from_millis(25));
        }
        false
    }
}

struct Rig {
    _d: tempfile::TempDir,
    root: PathBuf,
    project: String,
    dir: PathBuf,
    seen: Arc<Seen>,
    w: Arc<UsageWatcher>,
}

fn rig() -> Rig {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join(".claude");
    let project = d.path().join("repo").to_string_lossy().into_owned();
    let dir = transcript_dir(&root, &project);
    std::fs::create_dir_all(&dir).unwrap();
    let seen = Arc::new(Seen::default());
    let w = UsageWatcher::start(root.clone(), seen.clone());
    Rig { _d: d, root, project, dir, seen, w }
}

fn append(file: &Path, lines: &[String]) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file).unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

fn hook(pane: &str, event: &str, extra: Value) -> HookEvent {
    let mut h = json!({"hook_event_name": event});
    h.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
    crate::agent_hooks::parse_envelope(&json!({"pane": pane, "hook": h}).to_string()).unwrap()
}

#[test]
fn a_new_session_goes_to_the_pane_that_was_typed_in() {
    let r = rig();
    r.w.bind_pane("p_typed", &r.project);
    r.w.bind_pane("p_idle", &r.project);
    thread::sleep(Duration::from_millis(400)); // the first pass only inventories
    r.w.note_input("p_typed");
    let usage = json!({"input_tokens":1000,"output_tokens":20});
    append(&r.dir.join("s1.jsonl"), &[prompt("hi"), assistant(A { id: Some("m1"), usage: Some(usage), ..Default::default() })]);
    assert!(r.seen.wait_for("p_typed", WaitingInput));
    assert!(r.w.has_session("p_typed") && !r.w.has_session("p_idle"));
    let u = r.seen.usage.lock().unwrap().last().cloned().unwrap();
    assert_eq!((u.pane_id.as_str(), u.session_id.as_str(), u.context_tokens), ("p_typed", "s1", 1000));
    r.w.stop();
}

#[test]
fn a_session_that_was_already_there_gets_no_badge() {
    let r = rig();
    append(&r.dir.join("old.jsonl"), &[prompt("old")]);
    r.w.note_input("p_a");
    r.w.bind_pane("p_a", &r.project);
    thread::sleep(Duration::from_millis(600));
    assert!(!r.w.has_session("p_a"));
    r.w.stop();
}

#[test]
fn a_hook_names_the_session_and_reports_the_prompt_until_it_is_answered() {
    let r = rig();
    r.w.bind_pane("p_h", &r.project);
    let file = r.dir.join("s2.jsonl");
    append(&file, &[prompt("go"), assistant(A { stop: Some("tool_use"), tool: Some("Write"), ..Default::default() })]);
    r.w.apply_hook(&hook("p_h", "SessionStart", json!({"transcript_path": file.to_string_lossy()})));
    assert!(r.seen.wait_for("p_h", Working), "read from the top even though it predates the watch");
    r.w.apply_hook(&hook("p_h", "PermissionRequest", json!({"tool_name":"Write"})));
    assert_eq!(r.seen.last_status("p_h"), Some(WaitingApproval));
    // More lines that are not an answer keep it red.
    append(&file, &[assistant(A { id: Some("m9"), stop: Some("tool_use"), tool: Some("Write"), ..Default::default() })]);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(r.seen.last_status("p_h"), Some(WaitingApproval));
    // The answer lands: the dot goes back to the transcript's word.
    append(&file, &[tool_result(Some("t1"))]);
    assert!(r.seen.wait_for("p_h", Working));
    r.w.apply_hook(&hook("p_h", "Stop", json!({})));
    assert_eq!(r.seen.last_status("p_h"), Some(WaitingInput));
    r.w.apply_hook(&hook("p_h", "SessionEnd", json!({})));
    assert_eq!(r.seen.last_status("p_h"), Some(Idle));
    assert!(!r.w.has_session("p_h"));
    r.w.stop();
}

#[test]
fn hooked_panes_are_never_given_a_stranger_session_by_keystroke() {
    let r = rig();
    r.w.bind_pane("p_h", &r.project);
    r.w.apply_hook(&hook("p_h", "UserPromptSubmit", json!({})));
    thread::sleep(Duration::from_millis(400));
    r.w.note_input("p_h");
    append(&r.dir.join("stranger.jsonl"), &[prompt("not ours")]);
    thread::sleep(Duration::from_millis(600));
    assert!(!r.w.has_session("p_h"));
    r.w.stop();
}

#[test]
fn hooks_for_unknown_panes_are_ignored_and_unbinding_puts_the_dot_out() {
    let r = rig();
    r.w.apply_hook(&hook("p_ghost", "Stop", json!({})));
    assert_eq!(r.seen.last_status("p_ghost"), None);
    r.w.bind_pane("p_x", &r.project);
    r.w.apply_hook(&hook("p_x", "UserPromptSubmit", json!({})));
    r.w.unbind_pane("p_x");
    assert_eq!(r.seen.last_status("p_x"), Some(Idle));
    assert!(r.w.inner.lock().unwrap().projects.is_empty(), "no watch outlives its last pane");
    let _ = &r.root;
    r.w.stop();
}
