use super::*;
use std::fs;

#[test]
fn nul_fields_preserves_empty_fields() {
    let fields: Vec<_> = crate::command::nul_fields(b"first\0\0last\0").collect();
    assert_eq!(fields, [b"first".as_slice(), b"", b"last"]);
}

struct Repo(PathBuf);

impl Repo {
    fn temp_dir() -> Self {
        let path = std::env::temp_dir().join(format!("t3-git-primitives-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    async fn new() -> Self {
        let repo = Self::temp_dir();
        Self::init(&repo.0).await;
        repo
    }

    async fn init(path: &Path) {
        fs::create_dir_all(path).unwrap();
        git_output(path, &["init", "--initial-branch=main"])
            .await
            .unwrap();
        git_output(path, &["config", "user.name", "Git tests"])
            .await
            .unwrap();
        git_output(path, &["config", "user.email", "git-tests@example.invalid"])
            .await
            .unwrap();
        fs::write(path.join("tracked.txt"), "base\n").unwrap();
        git_output(path, &["add", "--", "tracked.txt"])
            .await
            .unwrap();
        git_output(path, &["commit", "-m", "initial"])
            .await
            .unwrap();
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn parent_workspace_resolves_one_checkout_through_worktree_cleanup() {
    let temp = Repo::temp_dir();
    let workspace = temp.0.join("workspace");
    let checkout = workspace.join("my repo");
    Repo::init(&checkout).await;
    fs::create_dir(workspace.join("documents")).unwrap();
    let manager = GitManager::new(temp.0.join("worktrees"));
    let (tree, branch) = manager
        .create_worktree(&workspace, "child", Some("main"))
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(tree.join("tracked.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(
        GitManager::current_branch(&workspace)
            .await
            .unwrap()
            .as_deref(),
        Some("main")
    );
    assert!(!GitManager::has_merge_in_progress(&workspace).await.unwrap());
    fs::write(tree.join("tracked.txt"), "edited\n").unwrap();
    GitManager::stage_file(&tree, "tracked.txt").await.unwrap();
    GitManager::commit(&tree, "child edit").await.unwrap();
    let diff = GitManager::branch_diff_summary(&workspace, "HEAD", &branch, false)
        .await
        .unwrap();
    assert_eq!(diff.files.len(), 1);
    assert!(matches!(
        GitManager::merge_branch_checked(&workspace, &branch, None)
            .await
            .unwrap(),
        MergeOutcome::Merged { .. }
    ));
    assert_eq!(
        fs::read_to_string(checkout.join("tracked.txt")).unwrap(),
        "edited\n"
    );
    assert!(
        manager
            .remove_worktree(&workspace, &tree)
            .await
            .unwrap()
            .is_none()
    );
    GitManager::delete_branch(&workspace, &branch)
        .await
        .unwrap();
    manager.prune_worktrees(&workspace).await.unwrap();
    assert!(!tree.exists());
    assert_eq!(
        GitManager::list_branches(&checkout).await.unwrap(),
        ["main"]
    );
}

#[tokio::test]
async fn parent_workspace_lists_only_immediate_checkouts_in_a_stable_order() {
    let temp = Repo::temp_dir();
    let workspace = temp.0.join("projects");
    let manager = GitManager::new(temp.0.join("worktrees"));
    Repo::init(&workspace.join("archive/nested")).await;
    let err = manager
        .create_worktree(&workspace, "task", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("no Git checkout"), "{err}");
    assert!(err.contains("select a repository"), "{err}");

    let zeta = workspace.join("zeta");
    Repo::init(&zeta).await;
    let alpha = workspace.join("alpha worker");
    let mut add = git(&zeta);
    add.args(["worktree", "add", "--detach", "--"]).arg(&alpha);
    checked_output(add, false).await.unwrap();
    let err = manager
        .create_worktree(&workspace, "task", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("select one as the project workspace"), "{err}");
    assert!(
        err.ends_with(&format!("{}, {}", alpha.display(), zeta.display())),
        "{err}"
    );
    assert!(!manager.worktrees_root.exists());

    // Selecting a checkout explicitly takes precedence over its nested repositories.
    Repo::init(&zeta.join("nested")).await;
    let (tree, branch) = manager.create_worktree(&zeta, "task", None).await.unwrap();
    assert!(
        GitManager::list_branches(&zeta)
            .await
            .unwrap()
            .contains(&branch)
    );
    assert!(
        !GitManager::list_branches(&zeta.join("nested"))
            .await
            .unwrap()
            .contains(&branch)
    );
    manager.remove_worktree(&zeta, &tree).await.unwrap();
}

#[tokio::test]
async fn snapshot_restores_tracked_and_untracked_files_without_changing_index() {
    let repo = Repo::new().await;
    fs::write(repo.0.join("tracked.txt"), "snapshot\n").unwrap();
    fs::write(repo.0.join("untracked.txt"), "keep\n").unwrap();
    let staged_before = git_output(&repo.0, &["diff", "--cached", "--raw"])
        .await
        .unwrap();
    let tree = GitManager::snapshot_tree(&repo.0).await.unwrap().unwrap();
    let staged_after = git_output(&repo.0, &["diff", "--cached", "--raw"])
        .await
        .unwrap();
    assert_eq!(staged_before, staged_after);

    fs::write(repo.0.join("tracked.txt"), "later\n").unwrap();
    fs::write(repo.0.join("new.txt"), "remove\n").unwrap();
    GitManager::restore_tree(&repo.0, &tree).await.unwrap();
    assert_eq!(
        fs::read_to_string(repo.0.join("tracked.txt")).unwrap(),
        "snapshot\n"
    );
    assert_eq!(
        fs::read_to_string(repo.0.join("untracked.txt")).unwrap(),
        "keep\n"
    );
    assert!(!repo.0.join("new.txt").exists());
}

#[tokio::test]
async fn file_operations_reject_parent_paths_and_commit_staged_changes() {
    let repo = Repo::new().await;
    assert!(GitManager::stage_file(&repo.0, "../outside").await.is_err());
    assert!(GitManager::discard_file(&repo.0, "/outside").await.is_err());
    fs::write(repo.0.join("tracked.txt"), "updated\n").unwrap();
    GitManager::stage_file(&repo.0, "tracked.txt")
        .await
        .unwrap();
    let sha = GitManager::commit(&repo.0, "update tracked file")
        .await
        .unwrap();
    assert_eq!(
        git_output(&repo.0, &["rev-parse", "HEAD"])
            .await
            .unwrap()
            .trim_ascii(),
        sha.as_bytes()
    );
    assert!(GitManager::commit(&repo.0, " ").await.is_err());
}

#[tokio::test]
async fn merges_and_deletes_a_validated_branch() {
    let repo = Repo::new().await;
    git_output(&repo.0, &["branch", "feature"]).await.unwrap();
    git_output(&repo.0, &["checkout", "feature"]).await.unwrap();
    fs::write(repo.0.join("feature.txt"), "feature\n").unwrap();
    git_output(&repo.0, &["add", "--", "feature.txt"])
        .await
        .unwrap();
    git_output(&repo.0, &["commit", "-m", "feature"])
        .await
        .unwrap();
    git_output(&repo.0, &["checkout", "main"]).await.unwrap();

    let sha = GitManager::merge_branch(&repo.0, "feature").await.unwrap();
    assert_eq!(
        git_output(&repo.0, &["rev-parse", "HEAD"])
            .await
            .unwrap()
            .trim_ascii(),
        sha.as_bytes()
    );
    GitManager::delete_branch(&repo.0, "feature").await.unwrap();
    assert!(
        !GitManager::list_branches(&repo.0)
            .await
            .unwrap()
            .iter()
            .any(|branch| branch == "feature")
    );
}

#[tokio::test]
async fn diff_summary_enforces_patch_and_total_budget_truncation() {
    let repo = Repo::new().await;
    let payload = "0123456789abcdef0123456789abcdef\n".repeat(7_000); // ~231 KiB > PATCH_LIMIT
    for i in 0..12 {
        fs::write(repo.0.join(format!("big_{i:02}.txt")), &payload).unwrap();
    }
    let diff = GitManager::diff_summary(&repo.0, false).await.unwrap();
    assert_eq!(diff.files.len(), 12);
    assert_eq!(diff.total_additions, 12 * 7_000);
    // First 10 files each consume PATCH_LIMIT (200 KiB) -> 2000 KiB; 11th consumes 48 KiB;
    // 12th hits exhausted budget without invoking extra patch diffs.
    for file in &diff.files[..11] {
        assert!(file.patch.len() <= PATCH_LIMIT, "{}", file.path);
        assert!(
            file.patch.ends_with(PATCH_TRUNCATED_MARKER),
            "{} did not end with truncation marker",
            file.path
        );
    }
    assert_eq!(diff.files[11].patch, BUDGET_TRUNCATED_MARKER);
    let non_marker_bytes: usize = diff.files[..11].iter().map(|f| f.patch.len()).sum();
    assert!(non_marker_bytes <= MAX_TOTAL_PATCH_BYTES);
}

#[tokio::test]
async fn has_merge_in_progress_detects_active_merge_and_protects_user_merge() {
    let repo = Repo::new().await;
    assert!(!GitManager::has_merge_in_progress(&repo.0).await.unwrap());

    git_output(&repo.0, &["checkout", "-b", "conflict-branch"])
        .await
        .unwrap();
    fs::write(repo.0.join("tracked.txt"), "branch side\n").unwrap();
    git_output(&repo.0, &["commit", "-am", "branch edit"])
        .await
        .unwrap();

    git_output(&repo.0, &["checkout", "main"]).await.unwrap();
    fs::write(repo.0.join("tracked.txt"), "main side\n").unwrap();
    git_output(&repo.0, &["commit", "-am", "main edit"])
        .await
        .unwrap();

    // Start a conflicting merge manually (simulating a user merge in progress).
    let merge = git(&repo.0)
        .args(["merge", "--no-edit", "conflict-branch"])
        .output()
        .await
        .unwrap();
    assert!(!merge.status.success());
    assert!(GitManager::has_merge_in_progress(&repo.0).await.unwrap());

    // merge_branch_checked MUST reject and MUST NOT abort the user's merge.
    let err = GitManager::merge_branch_checked(&repo.0, "conflict-branch", None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("merge is already in progress"));
    assert!(GitManager::has_merge_in_progress(&repo.0).await.unwrap());

    // Abort the manual merge and confirm MERGE_HEAD clears.
    git_output(&repo.0, &["merge", "--abort"]).await.unwrap();
    assert!(!GitManager::has_merge_in_progress(&repo.0).await.unwrap());

    // Now merge_branch_checked reports Conflict with conflict_files and aborts its own merge cleanly.
    let outcome = GitManager::merge_branch_checked(&repo.0, "conflict-branch", None)
        .await
        .unwrap();
    match outcome {
        MergeOutcome::Conflict { conflict_files, .. } => {
            assert_eq!(conflict_files, vec!["tracked.txt".to_owned()]);
        }
        MergeOutcome::Merged { .. } => panic!("expected merge conflict"),
    }
    assert!(!GitManager::has_merge_in_progress(&repo.0).await.unwrap());
}

#[tokio::test]
async fn has_uncommitted_changes_tracks_working_tree_state() {
    let repo = Repo::new().await;
    assert!(!GitManager::has_uncommitted_changes(&repo.0).await.unwrap());

    fs::write(repo.0.join("untracked.txt"), "new\n").unwrap();
    assert!(GitManager::has_uncommitted_changes(&repo.0).await.unwrap());

    git_output(&repo.0, &["add", "--", "untracked.txt"])
        .await
        .unwrap();
    assert!(GitManager::has_uncommitted_changes(&repo.0).await.unwrap());

    git_output(&repo.0, &["commit", "-m", "add untracked"])
        .await
        .unwrap();
    assert!(!GitManager::has_uncommitted_changes(&repo.0).await.unwrap());

    fs::write(repo.0.join("tracked.txt"), "modified\n").unwrap();
    assert!(GitManager::has_uncommitted_changes(&repo.0).await.unwrap());
}

#[tokio::test]
async fn branch_diff_summary_reports_three_dot_diff_and_enforces_budget() {
    let repo = Repo::new().await;
    fs::write(repo.0.join("space.txt"), "one two\n").unwrap();
    fs::write(repo.0.join("rename_me.txt"), "same line\n".repeat(20)).unwrap();
    git_output(&repo.0, &["add", "--", "."]).await.unwrap();
    git_output(&repo.0, &["commit", "-m", "setup"])
        .await
        .unwrap();

    // Create feature branch with added, renamed, and whitespace-only changes.
    git_output(&repo.0, &["checkout", "-b", "t3rs/feat"])
        .await
        .unwrap();
    fs::write(repo.0.join("space.txt"), "one   two\n").unwrap();
    fs::write(repo.0.join("added.txt"), "hello\nworld\n").unwrap();
    git_output(&repo.0, &["mv", "rename_me.txt", "renamed.txt"])
        .await
        .unwrap();
    git_output(&repo.0, &["add", "--", "."]).await.unwrap();
    git_output(&repo.0, &["commit", "-m", "feature changes"])
        .await
        .unwrap();

    // Advance main with an unrelated commit that three-dot diff must NOT include.
    git_output(&repo.0, &["checkout", "main"]).await.unwrap();
    fs::write(repo.0.join("main_only.txt"), "on main\n").unwrap();
    git_output(&repo.0, &["add", "--", "main_only.txt"])
        .await
        .unwrap();
    git_output(&repo.0, &["commit", "-m", "main commit"])
        .await
        .unwrap();

    let full = GitManager::branch_diff_summary(&repo.0, "main", "t3rs/feat", false)
        .await
        .unwrap();
    assert_eq!(full.branch.as_deref(), Some("t3rs/feat"));
    assert!(!full.clean);
    assert!(!full.files.iter().any(|f| f.path == "main_only.txt"));
    assert!(full.files.iter().any(|f| f.path == "space.txt"));
    let added = full.files.iter().find(|f| f.path == "added.txt").unwrap();
    assert_eq!(
        (added.status.as_str(), added.additions, added.deletions),
        ("A", 2, 0)
    );
    assert!(added.patch.contains("+hello\n+world"));
    let renamed = full.files.iter().find(|f| f.path == "renamed.txt").unwrap();
    assert!(renamed.status.starts_with('R'));
    assert!(renamed.patch.contains("rename from rename_me.txt"));

    let ignore_ws = GitManager::branch_diff_summary(&repo.0, "main", "t3rs/feat", true)
        .await
        .unwrap();
    assert!(!ignore_ws.files.iter().any(|f| f.path == "space.txt"));
    assert!(ignore_ws.files.iter().any(|f| f.path == "added.txt"));

    // Invalid ref is rejected.
    assert!(
        GitManager::branch_diff_summary(&repo.0, "--bad-ref", "t3rs/feat", false)
            .await
            .is_err()
    );

    // Budget enforcement on branch_diff_summary truncates once budget is exhausted.
    let tiny_budget =
        GitManager::branch_diff_summary_with_budget(&repo.0, "main", "t3rs/feat", false, 40)
            .await
            .unwrap();
    assert!(
        tiny_budget
            .files
            .iter()
            .any(|f| f.patch.ends_with(PATCH_TRUNCATED_MARKER))
    );
    assert!(
        tiny_budget
            .files
            .iter()
            .any(|f| f.patch == BUDGET_TRUNCATED_MARKER)
    );
}

#[tokio::test]
async fn diff_trees_compares_two_snapshot_trees_and_enforces_budget() {
    let repo = Repo::new().await;
    fs::write(repo.0.join("space.txt"), "one two\n").unwrap();
    fs::write(repo.0.join("rename_me.txt"), "same line\n".repeat(20)).unwrap();
    let tree_before = GitManager::snapshot_tree(&repo.0).await.unwrap().unwrap();

    // Identical tree SHAs report a clean diff.
    let same = GitManager::diff_trees(&repo.0, &tree_before, &tree_before, false)
        .await
        .unwrap();
    assert!(same.clean);
    assert!(same.files.is_empty());

    // Modify, add, rename, and make a whitespace-only edit without committing.
    fs::write(repo.0.join("space.txt"), "one   two\n").unwrap();
    fs::write(repo.0.join("added.txt"), "alpha\nbeta\n").unwrap();
    fs::rename(repo.0.join("rename_me.txt"), repo.0.join("renamed.txt")).unwrap();
    let tree_after = GitManager::snapshot_tree(&repo.0).await.unwrap().unwrap();

    let full = GitManager::diff_trees(&repo.0, &tree_before, &tree_after, false)
        .await
        .unwrap();
    assert!(!full.clean);
    assert_eq!(full.branch.as_deref(), Some("main"));
    assert!(full.files.iter().any(|f| f.path == "space.txt"));
    let added = full.files.iter().find(|f| f.path == "added.txt").unwrap();
    assert_eq!(
        (added.status.as_str(), added.additions, added.deletions),
        ("A", 2, 0)
    );
    assert!(added.patch.contains("+alpha\n+beta"));
    let renamed = full.files.iter().find(|f| f.path == "renamed.txt").unwrap();
    assert!(renamed.status.starts_with('R'));
    assert!(renamed.patch.contains("rename from rename_me.txt"));

    let ignore_ws = GitManager::diff_trees(&repo.0, &tree_before, &tree_after, true)
        .await
        .unwrap();
    assert!(!ignore_ws.files.iter().any(|f| f.path == "space.txt"));
    assert!(ignore_ws.files.iter().any(|f| f.path == "added.txt"));

    // Invalid or option-like tree refs are rejected cleanly.
    assert!(
        GitManager::diff_trees(&repo.0, "--bad-ref", &tree_after, false)
            .await
            .is_err()
    );
    assert!(
        GitManager::diff_trees(&repo.0, "", &tree_after, false)
            .await
            .is_err()
    );

    // Budget enforcement truncates patches once exhausted.
    let tiny = GitManager::diff_trees_with_budget(&repo.0, &tree_before, &tree_after, false, 40)
        .await
        .unwrap();
    assert!(
        tiny.files
            .iter()
            .any(|f| f.patch.ends_with(PATCH_TRUNCATED_MARKER))
    );
    assert!(
        tiny.files
            .iter()
            .any(|f| f.patch == BUDGET_TRUNCATED_MARKER)
    );
}

#[tokio::test]
async fn unborn_and_detached_head_are_handled_without_panicking() {
    // 1. Unborn HEAD (fresh repository with zero commits).
    let unborn = Repo::temp_dir();
    git_output(&unborn.0, &["init", "--initial-branch=main"])
        .await
        .unwrap();
    git_output(&unborn.0, &["config", "user.name", "Git tests"])
        .await
        .unwrap();
    git_output(
        &unborn.0,
        &["config", "user.email", "git-tests@example.invalid"],
    )
    .await
    .unwrap();

    assert_eq!(
        GitManager::current_branch(&unborn.0)
            .await
            .unwrap()
            .as_deref(),
        Some("main")
    );
    let empty_tree = GitManager::snapshot_tree(&unborn.0).await.unwrap().unwrap();
    fs::write(unborn.0.join("staged.txt"), "hello\n").unwrap();
    git_output(&unborn.0, &["add", "--", "staged.txt"])
        .await
        .unwrap();
    let unborn_diff = GitManager::diff_summary(&unborn.0, false).await.unwrap();
    assert_eq!(unborn_diff.files.len(), 1);
    assert_eq!(unborn_diff.files[0].path, "staged.txt");
    let staged_tree = GitManager::snapshot_tree(&unborn.0).await.unwrap().unwrap();
    let tree_diff = GitManager::diff_trees(&unborn.0, &empty_tree, &staged_tree, false)
        .await
        .unwrap();
    assert_eq!(tree_diff.files.len(), 1);
    assert_eq!(tree_diff.files[0].path, "staged.txt");

    // 2. Detached HEAD (checked out directly to a commit SHA).
    let repo = Repo::new().await;
    git_output(&repo.0, &["checkout", "--detach", "HEAD"])
        .await
        .unwrap();
    assert_eq!(GitManager::current_branch(&repo.0).await.unwrap(), None);

    fs::write(repo.0.join("tracked.txt"), "detached edit\n").unwrap();
    let detached_diff = GitManager::diff_summary(&repo.0, false).await.unwrap();
    assert_eq!(detached_diff.branch, None);
    assert_eq!(detached_diff.files.len(), 1);

    let status = GitManager::worktree_branch_status(&repo.0, "main")
        .await
        .unwrap();
    assert_eq!(status.changed_files, vec!["tracked.txt".to_owned()]);
    assert_eq!(status.behind, 0);

    // Worktree created from detached HEAD snapshots uncommitted work cleanly on removal.
    let manager = GitManager::new(repo.0.join(".worktrees"));
    let (wt, _branch) = manager
        .create_worktree(&repo.0, "detached-child", None)
        .await
        .unwrap();
    git_output(&wt, &["checkout", "--detach", "HEAD"])
        .await
        .unwrap();
    fs::write(wt.join("dirty.txt"), "unsaved\n").unwrap();
    let snapshot = manager.remove_worktree(&repo.0, &wt).await.unwrap();
    assert!(snapshot.is_some());
    assert!(!wt.exists());
}

#[tokio::test]
async fn remove_worktree_recovers_from_deleted_and_corrupted_worktree() {
    let temp = Repo::temp_dir();
    let repo = temp.0.join("repo");
    Repo::init(&repo).await;
    let manager = GitManager::new(temp.0.join("worktrees"));

    // Case 1: Worktree directory manually deleted externally before remove_worktree.
    let (wt_deleted, _branch1) = manager
        .create_worktree(&repo, "external-delete", Some("main"))
        .await
        .unwrap();
    fs::remove_dir_all(&wt_deleted).unwrap();
    assert!(
        manager
            .remove_worktree(&repo, &wt_deleted)
            .await
            .unwrap()
            .is_none()
    );
    let listed = String::from_utf8_lossy(
        &git_output(&repo, &["worktree", "list", "--porcelain"])
            .await
            .unwrap(),
    )
    .into_owned();
    assert!(!listed.contains(&wt_deleted.display().to_string()));

    // Case 2: Managed worktree has a corrupted `.git` file.
    let (wt_corrupt, _branch2) = manager
        .create_worktree(&repo, "corrupted-gitfile", Some("main"))
        .await
        .unwrap();
    fs::write(
        wt_corrupt.join(".git"),
        "gitdir: /nonexistent/corrupted/path\n",
    )
    .unwrap();
    assert!(
        manager
            .remove_worktree(&repo, &wt_corrupt)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!wt_corrupt.exists());
    let listed_after = String::from_utf8_lossy(
        &git_output(&repo, &["worktree", "list", "--porcelain"])
            .await
            .unwrap(),
    )
    .into_owned();
    assert!(!listed_after.contains(&wt_corrupt.display().to_string()));
}

#[cfg(unix)]
#[tokio::test]
async fn remove_worktree_refuses_parent_dir_and_symlink_escape_recovery() {
    use std::os::unix::fs::symlink;

    let temp = Repo::temp_dir();
    let repo = temp.0.join("repo");
    Repo::init(&repo).await;
    let worktrees_root = temp.0.join("worktrees");
    fs::create_dir_all(&worktrees_root).unwrap();
    let outside = temp.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "do not delete").unwrap();

    let manager = GitManager::new(worktrees_root.clone());

    let traversal = worktrees_root.join("..").join("outside");
    assert!(manager.remove_worktree(&repo, &traversal).await.is_err());
    assert!(outside.join("keep.txt").exists());

    let link_outside = worktrees_root.join("symlink-outside");
    symlink(&outside, &link_outside).unwrap();
    assert!(manager.remove_worktree(&repo, &link_outside).await.is_err());
    assert!(outside.join("keep.txt").exists());
    assert!(link_outside.symlink_metadata().is_ok());

    let sibling = worktrees_root.join("real-dir");
    fs::create_dir_all(&sibling).unwrap();
    fs::write(sibling.join("keep.txt"), "keep").unwrap();
    let link_inside = worktrees_root.join("symlink-inside");
    symlink(&sibling, &link_inside).unwrap();
    assert!(manager.remove_worktree(&repo, &link_inside).await.is_err());
    assert!(sibling.join("keep.txt").exists());
    assert!(link_inside.symlink_metadata().is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn discard_file_works_inside_symlinked_repo_and_blocks_escape() {
    use std::os::unix::fs::symlink;

    let temp = Repo::temp_dir();
    let real_repo = temp.0.join("real-repo");
    Repo::init(&real_repo).await;
    let link_repo = temp.0.join("link-repo");
    symlink(&real_repo, &link_repo).unwrap();

    fs::create_dir_all(link_repo.join("sub")).unwrap();
    fs::write(link_repo.join("sub/untracked.txt"), "temp\n").unwrap();
    assert!(ensure_inside_repo(&link_repo, &link_repo.join("sub/untracked.txt")).is_ok());
    GitManager::discard_file(&link_repo, "sub/untracked.txt")
        .await
        .unwrap();
    assert!(!real_repo.join("sub/untracked.txt").exists());

    let outside = temp.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "keep\n").unwrap();
    symlink(&outside, real_repo.join("escape")).unwrap();
    assert!(
        GitManager::discard_file(&link_repo, "escape/secret.txt")
            .await
            .is_err()
    );
    assert!(outside.join("secret.txt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn diff_trees_exhausted_budget_ignore_whitespace_keeps_non_whitespace_changes() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new().await;
    fs::write(repo.0.join("ws.txt"), "hello world\n").unwrap();
    fs::write(repo.0.join("rename_me.txt"), "same line\n".repeat(10)).unwrap();
    fs::write(repo.0.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
    fs::write(repo.0.join("mode.sh"), "#!/bin/sh\necho hi\n").unwrap();
    let tree_before = GitManager::snapshot_tree(&repo.0).await.unwrap().unwrap();

    fs::write(repo.0.join("ws.txt"), "hello   world\n").unwrap();
    fs::rename(repo.0.join("rename_me.txt"), repo.0.join("renamed.txt")).unwrap();
    fs::write(repo.0.join("bin.dat"), [0u8, 1, 2, 4]).unwrap();
    fs::write(repo.0.join("empty_added.txt"), "").unwrap();
    fs::set_permissions(repo.0.join("mode.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let tree_after = GitManager::snapshot_tree(&repo.0).await.unwrap().unwrap();

    let diff = GitManager::diff_trees_with_budget(&repo.0, &tree_before, &tree_after, true, 0)
        .await
        .unwrap();

    assert!(!diff.files.iter().any(|f| f.path == "ws.txt"));
    for expected in ["bin.dat", "renamed.txt", "empty_added.txt", "mode.sh"] {
        let file = diff
            .files
            .iter()
            .find(|f| f.path == expected)
            .unwrap_or_else(|| panic!("missing {expected} in diff"));
        assert_eq!(file.patch, BUDGET_TRUNCATED_MARKER);
    }
    let renamed = diff.files.iter().find(|f| f.path == "renamed.txt").unwrap();
    assert!(renamed.status.starts_with('R'));
    let added = diff
        .files
        .iter()
        .find(|f| f.path == "empty_added.txt")
        .unwrap();
    assert_eq!(added.status, "A");
}
