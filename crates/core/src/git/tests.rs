use super::*;
use std::fs;
use std::process::Command;

// ---------- pure ----------

#[test]
fn branch_names_a_person_would_mean_are_accepted() {
    for name in ["auth-fix", "feat/auth", "v2.1", "a_b-c", "WIP123"] {
        assert_eq!(branch_name_error(name), None, "{name}");
    }
}

#[test]
fn branch_names_git_would_misread_are_refused_with_a_sentence() {
    for name in [
        "", "   ", "my branch", "-x", ".hidden", "trailing.", "a..b", "head@{1}", "thing.lock", "/leading", "trailing/", "a//b",
        "ca^ret", "til~de", "co:lon", "ques?tion", "aster*isk", "brack[et", "back\\slash", "a\tb", "a\u{7f}b",
    ] {
        assert!(branch_name_error(name).is_some(), "{name:?}");
    }
    assert!(branch_name_error("my branch").unwrap().contains("spaces"));
}

#[test]
fn git_errors_report_the_failure_not_the_progress_above_it() {
    let exists = "Preparing worktree (new branch 'test-wt')\nfatal: a branch named 'test-wt' already exists\n";
    assert_eq!(git_error_message(exists, "fallback"), "a branch named 'test-wt' already exists");
    assert_eq!(git_error_message("fatal: not a git repository", "x"), "not a git repository");
    assert_eq!(git_error_message("error: pathspec is unknown", "x"), "pathspec is unknown");
    assert_eq!(git_error_message("doing a thing\nit went wrong", "x"), "it went wrong");
    assert_eq!(git_error_message("", "spawn git ENOENT"), "spawn git ENOENT");
    assert_eq!(git_error_message("   \n  \n", "spawn git ENOENT"), "spawn git ENOENT");
    assert_eq!(git_error_message("fatal:", "fallback"), "fallback");
}

#[test]
fn porcelain_separates_known_from_unknown_and_reads_a_rename_once() {
    let status = "R  new name.txt\0old name.txt\0 M sub/keep.txt\0?? untracked file.txt\0?? build/\0";
    let p = parse_porcelain(status);
    assert_eq!(p.modified, ["new name.txt", "sub/keep.txt"]);
    assert_eq!(p.untracked, ["untracked file.txt", "build/"]);
    assert_eq!(parse_porcelain(""), PendingWork::default());
}

fn pw(modified: &[&str], untracked: &[&str]) -> PendingWork {
    PendingWork { modified: modified.iter().map(|s| s.to_string()).collect(), untracked: untracked.iter().map(|s| s.to_string()).collect() }
}

#[test]
fn the_removal_warning_names_files_and_never_promises_untracked_ones_back() {
    assert_eq!(pending_work_warning(&pw(&[], &[])), None);
    let t = pending_work_warning(&pw(&[], &["notes/draft.md"])).unwrap();
    assert!(t.contains("notes/draft.md") && t.contains("1 untracked file") && t.contains("nothing brings it back"));
    let t = pending_work_warning(&pw(&["src/a.ts"], &[])).unwrap();
    assert!(t.contains("src/a.ts") && t.contains("The branch keeps every commit") && !t.contains("untracked"));
    let t = pending_work_warning(&pw(&["src/a.ts"], &["draft.md"])).unwrap();
    assert!(t.contains("1 modified file (src/a.ts) and 1 untracked file (draft.md)"));
    let t = pending_work_warning(&pw(&[], &["a", "b", "c", "d", "e", "f"])).unwrap();
    assert!(t.contains("6 untracked files (a, b, c, d and 2 more)"));
}

#[test]
fn worktrees_go_in_one_folder_beside_the_repository() {
    let dir = worktree_dir_for(Path::new("/work/lightcode"), "auth-fix");
    assert!(!dir.starts_with("/work/lightcode/"));
    assert_eq!(dir, Path::new("/work").join("lightcode-worktrees").join("auth-fix"));
    assert_eq!(worktree_dir_for(Path::new("/work/lightcode"), "a").parent(), worktree_dir_for(Path::new("/work/lightcode"), "b").parent());
    assert_eq!(worktree_dir_for(Path::new("/work/repo"), "feat/auth").file_name().unwrap(), "feat-auth");
}

#[test]
fn reads_upstream_tracking() {
    assert_eq!(parse_track("ahead 2, behind 1"), TrackState { ahead: 2, behind: 1, gone: false });
    assert_eq!(parse_track("ahead 3"), TrackState { ahead: 3, behind: 0, gone: false });
    assert_eq!(parse_track("behind 4"), TrackState { ahead: 0, behind: 4, gone: false });
    assert_eq!(parse_track("gone"), TrackState { ahead: 0, behind: 0, gone: true });
    assert_eq!(parse_track(""), TrackState::default());
}

// ---------- against real git ----------

/// A temp folder named the way git will name it back: Windows' TEMP can be an
/// 8.3 short path (MIKHAI~1) while git prints the long form, and macOS /var is
/// a symlink to /private/var.
struct Tmp {
    _d: tempfile::TempDir,
    path: PathBuf,
}

fn tmp() -> Tmp {
    let d = tempfile::tempdir().unwrap();
    let mut path = fs::canonicalize(d.path()).unwrap();
    if let Some(s) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        path = PathBuf::from(s);
    }
    Tmp { _d: d, path }
}

fn same(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| p.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_lowercase();
    n(a) == n(b)
}

fn sh(cwd: &Path, args: &[&str]) -> bool {
    Command::new("git").args(["-c", "user.email=t@example.com", "-c", "user.name=t"]).args(args).current_dir(cwd).output().unwrap().status.success()
}

fn sh_out(cwd: &Path, args: &[&str]) -> String {
    String::from_utf8(Command::new("git").args(args).current_dir(cwd).output().unwrap().stdout).unwrap()
}

fn commit(cwd: &Path, file: &str) {
    fs::write(cwd.join(file), format!("{file}\n")).unwrap();
    assert!(sh(cwd, &["add", "."]));
    assert!(sh(cwd, &["commit", "-qm", file]));
}

/// A repository with one commit on main.
fn repo(t: &Tmp) -> PathBuf {
    let repo = t.path.join("repo");
    assert!(sh(&t.path, &["init", "-q", "-b", "main", &repo.to_string_lossy()]));
    fs::write(repo.join("a.txt"), "hi\n").unwrap();
    assert!(sh(&repo, &["add", "."]));
    assert!(sh(&repo, &["commit", "-qm", "init"]));
    repo
}

fn added(r: WorktreeAddResult) -> PathBuf {
    match r {
        WorktreeAddResult::Ok { path, .. } => path,
        WorktreeAddResult::Err { error, .. } => panic!("{error}"),
    }
}

#[test]
fn reads_the_repository_and_says_nothing_outside_one() {
    let t = tmp();
    let repo = repo(&t);
    let info = git_info(&repo);
    assert!(info.repo && !info.dirty && !info.worktree);
    assert_eq!(info.branch.as_deref(), Some("main"));
    assert!(same(info.root.as_ref().unwrap(), &repo));
    let outside = tmp();
    assert_eq!(git_info(&outside.path), GitInfo::default());
}

#[test]
fn notices_a_tracked_change_and_reports_untracked_files_without_calling_them_dirty() {
    let t = tmp();
    let repo = repo(&t);
    fs::write(repo.join("a.txt"), "changed\n").unwrap();
    assert!(git_info(&repo).dirty);
    fs::write(repo.join("a.txt"), "hi\n").unwrap();
    fs::write(repo.join("scratch.txt"), "note\n").unwrap();
    let info = git_info(&repo);
    assert!(!info.dirty);
    assert_eq!(info.untracked, 1);
}

#[test]
fn worktree_lifecycle() {
    let t = tmp();
    let repo = repo(&t);
    // A bad name never reaches git.
    match add_worktree(&repo, "my branch") {
        WorktreeAddResult::Err { error, .. } => assert!(error.contains("spaces")),
        r => panic!("{r:?}"),
    }
    let path = added(add_worktree(&repo, "auth-fix"));
    assert!(same(&path, &worktree_dir_for(&repo, "auth-fix")));
    assert!(path.is_dir());
    let inside = git_info(&path);
    assert!(inside.repo && inside.worktree);
    assert_eq!(inside.branch.as_deref(), Some("auth-fix"));
    assert!(!git_info(&repo).worktree, "the repository never calls itself a worktree");
    // Branch work runs in the repository: the worktree folder can disappear.
    assert!(same(inside.main_root.as_ref().unwrap(), &repo));
    // A branch name is not reused.
    assert!(matches!(add_worktree(&repo, "auth-fix"), WorktreeAddResult::Err { .. }));
    // Uncommitted work stops the removal; forcing removes it and keeps the branch.
    fs::write(path.join("a.txt"), "work in progress\n").unwrap();
    let refused = remove_worktree(&repo, &path, false);
    assert!(!refused.ok && refused.needs_force == Some(true));
    assert!(remove_worktree(&repo, &path, true).ok);
    assert!(!path.exists());
    assert!(!sh_out(&repo, &["branch", "--list", "auth-fix"]).trim().is_empty());
}

fn worktree_with(t: &Tmp, seed: impl FnOnce(&Path)) -> (PathBuf, PathBuf) {
    let repo = repo(t);
    let path = added(add_worktree(&repo, "wt"));
    seed(&path);
    (repo, path)
}

#[test]
fn removal_names_what_it_would_destroy_and_deletes_nothing_yet() {
    let t = tmp();
    let (repo, path) = worktree_with(&t, |d| fs::write(d.join("draft.md"), "new\n").unwrap());
    let r = remove_worktree(&repo, &path, false);
    assert!(!r.ok && r.needs_force == Some(true));
    assert_eq!(r.pending, Some(pw(&[], &["draft.md"])));
    assert!(path.join("draft.md").exists());

    let t2 = tmp();
    let (repo, path) = worktree_with(&t2, |d| fs::write(d.join("a.txt"), "edited\n").unwrap());
    assert_eq!(remove_worktree(&repo, &path, false).pending, Some(pw(&["a.txt"], &[])));
}

#[test]
fn removal_still_refuses_when_status_show_untracked_files_is_off() {
    let t = tmp();
    let (repo, path) = worktree_with(&t, |d| fs::write(d.join("draft.md"), "new\n").unwrap());
    assert!(sh(&repo, &["config", "status.showUntrackedFiles", "no"]));
    // git itself, asked the same question, would go ahead:
    assert_eq!(sh_out(&path, &["status", "--porcelain"]).trim(), "");
    let r = remove_worktree(&repo, &path, false);
    assert!(!r.ok);
    assert_eq!(r.pending.unwrap().untracked, ["draft.md"]);
    assert!(path.join("draft.md").exists());
}

#[test]
fn an_untracked_folder_counts_once_and_an_empty_worktree_goes_without_force() {
    let t = tmp();
    let (repo, path) = worktree_with(&t, |d| {
        fs::create_dir(d.join("build")).unwrap();
        fs::write(d.join("build").join("out.js"), "x\n").unwrap();
        fs::write(d.join("build").join("out.css"), "y\n").unwrap();
    });
    assert_eq!(remove_worktree(&repo, &path, false).pending.unwrap().untracked, ["build/"]);

    let t2 = tmp();
    let (repo, path) = worktree_with(&t2, |_| {});
    assert_eq!(remove_worktree(&repo, &path, false), WorktreeRemoveResult { ok: true, ..Default::default() });
    assert!(!path.exists());
}

#[test]
fn branches_are_deleted_only_when_nothing_would_be_lost() {
    let t = tmp();
    let repo = repo(&t);
    assert!(sh(&repo, &["branch", "empty-1"]));
    assert_eq!(delete_branch(&repo, "empty-1"), BranchDeleteResult { ok: true, ..Default::default() });
    assert!(sh_out(&repo, &["branch", "--list", "empty-1"]).trim().is_empty());

    assert!(sh(&repo, &["checkout", "-q", "-b", "real-work"]));
    commit(&repo, "real-work.txt");
    assert!(sh(&repo, &["checkout", "-q", "main"]));
    let r = delete_branch(&repo, "real-work");
    assert!(!r.ok && r.has_work == Some(true));
    assert!(!sh_out(&repo, &["branch", "--list", "real-work"]).trim().is_empty());

    let r = delete_branch(&repo, "never-existed");
    assert!(!r.ok && r.has_work == Some(false));
}

#[test]
fn prune_forgets_a_worktree_whose_folder_was_deleted_outside_git() {
    let t = tmp();
    let repo = repo(&t);
    let path = added(add_worktree(&repo, "gone"));
    fs::remove_dir_all(&path).unwrap();
    assert!(sh_out(&repo, &["worktree", "list"]).contains("gone"));
    prune_worktrees(&repo);
    assert!(!sh_out(&repo, &["worktree", "list"]).contains("worktrees"));
}

/// main plus a `feature` branch two commits ahead, with a subject worth parsing.
fn tree_repo(t: &Tmp) -> PathBuf {
    let repo = repo(t);
    assert!(sh(&repo, &["checkout", "-q", "-b", "feature"]));
    fs::write(repo.join("b.txt"), "two\n").unwrap();
    assert!(sh(&repo, &["add", "."]));
    assert!(sh(&repo, &["commit", "-qm", "add b, with a comma and \"quotes\""]));
    commit(&repo, "c.txt");
    assert!(sh(&repo, &["checkout", "-q", "main"]));
    repo
}

#[test]
fn reads_branches_divergence_and_worktree_records() {
    let t = tmp();
    let repo = tree_repo(&t);
    assert_eq!(default_branch(&repo).as_deref(), Some("main"));
    assert_eq!(divergence(&repo, "main", "feature"), (2, 0));
    assert_eq!(divergence(&repo, "feature", "main"), (0, 2));
    assert_eq!(divergence(&repo, "main", "main"), (0, 0));
    let rows = list_branches(&repo);
    let mut names: Vec<&str> = rows.iter().map(|r| r.branch.as_str()).collect();
    names.sort();
    assert_eq!(names, ["feature", "main"]);
    assert_eq!(rows.iter().find(|r| r.branch == "feature").unwrap().subject, "c.txt");
    let main = rows.iter().find(|r| r.branch == "main").unwrap();
    assert!(main.head.len() == 40 && main.head.chars().all(|c| c.is_ascii_hexdigit()));
    let records = list_worktrees(&repo);
    assert!(same(&records.iter().find(|r| r.branch.as_deref() == Some("main")).unwrap().path, &repo));
}

#[test]
fn sees_a_conflicted_merge() {
    let t = tmp();
    let repo = repo(&t);
    assert!(!merge_in_progress(&repo));
    assert!(sh(&repo, &["checkout", "-q", "-b", "left"]));
    fs::write(repo.join("clash.txt"), "left\n").unwrap();
    assert!(sh(&repo, &["add", "."]) && sh(&repo, &["commit", "-qm", "left"]));
    assert!(sh(&repo, &["checkout", "-q", "main"]) && sh(&repo, &["checkout", "-q", "-b", "right"]));
    fs::write(repo.join("clash.txt"), "right\n").unwrap();
    assert!(sh(&repo, &["add", "."]) && sh(&repo, &["commit", "-qm", "right"]));
    assert!(!sh(&repo, &["merge", "--no-ff", "left"]), "the conflict");
    assert!(merge_in_progress(&repo));
    assert!(sh(&repo, &["merge", "--abort"]));
    assert!(!merge_in_progress(&repo));
}

#[test]
fn assembles_the_tree_and_moves_a_branch_into_the_worktree_list_once_held() {
    let t = tmp();
    let repo = tree_repo(&t);
    let tree = git_tree(&repo).unwrap();
    assert_eq!((tree.base.as_str(), tree.merge_in_progress, tree.remote.clone(), tree.last_fetch.clone()), ("main", false, None, None));
    let main = &tree.worktrees[0];
    assert!(same(&main.path, &repo));
    assert!(main.is_main && main.dirty == Some(false) && !main.prunable);
    assert_eq!(main.branch.as_deref(), Some("main"));
    assert!(!tree.worktrees.iter().any(|w| w.branch.as_deref() == Some("feature")));
    let feature = tree.branches.iter().find(|b| b.branch == "feature").unwrap();
    assert_eq!((feature.ahead, feature.behind, feature.upstream.clone()), (2, 0, None));

    let opened = added(checkout_worktree(&repo, "feature"));
    assert!(same(&opened, &worktree_dir_for(&repo, "feature")));
    let tree = git_tree(&repo).unwrap();
    let row = tree.worktrees.iter().find(|w| w.branch.as_deref() == Some("feature")).unwrap();
    assert!(same(&row.path, &opened));
    assert_eq!((row.is_main, row.ahead, row.dirty, row.untracked), (false, 2, Some(false), Some(0)));
    assert!(!tree.branches.iter().any(|b| b.branch == "feature"));
    match checkout_worktree(&repo, "no-such-branch") {
        WorktreeAddResult::Err { error, .. } => assert!(error.contains("no-such-branch")),
        r => panic!("{r:?}"),
    }
    let outside = tmp();
    assert_eq!(git_tree(&outside.path), None);
}

#[test]
fn reads_a_detached_and_locked_worktree() {
    let t = tmp();
    let repo = repo(&t);
    let path = worktree_dir_for(&repo, "detached-one");
    assert!(sh(&repo, &["worktree", "add", "--detach", &path.to_string_lossy(), "main"]));
    assert!(sh(&repo, &["worktree", "lock", &path.to_string_lossy()]));
    let rec = list_worktrees(&repo).into_iter().find(|r| r.branch.is_none() && r.locked).unwrap();
    assert_eq!(rec.head.len(), 40);
    let tree = git_tree(&repo).unwrap();
    let row = tree.worktrees.iter().find(|w| w.branch.is_none()).unwrap();
    assert!(row.locked);
    assert_eq!(row.subject, "init");
    assert!(sh(&repo, &["worktree", "unlock", &path.to_string_lossy()]));
}

#[test]
fn the_remote_side_of_the_tree() {
    let t = tmp();
    let origin = t.path.join("origin.git");
    let other = t.path.join("other");
    assert!(sh(&t.path, &["init", "-q", "--bare", "-b", "main", &origin.to_string_lossy()]));
    let repo = repo(&t);
    assert!(sh(&repo, &["remote", "add", "origin", &origin.to_string_lossy()]));
    assert!(sh(&repo, &["push", "-q", "-u", "origin", "main"]));
    assert!(sh(&t.path, &["clone", "-q", &origin.to_string_lossy(), &other.to_string_lossy()]));

    let tree = git_tree(&repo).unwrap();
    assert_eq!(tree.remote.as_deref(), Some("origin"));
    let w = &tree.worktrees[0];
    assert_eq!((w.upstream.as_deref(), w.upstream_ahead, w.upstream_behind, w.upstream_gone), (Some("origin/main"), 0, 0, false));

    // A commit not pushed yet.
    commit(&repo, "local.txt");
    assert_eq!(git_tree(&repo).unwrap().worktrees[0].upstream_ahead, 1);
    assert!(sh(&repo, &["push", "-q"]));
    assert_eq!(git_tree(&repo).unwrap().worktrees[0].upstream_ahead, 0);

    // Someone else's push is seen only after a fetch.
    assert!(sh(&other, &["pull", "-q"]));
    commit(&other, "theirs.txt");
    assert!(sh(&other, &["push", "-q"]));
    assert_eq!(git_tree(&repo).unwrap().worktrees[0].upstream_behind, 0);
    assert_eq!(fetch_remotes(&repo), FetchResult { ok: true, error: None });
    let tree = git_tree(&repo).unwrap();
    assert_eq!(tree.worktrees[0].upstream_behind, 1);
    assert!(tree.last_fetch.is_some());

    // Gone once the remote branch is deleted and pruned.
    assert!(sh(&repo, &["checkout", "-q", "-b", "topic"]));
    commit(&repo, "topic.txt");
    assert!(sh(&repo, &["push", "-q", "-u", "origin", "topic"]));
    assert!(sh(&repo, &["checkout", "-q", "main"]));
    assert!(sh(&origin, &["branch", "-D", "topic"]));
    fetch_remotes(&repo);
    assert!(git_tree(&repo).unwrap().branches.iter().find(|b| b.branch == "topic").unwrap().upstream_gone);

    // A remote that cannot be reached fails, without hanging.
    assert!(sh(&repo, &["remote", "add", "broken", &t.path.join("nowhere.git").to_string_lossy()]));
    let r = fetch_remotes(&repo);
    assert!(!r.ok && r.error.is_some());
}

#[test]
fn a_repository_with_no_remote_has_none_and_squads_live_beside_it() {
    let t = tmp();
    let repo = repo(&t);
    assert_eq!(primary_remote(&repo), None);
    let squad = prepare_squad(&repo, "auth").unwrap();
    assert!(squad.join("reports").is_dir());
    assert!(same(&squad, &worktree_dir_for(&repo, "auth-squad")));
}
