use super::*;
use crate::{
    args::{Cli, Command, DEFAULT_URL},
    export::*,
};
use clap::Parser;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};
use t3_core::DiffSummary;
use uuid::Uuid;

#[test]
fn serve_task_board_helper_option_is_applied_to_server_config() {
    let cli = Cli::try_parse_from([
        "t3d",
        "serve",
        "--task-board-helper",
        "/tmp/task-board-helper",
    ])
    .unwrap();
    let Command::Serve(args) = cli.command else {
        panic!("expected Serve command");
    };

    let config = args.into_config().unwrap();
    assert_eq!(
        config.task_board_helper.as_deref(),
        Some(Path::new("/tmp/task-board-helper"))
    );
}

#[test]
fn parse_threads_defaults_and_flags() {
    let cli = Cli::try_parse_from(["t3d", "threads"]).unwrap();
    match cli.command {
        Command::Threads {
            url,
            token,
            archived,
            limit,
            json,
        } => {
            assert_eq!(url, "http://127.0.0.1:3774");
            assert_eq!(token, None);
            assert!(!archived);
            assert_eq!(limit, 30);
            assert!(!json);
        }
        _ => panic!("expected Threads command"),
    }

    let cli = Cli::try_parse_from([
        "t3d",
        "threads",
        "--url",
        "http://localhost:4000",
        "--token",
        "secret-tok",
        "--archived",
        "--limit",
        "12",
        "--json",
    ])
    .unwrap();
    match cli.command {
        Command::Threads {
            url,
            token,
            archived,
            limit,
            json,
        } => {
            assert_eq!(url, "http://localhost:4000");
            assert_eq!(token.as_deref(), Some("secret-tok"));
            assert!(archived);
            assert_eq!(limit, 12);
            assert!(json);
        }
        _ => panic!("expected Threads command"),
    }
}

#[test]
fn parse_send_command() {
    let id = Uuid::new_v4();
    let id_str = id.to_string();
    let cli = Cli::try_parse_from(["t3d", "send", &id_str, "hello world"]).unwrap();
    match cli.command {
        Command::Send {
            thread_id,
            prompt,
            url,
            token,
            behavior,
            json,
        } => {
            assert_eq!(thread_id, id);
            assert_eq!(prompt, "hello world");
            assert_eq!(url, "http://127.0.0.1:3774");
            assert_eq!(token, None);
            assert_eq!(behavior, None);
            assert!(!json);
        }
        _ => panic!("expected Send command"),
    }

    let cli = Cli::try_parse_from([
        "t3d",
        "send",
        &id_str,
        "follow up",
        "--behavior",
        "queue",
        "--token",
        "tok",
        "--json",
    ])
    .unwrap();
    match cli.command {
        Command::Send {
            behavior,
            token,
            json,
            ..
        } => {
            assert_eq!(behavior.as_deref(), Some("queue"));
            assert_eq!(token.as_deref(), Some("tok"));
            assert!(json);
        }
        _ => panic!("expected Send command"),
    }
}

#[test]
fn parse_interrupt_and_limits_commands() {
    let id = Uuid::new_v4();
    let id_str = id.to_string();
    let cli = Cli::try_parse_from([
        "t3d",
        "interrupt",
        &id_str,
        "--url",
        "http://127.0.0.1:3888",
        "--token",
        "tok",
    ])
    .unwrap();
    match cli.command {
        Command::Interrupt {
            thread_id,
            url,
            token,
        } => {
            assert_eq!(thread_id, id);
            assert_eq!(url, "http://127.0.0.1:3888");
            assert_eq!(token.as_deref(), Some("tok"));
        }
        _ => panic!("expected Interrupt command"),
    }

    let cli = Cli::try_parse_from(["t3d", "limits", "--refresh", "--json"]).unwrap();
    match cli.command {
        Command::Limits {
            url,
            token,
            refresh,
            json,
        } => {
            assert_eq!(url, "http://127.0.0.1:3774");
            assert_eq!(token, None);
            assert!(refresh);
            assert!(json);
        }
        _ => panic!("expected Limits command"),
    }
}

#[test]
fn format_tables_handles_empty_and_populated_payloads() {
    assert_eq!(format_threads_table(&json!([])), "No threads.\n");
    let threads_out = format_threads_table(&json!([{
        "id": "00000000-0000-0000-0000-000000000001",
        "status": "running",
        "model_selection": { "provider": "codex", "model": "gpt-5" },
        "updated_at": "2026-11-25T10:20:30Z",
        "title": "Implement CLI\ncontrol",
        "archived": false
    }]));
    assert!(threads_out.contains("00000000-0000-0000-0000-000000000001"));
    assert!(threads_out.contains("codex/gpt-5"));
    assert!(threads_out.contains("2026-11-25 10:20:30"));
    assert!(threads_out.contains("Implement CLI control"));

    assert_eq!(
        format_limits_table(&json!({ "providers": [] })),
        "No provider limits.\n"
    );
    let limits_out = format_limits_table(&json!({
        "providers": [
            {
                "provider": "claude",
                "label": "Claude",
                "plan": "Max",
                "status": "ok",
                "windows": [
                    {
                        "label": "Session (5h)",
                        "used_percent": 25.0,
                        "remaining_percent": 75.0,
                        "resets_at": "2026-11-25T15:00:00Z"
                    }
                ]
            },
            {
                "provider": "codex",
                "label": "Codex",
                "plan": null,
                "status": "unavailable",
                "message": "not signed in",
                "windows": []
            }
        ]
    }));
    assert!(limits_out.contains("Claude"));
    assert!(limits_out.contains("25%"));
    assert!(limits_out.contains("75%"));
    assert!(limits_out.contains("not signed in"));
}

#[test]
fn mcp_command_configures_env_fallbacks_and_parses_flags() {
    use clap::CommandFactory;

    let cmd = Cli::command();
    let mcp = cmd
        .find_subcommand("mcp")
        .expect("mcp subcommand should exist");
    let url_arg = mcp
        .get_arguments()
        .find(|arg| arg.get_id() == "url")
        .expect("url arg");
    assert_eq!(
        url_arg.get_env().and_then(|v| v.to_str()),
        Some("T3_SERVER_URL")
    );
    let thread_arg = mcp
        .get_arguments()
        .find(|arg| arg.get_id() == "thread_id")
        .expect("thread_id arg");
    assert_eq!(
        thread_arg.get_env().and_then(|v| v.to_str()),
        Some("T3_THREAD_ID")
    );

    let tid = Uuid::new_v4();
    let tid_str = tid.to_string();
    let cli = Cli::try_parse_from([
        "t3d",
        "mcp",
        "--url",
        "http://127.0.0.1:4100",
        "--token",
        "tok",
        "--thread-id",
        &tid_str,
    ])
    .unwrap();
    match cli.command {
        Command::Mcp {
            url,
            token,
            thread_id,
        } => {
            assert_eq!(url, "http://127.0.0.1:4100");
            assert_eq!(token, "tok");
            assert_eq!(thread_id, Some(tid));
        }
        _ => panic!("expected Mcp command"),
    }
}

#[test]
fn parse_tier5_commands_defaults_and_flags() {
    let parent_id = Uuid::new_v4();
    let child_id = Uuid::new_v4();
    let parent_str = parent_id.to_string();
    let child_str = child_id.to_string();

    // diff defaults
    let cli = Cli::try_parse_from(["t3d", "diff", &parent_str]).unwrap();
    match cli.command {
        Command::Diff {
            thread_id,
            url,
            token,
            no_ignore_whitespace,
            patch,
            json,
        } => {
            assert_eq!(thread_id, parent_id);
            assert_eq!(url, DEFAULT_URL);
            assert_eq!(token, None);
            assert!(!no_ignore_whitespace);
            assert!(!patch);
            assert!(!json);
        }
        _ => panic!("expected Diff command"),
    }

    // diff with flags
    let cli = Cli::try_parse_from([
        "t3d",
        "diff",
        &parent_str,
        "--url",
        "http://localhost:4000",
        "--token",
        "tok-diff",
        "--no-ignore-whitespace",
        "--patch",
        "--json",
    ])
    .unwrap();
    match cli.command {
        Command::Diff {
            url,
            token,
            no_ignore_whitespace,
            patch,
            json,
            ..
        } => {
            assert_eq!(url, "http://localhost:4000");
            assert_eq!(token.as_deref(), Some("tok-diff"));
            assert!(no_ignore_whitespace);
            assert!(patch);
            assert!(json);
        }
        _ => panic!("expected Diff command"),
    }

    // merge defaults & flags
    let cli = Cli::try_parse_from(["t3d", "merge", &parent_str, &child_str]).unwrap();
    match cli.command {
        Command::Merge {
            parent_id: p,
            child_id: c,
            url,
            token,
            message,
            no_cleanup,
            json,
        } => {
            assert_eq!(p, parent_id);
            assert_eq!(c, child_id);
            assert_eq!(url, DEFAULT_URL);
            assert_eq!(token, None);
            assert_eq!(message, None);
            assert!(!no_cleanup);
            assert!(!json);
        }
        _ => panic!("expected Merge command"),
    }

    let cli = Cli::try_parse_from([
        "t3d",
        "merge",
        &parent_str,
        &child_str,
        "--message",
        "Merge child task",
        "--no-cleanup",
        "--token",
        "tok-merge",
        "--json",
    ])
    .unwrap();
    match cli.command {
        Command::Merge {
            message,
            no_cleanup,
            token,
            json,
            ..
        } => {
            assert_eq!(message.as_deref(), Some("Merge child task"));
            assert!(no_cleanup);
            assert_eq!(token.as_deref(), Some("tok-merge"));
            assert!(json);
        }
        _ => panic!("expected Merge command"),
    }

    // monitor defaults & flags
    let cli = Cli::try_parse_from(["t3d", "monitor"]).unwrap();
    match cli.command {
        Command::Monitor { url, token, json } => {
            assert_eq!(url, DEFAULT_URL);
            assert_eq!(token, None);
            assert!(!json);
        }
        _ => panic!("expected Monitor command"),
    }
    let cli = Cli::try_parse_from([
        "t3d",
        "monitor",
        "--url",
        "http://127.0.0.1:4555",
        "--token",
        "tok-mon",
        "--json",
    ])
    .unwrap();
    match cli.command {
        Command::Monitor { url, token, json } => {
            assert_eq!(url, "http://127.0.0.1:4555");
            assert_eq!(token.as_deref(), Some("tok-mon"));
            assert!(json);
        }
        _ => panic!("expected Monitor command"),
    }

    // export defaults & flags
    let cli = Cli::try_parse_from(["t3d", "export", &parent_str]).unwrap();
    match cli.command {
        Command::Export {
            thread_id,
            url,
            token,
            limit,
            output,
            json,
        } => {
            assert_eq!(thread_id, parent_id);
            assert_eq!(url, DEFAULT_URL);
            assert_eq!(token, None);
            assert_eq!(limit, 500);
            assert_eq!(output, None);
            assert!(!json);
        }
        _ => panic!("expected Export command"),
    }
    let cli = Cli::try_parse_from([
        "t3d",
        "export",
        &parent_str,
        "--limit",
        "150",
        "--output",
        "/tmp/transcript.md",
        "--token",
        "tok-exp",
        "--json",
    ])
    .unwrap();
    match cli.command {
        Command::Export {
            limit,
            output,
            token,
            json,
            ..
        } => {
            assert_eq!(limit, 150);
            assert_eq!(output, Some(PathBuf::from("/tmp/transcript.md")));
            assert_eq!(token.as_deref(), Some("tok-exp"));
            assert!(json);
        }
        _ => panic!("expected Export command"),
    }
}

#[test]
fn format_diff_table_patch_and_json_output() {
    use t3_core::DiffFile;

    let clean = DiffSummary {
        workspace_path: PathBuf::from("/repo"),
        git_managed: true,
        branch: Some("main".into()),
        clean: true,
        total_additions: 0,
        total_deletions: 0,
        files: vec![],
        risk: None,
    };
    assert_eq!(
        format_diff_output(&clean, false),
        "Workspace clean (branch: main).\n"
    );

    let dirty = DiffSummary {
        workspace_path: PathBuf::from("/repo"),
        git_managed: true,
        branch: Some("feat/cli".into()),
        clean: false,
        total_additions: 12,
        total_deletions: 3,
        files: vec![
            DiffFile {
                path: "crates/cli/src/main.rs".into(),
                status: "modified".into(),
                additions: 10,
                deletions: 3,
                patch: "@@ -1,3 +1,10 @@\n-old\n+new\n".into(),
            },
            DiffFile {
                path: "README.md".into(),
                status: "added".into(),
                additions: 2,
                deletions: 0,
                patch: String::new(),
            },
        ],
        risk: None,
    };

    let table_only = format_diff_output(&dirty, false);
    assert!(table_only.contains("Branch: feat/cli  Files: 2  +12 -3"));
    assert!(table_only.contains("modified"));
    assert!(table_only.contains("+10"));
    assert!(table_only.contains("-3"));
    assert!(table_only.contains("crates/cli/src/main.rs"));
    assert!(table_only.contains("README.md"));
    assert!(!table_only.contains("@@ -1,3 +1,10 @@"));

    let with_patch = format_diff_output(&dirty, true);
    assert!(with_patch.contains("--- crates/cli/src/main.rs (modified) ---"));
    assert!(with_patch.contains("@@ -1,3 +1,10 @@"));
    assert!(!with_patch.contains("--- README.md"));

    let json_str = serde_json::to_string_pretty(&dirty).unwrap();
    let parsed: Value = serde_json::from_str(&json_str).unwrap();
    assert_eq!(parsed["branch"], "feat/cli");
    assert_eq!(parsed["total_additions"], 12);
    assert_eq!(parsed["files"].as_array().unwrap().len(), 2);
}

#[test]
fn format_merge_result_handles_success_and_conflicts() {
    let ok_payload = json!({
        "merged": true,
        "child_thread_id": "00000000-0000-0000-0000-000000000002",
        "branch": "t3rs/child-1",
        "summary": "Merged feature (abc1234)",
        "conflict_files": [],
        "cleaned_up": true
    });
    assert!(!merge_has_conflict(&ok_payload));
    let ok_text = format_merge_result(&ok_payload);
    assert!(ok_text.contains("Merged branch t3rs/child-1"));
    assert!(ok_text.contains("Summary: Merged feature (abc1234)"));
    assert!(ok_text.contains("Cleanup: cleaned up"));

    let conflict_payload = json!({
        "merged": false,
        "child_thread_id": "00000000-0000-0000-0000-000000000002",
        "branch": "t3rs/child-2",
        "summary": "merge conflicted in 2 files",
        "conflict_files": ["src/lib.rs", "Cargo.toml"],
        "cleaned_up": false
    });
    assert!(merge_has_conflict(&conflict_payload));
    let conflict_text = format_merge_result(&conflict_payload);
    assert!(conflict_text.contains("Merge conflict on branch t3rs/child-2"));
    assert!(conflict_text.contains("Conflict files:"));
    assert!(conflict_text.contains("- src/lib.rs"));
    assert!(conflict_text.contains("- Cargo.toml"));

    let conflict_json = serde_json::to_string_pretty(&conflict_payload).unwrap();
    let parsed: Value = serde_json::from_str(&conflict_json).unwrap();
    assert_eq!(parsed["merged"], false);
    assert_eq!(parsed["conflict_files"][0], "src/lib.rs");
}

#[test]
fn format_monitor_table_handles_idle_and_populated_snapshots() {
    let idle = json!({
        "active_runs": [],
        "pending_requests": [],
        "queued_thread_ids": [],
        "active_shells": 0
    });
    assert_eq!(
        format_monitor_table(&idle),
        "Active runs: 0  Pending approvals: 0  Queued threads: 0  Active shells: 0\n"
    );

    let busy = json!({
        "active_runs": [{
            "thread_id": "00000000-0000-0000-0000-000000000001",
            "project_id": "00000000-0000-0000-0000-000000000009",
            "run_id": "00000000-0000-0000-0000-000000000010",
            "title": "Refactor CLI commands",
            "model_selection": { "provider": "claude", "model": "claude-sonnet-4-5" },
            "status": "running",
            "pending_count": 1
        }],
        "pending_requests": [{
            "id": "00000000-0000-0000-0000-000000000020",
            "thread_id": "00000000-0000-0000-0000-000000000001",
            "run_id": "00000000-0000-0000-0000-000000000010",
            "kind": "command_approval",
            "title": "Run cargo test",
            "payload": {},
            "created_at": "2026-11-25T10:30:00Z"
        }],
        "queued_thread_ids": [
            "00000000-0000-0000-0000-000000000030"
        ],
        "active_shells": 2
    });
    let out = format_monitor_table(&busy);
    assert!(
        out.contains("Active runs: 1  Pending approvals: 1  Queued threads: 1  Active shells: 2")
    );
    assert!(out.contains("claude/claude-sonnet-4-5"));
    assert!(out.contains("Refactor CLI commands"));
    assert!(out.contains("command_approval"));
    assert!(out.contains("Run cargo test"));
    assert!(out.contains("2026-11-25 10:30:00"));
    assert!(out.contains("00000000-0000-0000-0000-000000000030"));

    let json_str = serde_json::to_string_pretty(&busy).unwrap();
    let parsed: Value = serde_json::from_str(&json_str).unwrap();
    assert_eq!(parsed["active_shells"], 2);
    assert_eq!(parsed["queued_thread_ids"].as_array().unwrap().len(), 1);
}

#[test]
fn export_write_private_file_enforces_0600_and_truncates() {
    let dir = std::env::temp_dir().join(format!("t3-cli-export-test-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("transcript.md");

    write_private_file(&path, b"# Redacted Export\n\nSecret: [REDACTED]\n").unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# Redacted Export\n\nSecret: [REDACTED]\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // Simulate a pre-existing file with looser permissions and verify tightening + truncation.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    write_private_file(&path, b"# Shorter\n").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "# Shorter\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn export_write_failure_preserves_existing_destination() {
    use std::io::Write as _;

    let dir = std::env::temp_dir().join(format!("t3-cli-export-failure-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("transcript.md");
    fs::write(&path, b"previous complete export\n").unwrap();

    let error = write_private_file_with(&path, b"replacement export\n", |file, bytes| {
        file.write_all(&bytes[..5])?;
        Err(std::io::Error::other("injected write failure"))
    })
    .unwrap_err();

    assert_eq!(error.to_string(), "injected write failure");
    assert_eq!(fs::read(&path).unwrap(), b"previous complete export\n");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn export_write_private_file_accepts_bare_relative_filename() {
    let name = format!("t3-cli-export-{}.md", Uuid::new_v4());
    let path = PathBuf::from(&name);
    write_private_file(&path, b"relative export\n").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"relative export\n");
    let _ = fs::remove_file(path);
}

#[cfg(unix)]
#[test]
fn export_write_private_file_accepts_long_valid_basename() {
    let dir = std::env::temp_dir().join(format!("t3-cli-export-long-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("x".repeat(250));

    write_private_file(&path, b"long filename export\n").unwrap();

    assert_eq!(fs::read(&path).unwrap(), b"long filename export\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn export_write_private_file_rejects_nonregular_destinations() {
    let dir = std::env::temp_dir().join(format!("t3-cli-export-kind-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let error = write_private_file(&dir, b"contents").unwrap_err();
    assert!(error.to_string().contains("not a regular file"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let target = dir.join("target");
        let link = dir.join("link");
        fs::write(&target, b"target stays intact").unwrap();
        symlink(&target, &link).unwrap();
        let error = write_private_file(&link, b"replacement").unwrap_err();
        assert!(error.to_string().contains("not a regular file"));
        assert_eq!(fs::read(&target).unwrap(), b"target stays intact");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn run_export_markdown_calls_server_export_endpoint_and_writes_private_file() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let thread_id = Uuid::from_u128(7);
    let expected_path = format!("/api/threads/{thread_id}/export");
    let redacted_md = "# Server Export\n\n- Key: [REDACTED]\n";

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/markdown; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            redacted_md.len(),
            redacted_md
        );
        stream.write_all(resp.as_bytes()).await.unwrap();
        req
    });

    let dir = std::env::temp_dir().join(format!("t3-cli-run-export-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out_path = dir.join("out.md");

    let cli = Cli::try_parse_from([
        "t3d",
        "export",
        &thread_id.to_string(),
        "--url",
        &format!("http://{addr}"),
        "--token",
        "export-tok",
        "-o",
        out_path.to_str().unwrap(),
    ])
    .unwrap();

    let code = run(cli).await.unwrap();
    let req = server.await.unwrap();

    assert_eq!(code, ExitCode::SUCCESS);
    assert!(req.starts_with(&format!("GET {expected_path} HTTP/1.1\r\n")));
    assert_eq!(fs::read_to_string(&out_path).unwrap(), redacted_md);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&out_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn run_export_json_calls_thread_detail_endpoint_and_writes_private_file() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let thread_id = Uuid::from_u128(8);
    let expected_path = format!("/api/threads/{thread_id}?limit=25");
    let detail_body = r#"{"thread":{"id":"00000000-0000-0000-0000-000000000008","title":"JSON Test"},"items":[]}"#;

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            detail_body.len(),
            detail_body
        );
        stream.write_all(resp.as_bytes()).await.unwrap();
        req
    });

    let dir = std::env::temp_dir().join(format!("t3-cli-run-export-json-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out_path = dir.join("out.json");

    let cli = Cli::try_parse_from([
        "t3d",
        "export",
        &thread_id.to_string(),
        "--url",
        &format!("http://{addr}"),
        "--limit",
        "25",
        "--json",
        "-o",
        out_path.to_str().unwrap(),
    ])
    .unwrap();

    let code = run(cli).await.unwrap();
    let req = server.await.unwrap();

    assert_eq!(code, ExitCode::SUCCESS);
    assert!(req.starts_with(&format!("GET {expected_path} HTTP/1.1\r\n")));
    let written: Value = serde_json::from_str(&fs::read_to_string(&out_path).unwrap()).unwrap();
    assert_eq!(written["thread"]["title"], "JSON Test");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&out_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parse_gemini_command_defaults_and_flags() {
    let basic = Cli::try_parse_from(["t3d", "gemini", "hello"]).unwrap();
    match basic.command {
        Command::Gemini {
            prompt,
            prompt_file,
            model,
            effort,
            conversation,
            cua_bin,
            config,
            json,
        } => {
            assert_eq!(prompt.as_deref(), Some("hello"));
            assert!(prompt_file.is_none());
            assert_eq!(model, "hydrogen");
            assert!(effort.is_none());
            assert!(conversation.is_none());
            assert!(cua_bin.is_none());
            assert!(config.is_none());
            assert!(!json);
        }
        _ => panic!("expected gemini command"),
    }

    let flagged = Cli::try_parse_from([
        "t3d",
        "gemini",
        "--prompt-file",
        "-",
        "--model",
        "neon",
        "--effort",
        "high",
        "--conversation",
        "sidebar.conversation.1",
        "--json",
    ])
    .unwrap();
    match flagged.command {
        Command::Gemini {
            prompt,
            prompt_file,
            model,
            effort,
            conversation,
            json,
            ..
        } => {
            assert!(prompt.is_none());
            assert_eq!(prompt_file.as_deref(), Some(Path::new("-")));
            assert_eq!(model, "neon");
            assert_eq!(effort.as_deref(), Some("high"));
            assert_eq!(conversation.as_deref(), Some("sidebar.conversation.1"));
            assert!(json);
        }
        _ => panic!("expected gemini command"),
    }
}

#[test]
fn resolve_gemini_prompt_validates_sources() {
    assert!(resolve_gemini_prompt(None, None).is_err());
    assert!(resolve_gemini_prompt(Some("hi".into()), Some(Path::new("p.txt"))).is_err());
    assert!(resolve_gemini_prompt(Some("   ".into()), None).is_err());
    assert_eq!(
        resolve_gemini_prompt(Some("hello".into()), None).unwrap(),
        "hello"
    );

    let dir = std::env::temp_dir().join(format!("t3-cli-gemini-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("prompt.txt");
    fs::write(&file, "from file").unwrap();
    assert_eq!(
        resolve_gemini_prompt(None, Some(&file)).unwrap(),
        "from file"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn doctor_check_data_dir_rejects_file_ancestor_and_broken_symlink() {
    let dir = std::env::temp_dir().join(format!("t3-cli-doctor-{}", Uuid::new_v4()));
    if let Err(err) = fs::create_dir_all(&dir) {
        panic!("create temp dir failed: {err}");
    }

    let blocker = dir.join("not_a_dir");
    if let Err(err) = fs::write(&blocker, b"blocker") {
        panic!("write blocker file failed: {err}");
    }
    let direct_child = blocker.join("data");
    let direct_check = doctor::check_data_dir(&direct_child);
    assert!(!direct_check.ok);

    let nested_child = blocker.join("nested").join("data");
    let nested_check = doctor::check_data_dir(&nested_child);
    assert!(!nested_check.ok);

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let broken = dir.join("broken-data");
        if let Err(err) = symlink(dir.join("missing-target"), &broken) {
            panic!("create broken symlink failed: {err}");
        }
        let broken_check = doctor::check_data_dir(&broken);
        assert!(!broken_check.ok);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn display_sanitizes_control_characters_in_timestamps_and_single_line_text() {
    let ts_nl = display::format_timestamp("2026-12-08\nINJECTED_LINE");
    assert!(!ts_nl.chars().any(char::is_control), "got {ts_nl:?}");
    assert_eq!(ts_nl, "2026-12-08 INJEC ED");

    let ts_esc = display::format_timestamp("2026-12-08\x1b[31mRED\x1b[0m");
    assert!(!ts_esc.chars().any(char::is_control), "got {ts_esc:?}");

    assert_eq!(
        display::format_timestamp("2026-11-25T10:20:30Z"),
        "2026-11-25 10:20:30"
    );

    let single = display::truncate_single_line("hello\x1b[2J\tworld\n!", 32);
    assert!(!single.chars().any(char::is_control), "got {single:?}");
    assert_eq!(single, "hello [2J world !");
}

#[test]
fn serve_args_empty_bearer_token_preserves_config_file_token() {
    let dir = std::env::temp_dir().join(format!("t3-cli-config-{}", Uuid::new_v4()));
    if let Err(err) = fs::create_dir_all(&dir) {
        panic!("create temp dir failed: {err}");
    }
    let cfg_path = dir.join("config.toml");
    let toml_body = "[auth]\nmode = \"bearer\"\ntoken = \"0123456789abcdef-config-secret\"\n";
    if let Err(err) = fs::write(&cfg_path, toml_body) {
        panic!("write config failed: {err}");
    }

    let Some(cfg_str) = cfg_path.to_str() else {
        panic!("non-utf8 temp path");
    };
    let argv = ["t3d", "serve", "--config", cfg_str, "--bearer-token", ""];
    let cli = match Cli::try_parse_from(argv) {
        Ok(cli) => cli,
        Err(err) => panic!("parse failed: {err}"),
    };
    let Command::Serve(args) = cli.command else {
        panic!("expected Serve command");
    };
    let cfg = match args.into_config() {
        Ok(cfg) => cfg,
        Err(err) => panic!("into_config failed: {err}"),
    };
    match cfg.auth {
        t3_core::AuthConfig::Bearer { token } => {
            assert_eq!(token, "0123456789abcdef-config-secret");
        }
        other => panic!("expected Bearer auth, got {other:?}"),
    }

    let _ = fs::remove_dir_all(&dir);
}
