use super::ToolId;
use crate::decode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use t3_core::{CoreError, CoreResult};
use t3_maki::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_DEPTH, DEFAULT_MAX_HITS, DEFAULT_MAX_LINES, EditError,
    EditMatchStage, EditRequest, WorkspaceGuard, apply_edit_to_file, code_diff,
    code_diff_in_worktree, code_diff_scoped, code_grep, code_index, code_slice,
};

#[derive(Deserialize)]
struct IndexArgs {
    path: PathBuf,
    max_depth: Option<usize>,
    max_lines: Option<usize>,
}

#[derive(Deserialize)]
struct SliceArgs {
    path: PathBuf,
    symbol: Option<String>,
    start: Option<usize>,
    end: Option<usize>,
    max_bytes: Option<usize>,
}

#[derive(Deserialize)]
struct GrepArgs {
    pattern: String,
    path: PathBuf,
    glob: Option<String>,
    max_hits: Option<usize>,
    max_bytes: Option<usize>,
}

#[derive(Deserialize)]
struct DiffArgs {
    cwd: PathBuf,
    rev: Option<String>,
    path: Option<String>,
    max_bytes: Option<usize>,
}

#[derive(Deserialize)]
struct EditArgs {
    path: PathBuf,
    search: String,
    replace: String,
    expected_blake3: Option<String>,
    #[serde(default)]
    allow_multiple: bool,
}

pub(crate) async fn edit(args: Value, workspace: PathBuf) -> CoreResult<Value> {
    let args: EditArgs = decode(args)?;
    tokio::task::spawn_blocking(move || {
        let guard = WorkspaceGuard::new(workspace).map_err(CoreError::InvalidArgument)?;
        let applied = apply_edit_to_file(
            &guard,
            args.path,
            &EditRequest {
                search: args.search,
                replace: args.replace,
                expected_blake3: args.expected_blake3,
                allow_multiple: args.allow_multiple,
            },
        )
        .map_err(edit_error)?;
        let stage = match applied.stage {
            EditMatchStage::Exact => "exact",
            EditMatchStage::NormalizedWhitespaceAndQuotes => "normalized_whitespace_and_quotes",
            EditMatchStage::IndentShifted => "indent_shifted",
        };
        Ok(json!({
            "stage": stage,
            "new_blake3": applied.new_blake3,
            "replaced_count": applied.replaced_count,
            "start_line": applied.start_line,
            "end_line": applied.end_line,
        }))
    })
    .await
    .map_err(|error| CoreError::Internal(error.to_string()))?
}

fn edit_error(error: EditError) -> CoreError {
    match error {
        EditError::StaleFile { expected, actual } => CoreError::Conflict(format!(
            "stale file: expected BLAKE3 {expected}, found {actual}"
        )),
        EditError::EmptySearch => CoreError::InvalidArgument("search must not be empty".into()),
        EditError::AmbiguousMatch { count } => CoreError::InvalidArgument(format!(
            "search matched {count} locations; use a more specific search or set allow_multiple"
        )),
        EditError::NotFound { closest: None } => CoreError::NotFound("search text".into()),
        EditError::NotFound {
            closest: Some(closest),
        } => CoreError::NotFound(format!(
            "search text; closest match at lines {}–{} (similarity {:.2}): {:?}",
            closest.start_line, closest.end_line, closest.similarity, closest.snippet
        )),
        EditError::PathOutsideWorkspace(message) => CoreError::InvalidArgument(message),
        EditError::Io(message) => CoreError::Internal(message),
    }
}

/// Argument struct fields per code tool, compared against the tool schemas.
#[cfg(test)]
pub(crate) fn argument_fields() -> [(&'static str, Vec<&'static str>); 5] {
    use crate::tests::fields;
    [
        (
            "code_index",
            fields!(IndexArgs {
                path,
                max_depth,
                max_lines
            }),
        ),
        (
            "code_slice",
            fields!(SliceArgs {
                path,
                symbol,
                start,
                end,
                max_bytes
            }),
        ),
        (
            "code_grep",
            fields!(GrepArgs {
                pattern,
                path,
                glob,
                max_hits,
                max_bytes
            }),
        ),
        (
            "code_edit",
            fields!(EditArgs {
                path,
                search,
                replace,
                expected_blake3,
                allow_multiple
            }),
        ),
        (
            "code_diff",
            fields!(DiffArgs {
                cwd,
                rev,
                path,
                max_bytes
            }),
        ),
    ]
}

pub(crate) async fn call(
    id: ToolId,
    args: Value,
    workspace: Option<PathBuf>,
    project: Option<PathBuf>,
) -> CoreResult<Value> {
    tokio::task::spawn_blocking(move || execute(id, args, workspace.as_deref(), project.as_deref()))
        .await
        .map_err(|error| CoreError::Internal(error.to_string()))?
}

fn execute(
    id: ToolId,
    args: Value,
    workspace: Option<&Path>,
    project: Option<&Path>,
) -> CoreResult<Value> {
    let workspace = workspace
        .map(Path::canonicalize)
        .transpose()
        .map_err(|error| {
            CoreError::InvalidArgument(format!("cannot resolve caller workspace: {error}"))
        })?;
    let result = match id {
        ToolId::CodeIndex => {
            let args: IndexArgs = decode(args)?;
            let path = scoped_path(args.path, workspace.as_deref())?;
            code_index(
                &path,
                args.max_depth.unwrap_or(DEFAULT_MAX_DEPTH),
                args.max_lines.unwrap_or(DEFAULT_MAX_LINES),
            )
        }
        ToolId::CodeSlice => {
            let args: SliceArgs = decode(args)?;
            let path = scoped_path(args.path, workspace.as_deref())?;
            code_slice(
                &path,
                args.symbol.as_deref(),
                args.start,
                args.end,
                args.max_bytes.unwrap_or(DEFAULT_MAX_BYTES),
            )
        }
        ToolId::CodeGrep => {
            let args: GrepArgs = decode(args)?;
            let path = scoped_path(args.path, workspace.as_deref())?;
            code_grep(
                &args.pattern,
                &path,
                args.glob.as_deref(),
                args.max_hits.unwrap_or(DEFAULT_MAX_HITS),
                args.max_bytes.unwrap_or(DEFAULT_MAX_BYTES),
            )
        }
        ToolId::CodeDiff => {
            let args: DiffArgs = decode(args)?;
            let cwd = scoped_path(args.cwd, workspace.as_deref())?;
            let rev = args.rev.as_deref();
            let path = args.path.as_deref();
            let max_bytes = args.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);
            match (workspace, project) {
                (Some(root), Some(project)) => {
                    code_diff_in_worktree(&cwd, rev, path, max_bytes, &root, project)
                }
                (Some(root), None) => code_diff_scoped(&cwd, rev, path, max_bytes, &root),
                (None, _) => code_diff(&cwd, rev, path, max_bytes),
            }
        }
        _ => return Err(CoreError::InvalidArgument("not a code tool".into())),
    };
    result.map_err(CoreError::InvalidArgument)
}

fn scoped_path(path: PathBuf, workspace: Option<&Path>) -> CoreResult<PathBuf> {
    let Some(workspace) = workspace else {
        return Ok(path);
    };
    let path = workspace.join(path).canonicalize().map_err(|error| {
        CoreError::InvalidArgument(format!("cannot resolve workspace path: {error}"))
    })?;
    if !path.starts_with(workspace) {
        return Err(CoreError::InvalidArgument(
            "path is outside the caller's workspace".into(),
        ));
    }
    Ok(path)
}
