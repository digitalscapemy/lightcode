//! Can Light Code do what its features need, above all write the shortcuts into
//! $PROFILE? Each check tries the real thing in the gentlest way: a write test
//! drops a tiny temporary file and deletes it at once, and never creates or
//! changes anything the user has. Nothing here fixes a problem; each failed
//! check names the guide that walks the user through it.
//!
//! The full `check_permissions` list is assembled where the shortcuts module
//! (execution policy, profile targets) lives.

use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub ok: bool,
    /// Why not, in the terms the guides key on: EPERM for "the OS said no".
    pub reason: Option<String>,
}

impl Probe {
    fn ok() -> Self {
        Self { ok: true, reason: None }
    }
    fn no(reason: impl Into<String>) -> Self {
        Self { ok: false, reason: Some(reason.into()) }
    }
    /// Windows Defender's Controlled Folder Access and plain ACLs both look
    /// like this; the guide for it is offered only then.
    pub fn blocked_by_os(&self) -> bool {
        self.reason.as_deref() == Some("EPERM")
    }
}

fn reason(err: &std::io::Error) -> String {
    match err.kind() {
        ErrorKind::PermissionDenied => "EPERM".into(),
        ErrorKind::NotFound => "ENOENT".into(),
        _ => err.to_string(),
    }
}

/// Can a file be created in `dir`? Tries the nearest existing parent, which is
/// where a folder not made yet would really be created.
pub fn can_write_in(dir: &Path) -> Probe {
    let mut target = dir;
    while !target.exists() {
        match target.parent() {
            Some(up) if up != target && !up.as_os_str().is_empty() => target = up,
            _ => return Probe::no("no such folder"),
        }
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let probe = target.join(format!(".lightcode-write-test-{}-{nanos}", std::process::id()));
    match fs::write(&probe, "") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            Probe::ok()
        }
        Err(e) => {
            let _ = fs::remove_file(&probe);
            Probe::no(reason(&e))
        }
    }
}

/// Can an existing file be rewritten? Opens it for append without writing,
/// which asks the OS the real question and leaves content and mtime alone.
pub fn can_rewrite(file: &Path) -> Probe {
    if !file.exists() {
        return can_write_in(file.parent().unwrap_or(Path::new(".")));
    }
    match fs::metadata(file) {
        Ok(m) if !m.is_file() => return Probe::no("not a file"),
        Err(e) => return Probe::no(reason(&e)),
        _ => {}
    }
    match OpenOptions::new().append(true).open(file) {
        Ok(_) => Probe::ok(),
        Err(e) => Probe::no(reason(&e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
    }

    #[test]
    fn leaves_an_existing_profile_exactly_as_it_was() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("Microsoft.PowerShell_profile.ps1");
        fs::write(&file, "# mine\r\n").unwrap();
        let before = fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(can_rewrite(&file).ok);
        assert_eq!(fs::read_to_string(&file).unwrap(), "# mine\r\n");
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), before);
    }

    #[test]
    fn leaves_no_probe_file_behind() {
        let d = tempfile::tempdir().unwrap();
        assert!(can_write_in(d.path()).ok);
        assert!(names(d.path()).is_empty());
    }

    #[test]
    fn tests_the_nearest_existing_folder_for_one_not_made_yet() {
        let d = tempfile::tempdir().unwrap();
        assert!(can_write_in(&d.path().join("PowerShell").join("deeper")).ok);
        assert!(names(d.path()).is_empty());
    }

    #[test]
    fn reports_a_file_it_may_not_write_with_the_reason() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("profile.ps1");
        fs::write(&file, "x").unwrap();
        let mut perms = fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file, perms.clone()).unwrap();
        let r = can_rewrite(&file);
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&file, perms).unwrap();
        assert!(!r.ok);
        assert!(r.blocked_by_os(), "{r:?}");
    }
}
