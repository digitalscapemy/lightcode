//! Which agent CLIs are installed, and keeping PATH current after an install.
//!
//! An installer adds its folder to the user's PATH in the registry, but a
//! running app keeps the PATH it started with, and passes that stale PATH to
//! every pane it opens. So a user installs Claude Code, opens a new pane, and is
//! told `claude` is not recognised. `refresh_process_path` reads PATH as
//! Windows has it now and merges it in, so new panes (and this check) see the
//! install without restarting Light Code. On macOS/Linux a login shell re-reads
//! its own profile, so only the known install folders are added.
//!
//! The TS version rewrote `process.env.PATH`. Here the effective PATH is app
//! state (`current_path`) that pane spawns read, because changing the process
//! environment while other threads run is undefined behaviour.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::agent_bins::Platform;
use crate::proc::{first_line, hidden, run};
use crate::tools::{ToolStatus, TOOLS, tools_for};

const SEP: char = if cfg!(windows) { ';' } else { ':' };

static EFFECTIVE_PATH: RwLock<Option<String>> = RwLock::new(None);
static LAST_REFRESH: Mutex<Option<Instant>> = Mutex::new(None);

/// The PATH new panes and checks should use: the one the app started with,
/// plus whatever installs added since.
pub fn current_path() -> String {
    if let Some(p) = EFFECTIVE_PATH.read().unwrap().as_ref() {
        return p.clone();
    }
    std::env::var("PATH").unwrap_or_default()
}

/// `%VAR%` replaced by its value, the way Windows expands REG_EXPAND_SZ.
/// Unknown names stay as written. Names match case-insensitively.
pub fn expand_win_vars(s: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match lookup(name) {
                    Some(v) => out.push_str(&v),
                    None => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn env_lookup(name: &str) -> Option<String> {
    std::env::vars().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

/// The Path value out of `reg query` output, expanded.
pub fn parse_reg_path(out: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    for line in out.lines() {
        let mut parts = line.split_whitespace();
        if parts.next().is_some_and(|n| n.eq_ignore_ascii_case("path"))
            && parts.next().is_some_and(|t| t == "REG_SZ" || t == "REG_EXPAND_SZ")
        {
            let t = line.trim_start();
            // The value is everything after the type column, spaces inside it kept.
            let idx = t.find("REG_").unwrap();
            let value = t[idx..].split_once(char::is_whitespace).map_or("", |(_, v)| v).trim();
            return expand_win_vars(value, lookup);
        }
    }
    String::new()
}

/// One PATH value from the registry, or "" when it cannot be read.
fn reg_path(hive: &str) -> String {
    let mut cmd = hidden("reg.exe");
    cmd.args(["query", hive, "/v", "Path"]);
    match run(cmd, Duration::from_secs(3)) {
        Some(o) if o.success => parse_reg_path(&o.stdout, &env_lookup),
        _ => String::new(),
    }
}

/// Merge PATH lists, keeping order and dropping duplicates and blanks.
/// On Windows, `C:\x\` and `c:\X` are the same folder.
pub fn merge_paths(lists: &[&str], sep: char, windows: bool) -> String {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<&str> = Vec::new();
    for list in lists {
        for raw in list.split(sep) {
            let dir = raw.trim();
            if dir.is_empty() {
                continue;
            }
            let key = if windows {
                dir.trim_end_matches(['\\', '/']).to_lowercase()
            } else {
                dir.trim_end_matches('/').to_string()
            };
            if seen.insert(key) {
                out.push(dir);
            }
        }
    }
    out.join(&sep.to_string())
}

fn known_install_dirs() -> Vec<PathBuf> {
    let home = std::env::home_dir().unwrap_or_default();
    TOOLS
        .iter()
        .flat_map(|t| if cfg!(windows) { t.install_dirs_win } else { t.install_dirs_posix })
        .map(|d| home.join(d))
        .collect()
}

/// Bring the effective PATH up to date: at most every 10 s unless forced.
/// Existing entries keep their order; new ones are appended. Blocking (two
/// `reg query` runs on Windows): call it off the UI thread.
pub fn refresh_process_path(force: bool) {
    {
        let mut last = LAST_REFRESH.lock().unwrap();
        if !force && last.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
            return;
        }
        *last = Some(Instant::now());
    }
    let current = current_path();
    let fresh: Vec<String> = if cfg!(windows) {
        let (a, b) = thread::scope(|s| {
            let a = s.spawn(|| reg_path(r"HKCU\Environment"));
            let b = s.spawn(|| reg_path(r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment"));
            (a.join().unwrap_or_default(), b.join().unwrap_or_default())
        });
        vec![a, b]
    } else {
        Vec::new()
    };
    let existing: Vec<String> =
        known_install_dirs().into_iter().filter(|d| d.is_dir()).map(|d| d.to_string_lossy().into_owned()).collect();
    let existing = existing.join(&SEP.to_string());
    let mut lists: Vec<&str> = vec![&current];
    lists.extend(fresh.iter().map(String::as_str));
    lists.push(&existing);
    *EFFECTIVE_PATH.write().unwrap() = Some(merge_paths(&lists, SEP, cfg!(windows)));
}

/// The full path of `bin` on `path`, or None. Windows tries PATHEXT and .ps1.
pub fn which_in(bin: &str, path: &str, platform: Platform) -> Option<PathBuf> {
    let exts: Vec<String> = if platform == Platform::Windows {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        std::iter::once(String::new())
            .chain(pathext.split(';').filter(|e| !e.is_empty()).map(str::to_lowercase))
            .chain(std::iter::once(".ps1".to_string()))
            .collect()
    } else {
        vec![String::new()]
    };
    let sep = if platform == Platform::Windows { ';' } else { ':' };
    for dir in path.split(sep) {
        let d = dir.trim().trim_matches('"');
        if d.is_empty() {
            continue;
        }
        for ext in &exts {
            let file = Path::new(d).join(format!("{bin}{ext}"));
            if file.is_file() {
                return Some(file);
            }
        }
    }
    None
}

/// First line of `<file> --version`, or None. Never more than 5 s.
fn version_of(file: &Path) -> Option<String> {
    let lower = file.to_string_lossy().to_lowercase();
    if lower.ends_with(".ps1") {
        return None; // would need a policy-dependent host
    }
    let cmd = if cfg!(windows) && (lower.ends_with(".cmd") || lower.ends_with(".bat")) {
        let mut c = hidden("cmd.exe");
        c.arg("/d").arg("/c").arg(file).arg("--version");
        c
    } else {
        let mut c = hidden(file);
        c.arg("--version");
        c
    };
    run(cmd, Duration::from_secs(5)).and_then(|o| first_line(&o.stdout))
}

/// WSL. `wsl.exe` ships with every Windows 10/11, installed or not, so finding
/// it says nothing: `wsl --status` succeeds only once WSL is set up.
/// WSL_UTF8 makes it answer in UTF-8 rather than UTF-16.
fn check_wsl(path: &str) -> ToolStatus {
    let missing = ToolStatus { id: "wsl", installed: false, path: None, version: None };
    let Some(file) = which_in("wsl", path, Platform::Windows) else { return missing };
    let mut status = hidden(&file);
    status.arg("--status").env("WSL_UTF8", "1");
    if !run(status, Duration::from_secs(8)).is_some_and(|o| o.success) {
        return missing;
    }
    let mut version = hidden(&file);
    version.arg("--version").env("WSL_UTF8", "1");
    let version = run(version, Duration::from_secs(8)).and_then(|o| first_line(&o.stdout));
    ToolStatus { id: "wsl", installed: true, path: Some(file.to_string_lossy().into_owned()), version }
}

/// Installed or not, where, and which version: for every tool on this platform.
/// Blocking, checks run in parallel; call it off the UI thread.
pub fn check_tools() -> Vec<ToolStatus> {
    refresh_process_path(true);
    let path = current_path();
    let platform = Platform::current();
    thread::scope(|s| {
        let handles: Vec<_> = tools_for(platform, None)
            .map(|t| {
                let path = &path;
                s.spawn(move || {
                    if t.id == "wsl" {
                        return check_wsl(path);
                    }
                    match which_in(t.bin, path, platform) {
                        None => ToolStatus { id: t.id, installed: false, path: None, version: None },
                        Some(file) => ToolStatus {
                            id: t.id,
                            installed: true,
                            version: version_of(&file),
                            path: Some(file.to_string_lossy().into_owned()),
                        },
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(name: &str) -> Option<String> {
        match name.to_ascii_uppercase().as_str() {
            "USERPROFILE" => Some(r"C:\Users\me".into()),
            "SYSTEMROOT" => Some(r"C:\Windows".into()),
            _ => None,
        }
    }

    #[test]
    fn merge_keeps_order_and_drops_duplicates_and_blanks() {
        assert_eq!(merge_paths(&["/a:/b", "/b/::/c", "/a"], ':', false), "/a:/b:/c");
    }

    #[test]
    fn merge_treats_windows_folders_case_and_slash_insensitively() {
        assert_eq!(merge_paths(&[r"C:\Tools;c:\x\", r"c:\tools\;C:\X;D:\new"], ';', true), r"C:\Tools;c:\x\;D:\new");
    }

    #[test]
    fn expands_windows_variables_and_leaves_unknown_ones() {
        assert_eq!(expand_win_vars(r"%UserProfile%\bin;%NOPE%\x;50%", &vars), r"C:\Users\me\bin;%NOPE%\x;50%");
    }

    #[test]
    fn reads_the_path_value_out_of_reg_query_output() {
        let out = "\r\nHKEY_CURRENT_USER\\Environment\r\n    Path    REG_EXPAND_SZ    %USERPROFILE%\\.local\\bin;C:\\Program Files\\Git\\cmd\r\n\r\n";
        assert_eq!(parse_reg_path(out, &vars), r"C:\Users\me\.local\bin;C:\Program Files\Git\cmd");
        assert_eq!(parse_reg_path("ERROR: not found", &vars), "");
    }

    #[test]
    fn which_in_finds_a_file_and_nothing_else() {
        let d = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "tool.exe" } else { "tool" };
        std::fs::write(d.path().join(name), "").unwrap();
        std::fs::create_dir(d.path().join(if cfg!(windows) { "dir.exe" } else { "dir" })).unwrap();
        let path = d.path().to_string_lossy().into_owned();
        assert!(which_in("tool", &path, Platform::current()).is_some());
        assert!(which_in("dir", &path, Platform::current()).is_none());
        assert!(which_in("missing", &path, Platform::current()).is_none());
    }
}
