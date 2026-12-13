//! What one running Light Code may assume about the others.
//!
//! Two instances are a supported way to work: the `lc` socket was deliberately
//! made pid-keyed rather than taking the workflow away with a single-instance
//! lock. But "supported" only held for the socket. Everything else under the
//! data folder was written as though this process were the only one: a shared
//! hook spool that each launch purges, a whole-document state.json every window
//! rewrites, and settings files truncated in place while another instance's
//! agent is reading them.
//!
//! This module is the small set of primitives that makes the rest of it as
//! careful as the socket already was: is that pid still alive, write this file
//! without ever exposing a half-written version, and who owns the files only one
//! instance may own.

use std::fs;
use std::path::Path;

/// True unless the process is provably gone.
///
/// The distinction that matters is "no such process" versus everything else.
/// Access denied is a live process owned by another user: answering "dead"
/// there is how you delete a running instance's files. So anything other than
/// a definite "not found" is treated as alive, and the cost of being wrong is a
/// stale file nobody looks at rather than a window losing its work.
pub fn is_pid_alive(pid: i64) -> bool {
    if pid <= 0 || pid > u32::MAX as i64 {
        return false;
    }
    platform::alive(pid as u32)
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    pub fn alive(pid: u32) -> bool {
        // SAFETY: plain Win32 calls on a handle we open and close here.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                // Only "no such pid" means gone; access denied is somebody's live process.
                return GetLastError() != ERROR_INVALID_PARAMETER;
            }
            let mut code: u32 = 0;
            let ok = GetExitCodeProcess(h, &mut code);
            CloseHandle(h);
            // A process that has exited but whose handle someone still holds is gone too.
            ok == 0 || code == STILL_ACTIVE as u32
        }
    }
}

#[cfg(unix)]
mod platform {
    pub fn alive(pid: u32) -> bool {
        let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
        // SAFETY: signal 0 only checks for existence and permission.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
}

/// The pid a `<prefix><pid>` directory or file name belongs to, or None.
///
/// Strict on purpose: callers delete whatever this returns a pid for, and a
/// loose match is how a sweep reaches something it did not write.
pub fn owner_pid(name: &str, prefix: &str) -> Option<u32> {
    let digits = name.strip_prefix(prefix)?;
    let mut bytes = digits.bytes();
    let first = bytes.next()?;
    if !(b'1'..=b'9').contains(&first) || !bytes.all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Write a file so no reader can ever see it partly written.
///
/// Temporary beside the target, then rename: a same-directory rename is atomic,
/// so a concurrent reader gets either the whole old file or the whole new one.
/// The temporary carries our pid so two instances writing at once cannot land
/// on the same scratch name and hand each other's bytes over.
///
/// Returns false rather than failing loudly: every caller has something
/// sensible to do without the write, and none of them should take the app down.
pub fn atomic_write(file: &Path, data: &str) -> bool {
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = Path::new(&tmp);
    if fs::write(tmp, data).and_then(|_| fs::rename(tmp, file)).is_ok() {
        return true;
    }
    let _ = fs::remove_file(tmp);
    false
}

/// Claim a file only one instance may write, and say whether we got it.
///
/// Used for state.json, which is a whole-window document: tabs, layout, window
/// bounds. Two instances saving it means last-quit-wins and the other window's
/// tabs are simply gone. Merging two windows' tab lists does not mean anything,
/// so the answer is ownership rather than merging: the first instance saves,
/// later ones read the file and leave it alone.
///
/// A claim by a dead pid is taken over, so a crash costs nothing beyond the
/// next launch. A claim by a live pid is honoured even if that instance is
/// idle, because "idle" is not a state we can see and being wrong loses tabs.
pub fn claim_ownership(file: &Path) -> bool {
    let me = std::process::id();
    if let Ok(text) = fs::read_to_string(file)
        && let Some(pid) = owner_pid(text.trim(), "")
        && pid != me
        && is_pid_alive(pid as i64)
    {
        return false;
    }
    // Missing or unreadable claim: nobody's, overwrite it.
    atomic_write(file, &me.to_string())
}

/// Give up a claim, but only if it is still ours.
pub fn release_ownership(file: &Path) {
    let Ok(text) = fs::read_to_string(file) else { return };
    if owner_pid(text.trim(), "") == Some(std::process::id()) {
        let _ = fs::remove_file(file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A pid that is certainly not running. Not a small number: pid 1 exists
    /// on POSIX and low pids are real on Windows. Windows pids are multiples of
    /// 4, so an odd number is never handed out there either.
    const DEAD_PID: i64 = 4_194_303;

    fn dir() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("lc-inst-").tempdir().unwrap()
    }

    #[test]
    fn knows_its_own_process_is_running() {
        assert!(is_pid_alive(std::process::id() as i64));
    }

    #[test]
    fn reports_a_pid_nothing_owns_as_gone() {
        assert!(!is_pid_alive(DEAD_PID));
    }

    #[test]
    fn treats_nonsense_as_gone() {
        assert!(!is_pid_alive(0));
        assert!(!is_pid_alive(-1));
    }

    #[test]
    fn owner_pid_reads_a_bare_pid_and_one_behind_a_prefix() {
        assert_eq!(owner_pid("1234", ""), Some(1234));
        assert_eq!(owner_pid("lc-1234", "lc-"), Some(1234));
    }

    #[test]
    fn owner_pid_refuses_anything_it_did_not_write() {
        // Callers delete whatever this returns a pid for.
        assert_eq!(owner_pid("spool", ""), None);
        assert_eq!(owner_pid("012", ""), None); // a pid never has a leading zero
        assert_eq!(owner_pid("12a", ""), None);
        assert_eq!(owner_pid("", ""), None);
        assert_eq!(owner_pid("-5", ""), None);
        assert_eq!(owner_pid("+5", ""), None);
        assert_eq!(owner_pid("1234", "lc-"), None);
    }

    #[test]
    fn atomic_write_writes_and_replaces_whole() {
        let d = dir();
        let file = d.path().join("x.json");
        assert!(atomic_write(&file, "aaaaaaaaaaaaaaaa"));
        assert!(atomic_write(&file, "b"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "b");
    }

    #[test]
    fn atomic_write_leaves_no_temporary_behind() {
        let d = dir();
        atomic_write(&d.path().join("x.json"), "hi");
        let names = || -> Vec<String> {
            fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
        };
        assert_eq!(names(), ["x.json"]);
        // A folder that does not exist: the write cannot succeed, and no scratch file survives.
        assert!(!atomic_write(&d.path().join("sub").join("deep").join("y.json"), "hi"));
        assert_eq!(names(), ["x.json"]);
    }

    #[test]
    fn claim_is_granted_when_nobody_holds_it_and_regranted_to_us() {
        let d = dir();
        let file = d.path().join("state.owner");
        assert!(claim_ownership(&file));
        assert_eq!(fs::read_to_string(&file).unwrap(), std::process::id().to_string());
        assert!(claim_ownership(&file));
    }

    #[test]
    fn claim_is_refused_while_a_live_process_holds_it() {
        let d = dir();
        let file = d.path().join("state.owner");
        let mut other = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sleep" })
            .args(if cfg!(windows) { &["/c", "ping -n 5 127.0.0.1 >nul"][..] } else { &["5"][..] })
            .spawn()
            .unwrap();
        fs::write(&file, other.id().to_string()).unwrap();
        assert!(!claim_ownership(&file));
        let _ = other.kill();
        let _ = other.wait();
    }

    #[test]
    fn claim_is_taken_over_from_a_dead_or_unreadable_claim() {
        // A crash must not cost the next launch its ability to save.
        let d = dir();
        let file = d.path().join("state.owner");
        fs::write(&file, DEAD_PID.to_string()).unwrap();
        assert!(claim_ownership(&file));
        fs::write(&file, "not a pid at all").unwrap();
        assert!(claim_ownership(&file));
    }

    #[test]
    fn release_drops_only_our_own_claim() {
        let d = dir();
        let file = d.path().join("state.owner");
        claim_ownership(&file);
        release_ownership(&file);
        assert!(!file.exists());

        fs::write(&file, DEAD_PID.to_string()).unwrap();
        release_ownership(&file);
        assert!(file.exists());

        release_ownership(&d.path().join("nothing.owner")); // no claim: says nothing
    }
}
