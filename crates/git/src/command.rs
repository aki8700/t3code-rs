use super::*;

pub(super) fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "filter.lfs.smudge=",
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.clean=",
            "-c",
            "filter.lfs.required=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "protocol.file.allow=user",
        ])
        .kill_on_drop(true);
    command
}

pub(super) async fn disabled_filters(dir: &Path) -> CoreResult<Vec<String>> {
    let keys = git_output(dir, &["config", "--null", "--name-only", "--list"]).await?;
    let mut overrides = Vec::new();
    // Attributes can select any configured driver, including repository-specific drivers.
    for key in nul_fields(&keys) {
        if !key.starts_with(b"filter.") {
            continue;
        }
        let key = std::str::from_utf8(key).map_err(git_error)?;
        let Some((_, setting)) = key.rsplit_once('.') else {
            continue;
        };
        match setting {
            "clean" | "smudge" | "process" => overrides.push(format!("{key}=")),
            "required" => overrides.push(format!("{key}=false")),
            _ => {}
        }
    }
    overrides.sort_unstable();
    overrides.dedup();
    Ok(overrides)
}

pub(super) fn git_with_filters(dir: &Path, overrides: &[String]) -> Command {
    let mut command = git(dir);
    for key in overrides {
        command.args(["-c", key]);
    }
    command
}

pub(super) async fn git_output(dir: &Path, args: &[impl AsRef<OsStr>]) -> CoreResult<Vec<u8>> {
    let mut command = git(dir);
    command.args(args);
    checked_output(command, false).await
}

pub(super) async fn checked_output(
    mut command: Command,
    allow_differences: bool,
) -> CoreResult<Vec<u8>> {
    let output = command.output().await.map_err(git_error)?;
    if output.status.success()
        || (allow_differences && output.status.code() == Some(1) && output.stderr.is_empty())
    {
        Ok(output.stdout)
    } else {
        Err(command_error(&output))
    }
}

pub(super) async fn checked_output_bounded(
    mut command: Command,
    allow_differences: bool,
    max_bytes: usize,
) -> CoreResult<(Vec<u8>, bool)> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(git_error)?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| git_error("failed to capture git stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| git_error("failed to capture git stderr"))?;

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.take(64 * 1024).read_to_end(&mut buf).await;
        buf
    });

    let read_limit = max_bytes.saturating_add(1);
    let mut stdout_buf = Vec::with_capacity(read_limit.min(64 * 1024));
    stdout
        .take(read_limit as u64)
        .read_to_end(&mut stdout_buf)
        .await
        .map_err(git_error)?;

    let truncated = stdout_buf.len() > max_bytes;
    if truncated {
        stdout_buf.truncate(max_bytes);
        let _ = child.kill().await;
        let _ = child.wait().await;
        stderr_task.abort();
        return Ok((stdout_buf, true));
    }

    let status = child.wait().await.map_err(git_error)?;
    let stderr_buf = stderr_task.await.unwrap_or_default();
    if status.success() || (allow_differences && status.code() == Some(1) && stderr_buf.is_empty())
    {
        Ok((stdout_buf, false))
    } else {
        Err(command_error(&Output {
            status,
            stdout: stdout_buf,
            stderr: stderr_buf,
        }))
    }
}

pub(super) fn command_error(output: &Output) -> CoreError {
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.trim().is_empty() {
        git_error(output.status)
    } else {
        git_error(stderr.trim())
    }
}

pub(super) fn git_error(error: impl std::fmt::Display) -> CoreError {
    CoreError::Git(error.to_string())
}

pub(super) fn nul_fields(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split_inclusive(|byte| *byte == 0)
        .map(|field| field.strip_suffix(b"\0").unwrap_or(field))
}

#[cfg(unix)]
pub(super) fn git_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
pub(super) fn git_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).as_ref())
}
