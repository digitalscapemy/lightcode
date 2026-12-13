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

/// One row of the permissions view.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PermissionCheck {
    pub id: String,
    pub label: String,
    pub ok: bool,
    pub detail: String,
    /// The guide that walks the person through fixing it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guide: Option<&'static str>,
}

/// Every check, each trying the real thing gently. `policy` is the effective
/// PowerShell execution policy (Windows), `git` the first line of
/// `git --version`; both are asked by the caller, off the UI thread.
pub fn check_permissions(
    places: &crate::shortcuts::ShortcutPlaces,
    project_root: Option<&str>,
    policy: Option<&str>,
    git: Option<&str>,
) -> Vec<PermissionCheck> {
    use crate::shortcuts::{Style, policy_blocks_profile, profile_targets};
    let windows = places.style == Style::PowerShell;
    let mut out = Vec::new();
    if windows {
        let blocked = policy.is_some_and(policy_blocks_profile);
        let shown = match policy {
            None => "Could not read the execution policy".to_string(),
            Some(p) if blocked && p.eq_ignore_ascii_case("undefined") => "Execution policy: Restricted".into(),
            Some(p) => format!("Execution policy: {p}"),
        };
        out.push(PermissionCheck {
            id: "execution-policy".into(),
            label: "PowerShell loads $PROFILE".into(),
            ok: !blocked,
            detail: shown,
            guide: blocked.then_some("execution-policy"),
        });
    }
    let cfa = |p: &Probe| (windows && p.blocked_by_os()).then_some("controlled-folder-access");
    let detail = |ok: bool, path: &Path, p: &Probe| {
        if ok { path.display().to_string() } else { format!("{} ({})", path.display(), p.reason.as_deref().unwrap_or("?")) }
    };
    for file in profile_targets(places.style, &places.docs, &places.home) {
        let r = can_rewrite(&file);
        let label = if windows {
            "Write $PROFILE".to_string()
        } else {
            format!("Write ~/{}", file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
        };
        out.push(PermissionCheck { id: format!("profile:{}", file.display()), label, ok: r.ok, detail: detail(r.ok, &file, &r), guide: cfa(&r) });
    }
    let d = can_write_in(&places.data_dir);
    out.push(PermissionCheck {
        id: "app-data".into(),
        label: "Save settings and shortcuts".into(),
        ok: d.ok,
        detail: detail(d.ok, &places.data_dir, &d),
        guide: None,
    });
    if let Some(root) = project_root.filter(|r| !r.is_empty()) {
        let r = can_write_in(Path::new(root));
        out.push(PermissionCheck {
            id: "project-root".into(),
            label: "Create projects in the main folder".into(),
            ok: r.ok,
            detail: detail(r.ok, Path::new(root), &r),
            guide: cfa(&r),
        });
    }
    out.push(PermissionCheck {
        id: "git".into(),
        label: "Git (for worktrees and Fan-out)".into(),
        ok: git.is_some(),
        detail: git.unwrap_or("git was not found on PATH").into(),
        guide: git.is_none().then_some("git-missing"),
    });
    out
}

/// First line of `git --version`, or None when git cannot be run.
pub fn git_version() -> Option<String> {
    let mut cmd = crate::proc::hidden("git");
    cmd.arg("--version");
    crate::proc::run(cmd, std::time::Duration::from_secs(5)).filter(|o| o.success).and_then(|o| crate::proc::first_line(&o.stdout))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_full_list_names_each_check_and_the_guide_for_a_failure() {
        use crate::shortcuts::{ShortcutPlaces, Style};
        let d = tempfile::tempdir().unwrap();
        let places = ShortcutPlaces { data_dir: d.path().join("data"), docs: d.path().join("docs"), home: d.path().join("home"), style: Style::PowerShell };
        let checks = check_permissions(&places, Some(&d.path().to_string_lossy()), Some("Undefined"), None);
        let ids: Vec<&str> = checks.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids[0], "execution-policy");
        assert!(ids.iter().filter(|i| i.starts_with("profile:")).count() == 2);
        assert!(ids.contains(&"app-data") && ids.contains(&"project-root"));
        assert_eq!(checks[0].detail, "Execution policy: Restricted");
        assert_eq!(checks[0].guide, Some("execution-policy"));
        let git = checks.last().unwrap();
        assert_eq!((git.ok, git.guide), (false, Some("git-missing")));
        let fine = check_permissions(&places, None, Some("RemoteSigned"), Some("git version 2.56"));
        assert!(fine[0].ok && fine.last().unwrap().ok);
        assert!(!fine.iter().any(|c| c.id == "project-root"));
        assert!(super::git_version().is_some_and(|v| v.starts_with("git version")));
    }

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
