//! Running a short-lived helper program: hidden, bounded in time, never fatal.

use std::ffi::OsStr;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// A program's outcome: whether it exited 0, and what it printed on stdout.
#[derive(Debug, Clone)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// A command with no console window on Windows (the app has none to share).
pub fn hidden(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Run `cmd` to completion or kill it at `timeout`. None when it could not be
/// started or ran out of time: every caller treats that as "no answer".
pub fn run(mut cmd: Command, timeout: Duration) -> Option<Output> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    // Both pipes drained at once: a program filling one while we wait on the
    // other would block for ever.
    let err_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let bytes = reader.join().unwrap_or_default();
    let err = err_reader.join().unwrap_or_default();
    Some(Output {
        success: status.success(),
        stdout: String::from_utf8_lossy(&bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
    })
}

/// The first non-empty line of some output, at most 80 chars.
pub fn first_line(s: &str) -> Option<String> {
    s.replace('\0', "")
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(80).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_stdout_and_success() {
        let mut cmd = hidden(if cfg!(windows) { "cmd" } else { "sh" });
        cmd.args(if cfg!(windows) { &["/c", "echo hello"][..] } else { &["-c", "echo hello"][..] });
        let out = run(cmd, Duration::from_secs(5)).unwrap();
        assert!(out.success);
        assert_eq!(first_line(&out.stdout).as_deref(), Some("hello"));
    }

    #[test]
    fn gives_up_on_a_program_that_runs_too_long() {
        let mut cmd = hidden(if cfg!(windows) { "cmd" } else { "sleep" });
        cmd.args(if cfg!(windows) { &["/c", "ping -n 6 127.0.0.1 >nul"][..] } else { &["5"][..] });
        let started = Instant::now();
        assert!(run(cmd, Duration::from_millis(300)).is_none());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn says_nothing_for_a_program_that_does_not_exist() {
        assert!(run(hidden("no-such-program-lightcode"), Duration::from_secs(1)).is_none());
    }

    #[test]
    fn first_line_skips_blanks_and_nuls() {
        assert_eq!(first_line("\r\n\0 v1.2\0\r\nmore").as_deref(), Some("v1.2"));
        assert_eq!(first_line("  \n"), None);
    }
}
