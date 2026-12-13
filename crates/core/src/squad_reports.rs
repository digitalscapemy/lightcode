//! The reports a squad files: `<squadDir>/reports/<role>.md`, watched so the
//! lead's worker cards can show a dot the moment one lands and the Orchestra
//! panel can open it.
//!
//! The UI names the folder, so the folder is checked: only one this run's
//! prepare_squad made, or one with the shape prepare_squad gives every squad
//! folder (`<repo>-worktrees/<name>-squad`), which is what a restored squad
//! carries. Only `<role id>.md` files are listed or read, a read may not leave
//! the folder through a link, and none reads more than 256 KB. A window onto
//! one kind of folder, not a file reader that can be pointed anywhere.
//!
//! fs watching is quick but not to be trusted alone (network drives, editors'
//! atomic saves), so a slow poll backs it up, and a short debounce folds an
//! editor's burst of writes into one look.
//!
//! The TS version needed a pending count and an epoch to survive an unwatch
//! arriving while its async first look was still running. Here `watch` lists
//! and registers under one lock, so that race does not exist.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use notify::{RecursiveMode, Watcher};
use serde::Serialize;

use crate::roles::REPORTS_DIR;

/// The most of one report the viewer is given.
pub const REPORT_READ_CAP: u64 = 256 * 1024;
/// How often a watched folder is looked at whatever the watcher says.
const REPORT_POLL: Duration = Duration::from_secs(4);
/// How long a burst of change events is waited out before looking.
const REPORT_DEBOUNCE: Duration = Duration::from_millis(300);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SquadReportFile {
    /// `<role id>.md`. Nothing else in the folder is listed.
    pub name: String,
    pub size: u64,
    /// Last modified, in ms.
    pub mtime: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SquadReportUpdate {
    pub squad_dir: PathBuf,
    pub reports: Vec<SquadReportFile>,
    /// New or rewritten since the last look.
    pub changed: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SquadReportText {
    pub name: String,
    pub text: String,
    /// The file is larger than what was read.
    pub truncated: bool,
    pub mtime: f64,
}

/// One spelling per folder: Windows and macOS do not care about case.
fn dir_key(dir: &Path) -> String {
    let s = dir.to_string_lossy().replace('\\', "/");
    let s = s.trim_end_matches('/');
    if cfg!(target_os = "linux") { s.to_string() } else { s.to_lowercase() }
}

/// Whether the UI may watch or read this folder. Anything not handed out this
/// run must be absolute, free of `..`, and shaped `<x>-worktrees/<y>-squad`:
/// a squad restored from yesterday still gets its reports, a home directory or
/// a repository does not.
pub fn squad_dir_allowed(dir: &Path, granted: &HashSet<String>) -> bool {
    let s = dir.to_string_lossy();
    if s.is_empty() || s.contains('\0') || !dir.is_absolute() {
        return false;
    }
    if dir.components().any(|c| matches!(c, Component::ParentDir)) || s.split(['\\', '/']).any(|p| p == "..") {
        return false;
    }
    if granted.contains(&dir_key(dir)) {
        return true;
    }
    let name_of = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let squad = name_of(dir).is_some_and(|n| n.len() > "-squad".len() && n.ends_with("-squad"));
    let parent = dir.parent().and_then(name_of).is_some_and(|n| n.len() > "-worktrees".len() && n.ends_with("-worktrees"));
    squad && parent
}

/// `<role id>.md` and nothing else: no paths, no dotfiles, no other files.
pub fn report_name_ok(name: &str) -> bool {
    let Some(id) = name.strip_suffix(".md") else { return false };
    let b = id.as_bytes();
    (1..=32).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn signature(r: &SquadReportFile) -> String {
    // Size and mtime together: an editor can rewrite a file inside one mtime
    // tick, and a report can be rewritten at the same length.
    format!("{}:{}", r.size, r.mtime)
}

/// The reports new or rewritten since `seen` (name -> signature).
pub fn changed_reports(seen: &HashMap<String, String>, now: &[SquadReportFile]) -> Vec<String> {
    now.iter().filter(|r| seen.get(&r.name) != Some(&signature(r))).map(|r| r.name.clone()).collect()
}

fn mtime_ms(m: &fs::Metadata) -> f64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// Every report in a reports folder, by name. Empty when the folder is not there.
fn list_reports(reports_dir: &Path) -> Vec<SquadReportFile> {
    let Ok(entries) = fs::read_dir(reports_dir) else { return Vec::new() };
    let mut out: Vec<SquadReportFile> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok().filter(|n| report_name_ok(n))?;
            let m = fs::metadata(e.path()).ok().filter(fs::Metadata::is_file)?;
            Some(SquadReportFile { name, size: m.len(), mtime: mtime_ms(&m) })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub trait SquadEvents: Send + Sync {
    fn report(&self, update: SquadReportUpdate);
}

struct Watch {
    dir: PathBuf,
    refs: usize,
    seen: HashMap<String, String>,
    watcher: Option<notify::RecommendedWatcher>,
}

#[derive(Default)]
struct Inner {
    granted: HashSet<String>,
    watches: HashMap<String, Watch>,
}

enum Msg {
    Changed(String),
    Stop,
}

pub struct SquadReports {
    inner: Arc<Mutex<Inner>>,
    tx: Sender<Msg>,
    events: Arc<dyn SquadEvents>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl SquadReports {
    pub fn start(events: Arc<dyn SquadEvents>) -> Arc<Self> {
        let (tx, rx) = mpsc::channel();
        let me = Arc::new(Self { inner: Arc::default(), tx, events, worker: Mutex::new(None) });
        let weak = Arc::downgrade(&me);
        let worker = thread::spawn(move || {
            loop {
                let mut dirty: HashSet<String> = HashSet::new();
                match rx.recv_timeout(REPORT_POLL) {
                    Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                    Ok(Msg::Changed(k)) => {
                        dirty.insert(k);
                        thread::sleep(REPORT_DEBOUNCE);
                        while let Ok(m) = rx.try_recv() {
                            match m {
                                Msg::Changed(k) => {
                                    dirty.insert(k);
                                }
                                Msg::Stop => return,
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let Some(me) = weak.upgrade() else { return };
                let keys: Vec<String> =
                    if dirty.is_empty() { me.inner.lock().unwrap().watches.keys().cloned().collect() } else { dirty.into_iter().collect() };
                for k in keys {
                    me.scan_key(&k);
                }
            }
        });
        *me.worker.lock().unwrap() = Some(worker);
        me
    }

    /// A folder prepare_squad just made. Allowed whatever its name.
    pub fn grant(&self, dir: &Path) {
        self.inner.lock().unwrap().granted.insert(dir_key(dir));
    }

    /// Watch a squad folder's reports and return what is there now, or None
    /// when the folder is not one this will watch. Counted: two crews sharing
    /// a folder watch it once, and it stops when the last lets go.
    pub fn watch(&self, dir: &Path) -> Option<Vec<SquadReportFile>> {
        let mut inner = self.inner.lock().unwrap();
        if !squad_dir_allowed(dir, &inner.granted) {
            return None;
        }
        let key = dir_key(dir);
        let reports_dir = dir.join(REPORTS_DIR);
        let now = list_reports(&reports_dir);
        if let Some(w) = inner.watches.get_mut(&key) {
            w.refs += 1;
            return Some(now);
        }
        let tx = self.tx.clone();
        let k = key.clone();
        // Missing until the first report on a folder made by hand; the poll
        // notices it appear, and that is soon enough.
        let watcher = notify::recommended_watcher(move |_: notify::Result<notify::Event>| {
            let _ = tx.send(Msg::Changed(k.clone()));
        })
        .ok()
        .and_then(|mut w| w.watch(&reports_dir, RecursiveMode::NonRecursive).ok().map(|_| w));
        let seen = now.iter().map(|r| (r.name.clone(), signature(r))).collect();
        inner.watches.insert(key, Watch { dir: dir.to_path_buf(), refs: 1, seen, watcher });
        Some(now)
    }

    pub fn unwatch(&self, dir: &Path) {
        let mut inner = self.inner.lock().unwrap();
        let key = dir_key(dir);
        if let Some(w) = inner.watches.get_mut(&key) {
            w.refs -= 1;
            if w.refs == 0 {
                inner.watches.remove(&key);
            }
        }
    }

    /// How many folders are being watched.
    pub fn watching(&self) -> usize {
        self.inner.lock().unwrap().watches.len()
    }

    /// One report's text, at most REPORT_READ_CAP of it. None for a folder or
    /// name this will not read, a link out of the folder, or a missing file.
    pub fn read(&self, dir: &Path, name: &str) -> Option<SquadReportText> {
        if !squad_dir_allowed(dir, &self.inner.lock().unwrap().granted) || !report_name_ok(name) {
            return None;
        }
        let reports_dir = fs::canonicalize(dir.join(REPORTS_DIR)).ok()?;
        let file = fs::canonicalize(reports_dir.join(name)).ok()?;
        // A link inside reports/ pointing elsewhere is the one way left out of
        // the folder, and it is closed here.
        if file.parent() != Some(reports_dir.as_path()) {
            return None;
        }
        let f = fs::File::open(&file).ok()?;
        let meta = f.metadata().ok().filter(fs::Metadata::is_file)?;
        let mut buf = Vec::new();
        f.take(REPORT_READ_CAP).read_to_end(&mut buf).ok()?;
        Some(SquadReportText {
            name: name.into(),
            text: String::from_utf8_lossy(&buf).into_owned(),
            truncated: meta.len() > REPORT_READ_CAP,
            mtime: mtime_ms(&meta),
        })
    }

    /// Look at a watched folder now rather than at the next poll.
    pub fn rescan(&self, dir: &Path) {
        self.scan_key(&dir_key(dir));
    }

    pub fn stop_all(&self) {
        self.inner.lock().unwrap().watches.clear();
    }

    fn scan_key(&self, key: &str) {
        let update = {
            let mut inner = self.inner.lock().unwrap();
            let Some(w) = inner.watches.get_mut(key) else { return };
            let now = list_reports(&w.dir.join(REPORTS_DIR));
            let changed = changed_reports(&w.seen, &now);
            let removed = w.seen.keys().any(|n| !now.iter().any(|r| &r.name == n));
            w.seen = now.iter().map(|r| (r.name.clone(), signature(r))).collect();
            // Re-arm a watcher that could not start before the folder existed.
            if w.watcher.is_none() && w.dir.join(REPORTS_DIR).is_dir() {
                let tx = self.tx.clone();
                let k = key.to_string();
                w.watcher = notify::recommended_watcher(move |_: notify::Result<notify::Event>| {
                    let _ = tx.send(Msg::Changed(k.clone()));
                })
                .ok()
                .and_then(|mut n| n.watch(&w.dir.join(REPORTS_DIR), RecursiveMode::NonRecursive).ok().map(|_| n));
            }
            (!changed.is_empty() || removed).then(|| SquadReportUpdate { squad_dir: w.dir.clone(), reports: now, changed })
        };
        if let Some(u) = update {
            self.events.report(u);
        }
    }
}

impl Drop for SquadReports {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(w) = self.worker.lock().unwrap().take() {
            // Joining from the worker itself (the last Arc dropped there) would deadlock.
            if w.thread().id() != thread::current().id() {
                let _ = w.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abs(p: &str) -> PathBuf {
        if cfg!(windows) { PathBuf::from(format!("C:{}", p.replace('/', "\\"))) } else { PathBuf::from(p) }
    }

    #[test]
    fn allows_the_shape_prepare_squad_makes_and_what_it_handed_out() {
        let none = HashSet::new();
        assert!(squad_dir_allowed(&abs("/work/repo-worktrees/auth-squad"), &none));
        for bad in ["/work/repo", "/home/me", "/work/repo-worktrees/auth", "/work/x/auth-squad", "/work/repo-worktrees/-squad"] {
            assert!(!squad_dir_allowed(&abs(bad), &none), "{bad}");
        }
        let mut granted = HashSet::new();
        granted.insert(dir_key(&abs("/work/my-squad-folder")));
        assert!(squad_dir_allowed(&abs("/work/my-squad-folder"), &granted));
    }

    #[test]
    fn refuses_relative_paths_and_parent_steps() {
        let none = HashSet::new();
        assert!(!squad_dir_allowed(Path::new("repo-worktrees/auth-squad"), &none));
        assert!(!squad_dir_allowed(&abs("/work/../etc/repo-worktrees/auth-squad"), &none));
        assert!(!squad_dir_allowed(Path::new(""), &none));
    }

    #[test]
    fn takes_role_id_md_only() {
        for ok in ["developer.md", "ui-ux.md", "a1.md"] {
            assert!(report_name_ok(ok), "{ok}");
        }
        for bad in ["developer.txt", ".md", "../x.md", "a/b.md", "Dev.md", ".hidden.md", "-x.md", "notes"] {
            assert!(!report_name_ok(bad), "{bad}");
        }
    }

    #[test]
    fn names_new_and_rewritten_reports_including_a_same_time_rewrite_at_a_new_length() {
        let f = |name: &str, size: u64, mtime: f64| SquadReportFile { name: name.into(), size, mtime };
        let seen: HashMap<String, String> = [("a.md".to_string(), "10:1".to_string()), ("b.md".to_string(), "5:1".to_string())].into();
        assert_eq!(changed_reports(&seen, &[f("a.md", 10, 1.0), f("b.md", 6, 1.0), f("c.md", 1, 2.0)]), ["b.md", "c.md"]);
    }

    #[derive(Default)]
    struct Seen(Mutex<Vec<SquadReportUpdate>>);
    impl SquadEvents for Seen {
        fn report(&self, u: SquadReportUpdate) {
            self.0.lock().unwrap().push(u);
        }
    }

    fn squad() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("repo-worktrees").join("auth-squad");
        fs::create_dir_all(dir.join(REPORTS_DIR)).unwrap();
        (d, dir)
    }

    #[test]
    fn lists_only_reports_counts_watchers_and_refuses_other_folders() {
        let (d, dir) = squad();
        fs::write(dir.join(REPORTS_DIR).join("developer.md"), "done").unwrap();
        fs::write(dir.join(REPORTS_DIR).join("notes.txt"), "x").unwrap();
        let s = SquadReports::start(Arc::new(Seen::default()));
        let now = s.watch(&dir).unwrap();
        assert_eq!(now.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["developer.md"]);
        assert_eq!(s.watch(&d.path().join("repo")), None);
        s.watch(&dir);
        assert_eq!(s.watching(), 1);
        s.unwatch(&dir);
        assert_eq!(s.watching(), 1);
        s.unwatch(&dir);
        assert_eq!(s.watching(), 0);
    }

    #[test]
    fn pushes_a_new_report_and_only_once_for_an_unchanged_one() {
        let (_d, dir) = squad();
        let seen = Arc::new(Seen::default());
        let s = SquadReports::start(seen.clone());
        s.watch(&dir).unwrap();
        fs::write(dir.join(REPORTS_DIR).join("security.md"), "nothing found").unwrap();
        s.rescan(&dir);
        s.rescan(&dir);
        let got = seen.0.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].changed, ["security.md"]);
    }

    #[test]
    fn the_watcher_notices_a_report_on_its_own() {
        let (_d, dir) = squad();
        let seen = Arc::new(Seen::default());
        let s = SquadReports::start(seen.clone());
        s.watch(&dir).unwrap();
        fs::write(dir.join(REPORTS_DIR).join("developer.md"), "done").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while seen.0.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(seen.0.lock().unwrap()[0].changed, ["developer.md"]);
    }

    #[test]
    fn reads_a_report_and_nothing_outside_the_folder_cut_off_at_the_cap() {
        let (d, dir) = squad();
        let s = SquadReports::start(Arc::new(Seen::default()));
        fs::write(dir.join(REPORTS_DIR).join("developer.md"), "All 12 tests pass.").unwrap();
        let r = s.read(&dir, "developer.md").unwrap();
        assert_eq!((r.text.as_str(), r.truncated), ("All 12 tests pass.", false));
        assert_eq!(s.read(&dir, "../secret.md"), None);
        assert_eq!(s.read(&d.path().join("repo"), "developer.md"), None);
        assert_eq!(s.read(&dir, "missing.md"), None);
        fs::write(dir.join(REPORTS_DIR).join("big.md"), "x".repeat(REPORT_READ_CAP as usize + 10)).unwrap();
        let big = s.read(&dir, "big.md").unwrap();
        assert_eq!((big.text.len() as u64, big.truncated), (REPORT_READ_CAP, true));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_folder_is_not_followed() {
        let (d, dir) = squad();
        fs::write(d.path().join("secret.txt"), "private").unwrap();
        std::os::unix::fs::symlink(d.path().join("secret.txt"), dir.join(REPORTS_DIR).join("evil.md")).unwrap();
        let s = SquadReports::start(Arc::new(Seen::default()));
        assert_eq!(s.read(&dir, "evil.md"), None);
    }
}
