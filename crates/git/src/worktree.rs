use super::*;

/// Commit the worktree's uncommitted state and pin it under `refs/t3/snapshots/`.
/// `None` when the path is gone, is not a Git worktree, or has nothing uncommitted.
pub(super) async fn snapshot_worktree(
    repo_root: &Path,
    worktree: &Path,
) -> CoreResult<Option<String>> {
    if !tokio::fs::try_exists(worktree).await.map_err(git_error)? {
        return Ok(None);
    }
    let Some(tree) = GitManager::snapshot_tree(worktree).await? else {
        return Ok(None);
    };
    let rev = |spec: &'static str| async move {
        let output = git(worktree)
            .args(["rev-parse", "--verify", "--quiet", spec])
            .output()
            .await
            .map_err(git_error)?;
        match output.status.code() {
            Some(0) => Ok(Some(
                String::from_utf8_lossy(&output.stdout).trim().to_owned(),
            )),
            Some(1) => Ok(None),
            _ => Err(command_error(&output)),
        }
    };
    if rev("HEAD^{tree}").await?.as_deref() == Some(tree.as_str()) {
        return Ok(None);
    }
    let head = rev("HEAD^{commit}").await?;
    let branch = GitManager::current_branch(worktree).await?;
    let name = branch.clone().unwrap_or_else(|| {
        worktree
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let refname = format!(
        "refs/t3/snapshots/{}-{}",
        ref_safe_name(&name),
        chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ")
    );
    let message = format!(
        "t3 snapshot of {}\n\nbranch: {}\nhead: {}\n",
        worktree.display(),
        branch.as_deref().unwrap_or("(detached)"),
        head.as_deref().unwrap_or("(none)"),
    );
    let mut commit = git(repo_root);
    for (key, value) in [("NAME", "t3 snapshot"), ("EMAIL", "snapshot@t3.invalid")] {
        commit.env(format!("GIT_AUTHOR_{key}"), value);
        commit.env(format!("GIT_COMMITTER_{key}"), value);
    }
    commit.args(["-c", "commit.gpgSign=false", "commit-tree", "-m", &message]);
    if let Some(head) = &head {
        commit.args(["-p", head]);
    }
    commit.arg(&tree);
    let sha = checked_output(commit, false).await?;
    let sha = String::from_utf8_lossy(&sha).trim().to_owned();
    // The empty old value makes update-ref refuse to overwrite an existing snapshot.
    git_output(repo_root, &["update-ref", &refname, &sha, ""]).await?;
    if let Err(error) = GitManager::prune_snapshots(repo_root).await {
        tracing::warn!(%error, "Failed to prune expired worktree snapshots");
    }
    Ok(Some(refname))
}

/// Up to 64 characters of `name` with everything outside `[A-Za-z0-9_-]` turned into `-`.
pub(super) fn ref_safe_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .take(64)
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => ch,
            _ => '-',
        })
        .collect();
    let stem = safe.trim_matches('-');
    if stem.is_empty() { "worktree" } else { stem }.to_owned()
}

/// Prefer the supplied repository (including a subdirectory or an explicit bare repo).
/// Only a workspace outside Git needs discovery, limited to its immediate checkouts.
pub(super) async fn worktree_repo(workspace: &Path) -> CoreResult<PathBuf> {
    if tokio::fs::try_exists(workspace.join(".git"))
        .await
        .map_err(git_error)?
    {
        return Ok(workspace.to_owned());
    }
    let probe = git(workspace)
        .env("LC_ALL", "C")
        .args(["rev-parse", "--git-dir"])
        .output()
        .await
        .map_err(git_error)?;
    if probe.status.success() {
        return Ok(workspace.to_owned());
    }
    // Preserve Git errors such as dubious ownership or a malformed gitfile.
    if !probe.stderr.starts_with(b"fatal: not a git repository (") {
        return Err(command_error(&probe));
    }

    let mut entries = tokio::fs::read_dir(workspace).await.map_err(git_error)?;
    let mut candidates = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(git_error)? {
        if !entry.file_type().await.map_err(git_error)?.is_dir() {
            continue;
        }
        let path = entry.path();
        if tokio::fs::try_exists(path.join(".git"))
            .await
            .map_err(git_error)?
            && GitManager::is_git_repo(&path).await
        {
            candidates.push(path);
        }
    }
    candidates.sort();
    match candidates.len() {
        0 => Err(git_error(format!(
            "no Git checkout in {} or its immediate children; select a repository as the project workspace",
            workspace.display()
        ))),
        1 => candidates
            .into_iter()
            .next()
            .ok_or_else(|| git_error("expected single Git checkout candidate")),
        _ => Err(git_error(format!(
            "multiple Git checkouts under {}; select one as the project workspace: {}",
            workspace.display(),
            candidates
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

pub(super) async fn copy_worktree_includes(repo_root: &Path, worktree: &Path) -> CoreResult<()> {
    let root = git_output(repo_root, &["rev-parse", "--show-toplevel"]).await?;
    let root = git_path(root.strip_suffix(b"\n").unwrap_or(&root));
    let patterns = match tokio::fs::read_to_string(root.join(".worktreeinclude")).await {
        Ok(patterns) => patterns,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(git_error(error)),
    };
    let lines = || patterns.trim_start_matches('\u{feff}').lines();
    let all = include_matcher(&root, lines())?;
    // Fallback for files that an unreached `**/` pattern shadows in the full matcher.
    let rooted = include_matcher(&root, lines().filter(|line| !line.starts_with("**/")))?;
    let list = [
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
    ];
    let ignored = git_output(&root, &list).await?;
    let root = tokio::fs::canonicalize(&root).await.map_err(git_error)?;
    let mut cache = HashMap::new();
    for relative in nul_fields(&ignored).map(git_path) {
        if !is_included(&root, &all, &relative, &mut cache).await?
            && !is_included(&root, &rooted, &relative, &mut cache).await?
        {
            continue;
        }
        if let Err(error) = copy_include(&root, worktree, &relative).await {
            tracing::warn!(%error, path = %relative.display(), "Failed to copy included file");
        }
    }
    Ok(())
}

fn include_matcher<'a>(root: &Path, lines: impl Iterator<Item = &'a str>) -> CoreResult<Gitignore> {
    let mut builder = GitignoreBuilder::new(root);
    for line in lines {
        // Like Git, skip a malformed pattern without discarding the rest.
        if let Err(error) = builder.add_line(None, line) {
            tracing::warn!(%error, "Invalid .worktreeinclude pattern");
        }
    }
    builder.build().map_err(git_error)
}

async fn is_included(
    root: &Path,
    matcher: &Gitignore,
    relative: &Path,
    cache: &mut HashMap<PathBuf, bool>,
) -> CoreResult<bool> {
    let mut paths: Vec<&Path> = relative.ancestors().collect();
    paths.pop(); // the empty root
    paths.reverse();
    // Top down, as in Git: a matched directory includes everything below it.
    for (depth, path) in paths.iter().enumerate() {
        let Match::Ignore(glob) = matcher.matched(path, depth + 1 < paths.len()) else {
            continue;
        };
        let Some(rest) = glob.original().strip_prefix("**/") else {
            return Ok(true);
        };
        // `**/` enters a wholly ignored directory above the match only if it names it.
        for dir in &paths[..depth] {
            if !cache.contains_key(*dir) {
                cache.insert(dir.to_path_buf(), is_ignored(root, dir).await?);
            }
            if cache[*dir] {
                let name = rest.split('/').next();
                return Ok(dir.iter().any(|part| part.to_str() == name));
            }
        }
        return Ok(true);
    }
    Ok(false)
}

async fn is_ignored(dir: &Path, relative: &Path) -> CoreResult<bool> {
    let mut command = git(dir);
    // The `./` prefix keeps a leading `:` from being read as pathspec magic.
    command
        .args(["check-ignore", "-q", "--"])
        .arg(Path::new(".").join(relative));
    let output = command.output().await.map_err(git_error)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(command_error(&output)),
    }
}

async fn copy_include(root: &Path, worktree: &Path, relative: &Path) -> CoreResult<()> {
    // Resolving symlinks first rejects anything that leads outside the repo or into `.git`.
    let source = tokio::fs::canonicalize(root.join(relative))
        .await
        .map_err(git_error)?;
    let in_git = |path: &Path| path.iter().any(|part| part.eq_ignore_ascii_case(".git"));
    let inside = source.strip_prefix(root);
    if !inside.is_ok_and(|inside| !in_git(inside)) || in_git(relative) || !source.is_file() {
        return Ok(());
    }
    // Never overwrite checked-out content or write through a checked-out symlink. A file the
    // worktree's revision does not ignore is skipped too, so it cannot be committed by accident.
    let target = worktree.join(relative);
    if target.symlink_metadata().is_ok()
        || relative
            .ancestors()
            .skip(1)
            .any(|dir| worktree.join(dir).is_symlink())
        || !is_ignored(worktree, relative).await?
    {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(git_error)?;
    }
    // `copy` also carries over the permission bits.
    tokio::fs::copy(source, target).await.map_err(git_error)?;
    Ok(())
}

pub(super) async fn validate_branch(repo_root: &Path, branch: &str) -> CoreResult<()> {
    if branch.is_empty() {
        return Err(git_error("branch name must not be empty"));
    }
    let mut command = git(repo_root);
    command.args(["check-ref-format", "--branch", branch]);
    checked_output(command, false).await?;
    Ok(())
}

impl GitManager {
    pub async fn prune_worktrees(&self, repo_root: &Path) -> CoreResult<()> {
        let repo_root = &worktree_repo(repo_root).await?;
        let mut command = git(repo_root);
        command.args(["worktree", "prune"]);
        checked_output(command, false).await?;
        Ok(())
    }

    /// Remove worktree snapshot refs whose timestamp in the ref name is over 14 days old.
    /// Refs without the timestamp format used by `snapshot_worktree` are left untouched.
    pub async fn prune_snapshots(repo_root: &Path) -> CoreResult<usize> {
        let output = git_output(
            repo_root,
            &["for-each-ref", "--format=%(refname)", "refs/t3/snapshots/"],
        )
        .await?;
        // The ref name stores milliseconds, so leave one millisecond of slack to avoid
        // expiring a snapshot just before its full retention interval has elapsed.
        let cutoff = chrono::Utc::now()
            - chrono::Duration::days(SNAPSHOT_RETENTION_DAYS)
            - chrono::Duration::milliseconds(1);
        let mut pruned = 0;
        for reference in String::from_utf8_lossy(&output).lines() {
            let Some(timestamp) = reference
                .rsplit_once('-')
                .and_then(|(_, timestamp)| timestamp.strip_suffix('Z'))
            else {
                continue;
            };
            let Ok(created_at) =
                chrono::NaiveDateTime::parse_from_str(timestamp, "%Y%m%dT%H%M%S%3f")
            else {
                continue;
            };
            if created_at.and_utc() < cutoff {
                git_output(repo_root, &["update-ref", "-d", reference]).await?;
                pruned += 1;
            }
        }
        Ok(pruned)
    }

    pub async fn create_worktree(
        &self,
        repo_root: &Path,
        branch_name: &str,
        base_ref: Option<&str>,
    ) -> CoreResult<(PathBuf, String)> {
        let repo_root = &worktree_repo(repo_root).await?;
        let root = std::path::absolute(&self.worktrees_root).map_err(git_error)?;
        let mut dir = tokio::fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        dir.mode(0o700);
        dir.create(&root).await.map_err(git_error)?;
        let stem = ref_safe_name(branch_name);
        let suffix = Uuid::new_v4().simple().to_string();
        let name = format!("{stem}-{}", &suffix[..12]);
        let branch = format!("t3rs/{name}");
        let path = root.join(name);
        let filters = disabled_filters(repo_root).await?;
        let mut command = git_with_filters(repo_root, &filters);
        command
            .args(["worktree", "add", "-b", &branch, "--"])
            .arg(&path);
        if let Some(base_ref) = base_ref {
            let commit = git_output(
                repo_root,
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{base_ref}^{{commit}}"),
                ],
            )
            .await?;
            command.arg(String::from_utf8_lossy(&commit).trim());
        }
        checked_output(command, false).await?;
        // The worktree is usable without the local files, so a copy failure is not fatal.
        if let Err(error) = copy_worktree_includes(repo_root, &path).await {
            tracing::warn!(%error, "Failed to apply .worktreeinclude");
        }
        tracing::debug!("Created Git worktree");
        Ok((path, branch))
    }

    /// Remove a worktree without losing its uncommitted work. Tracked edits and untracked,
    /// non-ignored files are first committed (on top of the worktree's HEAD, so the branch's
    /// commits stay reachable even if the branch is deleted later) and pinned in the main
    /// repository as `refs/t3/snapshots/<branch>-<UTC time>`; that ref is returned. A clean
    /// worktree gets no ref. When the snapshot cannot be written the worktree is kept and the
    /// error returned, because `--force` would otherwise destroy the changes.
    ///
    /// To restore: `git for-each-ref refs/t3/snapshots` lists them, `git show --stat <ref>`
    /// shows one, and `git worktree add -b <new-branch> <dir> <ref>^` followed by
    /// `git -C <dir> restore --source=<ref> --worktree -- .` brings the files back as
    /// uncommitted changes. `git update-ref -d <ref>` drops a snapshot.
    pub async fn remove_worktree(
        &self,
        repo_root: &Path,
        worktree_path: &Path,
    ) -> CoreResult<Option<String>> {
        let repo_root = &worktree_repo(repo_root).await?;
        let snapshot = snapshot_worktree(repo_root, worktree_path).await?;
        if let Some(snapshot) = &snapshot {
            tracing::info!(%snapshot, path = %worktree_path.display(), "Saved worktree changes before removal");
        }
        let mut command = git(repo_root);
        command
            .args(["worktree", "remove", "--force", "--"])
            .arg(worktree_path);
        if let Err(remove_err) = checked_output(command, false).await {
            let exists = tokio::fs::try_exists(worktree_path).await.unwrap_or(true);
            if !exists {
                self.prune_worktrees(repo_root).await?;
                tracing::warn!(
                    path = %worktree_path.display(),
                    "Pruned stale registration for already-removed worktree"
                );
                return Ok(snapshot);
            }
            let has_parent_dir = worktree_path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir));
            let not_symlink = tokio::fs::symlink_metadata(worktree_path)
                .await
                .is_ok_and(|metadata| !metadata.file_type().is_symlink());
            let managed = if has_parent_dir || !not_symlink {
                false
            } else {
                match (
                    tokio::fs::canonicalize(&self.worktrees_root).await,
                    tokio::fs::canonicalize(worktree_path).await,
                ) {
                    (Ok(root), Ok(target)) => target != root && target.starts_with(&root),
                    _ => false,
                }
            };
            if managed && !Self::is_git_repo(worktree_path).await {
                tokio::fs::remove_dir_all(worktree_path)
                    .await
                    .map_err(git_error)?;
                self.prune_worktrees(repo_root).await?;
                tracing::warn!(
                    path = %worktree_path.display(),
                    "Recovered corrupted managed worktree directory and pruned stale registration"
                );
                return Ok(snapshot);
            }
            return Err(remove_err);
        }
        tracing::debug!("Removed Git worktree");
        Ok(snapshot)
    }
}
