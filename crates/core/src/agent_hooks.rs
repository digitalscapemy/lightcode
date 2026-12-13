//! Claude Code lifecycle events, straight from the CLI rather than inferred.
//!
//! Why this exists at all: the transcript is an honest record of what
//! *happened*, but a permission prompt leaves no trace in it. A tool_use line
//! followed by silence is byte-identical whether Claude is waiting for a human
//! to press "y" or running a ten-minute build. Hooks are the only source that
//! can tell those apart, so they are used for exactly two things the
//! transcript cannot do:
//!
//!   1. bind a session to the pane that started it, by name rather than by
//!      guessing from keystroke timing, and
//!   2. report a pending permission prompt.
//!
//! Everything else (token totals, context fill, turn phase) still comes from
//! the transcript. A pane with no hooks at all behaves exactly as before.
//!
//! How the config reaches Claude Code: it does NOT. Nothing here writes to the
//! user's ~/.claude/settings.json. The app generates its own settings file and
//! the shell integration launches `claude --settings <that file>`, which Claude
//! Code merges on top of the user's own settings. So the hooks exist only
//! inside Light Code's panes, and there is nothing to uninstall.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use notify::{RecursiveMode, Watcher};
use regex::Regex;
use serde_json::{Value, json};

use crate::instance::{atomic_write, is_pid_alive, owner_pid};
use crate::types::PaneStatus;

/// The events we ask for: deliberately one hook run per TURN, never per tool
/// call. PreToolUse/PostToolUse would spawn a process for every Edit and Bash,
/// which on Windows means a PowerShell launch each time.
pub const HOOK_EVENTS: &[&str] = &["SessionStart", "UserPromptSubmit", "PermissionRequest", "Notification", "Stop", "SessionEnd"];

/// Generous: the script writes one small file. Never blocks Claude anyway.
const HOOK_TIMEOUT_S: u64 = 10;
/// Coalesce the burst of fs events a single write produces.
const DRAIN_DEBOUNCE: Duration = Duration::from_millis(40);
/// fs watching dies silently when a directory is replaced; a slow poll re-arms.
const POLL: Duration = Duration::from_secs(4);

/// A pane id we generated. Anything else is not ours.
fn is_pane_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// One parsed hook delivery. All fields beyond pane/event may be absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookEvent {
    pub pane_id: String,
    pub event: String,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub transcript_path: Option<String>,
    pub tool_name: Option<String>,
    pub tool_use_id: Option<String>,
    pub message: Option<String>,
    /// Set on subagent events: those must not move the main-thread status.
    pub agent_id: Option<String>,
}

/// Parse one spooled envelope. Hostile-input safe: the file is written by a
/// script that interpolates an environment variable, so a malformed or
/// truncated envelope has to be survivable.
pub fn parse_envelope(text: &str) -> Option<HookEvent> {
    let v: Value = serde_json::from_str(text).ok()?;
    let pane = v.get("pane")?.as_str().filter(|p| is_pane_id(p))?;
    let hook = v.get("hook")?;
    let event = hook.get("hook_event_name")?.as_str().filter(|e| HOOK_EVENTS.contains(e))?;
    let field = |k: &str| hook.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    Some(HookEvent {
        pane_id: pane.into(),
        event: event.into(),
        session_id: field("session_id"),
        cwd: field("cwd"),
        transcript_path: field("transcript_path"),
        tool_name: field("tool_name"),
        tool_use_id: field("tool_use_id"),
        message: field("message"),
        agent_id: field("agent_id"),
    })
}

static PERMISSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bpermission\b|\bapprove\b|\ballow\b|\bwants to\b|\bneeds your\b").unwrap());

/// Whether a Notification is Claude asking for permission, as opposed to the
/// other thing Claude Code notifies about: that a session has been idle. The
/// idle one mapped to "needs approval" would light the red dot for a session
/// nobody is blocking on, so an unrecognised message is ignored, not guessed at.
pub fn is_permission_notification(message: Option<&str>) -> bool {
    message.is_some_and(|m| PERMISSION.is_match(m))
}

/// The status a hook event implies, or None when it carries none.
///
/// `SessionStart` deliberately sets nothing: a freshly opened Claude is idle at
/// its prompt, and reporting `waiting-input` there would arm the babysitter on
/// a session the user has not even typed into yet.
pub fn status_for_event(ev: &HookEvent) -> Option<PaneStatus> {
    if ev.agent_id.is_some() {
        return None; // subagent traffic never moves the main thread
    }
    match ev.event.as_str() {
        "UserPromptSubmit" => Some(PaneStatus::Working),
        "PermissionRequest" => Some(PaneStatus::WaitingApproval),
        "Notification" if is_permission_notification(ev.message.as_deref()) => Some(PaneStatus::WaitingApproval),
        "Stop" => Some(PaneStatus::WaitingInput),
        _ => None,
    }
}

// ---------- Asset generation ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookPaths {
    pub dir: PathBuf,
    pub spool: PathBuf,
    pub settings: PathBuf,
    pub script: PathBuf,
}

/// The folder holding every instance's hook assets, one subfolder per pid.
pub fn hook_root(data_dir: &Path) -> PathBuf {
    data_dir.join("agent-hooks")
}

/// This instance's hook assets, under its own pid.
///
/// The pid is not decoration, and its absence was a real bug. Every running
/// Light Code used to share one spool: the watcher purges the spool on start,
/// so a second window starting deleted the first one's in-flight envelopes,
/// and each pass unlinks files before dispatching them, so whichever instance
/// drained first ate events meant for the other. `waiting-approval` exists only
/// because of hooks, so the red dot went dark; and the babysitter arms only on
/// `waiting-input`, so a lost `Stop` stalled an autonomous run for good.
///
/// Keying the whole directory also means settings.json and the reporter, which
/// `claude --settings` reads by path at every start, are never rewritten under
/// another instance's starting agent.
pub fn hook_paths(data_dir: &Path, pid: u32) -> HookPaths {
    let dir = hook_root(data_dir).join(pid.to_string());
    HookPaths {
        spool: dir.join("spool"),
        settings: dir.join("settings.json"),
        script: dir.join(if cfg!(windows) { "report.ps1" } else { "report.sh" }),
        dir,
    }
}

/// Hook folders left by runs that were killed rather than closed. Only a pid
/// that is provably gone: deleting a live window's spool mid-turn is precisely
/// the accident the pid exists to prevent.
pub fn sweep_dead_hook_dirs(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for e in entries.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| owner_pid(n, "")) else { continue };
        if pid == std::process::id() || is_pid_alive(pid as i64) {
            continue;
        }
        let _ = fs::remove_dir_all(e.path()); // another instance may have swept it first
    }
}

/// The reporter, in POSIX sh so /bin/sh on any platform can run it.
///
/// It exits 0 on every path (any other code makes Claude Code print "<hook>
/// hook error" into the user's transcript), and it is a silent no-op without a
/// pane id, so the same file is harmless if reached from another terminal.
pub fn posix_script() -> &'static str {
    r#"#!/bin/sh
# Generated by Light Code. Reports Claude Code lifecycle events to the app.
# No pane id in the environment means this is not a Light Code pane: do nothing.
[ -n "$LIGHTCODE_PANE" ] || exit 0
[ -n "$LIGHTCODE_HOOK_DIR" ] || exit 0
[ -d "$LIGHTCODE_HOOK_DIR" ] || exit 0
tmp="$LIGHTCODE_HOOK_DIR/$(date -u +%Y%m%d%H%M%S)-$$"
# Written without an extension, then renamed: the app reads *.json only, so a
# same-directory rename (atomic) means it can never see a partial envelope.
{
  printf '{"pane":"%s","hook":' "$LIGHTCODE_PANE"
  cat
  printf '}'
} > "$tmp" 2>/dev/null || exit 0
mv "$tmp" "$tmp.json" 2>/dev/null || rm -f "$tmp" 2>/dev/null
exit 0
"#
}

/// The same reporter for Windows, where sh is not a given. CRLF, as a .ps1 has.
pub fn windows_script() -> &'static str {
    static SCRIPT: LazyLock<String> = LazyLock::new(|| WINDOWS_SCRIPT.lines().collect::<Vec<_>>().join("\r\n") + "\r\n");
    &SCRIPT
}

const WINDOWS_SCRIPT: &str = r#"# Generated by Light Code. Reports Claude Code lifecycle events to the app.
$ErrorActionPreference = "SilentlyContinue"
if (-not $env:LIGHTCODE_PANE) { exit 0 }
if (-not $env:LIGHTCODE_HOOK_DIR) { exit 0 }
if (-not (Test-Path -LiteralPath $env:LIGHTCODE_HOOK_DIR)) { exit 0 }
try {
  $raw = [Console]::In.ReadToEnd()
  if (-not $raw) { exit 0 }
  $name = (Get-Date).ToUniversalTime().ToString("yyyyMMddHHmmss") + "-" + $PID
  $tmp = Join-Path $env:LIGHTCODE_HOOK_DIR $name
  $body = '{"pane":"' + $env:LIGHTCODE_PANE + '","hook":' + $raw + '}'
  [System.IO.File]::WriteAllText($tmp, $body)
  Move-Item -LiteralPath $tmp -Destination ($tmp + ".json") -Force
} catch { }
exit 0
"#;

/// How Claude Code should invoke the reporter on this platform.
pub fn reporter_command(script: &Path) -> (String, Vec<String>) {
    let script = script.to_string_lossy().into_owned();
    if cfg!(windows) {
        let args = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"];
        return ("powershell.exe".into(), args.iter().map(|s| s.to_string()).chain([script]).collect());
    }
    // Through sh rather than relying on the execute bit surviving a packaged
    // install or a noexec mount.
    ("/bin/sh".into(), vec![script])
}

/// The settings file handed to `claude --settings`. Exec form (an explicit
/// args array) rather than a shell string, so nothing is ever re-tokenised by
/// a shell: data paths contain spaces on macOS. `async` keeps Claude from
/// waiting on us: a hook that blocked every turn boundary would be felt on
/// Windows, where each run is a PowerShell start-up.
pub fn render_hook_settings(command: &str, args: &[String], status_line: Option<Value>) -> Value {
    let handler = json!({ "type": "command", "command": command, "args": args, "timeout": HOOK_TIMEOUT_S, "async": true });
    let mut hooks = serde_json::Map::new();
    for event in HOOK_EVENTS {
        hooks.insert((*event).into(), json!([{ "hooks": [handler.clone()] }]));
    }
    let mut out = json!({ "hooks": hooks });
    // The plan-limits status line, which also runs the person's own.
    if let Some(sl) = status_line {
        out["statusLine"] = sl;
    }
    out
}

/// Write the reporter and its settings file. None when the assets could not
/// be created: the caller then runs without hooks and the transcript remains
/// the only signal, exactly as before.
pub fn install_hook_assets(paths: &HookPaths, status_line: Option<Value>) -> Option<()> {
    fs::create_dir_all(&paths.spool).ok()?;
    // Atomic: a crash mid-write would otherwise leave a truncated reporter that
    // `claude --settings` reads by path at every agent start.
    let script = if cfg!(windows) { windows_script() } else { posix_script() };
    atomic_write(&paths.script, script).then_some(())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&paths.script, fs::Permissions::from_mode(0o755)); // sh is given the path anyway
    }
    let (command, args) = reporter_command(&paths.script);
    let settings = serde_json::to_string_pretty(&render_hook_settings(&command, &args, status_line)).ok()?;
    atomic_write(&paths.settings, &settings).then_some(())
}

// ---------- Spool watcher ----------

/// Every finished envelope in the spool, oldest first.
///
/// Ordered by mtime rather than by name: the reporter's name carries a
/// one-second timestamp, which cannot separate two events in the same second,
/// and applying `Stop` before the `PermissionRequest` that preceded it would
/// leave the red dot lit after the prompt had been answered.
fn pending_envelopes(spool: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(spool) else { return Vec::new() };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| Some((fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort();
    files.into_iter().map(|(_, p)| p).collect()
}

/// Consume whatever is in the spool now, in order.
pub fn drain(spool: &Path, on_event: &dyn Fn(HookEvent)) {
    for file in pending_envelopes(spool) {
        let Ok(text) = fs::read_to_string(&file) else { continue }; // a concurrent pass took it
        // Removed before dispatching: a listener that panics must not leave the
        // envelope behind to be replayed on every later pass, forever.
        let _ = fs::remove_file(&file);
        if let Some(ev) = parse_envelope(&text) {
            on_event(ev);
        }
    }
}

/// Delete everything, envelopes and half-written temporaries alike.
fn purge(spool: &Path) {
    if let Ok(entries) = fs::read_dir(spool) {
        for e in entries.flatten() {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Watches a spool on its own thread and reports every envelope dropped in.
pub struct HookWatcher {
    stop: Arc<AtomicBool>,
    wake: mpsc::Sender<()>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl HookWatcher {
    /// Watch `spool`. Anything already there predates this launch (its panes
    /// are gone) and is thrown away first: true only because the spool is
    /// keyed by pid, see hook_paths.
    pub fn start(spool: PathBuf, on_event: impl Fn(HookEvent) + Send + 'static) -> Self {
        purge(&spool);
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<()>();
        let stop2 = Arc::clone(&stop);
        let fs_tx = tx.clone();
        let thread = thread::spawn(move || {
            let mut watcher: Option<notify::RecommendedWatcher> = None;
            let arm = |w: &mut Option<notify::RecommendedWatcher>| {
                if w.is_some() {
                    return;
                }
                let tx = fs_tx.clone();
                *w = notify::recommended_watcher(move |_: notify::Result<notify::Event>| {
                    let _ = tx.send(());
                })
                .ok()
                .and_then(|mut w| w.watch(&spool, RecursiveMode::NonRecursive).ok().map(|_| w));
            };
            arm(&mut watcher);
            while !stop2.load(Ordering::Relaxed) {
                match rx.recv_timeout(POLL) {
                    Ok(()) => {
                        // Let the burst of events one write produces settle.
                        thread::sleep(DRAIN_DEBOUNCE);
                        while rx.try_recv().is_ok() {}
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        // The slow poll: re-arm a watcher that died with its directory.
                        if !spool.is_dir() {
                            watcher = None;
                        }
                        arm(&mut watcher);
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if stop2.load(Ordering::Relaxed) {
                    break;
                }
                drain(&spool, &on_event);
            }
        });
        Self { stop, wake: tx, thread: Mutex::new(Some(thread)) }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.wake.send(());
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl Drop for HookWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn envelope(pane: &str, hook: Value) -> String {
        json!({ "pane": pane, "hook": hook }).to_string()
    }

    fn event(name: &str) -> HookEvent {
        HookEvent {
            pane_id: "p_abc123".into(),
            event: name.into(),
            session_id: Some("s1".into()),
            cwd: Some("/work".into()),
            transcript_path: Some("/root/projects/-work/s1.jsonl".into()),
            tool_name: None,
            tool_use_id: None,
            message: None,
            agent_id: None,
        }
    }

    #[test]
    fn reads_the_pane_the_event_and_the_fields_we_act_on() {
        let ev = parse_envelope(&envelope(
            "p_abc123",
            json!({"hook_event_name":"PermissionRequest","session_id":"s1","cwd":"/work","transcript_path":"/t.jsonl","tool_name":"Bash","tool_use_id":"tu1","extra":{"x":1}}),
        ))
        .unwrap();
        assert_eq!((ev.pane_id.as_str(), ev.event.as_str(), ev.tool_name.as_deref()), ("p_abc123", "PermissionRequest", Some("Bash")));
        let bare = parse_envelope(&envelope("p_a", json!({"hook_event_name":"Stop"}))).unwrap();
        assert_eq!((bare.tool_name, bare.agent_id), (None, None));
    }

    #[test]
    fn survives_every_malformed_envelope() {
        for text in [
            r#"{"pane":"p_a","hook":"#.to_string(),
            String::new(),
            json!({"hook":{"hook_event_name":"Stop"}}).to_string(),
            envelope("p_a", json!({})),
            envelope("p_a", json!({"hook_event_name":"PreToolUse"})),
            envelope("p_a", json!({"hook_event_name":7})),
            envelope("p a\"; rm -rf /", json!({"hook_event_name":"Stop"})),
        ] {
            assert_eq!(parse_envelope(&text), None, "{text}");
        }
    }

    #[test]
    fn tells_a_permission_notification_from_an_idle_one() {
        for m in ["Claude needs your permission to use Bash", "Claude wants to run a command", "Allow Edit to modify src/index.ts?"] {
            assert!(is_permission_notification(Some(m)), "{m}");
        }
        for m in ["Claude is waiting for your input", "Session idle for 60 seconds", ""] {
            assert!(!is_permission_notification(Some(m)), "{m}");
        }
        assert!(!is_permission_notification(None));
    }

    #[test]
    fn maps_events_to_statuses() {
        assert_eq!(status_for_event(&event("UserPromptSubmit")), Some(PaneStatus::Working));
        assert_eq!(status_for_event(&event("Stop")), Some(PaneStatus::WaitingInput));
        assert_eq!(status_for_event(&event("PermissionRequest")), Some(PaneStatus::WaitingApproval));
        let mut n = event("Notification");
        n.message = Some("Claude needs your permission to use Bash".into());
        assert_eq!(status_for_event(&n), Some(PaneStatus::WaitingApproval));
        n.message = Some("Claude is waiting for your input".into());
        assert_eq!(status_for_event(&n), None);
        assert_eq!(status_for_event(&event("SessionStart")), None);
        let mut sub = event("Stop");
        sub.agent_id = Some("a1".into());
        assert_eq!(status_for_event(&sub), None, "subagent traffic is not the main thread");
    }

    #[test]
    fn settings_subscribe_to_every_event_in_exec_form_and_never_block() {
        let args = vec!["-File".to_string(), "C:/Users/a b/report.ps1".to_string()];
        let s = render_hook_settings("powershell.exe", &args, None);
        let keys: Vec<&str> = s["hooks"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, HOOK_EVENTS);
        for e in HOOK_EVENTS {
            let h = &s["hooks"][e][0]["hooks"][0];
            assert_eq!(h["command"], "powershell.exe");
            assert_eq!(h["args"][1], "C:/Users/a b/report.ps1", "a path with a space stays one argument");
            assert_eq!(h["async"], true);
        }
        assert!(s.get("statusLine").is_none());
        let with = render_hook_settings("sh", &[], Some(json!({"type":"command","command":"x"})));
        assert_eq!(with["statusLine"]["command"], "x");
    }

    #[test]
    fn reporter_gets_the_script_as_an_argument() {
        let (cmd, args) = reporter_command(Path::new("/data/report.sh"));
        assert!(args.last().unwrap().ends_with("report.sh"));
        assert!(cmd.ends_with("sh") || cmd == "powershell.exe");
    }

    #[test]
    fn installs_both_assets_atomically_under_the_pid() {
        let d = tempfile::tempdir().unwrap();
        let p = hook_paths(d.path(), 4242);
        assert!(p.dir.ends_with("agent-hooks/4242") || p.dir.ends_with("agent-hooks\\4242"));
        install_hook_assets(&p, None).unwrap();
        assert!(p.spool.is_dir());
        let settings: Value = serde_json::from_str(&fs::read_to_string(&p.settings).unwrap()).unwrap();
        assert!(settings["hooks"]["Stop"].is_array());
        assert!(fs::read_to_string(&p.script).unwrap().contains("LIGHTCODE_PANE"));
    }

    /// The reporter is a script, so the only test worth having runs it, with
    /// the suite's own LIGHTCODE_* stripped (tests often run inside a pane).
    fn run_reporter(env: &[(&str, &str)], stdin: &str) -> (Option<i32>, Vec<String>) {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let d = tempfile::tempdir().unwrap();
        let p = hook_paths(d.path(), 1);
        install_hook_assets(&p, None).unwrap();
        let (cmd, args) = reporter_command(&p.script);
        let mut c = Command::new(cmd);
        c.args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        for (k, _) in std::env::vars() {
            if k.starts_with("LIGHTCODE_") {
                c.env_remove(k);
            }
        }
        c.env("LIGHTCODE_HOOK_DIR", &p.spool);
        for (k, v) in env {
            c.env(k, v);
        }
        let mut child = c.spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let code = child.wait().unwrap().code();
        let files: Vec<String> = fs::read_dir(&p.spool)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .map(|e| fs::read_to_string(e.path()).unwrap())
            .collect();
        (code, files)
    }

    #[test]
    fn the_reporter_writes_one_parseable_envelope_and_nothing_outside_a_pane() {
        let payload = json!({"hook_event_name":"Stop","session_id":"s1"}).to_string();
        let (code, files) = run_reporter(&[("LIGHTCODE_PANE", "p_xy")], &payload);
        assert_eq!(code, Some(0));
        assert_eq!(files.len(), 1);
        let ev = parse_envelope(&files[0]).unwrap();
        assert_eq!((ev.pane_id.as_str(), ev.event.as_str()), ("p_xy", "Stop"));

        // Outside a Light Code pane it does nothing, and still exits 0: any
        // other code prints "hook error" into the user's transcript.
        let (code, files) = run_reporter(&[], &payload);
        assert_eq!((code, files.len()), (Some(0), 0));
        let (code, files) = run_reporter(&[("LIGHTCODE_PANE", "p_xy"), ("LIGHTCODE_HOOK_DIR", "/nonexistent-lc")], &payload);
        assert_eq!((code, files.len()), (Some(0), 0));
    }

    fn drop_envelope(spool: &Path, name: &str, body: &str, mtime: i64) {
        let tmp = spool.join(name);
        fs::write(&tmp, body).unwrap();
        let done = spool.join(format!("{name}.json"));
        fs::rename(&tmp, &done).unwrap();
        let at = std::time::UNIX_EPOCH + Duration::from_secs(mtime as u64);
        fs::File::options().write(true).open(&done).unwrap().set_times(fs::FileTimes::new().set_modified(at)).unwrap();
    }

    fn env_for(event: &str, extra: Value) -> String {
        let mut hook = json!({"hook_event_name": event});
        hook.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
        json!({"pane":"p_a","hook":hook}).to_string()
    }

    fn drained(seed: impl FnOnce(&Path)) -> (Vec<String>, Vec<String>) {
        let d = tempfile::tempdir().unwrap();
        seed(d.path());
        let seen = Mutex::new(Vec::new());
        drain(d.path(), &|ev| seen.lock().unwrap().push(ev.event));
        let left = fs::read_dir(d.path()).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        (seen.into_inner().unwrap(), left)
    }

    #[test]
    fn reports_events_oldest_first_whatever_the_names_sort_like() {
        let (events, left) = drained(|s| {
            drop_envelope(s, "zzz-1", &env_for("PermissionRequest", json!({"tool_name":"Write"})), 1_700_000_000);
            drop_envelope(s, "aaa-2", &env_for("Stop", json!({})), 1_700_000_005);
        });
        assert_eq!(events, ["PermissionRequest", "Stop"]);
        assert!(left.is_empty(), "consumed, so nothing is replayed");
    }

    #[test]
    fn ignores_a_file_still_being_written_and_drops_bad_ones_without_losing_good_ones() {
        let (events, left) = drained(|s| {
            fs::write(s.join("partial-1"), r#"{"pane":"p_a","hook":"#).unwrap();
            drop_envelope(s, "a-1", &env_for("UserPromptSubmit", json!({})), 1_700_000_000);
            drop_envelope(s, "b-2", "not json at all", 1_700_000_001);
            drop_envelope(s, "c-3", &env_for("Stop", json!({})), 1_700_000_002);
        });
        assert_eq!(events, ["UserPromptSubmit", "Stop"]);
        assert_eq!(left, ["partial-1"]);
    }

    #[test]
    fn the_watcher_throws_away_the_last_runs_envelopes_and_reports_new_ones() {
        let d = tempfile::tempdir().unwrap();
        drop_envelope(d.path(), "stale-1", &env_for("Stop", json!({})), 1_700_000_000);
        let (tx, rx) = mpsc::channel();
        let w = HookWatcher::start(d.path().into(), move |ev| {
            let _ = tx.send(ev.event);
        });
        drop_envelope(d.path(), "new-1", &env_for("UserPromptSubmit", json!({})), 1_800_000_000);
        let got = rx.recv_timeout(Duration::from_secs(10)).expect("a new envelope is reported");
        assert_eq!(got, "UserPromptSubmit");
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "the stale one is never reported");
        let started = Instant::now();
        w.stop();
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn sweeps_only_dead_runs_folders() {
        let d = tempfile::tempdir().unwrap();
        let root = hook_root(d.path());
        let dead = root.join("4194303");
        let mine = root.join(std::process::id().to_string());
        let other = root.join("not-a-pid");
        for f in [&dead, &mine, &other] {
            fs::create_dir_all(f.join("spool")).unwrap();
        }
        sweep_dead_hook_dirs(&root);
        assert!(!dead.exists());
        assert!(mine.exists() && other.exists());
        sweep_dead_hook_dirs(&d.path().join("missing")); // says nothing
    }
}
