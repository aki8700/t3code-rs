use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
};

use t3_core::CoreError;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt},
    process::Command,
};

pub(crate) const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn resolve_cli_bin(configured: &Path) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH");
    let home = std::env::home_dir();
    resolve_cli_bin_in(configured, path_var.as_deref(), home.as_deref())
}

fn resolve_cli_bin_in(
    configured: &Path,
    path_var: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if configured.is_file() {
        return Some(configured.to_path_buf());
    }
    // Only search fallback locations for a bare binary name (not an explicit missing path).
    if configured.components().count() != 1 {
        return None;
    }
    let name = configured.file_name()?;
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Some(home) = home {
        let local = home.join(".local/bin").join(name);
        if local.is_file() {
            return Some(local);
        }
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

pub(crate) fn prepare_probe_cmd(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.envs([
        ("DO_NOT_TRACK", "1"),
        ("AGY_DISABLE_TELEMETRY", "1"),
        ("DISABLE_TELEMETRY", "1"),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("T3CODE_TELEMETRY_ENABLED", "false"),
        ("T3CODE_OTEL_SDK_DISABLED", "true"),
    ])
    .env_remove("T3_BEARER_TOKEN")
    .env_remove("T3_MCP_TOKEN")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    cmd
}

pub(crate) async fn read_capped_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> Result<usize, CoreError> {
    let read = AsyncReadExt::take(&mut *reader, (MAX_LINE_BYTES + 1) as u64)
        .read_until(b'\n', buf)
        .await
        .map_err(|e| CoreError::Provider(format!("probe stdout read failed: {e}")))?;
    if buf.len() > MAX_LINE_BYTES && buf.last() != Some(&b'\n') {
        loop {
            let chunk = reader
                .fill_buf()
                .await
                .map_err(|e| CoreError::Provider(format!("probe stdout skip failed: {e}")))?;
            if chunk.is_empty() {
                break;
            }
            if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                reader.consume(pos + 1);
                break;
            }
            let len = chunk.len();
            reader.consume(len);
        }
    }
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tokio::io::BufReader;

    #[test]
    fn resolve_cli_bin_in_finds_bare_binary_from_path() {
        let dir = std::env::temp_dir().join(format!("t3-cli-bin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("codex");
        std::fs::write(&fake, b"#!/bin/sh\n").unwrap();

        let resolved = resolve_cli_bin_in(Path::new("codex"), Some(dir.as_os_str()), None);
        assert_eq!(resolved, Some(fake));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_capped_line_skips_oversized_line_with_fixed_memory_and_reads_next() {
        let mut data = vec![b'x'; MAX_LINE_BYTES + 16_384];
        data.push(b'\n');
        data.extend_from_slice(b"{\"ok\":true}\n");

        let mut reader = BufReader::with_capacity(1024, Cursor::new(data));
        let mut buf = Vec::new();
        let first = read_capped_line(&mut reader, &mut buf).await.unwrap();
        assert_eq!(first, MAX_LINE_BYTES + 1);
        assert!(buf.len() > MAX_LINE_BYTES);

        buf.clear();
        let second = read_capped_line(&mut reader, &mut buf).await.unwrap();
        assert_eq!(second, b"{\"ok\":true}\n".len());
        assert_eq!(buf, b"{\"ok\":true}\n");
    }
}
