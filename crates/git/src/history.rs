use super::*;
use crate::diff::resolve_tree;

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RestorePreviewEntry {
    pub path: String,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct GitManager {
    pub(super) worktrees_root: PathBuf,
}

impl GitManager {
    pub fn new(worktrees_root: PathBuf) -> Self {
        Self { worktrees_root }
    }

    pub async fn is_git_repo(dir: &Path) -> bool {
        git_output(dir, &["rev-parse", "--is-inside-work-tree"])
            .await
            .is_ok_and(|output| output == b"true\n")
    }

    /// False only when `dir` is readable and neither it nor any parent has a `.git` entry.
    /// A missing or unreadable directory counts as managed so that Git reports the real error.
    pub async fn has_git_metadata(dir: &Path) -> bool {
        if !tokio::fs::metadata(dir)
            .await
            .is_ok_and(|metadata| metadata.is_dir())
        {
            return true;
        }
        for ancestor in dir.ancestors() {
            match tokio::fs::symlink_metadata(ancestor.join(".git")).await {
                Ok(_) => return true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return true,
            }
        }
        false
    }

    pub async fn current_branch(dir: &Path) -> CoreResult<Option<String>> {
        let dir = &worktree_repo(dir).await?;
        let output = git_output(dir, &["branch", "--show-current"]).await?;
        let name = output.strip_suffix(b"\n").unwrap_or(&output);
        Ok((!name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned()))
    }

    pub async fn list_branches(dir: &Path) -> CoreResult<Vec<String>> {
        let dir = &worktree_repo(dir).await?;
        let output = git_output(dir, &["branch", "--format=%(refname:short)"]).await?;
        Ok(String::from_utf8_lossy(&output)
            .lines()
            .map(str::to_owned)
            .collect())
    }

    /// Write the current worktree state (including non-ignored untracked files) to a tree.
    /// The temporary index keeps the repository's real index untouched.
    pub async fn snapshot_tree(dir: &Path) -> CoreResult<Option<String>> {
        if !Self::is_git_repo(dir).await {
            return Ok(None);
        }
        let root = repository_root(dir).await?;
        Self::snapshot_worktree(&root, &[]).await.map(Some)
    }

    async fn snapshot_worktree(root: &Path, include: &[&str]) -> CoreResult<String> {
        let filters = disabled_filters(root).await?;
        let index = std::env::temp_dir().join(format!("t3-git-index-{}", Uuid::new_v4()));
        let result = async {
            let head = git(root)
                .args(["rev-parse", "--verify", "--quiet", "HEAD"])
                .output()
                .await
                .map_err(git_error)?;
            let mut command = git(root);
            command.env("GIT_INDEX_FILE", &index);
            if head.status.success() {
                command.args(["read-tree", "HEAD"]);
            } else if head.status.code() == Some(1) {
                command.args(["read-tree", "--empty"]);
            } else {
                return Err(command_error(&head));
            }
            checked_output(command, false).await?;

            let mut add = git_with_filters(root, &filters);
            add.env("GIT_INDEX_FILE", &index)
                .args(["--literal-pathspecs", "add", "-A", "--", "."]);
            checked_output(add, false).await?;

            if !include.is_empty() {
                let mut add = git_with_filters(root, &filters);
                add.env("GIT_INDEX_FILE", &index)
                    .args(["--literal-pathspecs", "add", "-f", "--"])
                    .args(include);
                checked_output(add, false).await?;
            }

            let mut write = git(root);
            write.env("GIT_INDEX_FILE", &index).arg("write-tree");
            let tree = checked_output(write, false).await?;
            Ok(String::from_utf8_lossy(&tree).trim().to_owned())
        }
        .await;
        let _ = tokio::fs::remove_file(&index).await;
        let _ = tokio::fs::remove_file(index.with_extension("lock")).await;
        result
    }

    pub async fn restore_tree(dir: &Path, tree_sha: &str) -> CoreResult<()> {
        let root = repository_root(dir).await?;
        let tree = resolve_tree(&root, tree_sha).await?;
        let filters = disabled_filters(&root).await?;
        let index = std::env::temp_dir().join(format!("t3-git-index-{}", Uuid::new_v4()));
        let result = async {
            // Give clean an index containing the snapshot, so untracked files that belong
            // to the snapshot survive while files created afterwards are removed.
            let mut read = git(&root);
            read.env("GIT_INDEX_FILE", &index)
                .args(["read-tree", &tree]);
            checked_output(read, false).await?;
            let mut clean = git_with_filters(&root, &filters);
            clean.env("GIT_INDEX_FILE", &index).args(["clean", "-fd"]);
            checked_output(clean, false).await?;
            let mut restore = git_with_filters(&root, &filters);
            restore.args(["read-tree", "--reset", "-u", &tree]);
            checked_output(restore, false).await?;
            Ok(())
        }
        .await;
        let _ = tokio::fs::remove_file(&index).await;
        let _ = tokio::fs::remove_file(index.with_extension("lock")).await;
        result
    }

    pub async fn preview_restore_tree(
        repo_root: &Path,
        checkpoint_tree: &str,
        paths: Option<&[String]>,
    ) -> CoreResult<Vec<RestorePreviewEntry>> {
        preview_restore_tree(repo_root, checkpoint_tree, paths).await
    }

    pub async fn restore_tree_paths(
        repo_root: &Path,
        checkpoint_tree: &str,
        paths: &[String],
    ) -> CoreResult<Vec<RestorePreviewEntry>> {
        restore_tree_paths(repo_root, checkpoint_tree, paths).await
    }

    pub async fn stage_file(dir: &Path, rel_path: &str) -> CoreResult<()> {
        validate_relative_path(rel_path)?;
        let mut command = git(dir);
        command.args(["--literal-pathspecs", "add", "-A", "--", rel_path]);
        checked_output(command, false).await?;
        Ok(())
    }

    pub async fn discard_file(dir: &Path, rel_path: &str) -> CoreResult<()> {
        validate_relative_path(rel_path)?;
        let root_output = git_output(dir, &["rev-parse", "--show-toplevel"]).await?;
        let root = git_path(root_output.strip_suffix(b"\n").unwrap_or(&root_output));
        let in_head = git(&root)
            .args([
                "--literal-pathspecs",
                "ls-tree",
                "-r",
                "-z",
                "--name-only",
                "HEAD",
                "--",
                rel_path,
            ])
            .output()
            .await
            .map_err(git_error)?;
        let tracked = in_head.status.success()
            && nul_fields(&in_head.stdout).any(|path| path == rel_path.as_bytes());
        if tracked {
            let mut command = git(&root);
            command.args(["--literal-pathspecs", "checkout", "HEAD", "--", rel_path]);
            checked_output(command, false).await?;
        } else {
            let path = root.join(rel_path);
            ensure_inside_repo(&root, &path)?;
            match tokio::fs::symlink_metadata(&path).await {
                Ok(metadata) if metadata.is_dir() => {
                    tokio::fs::remove_dir_all(path).await.map_err(git_error)?;
                }
                Ok(_) => tokio::fs::remove_file(path).await.map_err(git_error)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(git_error(error)),
            }
        }
        Ok(())
    }

    pub async fn commit(dir: &Path, message: &str) -> CoreResult<String> {
        if message.trim().is_empty() {
            return Err(git_error("commit message must not be empty"));
        }
        let staged = git(dir)
            .args(["diff", "--cached", "--quiet", "--exit-code"])
            .output()
            .await
            .map_err(git_error)?;
        if staged.status.success() {
            let mut add = git(dir);
            add.args(["--literal-pathspecs", "add", "-A", "--", "."]);
            checked_output(add, false).await?;
        } else if staged.status.code() != Some(1) {
            return Err(command_error(&staged));
        }
        let mut command = git(dir);
        command.args(["commit", "-m", message]);
        checked_output(command, false).await?;
        let sha = git_output(dir, &["rev-parse", "HEAD"]).await?;
        Ok(String::from_utf8_lossy(&sha).trim().to_owned())
    }

    pub async fn has_merge_in_progress(workspace: &Path) -> CoreResult<bool> {
        let workspace = &worktree_repo(workspace).await?;
        let output = git(workspace)
            .args(["rev-parse", "--verify", "-q", "MERGE_HEAD"])
            .output()
            .await
            .map_err(git_error)?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(command_error(&output)),
        }
    }

    pub async fn has_uncommitted_changes(workspace: &Path) -> CoreResult<bool> {
        let filters = disabled_filters(workspace).await?;
        let mut command = git_with_filters(workspace, &filters);
        command.args(["status", "--porcelain"]);
        let output = checked_output(command, false).await?;
        Ok(!output.trim_ascii().is_empty())
    }

    pub async fn merge_branch(repo_root: &Path, branch: &str) -> CoreResult<String> {
        let repo_root = &worktree_repo(repo_root).await?;
        validate_branch(repo_root, branch).await?;
        if Self::has_merge_in_progress(repo_root).await? {
            return Err(git_error("a merge is already in progress"));
        }
        let mut command = git(repo_root);
        command.args(["merge", "--no-edit", "--", branch]);
        if let Err(error) = checked_output(command, false).await {
            if Self::has_merge_in_progress(repo_root)
                .await
                .unwrap_or(false)
            {
                let mut abort = git(repo_root);
                abort.args(["merge", "--abort"]);
                let _ = checked_output(abort, false).await;
            }
            return Err(error);
        }
        let sha = git_output(repo_root, &["rev-parse", "HEAD"]).await?;
        Ok(String::from_utf8_lossy(&sha).trim().to_owned())
    }

    pub async fn merge_branch_checked(
        repo_root: &Path,
        branch: &str,
        commit_message: Option<&str>,
    ) -> CoreResult<MergeOutcome> {
        let repo_root = &worktree_repo(repo_root).await?;
        validate_branch(repo_root, branch).await?;
        if Self::has_merge_in_progress(repo_root).await? {
            return Err(git_error("a merge is already in progress"));
        }
        let mut command = git(repo_root);
        command.args(["merge", "--no-edit"]);
        if let Some(message) = commit_message
            .map(str::trim)
            .filter(|message| !message.is_empty())
        {
            command.args(["--no-ff", "-m", message]);
        }
        command.args(["--", branch]);
        let output = command.output().await.map_err(git_error)?;
        if output.status.success() {
            let sha = git_output(repo_root, &["rev-parse", "HEAD"]).await?;
            let sha = String::from_utf8_lossy(&sha).trim().to_owned();
            let summary = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            return Ok(MergeOutcome::Merged { sha, summary });
        }
        if Self::has_merge_in_progress(repo_root)
            .await
            .unwrap_or(false)
        {
            let conflicts =
                git_output(repo_root, &["diff", "--name-only", "--diff-filter=U", "-z"])
                    .await
                    .unwrap_or_default();
            let conflict_files = nul_fields(&conflicts)
                .filter(|field| !field.is_empty())
                .map(|field| String::from_utf8_lossy(field).into_owned())
                .collect::<Vec<_>>();
            let mut abort = git(repo_root);
            abort.args(["merge", "--abort"]);
            let _ = checked_output(abort, false).await;
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let message = match (stdout.is_empty(), stderr.is_empty()) {
                (false, false) => format!("{stdout}\n{stderr}"),
                (false, true) => stdout,
                (true, false) => stderr,
                (true, true) => "merge conflict".to_owned(),
            };
            return Ok(MergeOutcome::Conflict {
                conflict_files,
                message,
            });
        }
        Err(command_error(&output))
    }

    pub async fn delete_branch(repo_root: &Path, branch: &str) -> CoreResult<()> {
        let repo_root = &worktree_repo(repo_root).await?;
        validate_branch(repo_root, branch).await?;
        let mut command = git(repo_root);
        command.args(["branch", "-D", "--", branch]);
        checked_output(command, false).await?;
        Ok(())
    }
}

async fn repository_root(dir: &Path) -> CoreResult<PathBuf> {
    let root = git_output(dir, &["rev-parse", "--show-toplevel"]).await?;
    Ok(git_path(root.strip_suffix(b"\n").unwrap_or(&root)))
}

/// Report file changes from the current worktree to the checkpoint.
pub async fn preview_restore_tree(
    repo_root: &Path,
    checkpoint_tree: &str,
    paths: Option<&[String]>,
) -> CoreResult<Vec<RestorePreviewEntry>> {
    Ok(restore_plan(repo_root, checkpoint_tree, paths)
        .await?
        .entries)
}

/// Restore only the listed files and preserve staged changes.
pub async fn restore_tree_paths(
    repo_root: &Path,
    checkpoint_tree: &str,
    paths: &[String],
) -> CoreResult<Vec<RestorePreviewEntry>> {
    let plan = restore_plan(repo_root, checkpoint_tree, Some(paths)).await?;
    if plan.entries.is_empty() {
        return Ok(plan.entries);
    }

    let filters = disabled_filters(&plan.root).await?;
    let index = std::env::temp_dir().join(format!("t3-git-index-{}", Uuid::new_v4()));
    let result = async {
        let mut read = git(&plan.root);
        read.env("GIT_INDEX_FILE", &index)
            .args(["read-tree", &plan.current]);
        checked_output(read, false).await?;
        let mut restore = git_with_filters(&plan.root, &filters);
        restore
            .env("GIT_INDEX_FILE", &index)
            .args([
                "--literal-pathspecs",
                "restore",
                "--worktree",
                "--ignore-skip-worktree-bits",
            ])
            .arg(format!("--source={}", plan.checkpoint))
            .arg("--")
            .args(plan.entries.iter().map(|entry| &entry.path));
        checked_output(restore, false).await
    }
    .await;
    let _ = tokio::fs::remove_file(&index).await;
    let _ = tokio::fs::remove_file(index.with_extension("lock")).await;
    result?;
    Ok(plan.entries)
}

struct RestorePlan {
    root: PathBuf,
    current: String,
    checkpoint: String,
    entries: Vec<RestorePreviewEntry>,
}

async fn restore_plan(
    dir: &Path,
    checkpoint_tree: &str,
    paths: Option<&[String]>,
) -> CoreResult<RestorePlan> {
    let root = repository_root(dir).await?;
    let checkpoint = resolve_tree(&root, checkpoint_tree).await?;
    let mut selected = std::collections::BTreeSet::new();
    let mut include = Vec::new();
    for path in paths.into_iter().flatten() {
        validate_relative_path(path)?;
        if path.split('/').any(|part| part.is_empty() || part == ".") {
            return Err(git_error(
                "restore paths must use canonical relative spelling",
            ));
        }
        if selected.insert(path.as_str()) && validate_restore_target(&root, Path::new(path)).await?
        {
            include.push(path.as_str());
        }
    }

    let current = GitManager::snapshot_worktree(&root, &include).await?;
    let mut command = git(&root);
    command.args([
        "--literal-pathspecs",
        "diff-tree",
        "-r",
        "--name-status",
        "--no-renames",
        "-z",
        &current,
        &checkpoint,
        "--",
    ]);
    command.args(&selected);
    let output = checked_output(command, false).await?;
    let mut fields = nul_fields(&output);
    let mut entries = Vec::new();
    while let Some(status) = fields.next() {
        let path = fields
            .next()
            .ok_or_else(|| git_error("incomplete restore diff entry"))?;
        let path = std::str::from_utf8(path).map_err(git_error)?;
        if paths.is_some() && !selected.contains(path) {
            if Path::new(path).ancestors().skip(1).any(|parent| {
                parent
                    .to_str()
                    .is_some_and(|parent| selected.contains(parent))
            }) {
                return Err(git_error(
                    "restore target names a directory in the checkpoint or worktree",
                ));
            }
            continue;
        }
        let status = match status {
            b"A" => "added",
            b"D" => "deleted",
            b"M" | b"T" => "modified",
            _ => return Err(git_error("unexpected restore diff status")),
        };
        entries.push(RestorePreviewEntry {
            path: path.to_owned(),
            status: status.to_owned(),
        });
    }

    Ok(RestorePlan {
        root,
        current,
        checkpoint,
        entries,
    })
}

async fn validate_restore_target(root: &Path, path: &Path) -> CoreResult<bool> {
    let mut current = root.to_owned();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        current.push(component.as_os_str());
        let metadata = match tokio::fs::symlink_metadata(&current).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(git_error(error)),
        };
        if components.peek().is_none() {
            if metadata.is_file() || metadata.is_symlink() {
                return Ok(true);
            }
            return Err(git_error("restore target must be a file"));
        }
        if !metadata.is_dir() {
            return Err(git_error("restore target parent must be a directory"));
        }
    }
    Ok(false)
}
