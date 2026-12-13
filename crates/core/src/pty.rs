//! The panes' processes: spawn a shell in a pty, stream its output, follow its
//! cwd, guess an unhooked agent's status, and say when it exits.
//!
//! What the Electron main process pushed over IPC arrives here through
//! `PtyEvents`. The modules this one talks to but that live elsewhere (the
//! usage watcher's session links, the lc server's tokens) come in as traits,
//! so a pane works with or without them.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use regex::bytes::Regex;

use crate::agents::{StatusVia, agent};
use crate::inherited_env::is_claude_session_var;
use crate::ps_quote::ps_native_arg_safe;
use crate::quiet_status::QuietWatcher;
use crate::shell::{ShellInfo, ShellIntegration, path_key};
use crate::shortcuts::{load_shortcuts, with_startup_shortcuts};
use crate::tool_check::{current_path, refresh_process_path};
use crate::types::{PaneStatus, StatusSource, StatusUpdate};

/// Set per pane from SpawnOptions crew/agent; never inherited from outside.
const CREW_ENV: &[&str] = &["LIGHTCODE_CREW", "LIGHTCODE_HANDLE", "LIGHTCODE_LEAD", "LIGHTCODE_AGENT"];

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

// ---------- cwd tracking ----------

/// OSC 9;9;<cwd> BEL|ST, emitted by the prompt hook shell.rs injects. A
/// quoted cwd must close its quote (the TS form used a backreference).
static CWD_OSC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\x1b\]9;9;(?:"([^\x07\x1b"]*)"|([^\x07\x1b]*))(?:\x07|\x1b\\)"#).unwrap());

/// How much unmatched output is kept in case a sequence is split across chunks.
const CARRY: usize = 256;

/// Follows one pane's live cwd from the OSC 9;9 its prompt emits.
#[derive(Default)]
pub struct CwdTracker {
    carry: Vec<u8>,
}

impl CwdTracker {
    /// The last cwd reported in this chunk, if any. Some means the shell drew a
    /// prompt, so whatever agent ran in the pane has exited.
    pub fn feed(&mut self, data: &[u8]) -> Option<String> {
        let mut text = std::mem::take(&mut self.carry);
        text.extend_from_slice(data);
        let mut cwd = None;
        let mut last_end = 0;
        for c in CWD_OSC.captures_iter(&text) {
            let m = c.get(1).or_else(|| c.get(2)).unwrap();
            cwd = Some(String::from_utf8_lossy(m.as_bytes()).into_owned());
            last_end = c.get(0).unwrap().end();
        }
        let keep_from = last_end.max(text.len().saturating_sub(CARRY));
        self.carry = text[keep_from..].to_vec();
        cwd.filter(|c| !c.is_empty())
    }
}

// ---------- environment ----------

/// An environment where names are compared the way the OS compares them:
/// case-insensitively on Windows, so `Path` and `PATH` are one variable.
#[derive(Default, Clone, Debug)]
pub struct EnvMap {
    vars: Vec<(String, String)>,
    case_insensitive: bool,
}

impl EnvMap {
    pub fn new(case_insensitive: bool) -> Self {
        Self { vars: Vec::new(), case_insensitive }
    }

    fn same(&self, a: &str, b: &str) -> bool {
        if self.case_insensitive { a.eq_ignore_ascii_case(b) } else { a == b }
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let (key, value) = (key.into(), value.into());
        if let Some(i) = self.vars.iter().position(|(k, _)| self.same(k, &key)) {
            // The first spelling stays: a Windows `Path` is not renamed `PATH`.
            self.vars[i].1 = value;
        } else {
            self.vars.push((key, value));
        }
    }

    pub fn remove(&mut self, key: &str) {
        let ci = self.case_insensitive;
        self.vars.retain(|(k, _)| if ci { !k.eq_ignore_ascii_case(key) } else { k != key });
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.iter().find(|(k, _)| self.same(k, key)).map(|(_, v)| v.as_str())
    }

    pub fn extend(&mut self, vars: impl IntoIterator<Item = (String, String)>) {
        for (k, v) in vars {
            self.set(k, v);
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &(String, String)> {
        self.vars.iter()
    }
}

/// A squad role a pane plays, read by the `claude` wrapper at every launch.
#[derive(Clone, Debug, Default)]
pub struct RoleEnv {
    pub id: String,
    pub prompt: String,
    pub squad_dir: String,
}

/// The orchestra a pane plays in.
#[derive(Clone, Debug, Default)]
pub struct CrewEnv {
    pub id: String,
    pub handle: String,
    pub lead: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SpawnOptions {
    pub pane_id: String,
    pub cwd: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub role: Option<RoleEnv>,
    pub crew: Option<CrewEnv>,
    pub agent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnResult {
    pub shell: String,
    pub cwd: String,
    pub cwd_fallback: bool,
}

/// Everything a pane's environment is built from.
pub struct EnvInputs<'a> {
    pub inherited: Vec<(String, String)>,
    pub windows: bool,
    pub effective_path: &'a str,
    pub shell: &'a ShellInfo,
    pub hook_env: Vec<(String, String)>,
    pub lc_env: Vec<(String, String)>,
    pub pane_id: &'a str,
    pub lc_token: Option<&'a str>,
    pub role: Option<&'a RoleEnv>,
    pub crew: Option<&'a CrewEnv>,
    pub agent: Option<&'a str>,
}

/// A pane's environment.
///
/// A Light Code started from inside a Light Code pane inherits that pane's lc
/// token and socket. Left in place they would reach the outer app and pass as
/// the outer pane, so only what this instance issues may stand. Likewise who
/// the outer pane was (crew, handle, lead), and the markers of an outer Claude
/// Code session (see inherited_env).
pub fn build_env(i: EnvInputs) -> EnvMap {
    let mut env = EnvMap::new(i.windows);
    for (k, v) in i.inherited {
        if is_claude_session_var(&k)
            || k.eq_ignore_ascii_case("LIGHTCODE_LC_TOKEN")
            || k.eq_ignore_ascii_case("LIGHTCODE_LC_SOCKET")
            || CREW_ENV.iter().any(|c| c.eq_ignore_ascii_case(&k))
        {
            continue;
        }
        env.set(k, v);
    }
    // A tool installed since Light Code started must be found in this pane.
    let key = env.vars.iter().find(|(k, _)| k.eq_ignore_ascii_case("path")).map_or_else(|| "PATH".to_string(), |(k, _)| k.clone());
    env.set(key, i.effective_path);
    env.set("TERM", "xterm-256color");
    env.set("COLORTERM", "truecolor");
    env.extend(i.shell.env.iter().cloned());
    env.extend(i.hook_env);
    env.extend(i.lc_env);
    // Read by the hook reporter, which stamps it onto every event: this is
    // what makes session→pane attribution a fact rather than a guess.
    env.set("LIGHTCODE_PANE", i.pane_id);
    // Who this pane is, in a form `lc` cannot be talked out of. The pane id is
    // public (`lc ls` prints it); the token is known only to this pty.
    if let Some(t) = i.lc_token {
        env.set("LIGHTCODE_LC_TOKEN", t);
    }
    if let Some(role) = i.role {
        env.set("LIGHTCODE_ROLE", role.id.clone());
        // Windows: the wrapper hands this to claude.exe as an argument; a `"`
        // in a repo's roles.json must not split it.
        let prompt = if i.windows { ps_native_arg_safe(&role.prompt) } else { role.prompt.clone() };
        env.set("LIGHTCODE_ROLE_PROMPT", prompt);
        env.set("LIGHTCODE_SQUAD_DIR", role.squad_dir.clone());
    }
    if let Some(crew) = i.crew {
        env.set("LIGHTCODE_CREW", crew.id.clone());
        env.set("LIGHTCODE_HANDLE", crew.handle.clone());
        if crew.lead {
            env.set("LIGHTCODE_LEAD", "1");
        }
    }
    if let Some(a) = i.agent {
        env.set("LIGHTCODE_AGENT", a);
    }
    env
}

// ---------- the manager ----------

/// What the UI hears from the panes.
pub trait PtyEvents: Send + Sync {
    fn data(&self, pane_id: &str, bytes: &[u8]);
    fn exit(&self, pane_id: &str, code: u32);
    fn cwd(&self, pane_id: &str, cwd: &str);
    fn status(&self, update: StatusUpdate);
}

/// The usage watcher's view of a pane: which Claude session it runs.
pub trait SessionLink: Send + Sync {
    fn note_input(&self, _pane_id: &str) {}
    fn reset_pane(&self, _pane_id: &str) {}
    fn bind_pane(&self, _pane_id: &str, _cwd: &str) {}
    fn unbind_pane(&self, _pane_id: &str) {}
    fn note_prompt(&self, _pane_id: &str) {}
    fn has_session(&self, _pane_id: &str) -> bool {
        false
    }
}

/// No usage watcher: every link is a no-op.
pub struct NoSessions;
impl SessionLink for NoSessions {}

/// The lc server's per-pane tokens.
pub trait TokenIssuer: Send + Sync {
    fn issue_token(&self, pane_id: &str) -> String;
    fn revoke_token(&self, pane_id: &str);
}

struct Pane {
    generation: u64,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

pub struct PtyManager {
    panes: Mutex<HashMap<String, Pane>>,
    generation: AtomicU64,
    shell: RwLock<ShellIntegration>,
    lc_socket: RwLock<Option<String>>,
    tokens: RwLock<Option<Arc<dyn TokenIssuer>>>,
    quiet: Mutex<QuietWatcher>,
    cwds: Mutex<HashMap<String, CwdTracker>>,
    events: Arc<dyn PtyEvents>,
    link: Arc<dyn SessionLink>,
}

impl PtyManager {
    pub fn new(shell: ShellIntegration, events: Arc<dyn PtyEvents>, link: Arc<dyn SessionLink>) -> Arc<Self> {
        Arc::new(Self {
            panes: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
            shell: RwLock::new(shell),
            lc_socket: RwLock::new(None),
            tokens: RwLock::new(None),
            quiet: Mutex::new(QuietWatcher::default()),
            cwds: Mutex::new(HashMap::new()),
            events,
            link,
        })
    }

    /// Where the agent CLI listens, so the claude wrapper can check it is on.
    pub fn set_lc_socket(&self, socket: Option<String>) {
        *self.lc_socket.write().unwrap() = socket;
    }

    pub fn set_lc_tokens(&self, tokens: Arc<dyn TokenIssuer>) {
        *self.tokens.write().unwrap() = Some(tokens);
    }

    /// Change what new panes are started with (hook settings, lc launcher).
    pub fn update_shell(&self, f: impl FnOnce(&mut ShellIntegration)) {
        f(&mut self.shell.write().unwrap());
    }

    fn emit_status(&self, pane_id: &str, status: PaneStatus, at: u64) {
        self.events.status(StatusUpdate {
            pane_id: pane_id.into(),
            status,
            last_tool: None,
            last_activity: at,
            source: Some(StatusSource::Heuristic),
        });
    }

    pub fn spawn(self: &Arc<Self>, o: SpawnOptions) -> std::io::Result<SpawnResult> {
        self.kill(&o.pane_id);
        let shell_cfg = self.shell.read().unwrap().clone();
        let shell = shell_cfg.detect();
        // Not on this thread's clock: a refresh runs two `reg query`s.
        thread::spawn(|| refresh_process_path(false));

        let (cwd, cwd_fallback) = match o.cwd.as_deref().filter(|c| !c.is_empty() && Path::new(c).is_dir()) {
            Some(c) => (c.to_string(), false),
            None => (std::env::home_dir().unwrap_or_default().to_string_lossy().into_owned(), true),
        };

        let socket = self.lc_socket.read().unwrap().clone();
        // Every pane gets its token, switch on or off: a pane opened before the
        // switch was turned on must still be able to prove which pane it is,
        // since the server grants nothing on an unproven claim.
        let token = self.tokens.read().unwrap().as_ref().map(|t| t.issue_token(&o.pane_id));
        let args = if cfg!(windows) { with_startup_shortcuts(&shell.args, &load_shortcuts(&shell_cfg.data_dir)) } else { shell.args.clone() };
        let path = current_path();
        let env = build_env(EnvInputs {
            inherited: std::env::vars().collect(),
            windows: cfg!(windows),
            effective_path: &path,
            shell: &shell,
            hook_env: shell_cfg.hook_env(),
            lc_env: shell_cfg.lc_env(socket.as_deref()),
            pane_id: &o.pane_id,
            lc_token: token.as_deref(),
            role: o.role.as_ref(),
            crew: o.crew.as_ref(),
            agent: o.agent.as_deref(),
        });
        debug_assert!(env.get(&path_key()).is_some() || !cfg!(windows));

        let pair = native_pty_system()
            .openpty(PtySize { rows: o.rows.max(1), cols: o.cols.max(2), pixel_width: 0, pixel_height: 0 })
            .map_err(std::io::Error::other)?;
        let mut cmd = CommandBuilder::new(&shell.file);
        cmd.args(&args);
        cmd.cwd(&cwd);
        cmd.env_clear();
        for (k, v) in env.iter() {
            cmd.env(k, v);
        }
        let mut child = pair.slave.spawn_command(cmd).map_err(std::io::Error::other)?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(std::io::Error::other)?;
        let writer = pair.master.take_writer().map_err(std::io::Error::other)?;

        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.panes.lock().unwrap().insert(
            o.pane_id.clone(),
            Pane { generation, master: pair.master, writer, killer: child.clone_killer() },
        );
        self.cwds.lock().unwrap().insert(o.pane_id.clone(), CwdTracker::default());
        self.watch_agent(&o.pane_id, o.agent.as_deref());
        self.link.reset_pane(&o.pane_id); // don't dedupe a fresh session against the old one
        self.link.bind_pane(&o.pane_id, &cwd);

        let me = Arc::clone(self);
        let pane_id = o.pane_id.clone();
        thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => me.on_output(&pane_id, generation, &buf[..n]),
                }
            }
        });

        let me = Arc::clone(self);
        let pane_id = o.pane_id.clone();
        thread::spawn(move || {
            let code = child.wait().map_or(1, |s| s.exit_code());
            // Only panes we still own: an explicit kill or a respawn is not an exit.
            let ours = {
                let mut panes = me.panes.lock().unwrap();
                if panes.get(&pane_id).is_some_and(|p| p.generation == generation) {
                    panes.remove(&pane_id);
                    true
                } else {
                    false
                }
            };
            if ours {
                me.forget(&pane_id);
                me.events.exit(&pane_id, code);
            }
        });

        Ok(SpawnResult { shell: shell.file, cwd, cwd_fallback })
    }

    fn on_output(&self, pane_id: &str, generation: u64, data: &[u8]) {
        if !self.panes.lock().unwrap().get(pane_id).is_some_and(|p| p.generation == generation) {
            return; // the tail of a pane that was killed or respawned
        }
        self.events.data(pane_id, data);
        let cwd = self.cwds.lock().unwrap().get_mut(pane_id).and_then(|t| t.feed(data));
        if let Some(cwd) = &cwd {
            // The hook fires on every prompt render: the shell is back at a
            // prompt, so claude has exited, whatever the cwd says.
            self.link.note_prompt(pane_id);
            self.link.bind_pane(pane_id, cwd);
            self.events.cwd(pane_id, cwd);
        }
        let mut quiet = self.quiet.lock().unwrap();
        if quiet.watching(pane_id) {
            let now = now_ms();
            // Claude started by hand in this pane speaks for itself, exactly.
            let changed = if cwd.is_some() {
                quiet.prompt(pane_id)
            } else if !self.link.has_session(pane_id) {
                quiet.output(pane_id, &String::from_utf8_lossy(data), now)
            } else {
                None
            };
            drop(quiet);
            if let Some(s) = changed {
                self.emit_status(pane_id, s, now);
            }
        }
    }

    /// Guess at this pane's status from its output when it was opened for an
    /// agent that reports nothing itself; stop guessing for any other.
    pub fn watch_agent(&self, pane_id: &str, agent_id: Option<&str>) {
        let mut quiet = self.quiet.lock().unwrap();
        if agent_id.and_then(agent).is_some_and(|a| a.status == StatusVia::Heuristic) {
            quiet.watch(pane_id);
        } else {
            quiet.forget(pane_id);
        }
    }

    /// Settle the guessed statuses whose quiet has lasted long enough. The app
    /// calls this on a timer, at `next_quiet_deadline` or every few hundred ms.
    pub fn tick(&self, now: u64) {
        let changes = self.quiet.lock().unwrap().poll(now);
        for (pane, status) in changes {
            self.emit_status(&pane, status, now);
        }
    }

    pub fn next_quiet_deadline(&self) -> Option<u64> {
        self.quiet.lock().unwrap().next_deadline()
    }

    /// Keystrokes from the UI. Fire-and-forget: a pane mid-exit just drops them.
    pub fn write(&self, pane_id: &str, data: &[u8]) {
        self.link.note_input(pane_id); // feeds session→pane attribution
        self.quiet.lock().unwrap().input(pane_id, &String::from_utf8_lossy(data));
        if let Some(p) = self.panes.lock().unwrap().get_mut(pane_id) {
            let _ = p.writer.write_all(data);
            let _ = p.writer.flush();
        }
    }

    pub fn resize(&self, pane_id: &str, cols: u16, rows: u16) {
        if let Some(p) = self.panes.lock().unwrap().get(pane_id) {
            // Can fail while the process is mid-exit.
            let _ = p.master.resize(PtySize { rows: rows.max(1), cols: cols.max(2), pixel_width: 0, pixel_height: 0 });
        }
    }

    pub fn has_session(&self, pane_id: &str) -> bool {
        self.link.has_session(pane_id)
    }

    pub fn is_running(&self, pane_id: &str) -> bool {
        self.panes.lock().unwrap().contains_key(pane_id)
    }

    fn forget(&self, pane_id: &str) {
        self.cwds.lock().unwrap().remove(pane_id);
        self.quiet.lock().unwrap().forget(pane_id);
        self.link.unbind_pane(pane_id);
        if let Some(t) = self.tokens.read().unwrap().as_ref() {
            t.revoke_token(pane_id);
        }
    }

    pub fn kill(&self, pane_id: &str) {
        let Some(mut pane) = self.panes.lock().unwrap().remove(pane_id) else { return };
        self.forget(pane_id);
        let _ = pane.killer.kill(); // already dead is fine
    }

    pub fn kill_all(&self) {
        let ids: Vec<String> = self.panes.lock().unwrap().keys().cloned().collect();
        for id in ids {
            self.kill(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn follows_the_cwd_in_one_chunk_and_reports_the_last() {
        let mut t = CwdTracker::default();
        assert_eq!(t.feed(b"\x1b]9;9;C:\\a\x07PS> \x1b]9;9;C:\\b\x07PS> ").as_deref(), Some("C:\\b"));
        assert_eq!(t.feed(b"plain output"), None);
    }

    #[test]
    fn follows_a_sequence_split_across_chunks() {
        let mut t = CwdTracker::default();
        assert_eq!(t.feed(b"out \x1b]9;9;/home/m"), None);
        assert_eq!(t.feed(b"e/w\x1b\\$ ").as_deref(), Some("/home/me/w"));
        // Consumed: the same sequence is not reported twice.
        assert_eq!(t.feed(b"more"), None);
    }

    #[test]
    fn reads_a_quoted_cwd_and_non_ascii_split_mid_character() {
        let mut t = CwdTracker::default();
        assert_eq!(t.feed(b"\x1b]9;9;\"C:\\My Dir\"\x07").as_deref(), Some("C:\\My Dir"));
        let osc = "\x1b]9;9;/home/zoë\x07".as_bytes();
        let cut = osc.len() - 3; // inside the two bytes of ë
        assert_eq!(t.feed(&osc[..cut]), None);
        assert_eq!(t.feed(&osc[cut..]).as_deref(), Some("/home/zoë"));
    }

    #[test]
    fn keeps_only_a_short_carry() {
        let mut t = CwdTracker::default();
        t.feed(&vec![b'x'; 10_000]);
        assert!(t.carry.len() <= CARRY);
    }

    fn inputs<'a>(shell: &'a ShellInfo, inherited: Vec<(&str, &str)>, windows: bool) -> EnvInputs<'a> {
        EnvInputs {
            inherited: inherited.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
            windows,
            effective_path: "/fresh/bin",
            shell,
            hook_env: vec![],
            lc_env: vec![],
            pane_id: "p_1",
            lc_token: None,
            role: None,
            crew: None,
            agent: None,
        }
    }

    #[test]
    fn a_pane_never_inherits_an_outer_panes_identity_or_an_outer_claude_session() {
        let shell = ShellInfo { file: "sh".into(), args: vec![], env: vec![] };
        let env = build_env(inputs(
            &shell,
            vec![
                ("HOME", "/home/me"),
                ("LIGHTCODE_LC_TOKEN", "outer"),
                ("LIGHTCODE_LC_SOCKET", "outer.sock"),
                ("LIGHTCODE_CREW", "c1"),
                ("LIGHTCODE_LEAD", "1"),
                ("CLAUDECODE", "1"),
                ("CLAUDE_CONFIG_DIR", "/me/.claude-1"),
            ],
            false,
        ));
        assert_eq!(env.get("HOME"), Some("/home/me"));
        assert_eq!(env.get("CLAUDE_CONFIG_DIR"), Some("/me/.claude-1"));
        for gone in ["LIGHTCODE_LC_TOKEN", "LIGHTCODE_LC_SOCKET", "LIGHTCODE_CREW", "LIGHTCODE_LEAD", "CLAUDECODE"] {
            assert_eq!(env.get(gone), None, "{gone}");
        }
        assert_eq!(env.get("LIGHTCODE_PANE"), Some("p_1"));
        assert_eq!(env.get("PATH"), Some("/fresh/bin"));
    }

    #[test]
    fn windows_path_keeps_its_spelling_and_is_one_variable() {
        let shell = ShellInfo { file: "pwsh".into(), args: vec![], env: vec![] };
        let mut i = inputs(&shell, vec![("Path", "C:\\old")], true);
        i.lc_env = vec![("Path".into(), "C:\\lc;C:\\fresh".into())];
        let env = build_env(i);
        let paths: Vec<_> = env.iter().filter(|(k, _)| k.eq_ignore_ascii_case("path")).collect();
        assert_eq!(paths, [&("Path".to_string(), "C:\\lc;C:\\fresh".to_string())]);
    }

    #[test]
    fn issued_identity_role_and_crew_are_set_only_when_given() {
        let shell = ShellInfo { file: "sh".into(), args: vec![], env: vec![] };
        let role = RoleEnv { id: "reviewer".into(), prompt: "Say \"hi\"".into(), squad_dir: "/r/.squad".into() };
        let crew = CrewEnv { id: "c9".into(), handle: "w1".into(), lead: false };
        let mut i = inputs(&shell, vec![], true);
        i.lc_token = Some("tok");
        i.role = Some(&role);
        i.crew = Some(&crew);
        i.agent = Some("codex");
        let env = build_env(i);
        assert_eq!(env.get("LIGHTCODE_LC_TOKEN"), Some("tok"));
        assert_eq!(env.get("LIGHTCODE_ROLE"), Some("reviewer"));
        assert!(!env.get("LIGHTCODE_ROLE_PROMPT").unwrap().contains('"'), "Windows prompt is made argument-safe");
        assert_eq!(env.get("LIGHTCODE_HANDLE"), Some("w1"));
        assert_eq!(env.get("LIGHTCODE_LEAD"), None);
        assert_eq!(env.get("LIGHTCODE_AGENT"), Some("codex"));
    }

    #[derive(Default)]
    struct Recorder {
        tx: Mutex<Option<mpsc::Sender<String>>>,
    }

    impl PtyEvents for Recorder {
        fn data(&self, _: &str, bytes: &[u8]) {
            if let Some(tx) = self.tx.lock().unwrap().as_ref() {
                let _ = tx.send(format!("data:{}", String::from_utf8_lossy(bytes)));
            }
        }
        fn exit(&self, pane: &str, code: u32) {
            if let Some(tx) = self.tx.lock().unwrap().as_ref() {
                let _ = tx.send(format!("exit:{pane}:{code}"));
            }
        }
        fn cwd(&self, _: &str, cwd: &str) {
            if let Some(tx) = self.tx.lock().unwrap().as_ref() {
                let _ = tx.send(format!("cwd:{cwd}"));
            }
        }
        fn status(&self, _: StatusUpdate) {}
    }

    /// A real shell in a real pty: output streams, input arrives, exit is reported.
    #[test]
    fn runs_a_shell_and_reports_its_output_and_exit() {
        let d = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let rec = Arc::new(Recorder { tx: Mutex::new(Some(tx)) });
        let mgr = PtyManager::new(ShellIntegration { data_dir: d.path().into(), ..Default::default() }, rec, Arc::new(NoSessions));
        let r = mgr
            .spawn(SpawnOptions { pane_id: "p_t".into(), cwd: Some(d.path().to_string_lossy().into()), cols: 80, rows: 24, ..Default::default() })
            .unwrap();
        assert!(!r.cwd_fallback);
        let mut seen = String::new();
        let mut exited = false;
        let mut typed = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(m) if m.starts_with("exit:p_t") => {
                    exited = true;
                    break;
                }
                Ok(m) => {
                    // ConPTY asks where the cursor is and waits for the answer;
                    // in the app the terminal emulator gives it.
                    if m.contains("\x1b[6n") {
                        mgr.write("p_t", b"\x1b[1;1R");
                    }
                    seen.push_str(&m);
                    // Type once the shell has drawn its first prompt.
                    if !typed && seen.contains("cwd:") {
                        typed = true;
                        mgr.write("p_t", b"echo light-$((40+2))-code\r");
                        mgr.write("p_t", b"exit\r");
                    }
                }
                Err(_) => {}
            }
        }
        assert!(exited, "no exit; output was: {seen}");
        assert!(seen.contains("cwd:"), "the prompt hook reports the cwd: {seen}");
        assert!(!mgr.is_running("p_t"));
    }

    #[test]
    fn a_missing_cwd_falls_back_to_home() {
        let d = tempfile::tempdir().unwrap();
        let mgr = PtyManager::new(ShellIntegration { data_dir: d.path().into(), ..Default::default() }, Arc::new(Recorder::default()), Arc::new(NoSessions));
        let r = mgr
            .spawn(SpawnOptions { pane_id: "p_x".into(), cwd: Some("/no/such/folder/here".into()), cols: 80, rows: 24, ..Default::default() })
            .unwrap();
        assert!(r.cwd_fallback);
        mgr.kill("p_x");
        assert!(!mgr.is_running("p_x"));
    }
}
