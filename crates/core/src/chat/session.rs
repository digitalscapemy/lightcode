//! One running chat: the agent's process, a thread reading its output, and
//! the protocol between them.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use super::{ChatAgent, ChatEvent, Decision, PermissionMode, Protocol, claude, codex};
use crate::agent_bins::Platform;
use crate::inherited_env::is_claude_session_var;
use crate::proc::hidden;
use crate::tool_check::{current_path, which_in};

#[derive(Clone, Debug)]
pub struct ChatOptions {
    pub agent: ChatAgent,
    pub cwd: PathBuf,
    pub mode: PermissionMode,
    /// A conversation to carry on (Claude's session id, Codex's thread id).
    pub resume: Option<String>,
    pub model: Option<String>,
    /// Extra environment, such as an account's CLAUDE_CONFIG_DIR.
    pub env: Vec<(String, String)>,
}

pub type OnEvent = Arc<dyn Fn(ChatEvent) + Send + Sync>;

struct Inner {
    proto: Mutex<Box<dyn Protocol>>,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    on_event: OnEvent,
}

impl Inner {
    fn write(&self, lines: Vec<String>) {
        if lines.is_empty() {
            return;
        }
        let mut stdin = self.stdin.lock().unwrap();
        if let Some(w) = stdin.as_mut() {
            for l in lines {
                if w.write_all(l.as_bytes()).and_then(|_| w.write_all(b"\n")).is_err() {
                    break;
                }
            }
            let _ = w.flush();
        }
    }

    fn emit(&self, events: Vec<ChatEvent>) {
        for e in events {
            (self.on_event)(e);
        }
    }
}

/// A running conversation. Dropping it ends the agent.
pub struct ChatSession {
    inner: Arc<Inner>,
}

/// How to start `bin` with `args` on this machine: npm installs a .cmd shim
/// on Windows, which only cmd.exe can run.
fn command_for(bin: &Path, args: &[String]) -> std::process::Command {
    let lower = bin.to_string_lossy().to_lowercase();
    if cfg!(windows) && (lower.ends_with(".cmd") || lower.ends_with(".bat")) {
        let mut c = hidden("cmd.exe");
        c.arg("/d").arg("/c").arg(bin).args(args);
        c
    } else if cfg!(windows) && lower.ends_with(".ps1") {
        let mut c = hidden("powershell.exe");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(bin).args(args);
        c
    } else {
        let mut c = hidden(bin);
        c.args(args);
        c
    }
}

impl ChatSession {
    pub fn start(opts: ChatOptions, on_event: OnEvent) -> std::io::Result<ChatSession> {
        let (bin, args, proto): (&str, Vec<String>, Box<dyn Protocol>) = match opts.agent {
            ChatAgent::Claude => (
                "claude",
                claude::args(opts.mode, opts.resume.as_deref(), opts.model.as_deref()),
                Box::new(claude::Claude::new()),
            ),
            ChatAgent::Codex => (
                "codex",
                codex::args(),
                Box::new(codex::Codex::new(&opts.cwd.to_string_lossy(), opts.mode, opts.resume.as_deref(), opts.model.as_deref())),
            ),
        };
        let path = current_path();
        let exe = which_in(bin, &path, Platform::current()).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, format!("{} is not installed, or not on PATH.", opts.agent.label()))
        })?;
        let mut cmd = command_for(&exe, &args);
        cmd.current_dir(&opts.cwd).env("PATH", &path);
        // A Light Code started from inside a Claude session must not hand the
        // agent that session's markers.
        for (k, _) in std::env::vars() {
            if is_claude_session_var(&k) {
                cmd.env_remove(k);
            }
        }
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let stdin = child.stdin.take();
        let inner = Arc::new(Inner { proto: Mutex::new(proto), stdin: Mutex::new(stdin), child: Mutex::new(Some(child)), on_event });
        let first = inner.proto.lock().unwrap().start();
        inner.write(first);

        // Kept for the exit message: an agent that dies at once says why on stderr.
        let last_err = Arc::new(Mutex::new(String::new()));
        let err_sink = Arc::clone(&last_err);
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut e = err_sink.lock().unwrap();
                if e.len() < 4096 {
                    e.push_str(&line);
                    e.push('\n');
                }
            }
        });

        let reader = Arc::clone(&inner);
        thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match r.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let (events, replies) = reader.proto.lock().unwrap().on_line(line.trim_end());
                        reader.write(replies);
                        reader.emit(events);
                    }
                }
            }
            let code = reader.child.lock().unwrap().as_mut().and_then(|c| c.wait().ok()).and_then(|s| s.code());
            let err = last_err.lock().unwrap().trim().to_string();
            if code.is_some_and(|c| c != 0) && !err.is_empty() {
                (reader.on_event)(ChatEvent::Error(err));
            }
            (reader.on_event)(ChatEvent::Exited { code });
        });
        Ok(ChatSession { inner })
    }

    pub fn send(&self, text: &str) {
        let lines = self.inner.proto.lock().unwrap().send(text);
        self.inner.write(lines);
    }

    pub fn decide(&self, request: &str, decision: Decision) {
        let (events, lines) = self.inner.proto.lock().unwrap().decide(request, decision);
        self.inner.write(lines);
        self.inner.emit(events);
    }

    pub fn interrupt(&self) {
        let lines = self.inner.proto.lock().unwrap().interrupt();
        self.inner.write(lines);
    }

    pub fn set_mode(&self, mode: PermissionMode) {
        let lines = self.inner.proto.lock().unwrap().set_mode(mode);
        self.inner.write(lines);
    }

    /// End the agent. Its conversation stays on disk and can be resumed.
    pub fn stop(&self) {
        self.inner.stdin.lock().unwrap().take();
        if let Some(c) = self.inner.child.lock().unwrap().as_mut() {
            // The agent may sit under a cmd.exe shim: end the whole tree.
            #[cfg(windows)]
            {
                let mut t = hidden("taskkill.exe");
                t.args(["/T", "/F", "/PID", &c.id().to_string()]);
                let _ = crate::proc::run(t, std::time::Duration::from_secs(5));
            }
            let _ = c.kill();
        }
    }
}

impl Drop for ChatSession {
    fn drop(&mut self) {
        self.stop();
    }
}
