use crate::error::{CliError, CliResult};
use chrono::Utc;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};
use t3_core::{
    InteractionMode, ModelSelection, NewTurnItem, ProviderId, Run, RunStatus, RuntimeMode,
    RuntimeSettings, ServerConfig, Store, SwarmMember, SwarmMemberState, SwarmRole, Thread,
    ThreadStatus, TurnItemKind,
};
use t3_store::SqliteStore;
use uuid::Uuid;

pub(crate) struct DemoSandbox {
    pub(crate) root_dir: PathBuf,
    pub(crate) repo_dir: PathBuf,
    pub(crate) data_dir: PathBuf,
    pub(crate) project_id: Uuid,
    pub(crate) coordinator_thread_id: Uuid,
    pub(crate) worker_thread_id: Uuid,
    pub(crate) board_id: Uuid,
    keep_dir: bool,
}

impl Drop for DemoSandbox {
    fn drop(&mut self) {
        if !self.keep_dir {
            let _ = fs::remove_dir_all(&self.root_dir);
        }
    }
}

pub(crate) async fn run_demo(
    host: String,
    port: u16,
    keep_dir: bool,
    no_serve: bool,
) -> CliResult<ExitCode> {
    let sandbox = create_demo_sandbox(keep_dir).await?;
    println!("t3d demo sandbox ready (zero API keys required)");
    println!("  workspace: {}", sandbox.repo_dir.display());
    println!("  data_dir:  {}", sandbox.data_dir.display());
    println!("  project:   {}", sandbox.project_id);
    println!(
        "  thread:    {} (Mock coordinator)",
        sandbox.coordinator_thread_id
    );
    println!("  worker:    {} (Mock worker)", sandbox.worker_thread_id);
    println!("  swarm:     {}", sandbox.board_id);

    if no_serve {
        if !keep_dir {
            println!("  cleanup:   temporary sandbox removed on exit (pass --keep-dir to retain)");
        }
        return Ok(ExitCode::SUCCESS);
    }

    let cfg = ServerConfig {
        host: host.clone(),
        port,
        data_dir: sandbox.data_dir.clone(),
        enabled_providers: vec![ProviderId::Mock],
        runtime: RuntimeSettings {
            default_model: ModelSelection {
                provider: ProviderId::Mock,
                model: "mock".into(),
                effort: None,
                agent: None,
            },
            ..RuntimeSettings::default()
        },
        ..ServerConfig::default()
    };
    println!("  url:       http://{host}:{port}");
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    t3_server::serve(cfg).await?;
    Ok(ExitCode::SUCCESS)
}

pub(crate) async fn create_demo_sandbox(keep_dir: bool) -> CliResult<DemoSandbox> {
    let root_dir = std::env::temp_dir().join(format!("t3-demo-{}", Uuid::new_v4()));
    let repo_dir = root_dir.join("workspace");
    let data_dir = root_dir.join("data");
    fs::create_dir_all(&repo_dir)?;
    fs::create_dir_all(&data_dir)?;

    seed_demo_git_repo(&repo_dir)?;

    let cfg = ServerConfig {
        data_dir: data_dir.clone(),
        enabled_providers: vec![ProviderId::Mock],
        ..ServerConfig::default()
    };
    let store = SqliteStore::open(cfg.db_path(), cfg.storage.clone())?;
    let project = store
        .create_project("Demo Sandbox".into(), repo_dir.clone())
        .await?;

    let mock_selection = ModelSelection {
        provider: ProviderId::Mock,
        model: "mock".into(),
        effort: None,
        agent: None,
    };
    let now = Utc::now();
    let coordinator = Thread {
        id: Uuid::new_v4(),
        project_id: project.id,
        parent_thread_id: None,
        relationship: None,
        title: "Demo: Mock Coordinator".into(),
        model_selection: mock_selection.clone(),
        runtime_mode: RuntimeMode::AutoAcceptEdits,
        interaction_mode: InteractionMode::Default,
        status: ThreadStatus::Completed,
        worktree_path: None,
        branch: Some("main".into()),
        provider_session_id: Some("mock-demo-coordinator".into()),
        archived: false,
        pinned: true,
        created_at: now,
        updated_at: now,
    };
    store.create_thread(coordinator.clone()).await?;

    let run = Run {
        id: Uuid::new_v4(),
        thread_id: coordinator.id,
        ordinal: 1,
        provider: ProviderId::Mock,
        model: "mock".into(),
        effort: None,
        status: RunStatus::Completed,
        prompt: "Review the pending git diff in src/lib.rs and coordinate a quick check.".into(),
        provider_session_id: Some("mock-demo-coordinator".into()),
        input_tokens: Some(120),
        output_tokens: Some(85),
        cache_read_tokens: Some(0),
        cache_creation_tokens: Some(0),
        reasoning_tokens: Some(0),
        duration_ms: Some(42),
        error_message: None,
        started_at: now,
        completed_at: Some(now),
    };
    store.create_run(run.clone()).await?;
    store
        .append_turn_item(NewTurnItem {
            thread_id: coordinator.id,
            run_id: run.id,
            kind: TurnItemKind::UserMessage,
            summary: Some("Review the pending git diff in src/lib.rs".into()),
            payload: serde_json::json!({
                "text": "Review the pending git diff in src/lib.rs and coordinate a quick check."
            }),
            searchable_text: Some("Review the pending git diff in src/lib.rs".into()),
        })
        .await?;
    store
        .append_turn_item(NewTurnItem {
            thread_id: coordinator.id,
            run_id: run.id,
            kind: TurnItemKind::AssistantMessage,
            summary: Some("Seeded demo diff and swarm board".into()),
            payload: serde_json::json!({
                "text": "Demo sandbox initialized with an uncommitted git diff in `src/lib.rs` and an active Swarm board."
            }),
            searchable_text: Some("Demo sandbox initialized".into()),
        })
        .await?;

    let worker = Thread {
        id: Uuid::new_v4(),
        project_id: project.id,
        parent_thread_id: Some(coordinator.id),
        relationship: Some("swarm-worker".into()),
        title: "Demo: Mock Reviewer".into(),
        model_selection: mock_selection,
        runtime_mode: RuntimeMode::AutoAcceptEdits,
        interaction_mode: InteractionMode::Default,
        status: ThreadStatus::Idle,
        worktree_path: None,
        branch: Some("main".into()),
        provider_session_id: Some("mock-demo-worker".into()),
        archived: false,
        pinned: false,
        created_at: now,
        updated_at: now,
    };
    store.create_thread(worker.clone()).await?;

    let board = store.ensure_swarm_board(coordinator.clone()).await?;
    store
        .upsert_swarm_member(SwarmMember {
            board_id: board.board_id,
            name: "reviewer".into(),
            thread_id: worker.id,
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            state: SwarmMemberState::Waiting,
            role: SwarmRole::Worker,
            last_read_seq: 0,
            created_at: now,
        })
        .await?;
    store
        .append_swarm_message(
            board.board_id,
            "coordinator".into(),
            "@reviewer Inspect the uncommitted change in src/lib.rs and report back.".into(),
            vec!["reviewer".into()],
        )
        .await?;
    store
        .append_swarm_message(
            board.board_id,
            "reviewer".into(),
            "@coordinator [done] Verified greeting helper update in src/lib.rs; ready for review."
                .into(),
            vec!["coordinator".into()],
        )
        .await?;

    Ok(DemoSandbox {
        root_dir,
        repo_dir,
        data_dir,
        project_id: project.id,
        coordinator_thread_id: coordinator.id,
        worker_thread_id: worker.id,
        board_id: board.board_id,
        keep_dir,
    })
}

fn seed_demo_git_repo(repo_dir: &Path) -> CliResult<()> {
    let src_dir = repo_dir.join("src");
    fs::create_dir_all(&src_dir)?;
    fs::write(
        repo_dir.join("README.md"),
        "# t3code-rs Demo Sandbox\n\nTemporary repository generated by `t3d demo`.\n",
    )?;
    fs::write(
        src_dir.join("lib.rs"),
        "pub fn greet(name: &str) -> String {\n    format!(\"hello, {name}\")\n}\n",
    )?;

    run_git(repo_dir, &["init", "-b", "main"])?;
    run_git(repo_dir, &["config", "user.name", "t3d-demo"])?;
    run_git(repo_dir, &["config", "user.email", "demo@example.invalid"])?;
    run_git(repo_dir, &["add", "."])?;
    run_git(repo_dir, &["commit", "-m", "initial demo commit"])?;

    // Leave a visible uncommitted diff for the diff/review UI.
    fs::write(
        src_dir.join("lib.rs"),
        "pub fn greet(name: &str) -> String {\n    let trimmed = name.trim();\n    format!(\"hello, {trimmed}!\")\n}\n",
    )?;
    Ok(())
}

fn run_git(dir: &Path, args: &[&str]) -> CliResult<()> {
    let out = Command::new("git").args(args).current_dir(dir).output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(CliError::Config(format!(
            "git {} failed: {stderr}",
            args.join(" ")
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn demo_sandbox_seeds_git_diff_mock_thread_and_swarm_board() {
        let sandbox = create_demo_sandbox(false).await.unwrap();
        let root = sandbox.root_dir.clone();

        // Git repo has an uncommitted diff in src/lib.rs.
        let diff = Command::new("git")
            .args(["diff", "--name-only"])
            .current_dir(&sandbox.repo_dir)
            .output()
            .unwrap();
        assert!(diff.status.success());
        assert_eq!(String::from_utf8_lossy(&diff.stdout).trim(), "src/lib.rs");

        // SQLite store has the seeded Mock thread and Swarm board with messages.
        let cfg = ServerConfig {
            data_dir: sandbox.data_dir.clone(),
            ..ServerConfig::default()
        };
        let store = SqliteStore::open(cfg.db_path(), cfg.storage).unwrap();
        let board = store
            .get_swarm_board_by_thread(sandbox.coordinator_thread_id)
            .await
            .unwrap()
            .expect("swarm board should exist");
        assert_eq!(board.board_id, sandbox.board_id);
        assert_eq!(board.members.len(), 2);
        assert_eq!(board.messages.len(), 2);

        drop(sandbox);
        assert!(
            !root.exists(),
            "temporary demo sandbox should be cleaned up"
        );
    }
}
