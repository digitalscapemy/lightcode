//! Which agents can be started here: is each adapter's command on PATH?
//!
//! For the pickers only, which dim an agent that is not found rather than hide
//! it: a PATH the app was started with is not always the PATH a pane's login
//! shell ends up with, so "not found" is said, never enforced.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::agents::AGENTS;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    Windows,
    Mac,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Linux
        }
    }
}

/// Places a command-line agent commonly lands that a GUI app's PATH may lack.
pub fn extra_dirs(platform: Platform, home: &Path) -> Vec<PathBuf> {
    if platform == Platform::Windows {
        return Vec::new();
    }
    vec![
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
        home.join(".local").join("bin"),
        home.join(".npm-global").join("bin"),
    ]
}

pub struct PathQuery<'a> {
    pub path: &'a str,
    pub pathext: Option<&'a str>,
    pub platform: Platform,
    pub extra: &'a [PathBuf],
    pub exists: &'a dyn Fn(&Path) -> bool,
}

/// Whether `bin` is a file in one of the PATH folders. On Windows a command is
/// found by any PATHEXT extension, plus `.ps1`, which is how npm installs one
/// for PowerShell. Pure apart from `exists`.
pub fn on_path(bin: &str, o: &PathQuery) -> bool {
    if bin.is_empty() {
        return true; // the shell adapter starts nothing, so it can never be missing
    }
    let sep = if o.platform == Platform::Windows { ';' } else { ':' };
    let exts: Vec<String> = if o.platform == Platform::Windows {
        std::iter::once(String::new())
            .chain(o.pathext.unwrap_or(".COM;.EXE;.BAT;.CMD").split(';').filter(|e| !e.is_empty()).map(String::from))
            .chain(std::iter::once(".PS1".to_string()))
            .map(|e| e.to_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    let dirs = o
        .path
        .split(sep)
        .filter(|d| !d.trim().is_empty())
        .map(|d| PathBuf::from(d.trim_matches('"')))
        .chain(o.extra.iter().cloned());
    for dir in dirs {
        for ext in &exts {
            if (o.exists)(&dir.join(format!("{bin}{ext}"))) {
                return true;
            }
        }
    }
    false
}

static CACHE: Mutex<Option<BTreeMap<&'static str, bool>>> = Mutex::new(None);

/// Forget the answer, after an install may have changed it.
pub fn reset_agent_availability() {
    *CACHE.lock().unwrap() = None;
}

/// Every adapter id, found or not. Worked out once per run: PATH does not move.
pub fn agent_availability() -> BTreeMap<&'static str, bool> {
    let mut cache = CACHE.lock().unwrap();
    if let Some(c) = cache.as_ref() {
        return c.clone();
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let pathext = std::env::var("PATHEXT").ok();
    let platform = Platform::current();
    let home = std::env::home_dir().unwrap_or_default();
    let extra = extra_dirs(platform, &home);
    let is_file = |f: &Path| f.is_file();
    let q = PathQuery { path: &path, pathext: pathext.as_deref(), platform, extra: &extra, exists: &is_file };
    let out: BTreeMap<_, _> = AGENTS.iter().map(|a| (a.id, on_path(a.bin, &q))).collect();
    *cache = Some(out.clone());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn has(files: &[PathBuf]) -> impl Fn(&Path) -> bool + '_ {
        move |f: &Path| {
            let f = f.to_string_lossy().to_lowercase();
            files.iter().any(|x| x.to_string_lossy().to_lowercase() == f)
        }
    }

    fn q<'a>(path: &'a str, pathext: Option<&'a str>, platform: Platform, extra: &'a [PathBuf], exists: &'a dyn Fn(&Path) -> bool) -> PathQuery<'a> {
        PathQuery { path, pathext, platform, extra, exists }
    }

    #[test]
    fn finds_a_command_in_a_path_folder() {
        let files = [Path::new("/usr/bin").join("codex")];
        let exists = has(&files);
        assert!(on_path("codex", &q("/bin:/usr/bin", None, Platform::Linux, &[], &exists)));
        assert!(!on_path("gemini", &q("/bin:/usr/bin", None, Platform::Linux, &[], &exists)));
    }

    #[test]
    fn looks_in_the_extra_folders_a_gui_app_may_lack() {
        let files = [Path::new("/opt/homebrew/bin").join("codex")];
        let exists = has(&files);
        let extra = [PathBuf::from("/opt/homebrew/bin")];
        assert!(on_path("codex", &q("/usr/bin", None, Platform::Mac, &extra, &exists)));
    }

    #[test]
    fn finds_a_windows_command_by_pathext_or_as_an_npm_ps1() {
        let dir = Path::new(r"C:\Users\me\AppData\Roaming\npm");
        let path = format!(r"C:\Windows;{}", dir.display());
        let cmd = [dir.join("codex.cmd")];
        let ps1 = [dir.join("codex.ps1")];
        let js = [dir.join("codex.js")];
        assert!(on_path("codex", &q(&path, Some(".EXE;.CMD"), Platform::Windows, &[], &has(&cmd))));
        assert!(on_path("codex", &q(&path, Some(".EXE"), Platform::Windows, &[], &has(&ps1))));
        assert!(!on_path("codex", &q(&path, Some(".EXE"), Platform::Windows, &[], &has(&js))));
    }

    #[test]
    fn takes_a_command_with_no_name_to_be_always_there() {
        assert!(on_path("", &q("", None, Platform::Linux, &[], &|_| false)));
    }

    #[test]
    fn skips_empty_path_entries() {
        let seen = RefCell::new(Vec::new());
        let exists = |f: &Path| {
            seen.borrow_mut().push(f.to_path_buf());
            false
        };
        on_path("x", &q("::/a:", None, Platform::Linux, &[], &exists));
        assert_eq!(*seen.borrow(), [Path::new("/a").join("x")]);
    }

    #[test]
    fn availability_lists_every_agent() {
        let got = agent_availability();
        assert_eq!(got.len(), AGENTS.len());
        assert_eq!(got.get("shell"), Some(&true));
    }
}
