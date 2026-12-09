mod run_lifecycle;

use super::{
    handoff::{
        HANDOFF_SUMMARY_MAX_BYTES, cap_handoff_summary, format_handoff, handoff_excerpt,
        handoff_item_issue,
    },
    worktree::workspace_merge_lock,
    *,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use t3_mcp::OrchestratorBackend;

#[test]
fn redacts_supported_credentials_before_truncating() {
    let credentials = [
        "sk-1234567890abcdef_-",
        "ghp_1234567890abcdef",
        "gho_1234567890abcdef",
        "ghu_1234567890abcdef",
        "xoxb-12345-fixture",
        "Bearer abcdefgh012345._~+/-",
        "t3mcp_0123456789abcdef",
        "eyJ1234567890.ABCDEFGHIJ.KLMNOPQRST",
    ];
    let text = format!("日本語 ({}) sk-short", credentials.join(", "));
    let expected = format!("日本語 ({}) sk-short", ["[REDACTED]"; 8].join(", "));
    assert_eq!(redact_credentials(&text), expected);
    assert_eq!(
        handoff_excerpt(&format!("error {}", credentials[0]), 10),
        "error [RED…"
    );
}

#[test]
fn preserves_an_unfinished_item_with_its_summary() {
    let item = TurnItem {
        id: Uuid::nil(),
        thread_id: Uuid::nil(),
        run_id: Uuid::nil(),
        ordinal: 7,
        kind: TurnItemKind::Subagent,
        summary: Some("Apply the outstanding migration".into()),
        payload: json!({"status": "running"}),
        raw_bytes: 0,
        compressed_bytes: None,
        created_at: Utc::now(),
    };
    let summary = format_handoff("Source", &[item], &[]);
    let (_, errors) = summary.split_once("## Unresolved / Recent Errors").unwrap();
    assert!(errors.contains("- Item 7 (unfinished): Apply the outstanding migration"));
}

#[test]
fn cap_handoff_summary_enforces_per_section_and_total_utf8_budgets() {
    let raw = format!(
        "## Changed Files\n{}\n\n## Recent Commands\n{}\n\n## Conversation Excerpt\n{}",
        "crates/server/src/日本語ファイル名テスト.rs\n".repeat(120),
        "cargo test -p t3-server --lib # テスト実行ログ\n".repeat(120),
        "ユーザー: ハンドオフ要約の日本語境界テストです。\n".repeat(160),
    );
    let result = cap_handoff_summary(&raw, HANDOFF_SUMMARY_MAX_BYTES);
    assert!(result.len() <= HANDOFF_SUMMARY_MAX_BYTES);
    assert!(result.contains("## Changed Files"));
    assert!(result.contains("## Recent Commands"));
    assert!(result.contains("## Conversation Excerpt"));
    assert_eq!(result.matches("[earlier entries omitted]").count(), 3);
    assert!(!result.contains("[truncated]"));

    let short = "## Changed Files\nsrc/lib.rs\n\n## Recent Commands\ncargo check";
    assert_eq!(cap_handoff_summary(short, HANDOFF_SUMMARY_MAX_BYTES), short);
}

#[test]
fn handoff_includes_modified_files_and_recent_commands() {
    let item = |ordinal, kind, summary: Option<&str>, payload| TurnItem {
        id: Uuid::new_v4(),
        thread_id: Uuid::nil(),
        run_id: Uuid::nil(),
        ordinal,
        kind,
        summary: summary.map(str::to_owned),
        payload,
        raw_bytes: 0,
        compressed_bytes: None,
        created_at: Utc::now(),
    };
    let summary = format_handoff(
        "Source",
        &[
            item(
                1,
                TurnItemKind::FileChange,
                None,
                json!({"changes":[{"path":"src/main.rs","kind":"update"}]}),
            ),
            item(
                2,
                TurnItemKind::CommandExecution,
                None,
                json!({"command":"cargo check", "exit_code":0}),
            ),
        ],
        &[],
    );
    assert!(summary.contains("## Modified Files\n- src/main.rs"));
    assert!(summary.contains("## Recent Commands\n- cargo check (exit code 0)"));
}

#[test]
fn handoff_deduplicates_paths_and_commands_after_selecting_latest_facts() {
    let item = |ordinal, kind, payload| TurnItem {
        id: Uuid::new_v4(),
        thread_id: Uuid::nil(),
        run_id: Uuid::nil(),
        ordinal,
        kind,
        summary: None,
        payload,
        raw_bytes: 0,
        compressed_bytes: None,
        created_at: Utc::now(),
    };
    let summary = format_handoff(
        "Source",
        &[
            item(
                1,
                TurnItemKind::FileChange,
                json!({"path":"src/repeated.rs"}),
            ),
            item(
                2,
                TurnItemKind::CommandExecution,
                json!({"command":"cargo test", "exit_code":1}),
            ),
            item(3, TurnItemKind::FileChange, json!({"path":"src/unique.rs"})),
            item(
                4,
                TurnItemKind::FileChange,
                json!({"path":"src/repeated.rs"}),
            ),
            item(
                5,
                TurnItemKind::CommandExecution,
                json!({"command":"cargo test", "exit_code":1}),
            ),
            item(
                6,
                TurnItemKind::CommandExecution,
                json!({"command":"cargo test", "exit_code":0}),
            ),
        ],
        &[],
    );

    assert_eq!(summary.matches("src/repeated.rs").count(), 1);
    assert_eq!(summary.matches("cargo test (exit code 1)").count(), 1);
    assert_eq!(summary.matches("cargo test (exit code 0)").count(), 1);
    assert!(summary.find("src/unique.rs").unwrap() < summary.find("src/repeated.rs").unwrap());
}

#[test]
fn handoff_expands_every_path_before_applying_latest_path_limit() {
    let item = TurnItem {
        id: Uuid::new_v4(),
        thread_id: Uuid::nil(),
        run_id: Uuid::nil(),
        ordinal: 1,
        kind: TurnItemKind::FileChange,
        summary: None,
        payload: json!({"changes": (0..13).map(|n| json!({"path":format!("src/change-{n:02}.rs")})).collect::<Vec<_>>()}),
        raw_bytes: 0,
        compressed_bytes: None,
        created_at: Utc::now(),
    };
    let summary = format_handoff("Source", &[item], &[]);
    assert!(summary.contains("src/change-12.rs"), "{summary}");
    assert!(!summary.contains("src/change-00.rs"), "{summary}");
}

#[test]
fn handoff_resolves_only_errors_with_a_later_matching_success() {
    let item = |ordinal, kind, payload| TurnItem {
        id: Uuid::new_v4(),
        thread_id: Uuid::nil(),
        run_id: Uuid::nil(),
        ordinal,
        kind,
        summary: None,
        payload,
        raw_bytes: 0,
        compressed_bytes: None,
        created_at: Utc::now(),
    };
    let summary = format_handoff(
        "Source",
        &[
            item(
                1,
                TurnItemKind::CommandExecution,
                json!({"command":"cargo check", "exit_code":101, "output":"OLD_FAILURE"}),
            ),
            item(
                2,
                TurnItemKind::CommandExecution,
                json!({"command":"cargo test", "exit_code":101, "output":"UNRESOLVED_FAILURE"}),
            ),
            item(
                3,
                TurnItemKind::CommandExecution,
                json!({"command":"cargo check", "exit_code":0}),
            ),
            item(
                4,
                TurnItemKind::ToolResult,
                json!({"is_error":true, "error":"UNKEYED_TOOL_ERROR"}),
            ),
            item(
                5,
                TurnItemKind::ToolResult,
                json!({"output":"later success without a matching target"}),
            ),
        ],
        &[],
    );
    assert!(!summary.contains("OLD_FAILURE"), "{summary}");
    assert!(summary.contains("UNRESOLVED_FAILURE"), "{summary}");
    assert!(summary.contains("UNKEYED_TOOL_ERROR"), "{summary}");
}

#[test]
fn handoff_long_user_excerpt_keeps_task_constraints_and_marks_omission() {
    let text = format!(
        "HEAD_MARKER {} Task: keep the migration behavior. Constraint: preserve API names. {}TAIL_MARKER",
        "early context ".repeat(24),
        "later context ".repeat(24)
    );
    let item = TurnItem {
        id: Uuid::new_v4(),
        thread_id: Uuid::nil(),
        run_id: Uuid::nil(),
        ordinal: 1,
        kind: TurnItemKind::UserMessage,
        summary: None,
        payload: json!({"text":text}),
        raw_bytes: 0,
        compressed_bytes: None,
        created_at: Utc::now(),
    };
    let summary = format_handoff("Source", &[item], &[]);
    for marker in [
        "HEAD_MARKER",
        "TAIL_MARKER",
        "Task: keep the migration behavior.",
        "Constraint: preserve API names.",
        "middle omitted",
    ] {
        assert!(summary.contains(marker), "missing {marker}: {summary}");
    }
}

#[test]
fn capped_handoff_preserves_recent_user_edges_and_latest_facts() {
    let item = |ordinal, kind, summary: Option<&str>, payload| TurnItem {
        id: Uuid::new_v4(),
        thread_id: Uuid::nil(),
        run_id: Uuid::nil(),
        ordinal,
        kind,
        summary: summary.map(str::to_owned),
        payload,
        raw_bytes: 0,
        compressed_bytes: None,
        created_at: Utc::now(),
    };
    let long_user = format!("USER_HEAD {} USER_TAIL", "日本語の制約。".repeat(180));
    let items = vec![
        item(
            1,
            TurnItemKind::UserMessage,
            Some("Old user"),
            json!({"text":"Old user"}),
        ),
        item(
            2,
            TurnItemKind::AssistantMessage,
            Some("Old assistant"),
            json!({"text":"Old assistant"}),
        ),
        item(
            3,
            TurnItemKind::UserMessage,
            Some("Older request"),
            json!({"text":"Older request"}),
        ),
        item(
            4,
            TurnItemKind::FileChange,
            None,
            json!({"path":"src/old.rs"}),
        ),
        item(
            5,
            TurnItemKind::CommandExecution,
            None,
            json!({"command":"cargo old", "exit_code":1}),
        ),
        item(
            6,
            TurnItemKind::UserMessage,
            Some(&long_user),
            json!({"text":long_user}),
        ),
        item(
            7,
            TurnItemKind::AssistantMessage,
            Some("LATEST_ASSISTANT"),
            json!({"text":"LATEST_ASSISTANT"}),
        ),
        item(
            8,
            TurnItemKind::ToolResult,
            None,
            json!({"status":"failed", "error":"LATEST_ERROR_8"}),
        ),
        item(
            9,
            TurnItemKind::FileChange,
            None,
            json!({"path":"src/latest.rs"}),
        ),
        item(
            10,
            TurnItemKind::CommandExecution,
            None,
            json!({"command":"cargo verify-latest", "exit_code":7}),
        ),
    ];
    let summary = cap_handoff_summary(
        &format_handoff("Source", &items, &[]),
        HANDOFF_SUMMARY_MAX_BYTES,
    );

    assert!(summary.contains("USER_HEAD"), "{summary}");
    assert!(summary.contains("USER_TAIL"), "{summary}");
    assert!(
        summary
            .lines()
            .filter_map(|line| {
                line.starts_with("User [#")
                    .then(|| line.split_once("]: ").map(|(_, body)| body))
                    .flatten()
            })
            .next_back()
            .is_some_and(|line| line.len() <= 180),
        "{summary}"
    );
    assert!(summary.contains("LATEST_ASSISTANT"), "{summary}");
    assert!(summary.contains("LATEST_ERROR_8"), "{summary}");
    assert!(summary.contains("src/latest.rs"), "{summary}");
    assert!(
        summary.contains("cargo verify-latest (exit code 7)"),
        "{summary}"
    );
}

#[tokio::test]
async fn t3_74_measurement_fixtures() {
    if std::env::var_os("T3_T74_MEASURE").is_none() {
        return;
    }
    let item = |ordinal, kind, payload| TurnItem {
        id: Uuid::new_v4(),
        thread_id: Uuid::nil(),
        run_id: Uuid::nil(),
        ordinal,
        kind,
        summary: None,
        payload,
        raw_bytes: 0,
        compressed_bytes: None,
        created_at: Utc::now(),
    };
    let fixture = |repeated: bool| {
        let mut items = Vec::new();
        for n in 0..110 {
            items.push(item(
                n,
                TurnItemKind::AssistantMessage,
                json!({"text":format!("OLD_{n}")}),
            ));
        }
        for n in 0..20 {
            items.push(item(110 + n, TurnItemKind::FileChange, json!({"path":if repeated { "src/repeated.rs".to_owned() } else { format!("src/change-{n}.rs") }})));
            items.push(item(130 + n, TurnItemKind::CommandExecution, json!({"command":if repeated { "cargo verify".to_owned() } else { format!("cargo verify-{n}") }, "exit_code":0})));
        }
        items.extend([
            item(150, TurnItemKind::FileChange, json!({"changes":[{"path":"src/unique-a.rs"},{"path":"src/unique-b.rs"}]})),
            item(151, TurnItemKind::FileChange, json!({"path":"src/unique-c.rs"})),
            item(152, TurnItemKind::UserMessage, json!({"text":format!("日本語のタスクと制約。USER_HEAD {} USER_TAIL", "制約です。".repeat(180))})),
            item(153, TurnItemKind::AssistantMessage, json!({"text":"LATEST_ASSISTANT"})),
            item(154, TurnItemKind::ToolResult, json!({"status":"failed", "error":"LATEST_ERROR_154 sk-1234567890abcdef"})),
            item(155, TurnItemKind::CommandExecution, json!({"command":"cargo test --workspace", "exit_code":101})),
            item(156, TurnItemKind::CommandExecution, json!({"command":"cargo test --workspace", "exit_code":0})),
        ]);
        let runs = [Run {
            id: Uuid::new_v4(),
            thread_id: Uuid::nil(),
            ordinal: 157,
            provider: ProviderId::Mock,
            model: "fixture".into(),
            effort: None,
            status: RunStatus::Failed,
            prompt: "日本語の移行作業を継続する".into(),
            provider_session_id: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: None,
            error_message: Some("LATEST_RUN_ERROR_157".into()),
            started_at: Utc::now(),
            completed_at: Some(Utc::now()),
        }];
        let summary = cap_handoff_summary(
            &format_handoff("日本語の移行作業", &items, &runs),
            HANDOFF_SUMMARY_MAX_BYTES,
        );
        format!(
            "Project instructions:\n日本語で回答し、制約を維持する。\n\nContext from the previous run:\n{summary}\n\nCurrent request:\n最新の制約に従って続ける。"
        )
    };
    for (name, repeated) in [("repeat", true), ("control", false)] {
        let prompt = fixture(repeated);
        let request = t3_core::TurnRequest {
            thread_id: Uuid::nil(),
            run_id: Uuid::new_v4(),
            workspace_dir: PathBuf::from("/fixture/workspace"),
            prompt: t3_core::PromptPayload::text(prompt),
            model_selection: t3_core::ModelSelection {
                provider: t3_core::ProviderId::Mock,
                model: "mock".into(),
                effort: None,
                agent: None,
            },
            runtime_mode: t3_core::RuntimeMode::default(),
            interaction_mode: t3_core::InteractionMode::default(),
            resume_session_id: None,
            attachments: Vec::new(),
            mcp_injection: None,
            tool_profile: t3_core::McpToolProfile::Base,
            harness_kind: t3_core::HarnessKind::Standard,
        };
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        t3_providers::MockDriver::new()
            .run_turn(request, tx)
            .await
            .unwrap();
        let mut captured = String::new();
        while let Some(event) = events.recv().await {
            if let t3_core::StreamEvent::AssistantDelta { text } = event {
                captured.push_str(&text);
            }
        }
        let prompt = captured;
        for marker in [
            "USER_HEAD",
            "USER_TAIL",
            "LATEST_ASSISTANT",
            "LATEST_ERROR_154",
            "LATEST_RUN_ERROR_157",
            "src/unique-c.rs",
            "cargo test --workspace (exit code 101)",
            "cargo test --workspace (exit code 0)",
        ] {
            assert!(prompt.contains(marker), "missing {marker}");
        }
        assert!(!prompt.contains("sk-1234567890abcdef"));
        println!(
            "T3_T74_MEASURE {name} {}",
            serde_json::to_string(&prompt).unwrap()
        );
    }
}

#[test]
fn preserves_provider_tool_errors_from_nested_payloads() {
    for payload in [
        json!({"is_error": true, "content": [{"type": "text", "text": "File missing"}]}),
        json!({"state": {"status": "error", "error": "File missing"}}),
    ] {
        let item = TurnItem {
            id: Uuid::nil(),
            thread_id: Uuid::nil(),
            run_id: Uuid::nil(),
            ordinal: 1,
            kind: TurnItemKind::ToolResult,
            summary: None,
            payload,
            raw_bytes: 0,
            compressed_bytes: None,
            created_at: Utc::now(),
        };
        assert!(handoff_item_issue(&item).unwrap().ends_with("File missing"));
    }
}

async fn run_git_cmd(dir: &Path, args: &[&str]) {
    let output = tokio::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn test_coordinator() -> (PathBuf, PathBuf, RunCoordinator, Project) {
    let root = std::env::temp_dir().join(format!("t3-threads-merge-{}", Uuid::new_v4()));
    let repo = root.join("repo");
    let data = root.join("data");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&data).unwrap();

    run_git_cmd(&repo, &["init", "--initial-branch=main"]).await;
    run_git_cmd(&repo, &["config", "user.name", "Test User"]).await;
    run_git_cmd(&repo, &["config", "user.email", "test@example.invalid"]).await;
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    run_git_cmd(&repo, &["add", "--", "base.txt"]).await;
    run_git_cmd(&repo, &["commit", "-m", "initial"]).await;

    let cfg = ServerConfig {
        data_dir: data,
        default_model: ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            agent: None,
        },
        enabled_providers: vec![ProviderId::Mock],
        ..ServerConfig::default()
    };
    let store = t3_store::SqliteStore::open(cfg.db_path(), cfg.storage.clone()).unwrap();
    let project = store
        .create_project("Test".into(), repo.clone())
        .await
        .unwrap();
    let coordinator = RunCoordinator::new(
        cfg,
        store,
        McpInjectionSpec {
            binary_path: PathBuf::from("/bin/true"),
            server_url: "http://127.0.0.1:0".into(),
            internal_token: "token".into(),
            thread_id: Uuid::nil(),
            cua_binary_path: None,
            computer_use_enabled: false,
            tool_profile: McpToolProfile::Orchestrator,
        },
    );
    (root, repo, coordinator, project)
}

#[tokio::test]
async fn child_worktree_diff_and_merge_enforce_safety_invariants() {
    let (root, repo, coordinator, project) = test_coordinator().await;
    let parent = coordinator
        .create_thread(CreateThread {
            project_id: project.id,
            title: "Parent".into(),
            model_selection: None,
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            isolation: IsolationMode::Shared,
            base_ref: None,
        })
        .await
        .unwrap();

    // Shared-workspace child must be rejected by both diff and merge.
    let shared_child = coordinator
        .new_thread(
            CreateThread {
                project_id: project.id,
                title: "Shared child".into(),
                model_selection: None,
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                isolation: IsolationMode::Shared,
                base_ref: None,
            },
            Some((&parent, "delegated")),
        )
        .await
        .unwrap();
    assert!(
        coordinator
            .child_worktree_diff(parent.id, shared_child.id, false)
            .await
            .is_err()
    );
    assert!(
        coordinator
            .merge_child_worktree(parent.id, shared_child.id, None, true)
            .await
            .is_err()
    );

    // Unrelated thread (not a child of parent) must be rejected.
    let unrelated = coordinator
        .create_thread(CreateThread {
            project_id: project.id,
            title: "Unrelated".into(),
            model_selection: None,
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            isolation: IsolationMode::Worktree,
            base_ref: None,
        })
        .await
        .unwrap();
    assert!(
        coordinator
            .child_worktree_diff(parent.id, unrelated.id, false)
            .await
            .is_err()
    );

    // Create isolated worktree child.
    let child = coordinator
        .new_thread(
            CreateThread {
                project_id: project.id,
                title: "Worker".into(),
                model_selection: None,
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                isolation: IsolationMode::Worktree,
                base_ref: None,
            },
            Some((&parent, "delegated")),
        )
        .await
        .unwrap();
    let child_wt = child.worktree_path.clone().unwrap();
    let child_branch = child.branch.clone().unwrap();
    assert!(child_branch.starts_with("t3rs/"));

    // Uncommitted changes in child worktree must reject merge.
    std::fs::write(child_wt.join("worker.txt"), "hello from worker\n").unwrap();
    let uncommitted_err = coordinator
        .merge_child_worktree(parent.id, child.id, None, true)
        .await
        .unwrap_err();
    assert!(uncommitted_err.to_string().contains("uncommitted"));

    // Commit changes in child worktree.
    run_git_cmd(&child_wt, &["add", "--", "worker.txt"]).await;
    run_git_cmd(&child_wt, &["commit", "-m", "worker change"]).await;

    // child_worktree_diff reports the committed branch diff.
    let diff = coordinator
        .child_worktree_diff(parent.id, child.id, false)
        .await
        .unwrap();
    assert!(!diff.clean);
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "worker.txt");
    assert!(diff.files[0].patch.contains("+hello from worker"));

    // Plan mode parent must reject merge.
    coordinator
        .0
        .store
        .update_thread_modes(parent.id, RuntimeMode::FullAccess, InteractionMode::Plan)
        .await
        .unwrap();
    let plan_err = coordinator
        .merge_child_worktree(parent.id, child.id, None, true)
        .await
        .unwrap_err();
    assert!(plan_err.to_string().contains("plan"));
    coordinator
        .0
        .store
        .update_thread_modes(parent.id, RuntimeMode::FullAccess, InteractionMode::Default)
        .await
        .unwrap();

    // Merge with cleanup=true succeeds, merges file, removes worktree, deletes t3rs/* branch.
    let merged = coordinator
        .merge_child_worktree(parent.id, child.id, Some("Merge worker".into()), true)
        .await
        .unwrap();
    assert!(merged.merged);
    assert!(merged.cleaned_up);
    assert!(merged.conflict_files.is_empty());
    assert_eq!(
        std::fs::read_to_string(repo.join("worker.txt")).unwrap(),
        "hello from worker\n"
    );
    assert!(!child_wt.exists());
    assert!(
        !GitManager::list_branches(&repo)
            .await
            .unwrap()
            .iter()
            .any(|branch| branch == &child_branch)
    );

    // Verify per-workspace lock identity.
    let lock_a = workspace_merge_lock(&repo);
    let lock_b = workspace_merge_lock(&repo);
    assert!(Arc::ptr_eq(&lock_a, &lock_b));

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn merge_child_worktree_reports_conflict_and_preserves_user_merge() {
    let (root, repo, coordinator, project) = test_coordinator().await;
    let parent = coordinator
        .create_thread(CreateThread {
            project_id: project.id,
            title: "Parent".into(),
            model_selection: None,
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            isolation: IsolationMode::Shared,
            base_ref: None,
        })
        .await
        .unwrap();
    let child = coordinator
        .new_thread(
            CreateThread {
                project_id: project.id,
                title: "Conflicting worker".into(),
                model_selection: None,
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                isolation: IsolationMode::Worktree,
                base_ref: None,
            },
            Some((&parent, "delegated")),
        )
        .await
        .unwrap();
    let child_wt = child.worktree_path.clone().unwrap();

    std::fs::write(child_wt.join("base.txt"), "child edit\n").unwrap();
    run_git_cmd(&child_wt, &["commit", "-am", "child edit"]).await;

    std::fs::write(repo.join("base.txt"), "parent edit\n").unwrap();
    run_git_cmd(&repo, &["commit", "-am", "parent edit"]).await;

    // Conflicting merge returns merged=false with conflict_files, does not clean up.
    let result = coordinator
        .merge_child_worktree(parent.id, child.id, None, true)
        .await
        .unwrap();
    assert!(!result.merged);
    assert!(!result.cleaned_up);
    assert_eq!(result.conflict_files, vec!["base.txt".to_owned()]);
    assert!(child_wt.exists());
    assert!(!GitManager::has_merge_in_progress(&repo).await.unwrap());

    // Start a user merge in parent repo and ensure merge_child_worktree rejects without aborting it.
    let manual = tokio::process::Command::new("git")
        .current_dir(&repo)
        .args(["merge", "--no-edit", child.branch.as_deref().unwrap()])
        .output()
        .await
        .unwrap();
    assert!(!manual.status.success());
    assert!(GitManager::has_merge_in_progress(&repo).await.unwrap());

    let err = coordinator
        .merge_child_worktree(parent.id, child.id, None, true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("merge in progress"));
    assert!(GitManager::has_merge_in_progress(&repo).await.unwrap());

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn task_merge_blocks_no_undo_for_agents_while_human_merge_succeeds() {
    let (root, _repo, coordinator, project) = test_coordinator().await;
    let parent = coordinator
        .create_thread(CreateThread {
            project_id: project.id,
            title: "Parent".into(),
            model_selection: None,
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            isolation: IsolationMode::Shared,
            base_ref: None,
        })
        .await
        .unwrap();
    let child = coordinator
        .new_thread(
            CreateThread {
                project_id: project.id,
                title: "Migration worker".into(),
                model_selection: None,
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                isolation: IsolationMode::Worktree,
                base_ref: None,
            },
            Some((&parent, "delegated")),
        )
        .await
        .unwrap();
    let child_wt = child.worktree_path.clone().unwrap();

    std::fs::create_dir_all(child_wt.join("migrations")).unwrap();
    std::fs::write(
        child_wt.join("migrations/001_init.sql"),
        "CREATE TABLE t(id INTEGER);\n",
    )
    .unwrap();
    run_git_cmd(&child_wt, &["add", "migrations/001_init.sql"]).await;
    run_git_cmd(&child_wt, &["commit", "-m", "add migration"]).await;

    // Diff reports NoUndo tier.
    let diff = coordinator
        .child_worktree_diff(parent.id, child.id, false)
        .await
        .unwrap();
    let risk = diff.risk.expect("risk report populated");
    assert_eq!(risk.tier, UndoTier::NoUndo);
    assert_eq!(risk.flagged_paths, vec!["migrations/001_init.sql"]);

    // Autonomous agent MCP `task_merge` is blocked by the no-undo gate.
    let err = OrchestratorBackend::task_merge(&coordinator, parent.id, child.id, None, true)
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Auth(_)), "got: {err:?}");
    assert!(err.to_string().contains("no-undo"));
    assert!(err.to_string().contains("migrations/001_init.sql"));

    // Explicit human merge via `merge_child_worktree` still succeeds.
    let merged = coordinator
        .merge_child_worktree(parent.id, child.id, Some("Human approved".into()), true)
        .await
        .unwrap();
    assert!(merged.merged);
    assert!(merged.cleaned_up);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn unrelated_run_finishes_while_git_commit_is_pending() {
    use std::time::Duration;

    let (root, repo, coordinator, project) = test_coordinator().await;
    let create = |title: &str| CreateThread {
        project_id: project.id,
        title: title.into(),
        model_selection: None,
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: InteractionMode::Default,
        isolation: IsolationMode::Shared,
        base_ref: None,
    };
    let writer = coordinator.create_thread(create("Writer")).await.unwrap();
    let reader = coordinator.create_thread(create("Reader")).await.unwrap();
    std::fs::write(repo.join("base.txt"), "updated\n").unwrap();
    coordinator.git_stage(writer.id, "base.txt").await.unwrap();

    // Poll the commit up to its first pending I/O, then leave it suspended. This
    // models an arbitrarily slow operation without a sleep or a timing race.
    let commit = coordinator.git_commit(writer.id, "update");
    tokio::pin!(commit);
    tokio::select! {
        biased;
        result = &mut commit => panic!("commit did not suspend: {result:?}"),
        () = std::future::ready(()) => {}
    }
    let mut events = coordinator.subscribe();
    let unrelated = tokio::time::timeout(Duration::from_secs(3), async {
        let run = coordinator
            .send(
                reader.id,
                Message {
                    prompt: "hello".into(),
                    ..Default::default()
                },
                true,
            )
            .await
            .unwrap();
        loop {
            if let WsServerMessage::RunStatusChanged { run_id, status, .. } =
                events.recv().await.unwrap()
                && run_id == run
                && status == RunStatus::Completed
            {
                break;
            }
        }

        let slow_run = coordinator
            .send(
                reader.id,
                Message {
                    prompt: "[slow]".into(),
                    ..Default::default()
                },
                true,
            )
            .await
            .unwrap();
        let deletion = coordinator.delete_project(project.id).await.unwrap_err();
        assert!(deletion.to_string().contains("project has active runs"));
        coordinator.interrupt(reader.id).await.unwrap();
        let runs = coordinator.0.store.list_runs(reader.id).await.unwrap();
        assert!(
            runs.iter()
                .any(|run| run.id == slow_run && run.status == RunStatus::Cancelled)
        );
    });
    let completion = tokio::select! {
        biased;
        result = coordinator.interrupt(writer.id) => panic!("same-thread interrupt overtook commit: {result:?}"),
        result = unrelated => result,
    };
    commit.await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
    completion.expect("an unrelated run must finish while the commit is suspended");
}

#[tokio::test]
async fn thread_read_detects_missing_mutated_and_stale_commit_within_byte_cap() {
    let (root, repo, coordinator, project) = test_coordinator().await;
    let thread = coordinator
        .create_thread(CreateThread {
            project_id: project.id,
            title: "Handoff Verification".into(),
            model_selection: None,
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            isolation: IsolationMode::Shared,
            base_ref: None,
        })
        .await
        .unwrap();
    let run_id = Uuid::new_v4();
    let now = Utc::now();
    coordinator
        .0
        .store
        .create_run(Run {
            id: run_id,
            thread_id: thread.id,
            ordinal: 1,
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            status: RunStatus::Completed,
            prompt: "initial".into(),
            provider_session_id: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: None,
            error_message: None,
            started_at: now,
            completed_at: Some(now),
        })
        .await
        .unwrap();
    let item = coordinator
        .0
        .store
        .append_turn_item(NewTurnItem {
            thread_id: thread.id,
            run_id,
            kind: TurnItemKind::UserMessage,
            summary: None,
            payload: json!({"text": "original message"}),
            searchable_text: None,
        })
        .await
        .unwrap();
    let expected_hash = super::handoff::item_payload_hash(&item.payload);
    let summary = coordinator.handoff_summary(&thread).await.unwrap();
    assert!(summary.contains(&format!("src={}", thread.id)), "{summary}");
    assert!(summary.contains("commit="), "{summary}");
    assert!(
        summary.contains(&format!("[#{}:{expected_hash}]", item.ordinal)),
        "{summary}"
    );

    // Matching ordinal + hash returns item with no warnings.
    let exact = OrchestratorBackend::thread_read(
        &coordinator,
        thread.id,
        t3_mcp::ThreadReadOptions {
            limit: 5,
            around_ordinal: Some(item.ordinal),
            expected_hash: Some(expected_hash.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(exact.warnings.is_empty(), "{:?}", exact.warnings);
    assert!(
        serde_json::to_vec(&exact).unwrap().len() <= super::orchestrator::THREAD_READ_MAX_BYTES
    );

    // Wrong hash emits [mutated-item].
    let mutated = OrchestratorBackend::thread_read(
        &coordinator,
        thread.id,
        t3_mcp::ThreadReadOptions {
            limit: 5,
            around_ordinal: Some(item.ordinal),
            expected_hash: Some("000000".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(mutated.warnings.iter().any(|w| w == "[mutated-item]"));

    // Non-existent ordinal emits [missing-item].
    let missing = OrchestratorBackend::thread_read(
        &coordinator,
        thread.id,
        t3_mcp::ThreadReadOptions {
            limit: 5,
            around_ordinal: Some(999),
            expected_hash: Some(expected_hash),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(missing.warnings.iter().any(|w| w == "[missing-item]"));

    // Stale commit SHA emits [stale-commit].
    std::fs::write(repo.join("base.txt"), "changed\n").unwrap();
    run_git_cmd(&repo, &["commit", "-am", "advance head"]).await;
    let stale = OrchestratorBackend::thread_read(
        &coordinator,
        thread.id,
        t3_mcp::ThreadReadOptions {
            limit: 5,
            expected_commit: Some("00000000".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(stale.warnings.iter().any(|w| w == "[stale-commit]"));

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn task_merge_checks_parent_plan_mode_and_no_undo_under_locks() {
    let (root, _repo, coordinator, project) = test_coordinator().await;
    let parent = coordinator
        .create_thread(CreateThread {
            project_id: project.id,
            title: "Parent".into(),
            model_selection: None,
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            isolation: IsolationMode::Shared,
            base_ref: None,
        })
        .await
        .unwrap();
    let child = coordinator
        .new_thread(
            CreateThread {
                project_id: project.id,
                title: "Worker".into(),
                model_selection: None,
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                isolation: IsolationMode::Worktree,
                base_ref: None,
            },
            Some((&parent, "delegated")),
        )
        .await
        .unwrap();
    let child_wt = child.worktree_path.clone().unwrap();
    std::fs::write(child_wt.join("change.txt"), "ok\n").unwrap();
    run_git_cmd(&child_wt, &["add", "--", "change.txt"]).await;
    run_git_cmd(&child_wt, &["commit", "-m", "safe change"]).await;

    // Hold parent thread lock, switch parent to Plan mode, then release.
    let parent_guard = coordinator.lock_thread(parent.id).await;
    let coord_clone = coordinator.clone();
    let merge_fut = tokio::spawn(async move {
        OrchestratorBackend::task_merge(&coord_clone, parent.id, child.id, None, true).await
    });
    tokio::task::yield_now().await;
    coordinator
        .0
        .store
        .update_thread_modes(parent.id, RuntimeMode::FullAccess, InteractionMode::Plan)
        .await
        .unwrap();
    drop(parent_guard);

    let err = merge_fut.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("plan"), "got: {err:?}");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn pack_thread_read_sets_next_before_ordinal_before_clearing_oversized_item() {
    let (root, _repo, coordinator, project) = test_coordinator().await;
    let thread = coordinator
        .create_thread(CreateThread {
            project_id: project.id,
            title: "Pack".into(),
            model_selection: None,
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            isolation: IsolationMode::Shared,
            base_ref: None,
        })
        .await
        .unwrap();
    let now = Utc::now();
    let thread_id = thread.id;
    let make_item = |ordinal: i64| TurnItem {
        id: Uuid::new_v4(),
        thread_id,
        run_id: Uuid::new_v4(),
        ordinal,
        kind: TurnItemKind::UserMessage,
        summary: Some("x".repeat(40)),
        payload: json!({"text": "y".repeat(200)}),
        raw_bytes: 240,
        compressed_bytes: None,
        created_at: now,
    };
    let packed = super::orchestrator::pack_thread_read(
        thread,
        vec![make_item(4), make_item(5)],
        true,
        5,
        120,
        Vec::new(),
    )
    .unwrap();
    assert!(packed.truncated);
    assert!(packed.items.is_empty());
    assert_eq!(packed.next_before_ordinal, Some(6));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn set_thread_mcp_settings_preserves_concurrent_patch_thread_updates() {
    let (root, _repo, coordinator, project) = test_coordinator().await;
    let thread = coordinator
        .create_thread(CreateThread {
            project_id: project.id,
            title: "Settings".into(),
            model_selection: None,
            runtime_mode: RuntimeMode::FullAccess,
            interaction_mode: InteractionMode::Default,
            isolation: IsolationMode::Shared,
            base_ref: None,
        })
        .await
        .unwrap();

    let gate = coordinator.lock_thread(thread.id).await;
    let coord_clone = coordinator.clone();
    let set_profile = tokio::spawn(async move {
        coord_clone
            .set_thread_mcp_settings(thread.id, Some(McpToolProfile::Orchestrator), None)
            .await
    });
    tokio::task::yield_now().await;

    // Simulate a concurrent PATCH updating computer_use_enabled while holding the lock.
    coordinator
        .0
        .store
        .set_thread_mcp_settings(thread.id, McpToolProfile::Base, true)
        .await
        .unwrap();
    drop(gate);

    set_profile.await.unwrap().unwrap();
    assert_eq!(
        coordinator.thread_mcp_settings(thread.id).await.unwrap(),
        (McpToolProfile::Orchestrator, true)
    );
    let _ = std::fs::remove_dir_all(&root);
}
