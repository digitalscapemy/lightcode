//! The door `lc` comes through.
//!
//! A local socket (a named pipe on Windows), never a network port. Nothing here
//! binds to anything reachable from off the machine: a terminal multiplexer has
//! no business listening on TCP, and a port is a door you cannot see.
//!
//! What this module does NOT do is answer questions. Everything `lc` asks about
//! (pane status, token counts, branches, scrollback) lives with the UI, so a
//! request is handed to an `LcHandler` and its reply carried back. This module
//! owns the socket, the on/off switch, the caller's identity and the timeout.
//!
//! On the switch: it is off until turned on. A socket at 0600 keeps other
//! *users* out; it cannot keep out other programs running as you, and it never
//! could, because letting a program running as you type into a pane is the
//! entire feature. So the protection is not prevention. It is that nothing
//! listens until you say so, and that every pane says when something drove it.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use interprocess::local_socket::{GenericFilePath, ListenerNonblockingMode, ListenerOptions, Stream, prelude::*};
use serde_json::{Map, Value, json};

use crate::instance::atomic_write;
#[cfg(unix)]
use crate::instance::is_pid_alive;
use crate::lc::{LC_OFF_MESSAGE, LC_PIPE_PREFIX, LC_SOCKET_PREFIX, LC_SOCKET_SUFFIX, LcErrorKind, fail, parse_request, resolve_caller, timeout_for};

/// One request is one line; anything larger is not a request we made.
const MAX_REQUEST_BYTES: usize = 256 * 1024;

/// Answers a forwarded request. Call `reply` once, from any thread, whenever
/// the answer is ready; a reply after the timeout is dropped.
pub trait LcHandler: Send + Sync {
    fn handle(&self, req: Map<String, Value>, reply: Box<dyn FnOnce(Value) + Send>);
}

/// Where an instance listens: one path per running app, hence the pid.
///
/// It used to be a single fixed `lc.sock` for everyone, and two Light Codes at
/// once is an ordinary Tuesday. The one that started later unlinked the live
/// socket of the one already running and bound its own at the same path; every
/// `lc` from the first app's panes then landed in the other window. Worst of
/// all, no row in that list matched the caller, so none came back marked `*`,
/// and an agent obeying "never drive your own pane" read a list with no
/// asterisk as a list where everything was safe to drive.
pub fn socket_path(data_dir: &Path, pid: u32) -> PathBuf {
    if cfg!(windows) {
        // The pipe namespace is machine-wide and a pid is easy to guess, so the
        // name also carries 64 random bits: nobody can sit on it in advance.
        // Panes learn it from LIGHTCODE_LC_SOCKET, never by building it.
        let mut r = [0u8; 8];
        getrandom::fill(&mut r).expect("OS random source");
        let tag: String = r.iter().map(|b| format!("{b:02x}")).collect();
        PathBuf::from(format!("{LC_PIPE_PREFIX}{pid}-{tag}"))
    } else {
        socket_dir(data_dir).join(format!("{LC_SOCKET_PREFIX}{pid}{LC_SOCKET_SUFFIX}"))
    }
}

/// The folder unix sockets live in: private to this user (0700), so the
/// socket is never reachable by anyone else, even in the moment between bind
/// and chmod.
pub fn socket_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("lc").join("run")
}

/// Make the socket folder and prove it is ours and closed to everyone else.
/// Refuses (and so leaves the switch off) rather than bind somewhere open.
#[cfg(unix)]
fn private_socket_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let m = fs::symlink_metadata(dir)?;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if !m.is_dir() || m.uid() != me || m.mode() & 0o077 != 0 {
        return Err(std::io::Error::new(ErrorKind::PermissionDenied, "the lc socket folder is not private to this user"));
    }
    Ok(())
}

/// Owner (and SYSTEM) only, protected from inherited entries. The default
/// named-pipe DACL lets everyone read; nobody but this user has any business here.
#[cfg(windows)]
fn owner_only() -> std::io::Result<interprocess::os::windows::security_descriptor::SecurityDescriptor> {
    let sddl = widestring::U16CString::from_str("D:P(A;;GA;;;OW)(A;;GA;;;SY)").map_err(std::io::Error::other)?;
    interprocess::os::windows::security_descriptor::SecurityDescriptor::deserialize(&sddl)
}

/// The pid a socket filename belongs to, or None when the name is not one we
/// wrote. Strict: the sweep deletes whatever this returns a pid for.
pub fn socket_owner_pid(name: &str) -> Option<u32> {
    let digits = name.strip_prefix(LC_SOCKET_PREFIX)?.strip_suffix(LC_SOCKET_SUFFIX)?;
    crate::instance::owner_pid(digits, "")
}

/// Sockets left behind by runs that were killed rather than closed. Only ones
/// whose process is gone: a pid that still answers may be a Light Code
/// somebody is using, and deleting its socket is the accident the pid exists
/// to prevent.
#[cfg(unix)]
fn sweep_dead_sockets(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let Some(name) = e.file_name().to_str().map(String::from) else { continue };
        let Some(pid) = socket_owner_pid(&name) else { continue };
        if pid == std::process::id() || is_pid_alive(pid as i64) {
            continue;
        }
        let _ = fs::remove_file(e.path()); // another instance may have swept it first
    }
}

/// Where the switch is remembered. Its own file, so it survives a state reset.
fn switch_file(data_dir: &Path) -> PathBuf {
    data_dir.join("lc").join("enabled.json")
}

/// Off unless a previous run was explicitly told otherwise.
pub fn load_lc_enabled(data_dir: &Path) -> bool {
    fs::read_to_string(switch_file(data_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .is_some_and(|v| v.get("enabled") == Some(&Value::Bool(true)))
}

pub fn save_lc_enabled(data_dir: &Path, enabled: bool) {
    // Atomic: this file is shared by every running instance, and a reader that
    // caught it half-written would read the switch as off.
    if fs::create_dir_all(data_dir.join("lc")).is_ok() {
        atomic_write(&switch_file(data_dir), &json!({ "enabled": enabled }).to_string());
    }
}

#[derive(Default)]
struct Tokens {
    pane_of: HashMap<String, String>,
    token_of: HashMap<String, String>,
}

type Pending = Arc<Mutex<HashMap<u64, Sender<Value>>>>;

struct Running {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

pub struct LcServer {
    path: PathBuf,
    #[cfg_attr(windows, allow(dead_code))] // the socket folder is a unix thing
    data_dir: PathBuf,
    handler: Arc<dyn LcHandler>,
    tokens: Mutex<Tokens>,
    pending: Pending,
    next_id: Arc<AtomicU64>,
    /// Serialises set_enabled: no two binds are ever in flight at once.
    running: Mutex<Option<Running>>,
}

impl LcServer {
    pub fn new(data_dir: PathBuf, handler: Arc<dyn LcHandler>) -> Arc<Self> {
        let path = socket_path(&data_dir, std::process::id());
        Self::at(path, data_dir, handler)
    }

    /// A server at a chosen path (tests run several in one process).
    pub fn at(path: PathBuf, data_dir: PathBuf, handler: Arc<dyn LcHandler>) -> Arc<Self> {
        Arc::new(Self {
            path,
            data_dir,
            handler,
            tokens: Mutex::new(Tokens::default()),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            running: Mutex::new(None),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Mint the secret a pane's shell carries as LIGHTCODE_LC_TOKEN. One per
    /// pty, replacing any the pane held before: a respawned shell is a new
    /// caller, and the old one's token must stop working with it.
    pub fn issue_token(&self, pane_id: &str) -> String {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("OS random source");
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut t = self.tokens.lock().unwrap();
        if let Some(old) = t.token_of.remove(pane_id) {
            t.pane_of.remove(&old);
        }
        t.pane_of.insert(token.clone(), pane_id.into());
        t.token_of.insert(pane_id.into(), token.clone());
        token
    }

    /// The pty is gone; a request still carrying its token is no longer anyone.
    pub fn revoke_token(&self, pane_id: &str) {
        let mut t = self.tokens.lock().unwrap();
        if let Some(token) = t.token_of.remove(pane_id) {
            t.pane_of.remove(&token);
        }
    }

    pub fn pane_of_token(&self, token: &str) -> Option<String> {
        self.tokens.lock().unwrap().pane_of.get(token).cloned()
    }

    /// Whether `lc` can be reached right now: a fact about the socket, not a
    /// memory of what was last asked for. A bind that failed leaves this false.
    pub fn is_enabled(&self) -> bool {
        self.running.lock().unwrap().is_some()
    }

    /// Turn the door on or off. Off closes the socket outright rather than
    /// answering "refused": a socket that is not there cannot be probed.
    /// Returns once the bind has actually succeeded or failed, so the caller
    /// can report what happened instead of what was intended.
    pub fn set_enabled(self: &Arc<Self>, on: bool) -> std::io::Result<()> {
        let mut running = self.running.lock().unwrap();
        if on == running.is_some() {
            return Ok(());
        }
        if !on {
            Self::shutdown(running.take(), &self.pending, &self.path);
            return Ok(());
        }
        #[cfg(unix)]
        {
            private_socket_dir(&socket_dir(&self.data_dir))?;
            sweep_dead_sockets(&socket_dir(&self.data_dir));
            // A socket somebody still answers on is theirs: refuse rather than
            // unlink it and leave two listeners behind one name. Only a file
            // nobody answers on is a corpse from a run killed before cleanup.
            if let Ok(name) = self.path.as_os_str().to_fs_name::<GenericFilePath>() {
                if Stream::connect(name).is_ok() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AddrInUse,
                        "another program is already listening on the lc socket",
                    ));
                }
            }
            let _ = fs::remove_file(&self.path);
        }
        let name = self.path.as_os_str().to_fs_name::<GenericFilePath>()?;
        // Blocking accept: a request is answered the moment it arrives. Polling
        // a non-blocking accept put its sleep on every single `lc` call.
        #[allow(unused_mut)]
        let mut options = ListenerOptions::new().name(name).nonblocking(ListenerNonblockingMode::Neither);
        #[cfg(windows)]
        {
            use interprocess::os::windows::local_socket::ListenerOptionsExt;
            // The first instance is created with FILE_FLAG_FIRST_PIPE_INSTANCE
            // and remote clients are rejected, both by interprocess itself.
            options = options.security_descriptor(owner_only()?);
        }
        let listener = options.create_sync()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Belt and braces inside the private folder; a failure here is a
            // socket nobody can vouch for, so the switch stays off.
            if let Err(e) = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600)) {
                drop(listener);
                let _ = fs::remove_file(&self.path);
                return Err(e);
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let me = Arc::clone(self);
        let stop2 = Arc::clone(&stop);
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let thread = thread::spawn(move || {
            let _ = ready_tx.send(());
            loop {
                let conn = listener.accept();
                // Woken by `shutdown` connecting to us once the flag is set.
                if stop2.load(Ordering::Relaxed) {
                    break;
                }
                match conn {
                    Ok(conn) => {
                        let me = Arc::clone(&me);
                        thread::spawn(move || me.serve(conn));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(50)),
                }
            }
        });
        // Reported on only once the listener is running, so an immediate
        // switch-off finds a thread to stop.
        let _ = ready_rx.recv();
        *running = Some(Running { stop, thread });
        Ok(())
    }

    pub fn stop(&self) {
        let r = self.running.lock().unwrap().take();
        Self::shutdown(r, &self.pending, &self.path);
    }

    fn shutdown(r: Option<Running>, pending: &Pending, path: &Path) {
        let Some(r) = r else { return };
        r.stop.store(true, Ordering::Relaxed);
        // The listener sits in a blocking accept; one connection wakes it to
        // see the flag. If even that fails the listener is already broken.
        // A connection that lands before the thread is back in accept (or
        // before a pipe instance exists) wakes nothing, so knock until it has
        // actually stopped. Bounded: a listener that never wakes is left to
        // the process exit rather than hanging the switch.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !r.thread.is_finished() && std::time::Instant::now() < deadline {
            if let Ok(name) = path.as_os_str().to_fs_name::<GenericFilePath>() {
                let _ = Stream::connect(name);
            }
            thread::sleep(Duration::from_millis(5));
        }
        if r.thread.is_finished() {
            let _ = r.thread.join();
        }
        for (_, tx) in pending.lock().unwrap().drain() {
            let _ = tx.send(fail(LC_OFF_MESSAGE, LcErrorKind::Transport));
        }
        // Only a path this process is known to have bound.
        if !cfg!(windows) {
            let _ = fs::remove_file(path);
        }
    }

    fn serve(&self, conn: Stream) {
        let mut reader = BufReader::new(conn);
        let mut line = Vec::new();
        let read = (&mut reader).take(MAX_REQUEST_BYTES as u64 + 1).read_until(b'\n', &mut line);
        let answer = match read {
            Err(_) | Ok(0) => return,
            Ok(_) if line.len() > MAX_REQUEST_BYTES => fail("Request too large.", LcErrorKind::Usage),
            Ok(_) if !line.ends_with(b"\n") => return, // the client hung up mid-line
            Ok(_) => self.dispatch(&String::from_utf8_lossy(&line[..line.len() - 1])),
        };
        let mut conn = reader.into_inner();
        let _ = conn.write_all(format!("{answer}\n").as_bytes());
        let _ = conn.flush();
    }

    fn dispatch(&self, line: &str) -> Value {
        if !self.is_enabled() {
            return fail(LC_OFF_MESSAGE, LcErrorKind::Transport);
        }
        let req = match parse_request(line.trim_end_matches('\r')) {
            Ok(r) => r,
            Err(e) => return fail(&e, LcErrorKind::Usage),
        };
        let req = resolve_caller(req, |t| self.pane_of_token(t));
        let timeout = Duration::from_millis(timeout_for(&req));
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let pending = Arc::clone(&self.pending);
        self.handler.handle(
            req,
            Box::new(move |res| {
                // Gone already when it timed out or the switch went off.
                if let Some(tx) = pending.lock().unwrap().remove(&id) {
                    let _ = tx.send(res);
                }
            }),
        );
        let res = rx.recv_timeout(timeout);
        self.pending.lock().unwrap().remove(&id);
        res.unwrap_or_else(|_| fail("The app did not answer in time.", LcErrorKind::Transport))
    }
}

impl crate::pty::TokenIssuer for LcServer {
    fn issue_token(&self, pane_id: &str) -> String {
        LcServer::issue_token(self, pane_id)
    }
    fn revoke_token(&self, pane_id: &str) {
        LcServer::revoke_token(self, pane_id)
    }
}

/// Send one request and read one reply: what the `lc` binary does.
pub fn request(path: &Path, req: &Value, timeout: Duration) -> std::io::Result<Value> {
    let name = path.as_os_str().to_fs_name::<GenericFilePath>()?;
    let conn = Stream::connect(name)?;
    let _ = conn.set_recv_timeout(Some(timeout));
    let mut conn = BufReader::new(conn);
    conn.get_mut().write_all(format!("{req}\n").as_bytes())?;
    let mut line = String::new();
    conn.read_line(&mut line)?;
    serde_json::from_str(&line).map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Echoes the request back, or never answers when it asks to wait.
    struct Echo;
    impl LcHandler for Echo {
        fn handle(&self, req: Map<String, Value>, reply: Box<dyn FnOnce(Value) + Send>) {
            if req.get("cmd") == Some(&json!("wait")) {
                std::mem::forget(reply); // a handler that never answers
                return;
            }
            reply(crate::lc::ok(json!({ "echo": req })));
        }
    }

    fn server(d: &Path) -> Arc<LcServer> {
        let tag = format!("{}-{}", std::process::id(), d.file_name().unwrap().to_string_lossy());
        let path = if cfg!(windows) { PathBuf::from(format!(r"\\.\pipe\lightcode-lc-test-{tag}")) } else { d.join("lc-test.sock") };
        LcServer::at(path, d.into(), Arc::new(Echo))
    }

    fn ask(s: &LcServer, req: Value) -> Value {
        request(s.path(), &req, Duration::from_secs(10)).unwrap()
    }

    #[test]
    fn socket_names_are_read_strictly() {
        assert_eq!(socket_owner_pid("lc-1234.sock"), Some(1234));
        for bad in ["lc-.sock", "lc-012.sock", "lc-12a.sock", "lc.sock", "lc-1234.sock.bak", "x-1234.sock"] {
            assert_eq!(socket_owner_pid(bad), None, "{bad}");
        }
    }

    #[test]
    fn tokens_are_per_pane_and_replaced_on_respawn() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let a = s.issue_token("p_1");
        assert_eq!(a.len(), 32);
        assert_eq!(s.pane_of_token(&a).as_deref(), Some("p_1"));
        let b = s.issue_token("p_1");
        assert_ne!(a, b);
        assert_eq!(s.pane_of_token(&a), None, "the old shell's token stops working");
        s.revoke_token("p_1");
        assert_eq!(s.pane_of_token(&b), None);
    }

    #[test]
    fn answers_through_the_handler_with_the_caller_resolved() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        s.set_enabled(true).unwrap();
        assert!(s.is_enabled());
        let token = s.issue_token("p_real");
        let r = ask(&s, json!({"cmd":"ls","token":token,"from":"p_fake"}));
        assert_eq!(r["ok"], true);
        assert_eq!(r["echo"]["from"], "p_real");
        assert!(r["echo"].get("token").is_none(), "the token never reaches the handler");
        s.stop();
    }

    #[test]
    fn refuses_bad_requests_with_a_usage_error() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        s.set_enabled(true).unwrap();
        let r = ask(&s, json!({"cmd":"format-c"}));
        assert_eq!((r["ok"].clone(), r["kind"].clone()), (json!(false), json!("usage")));
        let huge = json!({"cmd":"send","text":"x".repeat(MAX_REQUEST_BYTES + 10)});
        let r = ask(&s, huge);
        assert_eq!(r["error"], "Request too large.");
        s.stop();
    }

    #[test]
    fn a_handler_that_never_answers_is_settled_when_the_switch_goes_off() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        s.set_enabled(true).unwrap();
        let path = s.path().to_path_buf();
        let waiter = thread::spawn(move || request(&path, &json!({"cmd":"wait","timeoutMs":600000}), Duration::from_secs(20)));
        thread::sleep(Duration::from_millis(300));
        s.stop();
        let r = waiter.join().unwrap().unwrap();
        assert_eq!(r["error"], LC_OFF_MESSAGE);
        assert!(!s.is_enabled());
    }

    #[test]
    fn off_means_no_socket_at_all() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        s.set_enabled(true).unwrap();
        s.set_enabled(false).unwrap();
        assert!(request(s.path(), &json!({"cmd":"ls"}), Duration::from_secs(2)).is_err());
        // And it can be turned on again.
        s.set_enabled(true).unwrap();
        assert_eq!(ask(&s, json!({"cmd":"ls"}))["ok"], true);
        s.stop();
    }

    #[test]
    fn switching_on_and_off_at_once_never_hangs_or_leaves_a_listener() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        for _ in 0..25 {
            s.set_enabled(true).unwrap();
            s.set_enabled(false).unwrap();
        }
        assert!(request(s.path(), &json!({"cmd":"ls"}), Duration::from_secs(2)).is_err());
    }

    #[test]
    fn a_name_already_taken_is_refused_not_shared() {
        // Somebody (another program, another user) holding the name first must
        // turn the switch off, never leave two listeners behind one name.
        let d = tempfile::tempdir().unwrap();
        let first = server(d.path());
        first.set_enabled(true).unwrap();
        let squatter = LcServer::at(first.path().to_path_buf(), d.path().into(), Arc::new(Echo));
        assert!(squatter.set_enabled(true).is_err());
        assert!(!squatter.is_enabled());
        assert_eq!(ask(&first, json!({"cmd":"ls"}))["ok"], true);
        first.stop();
    }

    #[cfg(windows)]
    #[test]
    fn pipe_names_cannot_be_guessed_from_the_pid() {
        let d = std::path::Path::new("unused");
        let (a, b) = (socket_path(d, 42), socket_path(d, 42));
        assert_ne!(a, b);
        assert!(a.to_string_lossy().starts_with(r"\\.\pipe\lightcode-lc-42-"));
    }

    #[cfg(unix)]
    #[test]
    fn the_socket_lives_in_a_folder_only_its_owner_can_enter() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let s = LcServer::new(d.path().into(), Arc::new(Echo));
        s.set_enabled(true).unwrap();
        let mode = fs::metadata(socket_dir(d.path())).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        s.stop();
    }

    #[test]
    fn the_switch_is_remembered_and_off_by_default() {
        let d = tempfile::tempdir().unwrap();
        assert!(!load_lc_enabled(d.path()));
        save_lc_enabled(d.path(), true);
        assert!(load_lc_enabled(d.path()));
        save_lc_enabled(d.path(), false);
        assert!(!load_lc_enabled(d.path()));
    }
}
