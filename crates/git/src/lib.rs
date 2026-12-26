//! Git repository, worktree, and diff operations for t3code-rs.

pub mod coalesce;
pub use coalesce::RepoCoalescer;

use std::{
    collections::HashMap,
    ffi::OsStr,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::OnceLock,
};

use ignore::{
    Match,
    gitignore::{Gitignore, GitignoreBuilder},
};
use t3_core::{CoreError, CoreResult, DiffFile, DiffSummary, classify_diff_risk};
use tokio::{io::AsyncReadExt, process::Command};
use uuid::Uuid;

const PATCH_LIMIT: usize = 200 * 1024;
const MAX_TOTAL_PATCH_BYTES: usize = 2 * 1024 * 1024;
/// Keeps the arguments of one `git diff` far below the system limit.
const EDITED_FILES_PER_DIFF: usize = 200;
/// Enough for the total patch budget even when files are cut at `PATCH_LIMIT`.
const EDITED_FILES_OUTPUT_LIMIT: usize = 2 * MAX_TOTAL_PATCH_BYTES;
const PATCH_TRUNCATED_MARKER: &str = "\n... [truncated]";
const BUDGET_TRUNCATED_MARKER: &str = "[truncated: total diff patch budget exceeded]";
const SNAPSHOT_RETENTION_DAYS: i64 = 14;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged {
        sha: String,
        summary: String,
    },
    Conflict {
        conflict_files: Vec<String>,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchWorktreeStatus {
    pub changed_files: Vec<String>,
    pub behind: usize,
}

mod command;
mod diff;
mod history;
mod worktree;

use command::{
    checked_output, checked_output_bounded, command_error, disabled_filters, git, git_error,
    git_output, git_path, git_with_filters, nul_fields,
};
#[cfg(test)]
use diff::{numstat, status_entries};
pub use history::{GitManager, RestorePreviewEntry, preview_restore_tree, restore_tree_paths};
use worktree::{validate_branch, worktree_repo};

fn validate_relative_path(path: &str) -> CoreResult<()> {
    let path = Path::new(path);
    let mut has_normal = false;
    let invalid = path.as_os_str().is_empty()
        || path.is_absolute()
        || path.components().any(|component| match component {
            std::path::Component::Normal(seg) => {
                has_normal = true;
                seg.to_str().is_some_and(|s| s.eq_ignore_ascii_case(".git"))
            }
            _ => true,
        })
        || !has_normal;
    if invalid {
        return Err(git_error(
            "path must be a non-empty repository-relative path without '.', '..', or '.git'",
        ));
    }
    Ok(())
}

fn ensure_inside_repo(root: &Path, path: &Path) -> CoreResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| git_error("invalid repository-relative path"))?;
    if let Ok(parent) = parent.canonicalize()
        && !parent.starts_with(root)
    {
        return Err(git_error("path resolves outside repository"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "tests/primitives.rs"]
mod primitive_tests;
