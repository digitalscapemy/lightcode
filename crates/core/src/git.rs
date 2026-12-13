//! Just enough git for a terminal to say where it is.
//!
//! The point of worktrees here is that several agents can work on one
//! repository without treading on each other's files. So this module reports
//! the branch a pane is on, creates and removes worktrees, and reads the shape
//! of the repository for the git panel.
//!
//! There is deliberately no diff view, no merge UI and no "pick the winner"
//! button. Those belong to an editor, and this is a terminal: `git` is already
//! installed, already better at it, and already what the user knows.
//!
//! The one network operation it runs itself is `fetch`, because fetching only
//! updates what the app can *see* of the remote and changes no branch and no
//! file. Pull and push change things, so those are typed into a pane where
//! their output, their prompts and their refusals stay in front of the user.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::thread;
use std::time::Duration;

use regex::Regex;
use serde::Serialize;

use crate::proc::{hidden, run};

/// Long enough for a cold index on a large repository, short enough to fail.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Long enough for a slow remote over a bad connection, short enough to give up.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(60);

// ---------- branch names and the removal warning (was shared/git.ts) ----------

/// Why a branch name would be rejected, or None when it is fine.
///
/// Git's own rules (git-check-ref-format) are wider than this, and permit names
/// a person would never mean: `-x` reads as a flag, `a..b` as a range. Saying
/// so before the name is used gives a sentence about the name, where git would
/// later give a `fatal:` about a ref.
pub fn branch_name_error(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        return Some("Give the branch a name.");
    }
    if name != name.trim() {
        return Some("Branch names cannot start or end with a space.");
    }
    if name.chars().any(char::is_whitespace) {
        return Some("Branch names cannot contain spaces, try dashes.");
    }
    if name.contains(['~', '^', ':', '?', '*', '[', '\\']) {
        return Some("Branch names cannot contain ~ ^ : ? * [ or \\");
    }
    if name.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return Some("Branch names cannot contain control characters.");
    }
    if name.starts_with('-') {
        return Some("Branch names cannot start with a dash.");
    }
    if name.starts_with('.') || name.ends_with('.') {
        return Some("Branch names cannot start or end with a dot.");
    }
    if name.contains("..") {
        return Some("Branch names cannot contain two dots in a row.");
    }
    if name.contains("@{") {
        return Some("Branch names cannot contain @{");
    }
    if name.ends_with(".lock") {
        return Some("Branch names cannot end with .lock");
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Some("Branch names cannot start, end, or double up on /");
    }
    None
}

/// What deleting a folder would take with it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PendingWork {
    pub modified: Vec<String>,
    pub untracked: Vec<String>,
}

impl PendingWork {
    pub fn is_empty(&self) -> bool {
        self.modified.is_empty() && self.untracked.is_empty()
    }
}

/// Enough names to recognise the work; past that the list stops being read.
const NAMES_SHOWN: usize = 4;

fn names(paths: &[String]) -> String {
    let shown = paths[..paths.len().min(NAMES_SHOWN)].join(", ");
    match paths.len().saturating_sub(NAMES_SHOWN) {
        0 => shown,
        rest => format!("{shown} and {rest} more"),
    }
}

fn plural(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// What removing a worktree would destroy, as a sentence, or None when it
/// would destroy nothing.
///
/// The wording is the fix for a real way of losing work. An agent writes a new
/// file and never runs `git add`; the header shows no dirty dot, because an
/// untracked build directory must not light that marker for ever. The removal
/// dialog then said only "uncommitted changes", which read, against a header
/// saying clean, as the app being over-careful. So this names the files, and
/// never offers "the branch is kept" as comfort for a file never on the branch.
pub fn pending_work_warning(p: &PendingWork) -> Option<String> {
    if p.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !p.modified.is_empty() {
        parts.push(format!("{} ({})", plural(p.modified.len(), "modified file"), names(&p.modified)));
    }
    if !p.untracked.is_empty() {
        parts.push(format!("{} ({})", plural(p.untracked.len(), "untracked file"), names(&p.untracked)));
    }
    let head = format!("This worktree holds {}. Removing it deletes the folder and everything in it.", parts.join(" and "));
    if p.untracked.is_empty() {
        return Some(format!("{head} The branch keeps every commit; these edits are not in one."));
    }
    let one = p.untracked.len() == 1;
    let them = if one { "it" } else { "them" };
    if p.modified.is_empty() {
        let were = if one { "That file was" } else { "Those files were" };
        return Some(format!("{head} {were} never committed, so the branch has no copy of {them} and nothing brings {them} back."));
    }
    let were = if one { "file was" } else { "files were" };
    Some(format!("{head} The branch keeps every commit, but the untracked {were} never committed to anything, nothing brings {them} back."))
}

// ---------- running git ----------

/// What actually went wrong, out of everything git said on the way down.
///
/// git narrates progress on stderr and then fails underneath it, so the first
/// line is the wrong one to show ("Preparing worktree" over an OK button reads
/// like success). The reason is the line that announces itself as one; failing
/// that, the last thing said before giving up.
pub fn git_error_message(stderr: &str, fallback: &str) -> String {
    static LABELLED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(fatal|error):\s*").unwrap());
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let reason = lines.iter().find(|l| LABELLED.is_match(l)).or(lines.last()).copied().unwrap_or(fallback);
    let msg = LABELLED.replace(reason, "").trim().to_string();
    if msg.is_empty() { fallback.to_string() } else { msg }
}

struct GitOut {
    out: String,
    error: Option<String>,
}

/// Run git in `cwd`. A network command gets the longer timeout and is told
/// never to ask for credentials: a background fetch has no terminal, and a
/// prompt nobody can see would sit there until the timeout, or, with Git
/// Credential Manager, pop a login window over whatever the user was doing.
fn git(cwd: &Path, args: &[&str], network: bool) -> GitOut {
    let mut cmd = hidden("git");
    cmd.args(args).current_dir(cwd);
    if network {
        cmd.env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never");
    }
    match run(cmd, if network { NETWORK_TIMEOUT } else { TIMEOUT }) {
        Some(o) if o.success => GitOut { out: o.stdout, error: None },
        Some(o) => GitOut { out: String::new(), error: Some(git_error_message(&o.stderr, "git failed")) },
        None => GitOut { out: String::new(), error: Some("git did not answer (missing, or it timed out).".into()) },
    }
}

/// Split a `status --porcelain -z` run into what is changed and what git has
/// never heard of. NUL-separated because plain `--porcelain` C-quotes any path
/// with a space in it, and a dialog naming the file about to be deleted must
/// name the file. Renames spend a second field on where the file came from;
/// reading it as another entry would list a path that is no longer on disk.
pub fn parse_porcelain(out: &str) -> PendingWork {
    let mut p = PendingWork::default();
    let mut fields = out.split('\0');
    while let Some(entry) = fields.next() {
        // A real entry is two status letters, a space, and a path.
        if entry.len() < 4 || !entry.is_char_boundary(3) {
            continue;
        }
        let (code, path) = (&entry[..2], &entry[3..]);
        if code.contains(['R', 'C']) {
            fields.next();
        }
        if code == "??" { p.untracked.push(path.into()) } else { p.modified.push(path.into()) }
    }
    p
}

/// Everything in `dir` that deleting the directory would take with it.
///
/// `--untracked-files=normal` is spelled out because the default is a user
/// setting, and `git worktree remove` runs its own `git status` without -u: with
/// `status.showUntrackedFiles=no`, a worktree holding an untracked file is
/// removed silently. Asking explicitly makes this app's warning independent of
/// that config. A status that could not run reports nothing rather than
/// inventing work: git still refuses the removal on its own.
pub fn pending_work(dir: &Path) -> PendingWork {
    let r = git(dir, &["status", "--porcelain", "-z", "--untracked-files=normal", "--ignore-submodules=none"], false);
    if r.error.is_some() { PendingWork::default() } else { parse_porcelain(&r.out) }
}

/// Where a worktree for `name` goes: `<repo>-worktrees/<name>`, next to the
/// repository rather than inside it.
///
/// Outside, because inside is quietly destructive: a test runner from the root
/// finds a nested checkout's tests too, and an agent told to work on the repo
/// finds every file sixteen times over and can edit the wrong copy. One folder
/// rather than loose siblings, so a fan-out of sixteen does not litter the
/// parent. A slash in a branch name cannot go into a folder name, so only the
/// folder flattens it.
pub fn worktree_dir_for(root: &Path, name: &str) -> PathBuf {
    let base = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    root.parent().unwrap_or(root).join(format!("{base}-worktrees")).join(name.replace('/', "-"))
}

/// What a pane's directory is, git-wise.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitInfo {
    pub repo: bool,
    pub root: Option<PathBuf>,
    /// The repository a worktree belongs to (itself, for the repository).
    pub main_root: Option<PathBuf>,
    pub branch: Option<String>,
    /// Tracked changes. Untracked files are excluded on purpose: a build
    /// directory is not work in progress, and counting it would leave the
    /// marker always lit. They are reported beside it instead.
    pub dirty: bool,
    pub untracked: usize,
    pub worktree: bool,
}

/// Called when a shell prompt renders rather than on a timer: that is when a
/// command has just finished, so it is when the answer can have changed.
pub fn git_info(cwd: &Path) -> GitInfo {
    // One process for the facts. --abbrev-ref stays in effect for everything
    // after it, which is why no sha is asked for here.
    let r = git(cwd, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-dir", "--git-common-dir", "--abbrev-ref", "HEAD"], false);
    if r.error.is_some() {
        return GitInfo::default();
    }
    let lines: Vec<&str> = r.out.lines().map(str::trim).collect();
    let (Some(root), Some(git_dir), Some(common)) = (lines.first(), lines.get(1), lines.get(2)) else { return GitInfo::default() };
    if root.is_empty() || git_dir.is_empty() || common.is_empty() {
        return GitInfo::default();
    }
    let head = lines.get(3).copied().unwrap_or("");
    let pending = pending_work(cwd);
    GitInfo {
        repo: true,
        root: Some(PathBuf::from(root)),
        // <main>/.git for a worktree and the repository alike.
        main_root: Path::new(common).parent().map(Path::to_path_buf),
        // A detached HEAD reports the literal "HEAD": there is no branch to name.
        branch: (!head.is_empty() && head != "HEAD").then(|| head.to_string()),
        dirty: !pending.modified.is_empty(),
        untracked: pending.untracked.len(),
        // In a linked worktree the git dir is under <common>/worktrees/<name>.
        worktree: git_dir != common,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum WorktreeAddResult {
    Ok { ok: bool, path: PathBuf, branch: String },
    Err { ok: bool, error: String },
}

impl WorktreeAddResult {
    fn ok(path: PathBuf, branch: &str) -> Self {
        Self::Ok { ok: true, path, branch: branch.into() }
    }
    fn err(e: impl Into<String>) -> Self {
        Self::Err { ok: false, error: e.into() }
    }
}

const NOT_A_REPO: &str = "This pane is not inside a git repository.";

/// Create a worktree on a new branch and report where it landed.
pub fn add_worktree(cwd: &Path, name: &str) -> WorktreeAddResult {
    if let Some(e) = branch_name_error(name) {
        return WorktreeAddResult::err(e);
    }
    let info = git_info(cwd);
    let Some(root) = info.root.filter(|_| info.repo) else { return WorktreeAddResult::err(NOT_A_REPO) };
    let path = worktree_dir_for(&root, name);
    match git(&root, &["worktree", "add", "-b", name, &path.to_string_lossy()], false).error {
        Some(e) => WorktreeAddResult::err(e),
        None => WorktreeAddResult::ok(path, name),
    }
}

/// Give a branch that already exists a worktree of its own. git refuses a
/// branch already checked out elsewhere, and says where.
pub fn checkout_worktree(cwd: &Path, branch: &str) -> WorktreeAddResult {
    if let Some(e) = branch_name_error(branch) {
        return WorktreeAddResult::err(e);
    }
    let info = git_info(cwd);
    let Some(main) = info.main_root.filter(|_| info.repo) else { return WorktreeAddResult::err(NOT_A_REPO) };
    if git(&main, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")], false).error.is_some() {
        return WorktreeAddResult::err(format!("There is no branch named {branch}."));
    }
    let path = worktree_dir_for(&main, branch);
    match git(&main, &["worktree", "add", &path.to_string_lossy(), branch], false).error {
        Some(e) => WorktreeAddResult::err(e),
        None => WorktreeAddResult::ok(path, branch),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRemoveResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_force: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingWork>,
}

/// Remove a worktree. Without `force`, anything still in it stops the removal
/// and comes back named. The branch is left alone either way: removing a
/// worktree is not abandoning it.
///
/// git's own refusal says "contains modified or untracked files" and nothing
/// else, and it is not unconditional (see pending_work), so the worktree is read
/// first. git stays the authority on everything else it guards: a locked
/// worktree, a dirty submodule, a path that is not a worktree.
pub fn remove_worktree(cwd: &Path, path: &Path, force: bool) -> WorktreeRemoveResult {
    let info = git_info(cwd);
    let Some(root) = info.root.filter(|_| info.repo) else {
        return WorktreeRemoveResult { error: Some(NOT_A_REPO.into()), ..Default::default() };
    };
    if !force {
        let pending = pending_work(path);
        if !pending.is_empty() {
            return WorktreeRemoveResult {
                ok: false,
                error: Some(format!("{} contains modified or untracked files.", path.display())),
                needs_force: Some(true),
                pending: Some(pending),
            };
        }
    }
    let p = path.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&p);
    match git(&root, &args, false).error {
        // "use --force" is git saying the work is not saved: reached for what
        // the read above could not see, a dirty submodule say.
        Some(e) => WorktreeRemoveResult { ok: false, needs_force: Some(e.contains("--force")), error: Some(e), pending: None },
        None => WorktreeRemoveResult { ok: true, ..Default::default() },
    }
}

/// Forget worktrees whose folders have already gone. Touches no files: it only
/// drops records for directories that are not there.
pub fn prune_worktrees(cwd: &Path) {
    git(cwd, &["worktree", "prune"], false);
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDeleteResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_work: Option<bool>,
}

/// Delete a branch, with git deciding whether that is allowed. Lowercase -d,
/// never -D: git refuses a branch holding commits that exist nowhere else.
pub fn delete_branch(cwd: &Path, branch: &str) -> BranchDeleteResult {
    match git(cwd, &["branch", "-d", branch], false).error {
        None => BranchDeleteResult { ok: true, ..Default::default() },
        Some(e) => BranchDeleteResult { ok: false, has_work: Some(e.to_lowercase().contains("not fully merged")), error: Some(e) },
    }
}

// ---------- reading the shape of the repository ----------
//
// Everything below reads and nothing writes. Showing which branch is ahead of
// main is navigation; showing what changed inside it is an editor's job.

/// One worktree, as `git worktree list --porcelain` describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeRecord {
    pub path: PathBuf,
    pub head: String,
    pub branch: Option<String>,
    pub locked: bool,
    /// Its folder is gone; the record is only waiting for `worktree prune`.
    pub prunable: bool,
}

/// Every worktree of this repository, its own checkout included (first).
/// Porcelain, because the readable form aligns with spaces and a path with a
/// space in it cannot be told from the next column.
pub fn list_worktrees(cwd: &Path) -> Vec<WorktreeRecord> {
    let r = git(cwd, &["worktree", "list", "--porcelain"], false);
    if r.error.is_some() {
        return Vec::new();
    }
    let mut records = Vec::new();
    let mut current: Option<WorktreeRecord> = None;
    for line in r.out.lines() {
        let text = line.trim_end();
        if text.is_empty() {
            records.extend(current.take());
            continue;
        }
        if let Some(path) = text.strip_prefix("worktree ") {
            records.extend(current.take());
            current = Some(WorktreeRecord { path: PathBuf::from(path), ..Default::default() });
            continue;
        }
        let Some(c) = current.as_mut() else { continue };
        // `locked` and `prunable` may carry a reason after a space, or stand alone.
        match text.split(' ').next() {
            Some("HEAD") => c.head = text["HEAD ".len().min(text.len())..].to_string(),
            Some("branch") => c.branch = Some(text["branch ".len().min(text.len())..].trim_start_matches("refs/heads/").to_string()),
            Some("locked") => c.locked = true,
            Some("prunable") => c.prunable = true,
            _ => {}
        }
    }
    records.extend(current);
    records
}

/// Where a branch stands against the remote branch it tracks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrackState {
    pub ahead: u32,
    pub behind: u32,
    /// It tracks a remote branch that no longer exists (deleted after a merge).
    pub gone: bool,
}

/// Read `%(upstream:track,nobracket)`: `ahead 2, behind 1`, either half alone,
/// `gone`, or nothing when the two are level.
pub fn parse_track(text: &str) -> TrackState {
    static AHEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"ahead (\d+)").unwrap());
    static BEHIND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"behind (\d+)").unwrap());
    let t = text.trim();
    if t == "gone" {
        return TrackState { gone: true, ..Default::default() };
    }
    let n = |re: &Regex| re.captures(t).and_then(|c| c[1].parse().ok()).unwrap_or(0);
    TrackState { ahead: n(&AHEAD), behind: n(&BEHIND), gone: false }
}

/// One local branch and its tip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchRecord {
    pub branch: String,
    pub head: String,
    pub subject: String,
    pub when: String,
    pub upstream: Option<String>,
    pub track: TrackState,
}

/// Every local branch, newest commit first. A NUL between fields and a
/// terminator git will not emit itself, because a subject can contain anything.
pub fn list_branches(cwd: &Path) -> Vec<BranchRecord> {
    let r = git(
        cwd,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)%00%(objectname)%00%(committerdate:iso-strict)%00%(upstream:short)%00%(upstream:track,nobracket)%00%(contents:subject)%00%0a",
            "refs/heads",
        ],
        false,
    );
    if r.error.is_some() {
        return Vec::new();
    }
    r.out
        .split("\0\n")
        .filter(|rec| !rec.trim().is_empty())
        .filter_map(|rec| {
            let f: Vec<&str> = rec.trim_start_matches('\n').split('\0').collect();
            let (branch, head) = (f.first()?, f.get(1)?);
            if branch.is_empty() || head.is_empty() {
                return None;
            }
            Some(BranchRecord {
                branch: branch.to_string(),
                head: head.to_string(),
                when: f.get(2).unwrap_or(&"").to_string(),
                upstream: f.get(3).filter(|u| !u.is_empty()).map(|u| u.to_string()),
                track: parse_track(f.get(4).unwrap_or(&"")),
                subject: f.get(5).unwrap_or(&"").to_string(),
            })
        })
        .collect()
}

/// How far apart two branches are: commits each has that the other has not.
/// Local on purpose: a never-pushed repository has no origin/main to measure.
pub fn divergence(cwd: &Path, base: &str, branch: &str) -> (u32, u32) {
    if base == branch {
        return (0, 0);
    }
    let r = git(cwd, &["rev-list", "--left-right", "--count", &format!("{base}...{branch}")], false);
    if r.error.is_some() {
        return (0, 0);
    }
    let mut it = r.out.split_whitespace().map(|n| n.parse::<u32>().unwrap_or(0));
    let behind = it.next().unwrap_or(0);
    let ahead = it.next().unwrap_or(0);
    (ahead, behind)
}

/// The branch everything else is measured against: origin/HEAD, then main or
/// master, then the current branch.
pub fn default_branch(cwd: &Path) -> Option<String> {
    let head = git(cwd, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"], false);
    if head.error.is_none() {
        let name = head.out.trim().trim_start_matches("origin/");
        if !name.is_empty() {
            return Some(name.into());
        }
    }
    for name in ["main", "master"] {
        if git(cwd, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{name}")], false).error.is_none() {
            return Some(name.into());
        }
    }
    let current = git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"], false);
    let name = current.out.trim();
    (!name.is_empty() && name != "HEAD").then(|| name.to_string())
}

/// True when a merge has been started here and not finished: what Integrate
/// stops on, so one conflict never turns into a mess nobody can unpick.
pub fn merge_in_progress(cwd: &Path) -> bool {
    git(cwd, &["rev-parse", "-q", "--verify", "MERGE_HEAD"], false).error.is_none()
}

/// origin when there is one, otherwise whichever remote exists, else None.
pub fn primary_remote(cwd: &Path) -> Option<String> {
    let r = git(cwd, &["remote"], false);
    if r.error.is_some() {
        return None;
    }
    let names: Vec<&str> = r.out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if names.contains(&"origin") { Some("origin".into()) } else { names.first().map(|n| n.to_string()) }
}

/// When this repository last fetched, from FETCH_HEAD's modification time:
/// rewritten by every fetch whoever ran it, so it answers how stale the
/// picture of the remote is.
pub fn last_fetch_time(cwd: &Path) -> Option<String> {
    let r = git(cwd, &["rev-parse", "--path-format=absolute", "--git-path", "FETCH_HEAD"], false);
    if r.error.is_some() {
        return None;
    }
    let mtime = std::fs::metadata(r.out.trim()).ok()?.modified().ok()?;
    Some(chrono::DateTime::<chrono::Utc>::from(mtime).to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FetchResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Bring the app's picture of every remote up to date. `--prune` so a branch
/// deleted on GitHub after its PR merged reads as "upstream gone" here too.
/// Changes no local branch and no file.
pub fn fetch_remotes(cwd: &Path) -> FetchResult {
    let info = git_info(cwd);
    let Some(main) = info.main_root.filter(|_| info.repo) else { return FetchResult { ok: false, error: Some(NOT_A_REPO.into()) } };
    match git(&main, &["fetch", "--all", "--prune", "--quiet"], true).error {
        None => FetchResult { ok: true, error: None },
        Some(e) => FetchResult { ok: false, error: Some(e) },
    }
}

fn commit_summary(cwd: &Path) -> (String, String) {
    let r = git(cwd, &["log", "-1", "--format=%s%x00%cI"], false);
    let mut it = r.out.trim().splitn(2, '\0');
    (it.next().unwrap_or("").to_string(), it.next().unwrap_or("").to_string())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitBranchRow {
    pub branch: String,
    pub head: String,
    pub subject: String,
    pub when: String,
    pub ahead: u32,
    pub behind: u32,
    pub upstream: Option<String>,
    pub upstream_ahead: u32,
    pub upstream_behind: u32,
    pub upstream_gone: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitWorktreeRow {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: String,
    pub subject: String,
    pub when: String,
    pub ahead: u32,
    pub behind: u32,
    pub upstream: Option<String>,
    pub upstream_ahead: u32,
    pub upstream_behind: u32,
    pub upstream_gone: bool,
    /// None for a folder that is gone: "clean" would imply it exists.
    pub dirty: Option<bool>,
    pub untracked: Option<usize>,
    pub is_main: bool,
    pub locked: bool,
    pub prunable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTree {
    pub root: PathBuf,
    pub base: String,
    pub remote: Option<String>,
    pub last_fetch: Option<String>,
    pub worktrees: Vec<GitWorktreeRow>,
    pub branches: Vec<GitBranchRow>,
    pub merge_in_progress: bool,
}

/// The whole picture: every worktree, what it holds, how far its branch has
/// moved from the base and from the remote, and every branch no worktree holds.
/// None outside a repository, which the panel shows as nothing at all.
pub fn git_tree(cwd: &Path) -> Option<GitTree> {
    let info = git_info(cwd);
    let root = info.main_root.filter(|_| info.repo)?;
    let base = default_branch(&root)?;
    let (branches, records, remote, last_fetch, merging) = thread::scope(|s| {
        let b = s.spawn(|| list_branches(&root));
        let r = s.spawn(|| list_worktrees(&root));
        let m = s.spawn(|| primary_remote(&root));
        let f = s.spawn(|| last_fetch_time(&root));
        let g = s.spawn(|| merge_in_progress(&root));
        (b.join().unwrap(), r.join().unwrap(), m.join().unwrap(), f.join().unwrap(), g.join().unwrap())
    });
    let by_name = |name: &str| branches.iter().find(|b| b.branch == name);

    // In parallel: this runs whenever a prompt renders, and thirty branches
    // would otherwise be sixty git processes one after another.
    let mut worktrees: Vec<GitWorktreeRow> = thread::scope(|s| {
        let handles: Vec<_> = records
            .iter()
            .enumerate()
            .map(|(index, w)| {
                let (root, base) = (&root, &base);
                let b = w.branch.as_deref().and_then(by_name);
                s.spawn(move || {
                    let (ahead, behind) = w.branch.as_deref().map_or((0, 0), |br| divergence(root, base, br));
                    let pending = (!w.prunable).then(|| pending_work(&w.path));
                    let (subject, when) = match (b, w.prunable) {
                        (Some(b), _) => (b.subject.clone(), b.when.clone()),
                        (None, true) => (String::new(), String::new()),
                        (None, false) => commit_summary(&w.path),
                    };
                    GitWorktreeRow {
                        path: w.path.clone(),
                        branch: w.branch.clone(),
                        head: w.head.clone(),
                        subject,
                        when,
                        ahead,
                        behind,
                        upstream: b.and_then(|b| b.upstream.clone()),
                        upstream_ahead: b.map_or(0, |b| b.track.ahead),
                        upstream_behind: b.map_or(0, |b| b.track.behind),
                        upstream_gone: b.is_some_and(|b| b.track.gone),
                        dirty: pending.as_ref().map(|p| !p.modified.is_empty()),
                        untracked: pending.as_ref().map(|p| p.untracked.len()),
                        // git always lists the repository's own checkout first.
                        is_main: index == 0,
                        locked: w.locked,
                        prunable: w.prunable,
                    }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    // The repository's own checkout stays on top; the rest newest first.
    if worktrees.len() > 1 {
        worktrees[1..].sort_by(|a, b| b.when.cmp(&a.when));
    }
    let held: Vec<&str> = records.iter().filter_map(|w| w.branch.as_deref()).collect();
    let loose: Vec<GitBranchRow> = thread::scope(|s| {
        let handles: Vec<_> = branches
            .iter()
            .filter(|b| !held.contains(&b.branch.as_str()))
            .map(|b| {
                let (root, base) = (&root, &base);
                s.spawn(move || {
                    let (ahead, behind) = divergence(root, base, &b.branch);
                    GitBranchRow {
                        branch: b.branch.clone(),
                        head: b.head.clone(),
                        subject: b.subject.clone(),
                        when: b.when.clone(),
                        ahead,
                        behind,
                        upstream: b.upstream.clone(),
                        upstream_ahead: b.track.ahead,
                        upstream_behind: b.track.behind,
                        upstream_gone: b.track.gone,
                    }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    Some(GitTree { root, base, remote, last_fetch, worktrees, branches: loose, merge_in_progress: merging })
}

/// The folder a squad shares, created and ready: beside the repository, so a
/// report never shows up in anybody's `git status`, named for the task so two
/// squads do not read each other's post. `reports/` exists from the start, so
/// no role prompt has to tell an agent to create it.
pub fn prepare_squad(cwd: &Path, task: &str) -> Option<PathBuf> {
    let info = git_info(cwd);
    let main = info.main_root.filter(|_| info.repo)?;
    let dir = worktree_dir_for(&main, &format!("{task}-squad"));
    std::fs::create_dir_all(dir.join("reports")).ok()?;
    Some(dir)
}

#[cfg(test)]
mod tests;
