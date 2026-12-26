use super::*;

impl GitManager {
    pub async fn diff_summary(dir: &Path, ignore_whitespace: bool) -> CoreResult<DiffSummary> {
        static COALESCER: OnceLock<RepoCoalescer<DiffSummary>> = OnceLock::new();
        let mut key = dir.to_path_buf();
        if ignore_whitespace {
            key.push("\0ignore-whitespace");
        }
        COALESCER
            .get_or_init(RepoCoalescer::new)
            .run(&key, || {
                Self::diff_summary_with_budget(dir, ignore_whitespace, MAX_TOTAL_PATCH_BYTES)
            })
            .await
    }

    pub(super) async fn diff_summary_with_budget(
        dir: &Path,
        ignore_whitespace: bool,
        max_total_patch_bytes: usize,
    ) -> CoreResult<DiffSummary> {
        let root = git_output(dir, &["rev-parse", "--show-toplevel"]).await?;
        let root = git_path(root.strip_suffix(b"\n").unwrap_or(&root));
        let branch = Self::current_branch(&root).await?;
        let filters = disabled_filters(&root).await?;
        let mut status = git_with_filters(&root, &filters);
        status.args(["status", "--porcelain=v1", "-z", "--untracked-files=all"]);
        let status = checked_output(status, false).await?;
        let entries = status_entries(&status)?;
        let base = diff_base(&root, &entries).await?;
        let mut edits = match base.as_deref() {
            Some(base) => edited_files(&root, &filters, base, &entries, ignore_whitespace).await?,
            None => EditedFiles::default(),
        };

        let mut remaining_patch_bytes = max_total_patch_bytes;
        let mut files = Vec::with_capacity(entries.len());
        for entry in entries {
            let path = git_path(entry.path);
            let diff = FileDiff {
                root: &root,
                filters: &filters,
                path: &path,
                base: base.as_deref(),
                rename_from: entry.rename_from.map(git_path),
                untracked: entry.status == b"??",
                ignore_whitespace,
            };
            let lines = edits.lines.get(entry.path).copied();
            let (additions, deletions, patch) =
                if remaining_patch_bytes < PATCH_TRUNCATED_MARKER.len() {
                    let lines = match lines {
                        Some(lines) => lines,
                        None => {
                            let raw = diff.output("--numstat").await?;
                            (!raw.is_empty()).then(|| numstat(&raw)).transpose()?
                        }
                    };
                    if lines.is_none() && ignore_whitespace && !diff.untracked {
                        continue;
                    }
                    let (additions, deletions) = lines.unwrap_or_default();
                    (additions, deletions, BUDGET_TRUNCATED_MARKER.to_owned())
                } else {
                    let file_limit = PATCH_LIMIT.min(remaining_patch_bytes);
                    let (raw_patch, truncated) = match edits.patches.remove(entry.path) {
                        Some(mut patch) => {
                            let truncated = patch.len() > file_limit;
                            patch.truncate(file_limit);
                            (patch, truncated)
                        }
                        None => diff.bounded_output("--patch", file_limit).await?,
                    };
                    if raw_patch.is_empty() && ignore_whitespace && !diff.untracked {
                        continue;
                    }
                    let (additions, deletions) = match lines {
                        Some(lines) => lines.unwrap_or_default(),
                        None => numstat(&diff.output("--numstat").await?)?,
                    };
                    let patch = format_patch(&raw_patch, file_limit, truncated);
                    let consumed = if truncated { file_limit } else { patch.len() };
                    remaining_patch_bytes = remaining_patch_bytes.saturating_sub(consumed);
                    (additions, deletions, patch)
                };
            files.push(DiffFile {
                path: path.to_string_lossy().into_owned(),
                status: String::from_utf8_lossy(entry.status).into_owned(),
                additions,
                deletions,
                patch,
            });
        }

        let risk = Some(classify_diff_risk(&files));
        Ok(DiffSummary {
            workspace_path: dir.to_owned(),
            git_managed: true,
            branch,
            clean: files.is_empty(),
            total_additions: files.iter().map(|file| file.additions).sum(),
            total_deletions: files.iter().map(|file| file.deletions).sum(),
            files,
            risk,
        })
    }

    pub async fn branch_diff_summary(
        workspace: &Path,
        base_ref: &str,
        head_ref: &str,
        ignore_whitespace: bool,
    ) -> CoreResult<DiffSummary> {
        let workspace = &worktree_repo(workspace).await?;
        Self::branch_diff_summary_with_budget(
            workspace,
            base_ref,
            head_ref,
            ignore_whitespace,
            MAX_TOTAL_PATCH_BYTES,
        )
        .await
    }

    /// Read the paths changed by a worktree since it diverged from `base_ref`, plus its dirty files.
    /// All git commands here are read-only and disable external diff/text conversion drivers.
    pub async fn worktree_branch_status(
        worktree: &Path,
        base_ref: &str,
    ) -> CoreResult<BranchWorktreeStatus> {
        let base = resolve_commit(worktree, base_ref).await?;
        let head = resolve_commit(worktree, "HEAD").await?;
        let merge_base = git_output(worktree, &["merge-base", &base, &head]).await?;
        let merge_base = String::from_utf8_lossy(&merge_base).trim().to_owned();
        let committed = git_output(
            worktree,
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                &merge_base,
                &head,
                "--",
            ],
        )
        .await?;
        let dirty = git_output(
            worktree,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "--untracked-files=all",
            ],
        )
        .await?;
        let behind = git_output(
            worktree,
            &["rev-list", "--count", &format!("{head}..{base}")],
        )
        .await?;
        let behind = String::from_utf8_lossy(&behind)
            .trim()
            .parse()
            .map_err(git_error)?;
        let mut changed_files = nul_fields(&committed)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect::<Vec<_>>();
        changed_files.extend(
            status_entries(&dirty)?
                .into_iter()
                .map(|entry| String::from_utf8_lossy(entry.path).into_owned()),
        );
        changed_files.sort_unstable();
        changed_files.dedup();
        Ok(BranchWorktreeStatus {
            changed_files,
            behind,
        })
    }

    pub async fn diff_trees(
        workspace: &Path,
        from_tree: &str,
        to_tree: &str,
        ignore_whitespace: bool,
    ) -> CoreResult<DiffSummary> {
        let workspace = &worktree_repo(workspace).await?;
        Self::diff_trees_with_budget(
            workspace,
            from_tree,
            to_tree,
            ignore_whitespace,
            MAX_TOTAL_PATCH_BYTES,
        )
        .await
    }

    pub(super) async fn diff_trees_with_budget(
        workspace: &Path,
        from_tree: &str,
        to_tree: &str,
        ignore_whitespace: bool,
        max_total_patch_bytes: usize,
    ) -> CoreResult<DiffSummary> {
        let root = git_output(workspace, &["rev-parse", "--show-toplevel"]).await?;
        let root = git_path(root.strip_suffix(b"\n").unwrap_or(&root));
        let from_sha = resolve_tree(&root, from_tree).await?;
        let to_sha = resolve_tree(&root, to_tree).await?;
        let branch = Self::current_branch(&root).await?;
        Self::diff_spec_with_budget(
            workspace,
            &root,
            &[from_sha.as_str(), to_sha.as_str()],
            branch,
            ignore_whitespace,
            max_total_patch_bytes,
        )
        .await
    }

    pub(super) async fn branch_diff_summary_with_budget(
        workspace: &Path,
        base_ref: &str,
        head_ref: &str,
        ignore_whitespace: bool,
        max_total_patch_bytes: usize,
    ) -> CoreResult<DiffSummary> {
        let root = git_output(workspace, &["rev-parse", "--show-toplevel"]).await?;
        let root = git_path(root.strip_suffix(b"\n").unwrap_or(&root));
        let base_sha = resolve_commit(&root, base_ref).await?;
        let head_sha = resolve_commit(&root, head_ref).await?;
        let range = format!("{base_sha}...{head_sha}");
        Self::diff_spec_with_budget(
            workspace,
            &root,
            &[range.as_str()],
            Some(head_ref.to_owned()),
            ignore_whitespace,
            max_total_patch_bytes,
        )
        .await
    }

    async fn diff_spec_with_budget(
        workspace: &Path,
        root: &Path,
        diff_args: &[&str],
        branch: Option<String>,
        ignore_whitespace: bool,
        max_total_patch_bytes: usize,
    ) -> CoreResult<DiffSummary> {
        let filters = disabled_filters(root).await?;

        let mut name_status_cmd = git_with_filters(root, &filters);
        name_status_cmd.args([
            "--literal-pathspecs",
            "diff",
            "--name-status",
            "-z",
            "--find-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
        ]);
        if ignore_whitespace {
            name_status_cmd.arg("-w");
        }
        name_status_cmd.args(diff_args).arg("--");
        let name_status_raw = checked_output(name_status_cmd, false).await?;
        let entries = parse_name_status(&name_status_raw)?;

        let mut numstat_cmd = git_with_filters(root, &filters);
        numstat_cmd.args([
            "--literal-pathspecs",
            "diff",
            "--numstat",
            "-z",
            "--find-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
        ]);
        if ignore_whitespace {
            numstat_cmd.arg("-w");
        }
        numstat_cmd.args(diff_args).arg("--");
        let numstat_raw = checked_output(numstat_cmd, false).await?;
        let stats: HashMap<_, _> = numstat_entries(&numstat_raw)?.into_iter().collect();

        let mut remaining_patch_bytes = max_total_patch_bytes;
        let mut files = Vec::with_capacity(entries.len());
        for entry in entries {
            let (additions, deletions) = stats.get(&entry.path).copied().unwrap_or((0, 0));
            let path = git_path(&entry.path);
            let patch = if remaining_patch_bytes < PATCH_TRUNCATED_MARKER.len() {
                if ignore_whitespace && additions == 0 && deletions == 0 {
                    continue;
                }
                BUDGET_TRUNCATED_MARKER.to_owned()
            } else {
                let mut patch_cmd = git_with_filters(root, &filters);
                patch_cmd.args([
                    "--literal-pathspecs",
                    "diff",
                    "--patch",
                    "--find-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                ]);
                if ignore_whitespace {
                    patch_cmd.arg("-w");
                }
                patch_cmd.args(diff_args).arg("--").arg(&path);
                if let Some(source) = &entry.rename_from {
                    patch_cmd.arg(git_path(source));
                }
                let file_limit = PATCH_LIMIT.min(remaining_patch_bytes);
                let (raw_patch, truncated) =
                    checked_output_bounded(patch_cmd, false, file_limit).await?;
                if raw_patch.is_empty() && ignore_whitespace {
                    continue;
                }
                let patch = format_patch(&raw_patch, file_limit, truncated);
                let consumed = if truncated { file_limit } else { patch.len() };
                remaining_patch_bytes = remaining_patch_bytes.saturating_sub(consumed);
                patch
            };
            files.push(DiffFile {
                path: path.to_string_lossy().into_owned(),
                status: entry.status,
                additions,
                deletions,
                patch,
            });
        }

        let risk = Some(classify_diff_risk(&files));
        Ok(DiffSummary {
            workspace_path: workspace.to_owned(),
            git_managed: true,
            branch,
            clean: files.is_empty(),
            total_additions: files.iter().map(|file| file.additions).sum(),
            total_deletions: files.iter().map(|file| file.deletions).sum(),
            files,
            risk,
        })
    }
}

pub(super) struct StatusEntry<'a> {
    pub(super) status: &'a [u8],
    pub(super) path: &'a [u8],
    pub(super) rename_from: Option<&'a [u8]>,
}

async fn diff_base(root: &Path, entries: &[StatusEntry<'_>]) -> CoreResult<Option<String>> {
    let head = git(root)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .await
        .map_err(git_error)?;
    match head.status.code() {
        Some(0) => Ok(Some("HEAD".to_owned())),
        // An empty tree includes files staged before the first commit.
        Some(1)
            if entries
                .iter()
                .any(|entry| !matches!(entry.status[0], b' ' | b'?')) =>
        {
            let empty_tree = git_output(root, &["hash-object", "-t", "tree", "--stdin"]).await?;
            Ok(Some(String::from_utf8_lossy(&empty_tree).trim().to_owned()))
        }
        Some(1) => Ok(None),
        _ => Err(command_error(&head)),
    }
}

pub(super) fn status_entries(status: &[u8]) -> CoreResult<Vec<StatusEntry<'_>>> {
    let mut fields = nul_fields(status);
    let mut entries = Vec::new();
    while let Some(entry) = fields.next() {
        if entry.len() < 4 || entry[2] != b' ' {
            return Err(git_error("invalid Git porcelain status entry"));
        }
        let status = &entry[..2];
        let rename_from = if status.iter().any(|byte| matches!(byte, b'R' | b'C')) {
            let source = fields
                .next()
                .filter(|source| !source.is_empty())
                .ok_or_else(|| git_error("missing source path in Git porcelain status"))?;
            // A copied destination is new relative to the base tree; its source has its own diff.
            status.contains(&b'R').then_some(source)
        } else {
            None
        };
        entries.push(StatusEntry {
            status,
            path: &entry[3..],
            rename_from,
        });
    }
    Ok(entries)
}

struct FileDiff<'a> {
    root: &'a Path,
    filters: &'a [String],
    path: &'a Path,
    base: Option<&'a str>,
    rename_from: Option<PathBuf>,
    untracked: bool,
    ignore_whitespace: bool,
}

impl FileDiff<'_> {
    fn command(&self, format: &str) -> Command {
        let mut command = git_with_filters(self.root, self.filters);
        command.args([
            "--literal-pathspecs",
            "diff",
            format,
            "-z",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
        ]);
        if self.untracked {
            // Git counts text lines and represents binary files and symlinks itself.
            // Prefix relative paths so Git treats a file named "-" as a file.
            command
                .args(["--no-index", "--", "/dev/null"])
                .arg(Path::new(".").join(self.path));
        } else {
            if self.ignore_whitespace {
                command.arg("-w");
            }
            command.arg("--find-renames");
            if let Some(base) = self.base {
                command.arg(base);
            }
            command.arg("--").arg(self.path);
            if let Some(source) = &self.rename_from {
                command.arg(source);
            }
        }
        command
    }

    async fn output(&self, format: &str) -> CoreResult<Vec<u8>> {
        checked_output(self.command(format), self.untracked).await
    }

    async fn bounded_output(&self, format: &str, max_bytes: usize) -> CoreResult<(Vec<u8>, bool)> {
        checked_output_bounded(self.command(format), self.untracked, max_bytes).await
    }
}

/// Diffs of plain edits to tracked files, read together instead of two Git processes per file.
/// A file that is missing here is read on its own.
#[derive(Default)]
pub(super) struct EditedFiles {
    /// `None` means that Git reports no difference.
    pub(super) lines: HashMap<Vec<u8>, Option<LineCounts>>,
    /// At most one byte more than `PATCH_LIMIT`, so that truncation stays visible.
    pub(super) patches: HashMap<Vec<u8>, Vec<u8>>,
}

pub(super) async fn edited_files(
    root: &Path,
    filters: &[String],
    base: &str,
    entries: &[StatusEntry<'_>],
    ignore_whitespace: bool,
) -> CoreResult<EditedFiles> {
    // Any other change can pair up as a rename when it is compared together with its neighbours,
    // and a submodule (a directory) can print its log instead of a patch.
    let paths: Vec<&[u8]> = entries
        .iter()
        .filter(|entry| matches!(entry.status, b" M" | b"M " | b"MM"))
        .map(|entry| entry.path)
        .filter(|path| !root.join(git_path(path)).is_dir())
        .collect();
    let mut edits = EditedFiles::default();
    let mut patch_bytes = 0;
    for paths in paths.chunks(EDITED_FILES_PER_DIFF) {
        let mut command = git_with_filters(root, filters);
        command.args([
            "--literal-pathspecs",
            "diff",
            "--numstat",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
        ]);
        if patch_bytes < MAX_TOTAL_PATCH_BYTES {
            command.arg("--patch");
        }
        if ignore_whitespace {
            command.arg("-w");
        }
        command
            .arg(base)
            .arg("--")
            .args(paths.iter().map(|path| git_path(path)));
        let (output, truncated) =
            checked_output_bounded(command, false, EDITED_FILES_OUTPUT_LIMIT).await?;

        // An empty field ends the line counts; the patches follow in the same order.
        let end = output.windows(2).position(|pair| pair == b"\0\0");
        if end.is_none() && truncated {
            continue;
        }
        let (counts, patches) = output.split_at(end.map_or(output.len(), |end| end + 1));
        let counts = numstat_entries(counts)?;
        let sections = patch_sections(patches.strip_prefix(b"\0").unwrap_or(patches));
        edits
            .lines
            .extend(paths.iter().map(|path| (path.to_vec(), None)));
        edits.lines.extend(
            counts
                .iter()
                .map(|(path, lines)| (path.clone(), Some(*lines))),
        );
        if !truncated && sections.len() == counts.len() {
            edits
                .patches
                .extend(paths.iter().map(|path| (path.to_vec(), Vec::new())));
        } else if !truncated {
            continue;
        }
        let last = sections.len().saturating_sub(1);
        for (index, ((path, _), section)) in counts.iter().zip(sections).enumerate() {
            // A cut output cannot be counted, so each patch must name its file, and only a
            // file over the limit may be incomplete.
            let named = section
                .split(|byte| *byte == b'\n')
                .next()
                .is_some_and(|header| header.ends_with(path));
            if truncated && (!named || (index == last && section.len() <= PATCH_LIMIT)) {
                break;
            }
            let section = &section[..section.len().min(PATCH_LIMIT + 1)];
            patch_bytes += section.len();
            edits.patches.insert(path.clone(), section.to_vec());
        }
    }
    Ok(edits)
}

/// Every line inside a patch starts with a marker, so only a header starts with `diff --git `.
fn patch_sections(patches: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in patches.split_inclusive(|byte| *byte == b'\n') {
        if line.starts_with(b"diff --git ") {
            starts.push(offset);
        }
        offset += line.len();
    }
    let ends = starts.iter().skip(1).copied().chain([patches.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| &patches[start..end])
        .collect()
}

struct BranchDiffEntry {
    status: String,
    path: Vec<u8>,
    rename_from: Option<Vec<u8>>,
}

fn parse_name_status(bytes: &[u8]) -> CoreResult<Vec<BranchDiffEntry>> {
    let mut fields = nul_fields(bytes);
    let mut entries = Vec::new();
    while let Some(status_bytes) = fields.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status = String::from_utf8_lossy(status_bytes).into_owned();
        if matches!(status_bytes[0], b'R' | b'C') {
            let old_path = fields
                .next()
                .filter(|path| !path.is_empty())
                .ok_or_else(|| git_error("missing source path in Git diff name-status"))?;
            let new_path = fields
                .next()
                .filter(|path| !path.is_empty())
                .ok_or_else(|| git_error("missing destination path in Git diff name-status"))?;
            entries.push(BranchDiffEntry {
                status,
                path: new_path.to_vec(),
                rename_from: Some(old_path.to_vec()),
            });
        } else {
            let path = fields
                .next()
                .filter(|path| !path.is_empty())
                .ok_or_else(|| git_error("missing path in Git diff name-status"))?;
            entries.push(BranchDiffEntry {
                status,
                path: path.to_vec(),
                rename_from: None,
            });
        }
    }
    Ok(entries)
}

type LineCounts = (usize, usize);

fn numstat_entries(bytes: &[u8]) -> CoreResult<Vec<(Vec<u8>, LineCounts)>> {
    let mut fields = nul_fields(bytes);
    let mut stats = Vec::new();
    while let Some(entry) = fields.next() {
        if entry.is_empty() {
            continue;
        }
        let mut columns = entry.splitn(3, |byte| *byte == b'\t');
        let (Some(added), Some(deleted), Some(path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            return Err(git_error("invalid Git numstat entry"));
        };
        let additions = line_count(added)?;
        let deletions = line_count(deleted)?;
        let key = if path.is_empty() {
            let _old = fields
                .next()
                .ok_or_else(|| git_error("missing source path in Git numstat rename"))?;
            let new = fields
                .next()
                .ok_or_else(|| git_error("missing destination path in Git numstat rename"))?;
            new.to_vec()
        } else {
            path.to_vec()
        };
        stats.push((key, (additions, deletions)));
    }
    Ok(stats)
}

async fn resolve_commit(repo_root: &Path, rev: &str) -> CoreResult<String> {
    if rev.trim().is_empty() {
        return Err(git_error("git ref must not be empty"));
    }
    let commit = git_output(
        repo_root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .await?;
    Ok(String::from_utf8_lossy(&commit).trim().to_owned())
}

pub(super) async fn resolve_tree(repo_root: &Path, rev: &str) -> CoreResult<String> {
    if rev.trim().is_empty() {
        return Err(git_error("git tree ref must not be empty"));
    }
    let tree = git_output(
        repo_root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{tree}}"),
        ],
    )
    .await?;
    Ok(String::from_utf8_lossy(&tree).trim().to_owned())
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    let start = len.saturating_sub(3);
    for i in (start..len).rev() {
        let b = bytes[i];
        if (b & 0xC0) != 0x80 {
            let expected = if b < 0x80 {
                1
            } else if (b & 0xE0) == 0xC0 {
                2
            } else if (b & 0xF0) == 0xE0 {
                3
            } else if (b & 0xF8) == 0xF0 {
                4
            } else {
                return bytes;
            };
            return if len - i < expected {
                &bytes[..i]
            } else {
                bytes
            };
        }
    }
    bytes
}

fn format_patch(bytes: &[u8], limit: usize, truncated: bool) -> String {
    let clean = if truncated {
        trim_incomplete_utf8_tail(bytes)
    } else {
        bytes
    };
    let text = String::from_utf8_lossy(clean);
    if !truncated && text.len() <= limit {
        return text.into_owned();
    }
    if limit >= PATCH_TRUNCATED_MARKER.len() {
        let cap = (limit - PATCH_TRUNCATED_MARKER.len()).min(text.len());
        let keep = text.floor_char_boundary(cap);
        let mut out = String::with_capacity(keep + PATCH_TRUNCATED_MARKER.len());
        out.push_str(&text[..keep]);
        out.push_str(PATCH_TRUNCATED_MARKER);
        out
    } else {
        text[..text.floor_char_boundary(limit.min(text.len()))].to_owned()
    }
}

pub(super) fn numstat(bytes: &[u8]) -> CoreResult<(usize, usize)> {
    let mut fields = nul_fields(bytes);
    let mut additions = 0;
    let mut deletions = 0;
    while let Some(entry) = fields.next() {
        let mut columns = entry.splitn(3, |byte| *byte == b'\t');
        let (Some(added), Some(deleted), Some(path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            return Err(git_error("invalid Git numstat entry"));
        };
        additions += line_count(added)?;
        deletions += line_count(deleted)?;
        // With -z, a rename has an empty path column followed by two NUL-separated paths.
        if path.is_empty() && (fields.next().is_none() || fields.next().is_none()) {
            return Err(git_error("missing paths in Git numstat rename"));
        }
    }
    Ok((additions, deletions))
}

fn line_count(field: &[u8]) -> CoreResult<usize> {
    if field == b"-" {
        return Ok(0);
    }
    std::str::from_utf8(field)
        .map_err(git_error)?
        .parse()
        .map_err(git_error)
}
