//! HTTP, WebSocket, and MCP services for t3code-rs.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod acp;
mod assets;
pub mod auth;
mod compact;
mod compression;
pub mod coordinator;
mod export;
pub mod gemini_app;
pub mod gemini_web;
mod limits;
mod perf_cache;
pub mod privacy;
mod provider_hold;
mod resume;
pub mod routes;
mod routines;
mod settings;
mod shell;
mod sleep_guard;
mod swarm;
mod threads;
mod usage;
mod verify;
mod workspace_meta;
mod ws;

use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use t3_core::{CoreError, CoreResult, McpInjectionSpec, ServerConfig, Store, create_private_dir};
use t3_git::GitManager;
use t3_mcp::McpServer;
use t3_store::{DaemonLock, RecoveredRuns, SqliteStore, acquire_daemon_lock};
use tokio::{net::TcpListener, sync::watch};
use uuid::Uuid;

pub use auth::AuthLayer;
pub use coordinator::RunCoordinator;
pub use privacy::audit_privacy;
pub use routes::router;
pub use t3_store::orchestration_stats;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct ServerState {
    pub coordinator: RunCoordinator,
    pub store: SqliteStore,
    pub config: Arc<ServerConfig>,
    settings: settings::SettingsStore,
    routines: routines::RoutineStore,
    auth: AuthLayer,
    usage_home: Option<PathBuf>,
    usage_cache: Arc<Mutex<usage::UsageScanCache>>,
    limits_cache: Arc<limits::UsageLimitsCache>,
    provider_health: Arc<perf_cache::SwrCell<Vec<t3_core::ProviderHealth>>>,
    routines_cache: Arc<perf_cache::SwrCell<Result<routines::RoutinesReport, String>>>,
    workspace_meta_cache: Arc<perf_cache::KeyedSwr<PathBuf, workspace_meta::WorkspaceMeta>>,
    shells: shell::ActiveShells,
    mcp: Arc<McpServer<RunCoordinator>>,
    daemon_lock: Arc<DaemonLock>,
    task_board_cache: routes::TaskBoardSnapshotCache,
}

impl ServerState {
    pub fn new(config: ServerConfig, server_url: String) -> CoreResult<Self> {
        Self::recover(config, server_url).map(|(state, _)| state)
    }

    /// Like `new`, also returning the runs the previous server left in flight.
    fn recover(config: ServerConfig, server_url: String) -> CoreResult<(Self, RecoveredRuns)> {
        let tokens = auth::McpTokens::default();
        let auth = AuthLayer::new(&config, tokens.clone())?;
        create_private_dir(&config.data_dir).map_err(storage_io)?;
        let daemon_lock = Arc::new(acquire_daemon_lock(&config.data_dir)?);
        let store = SqliteStore::open(config.db_path(), config.storage.clone())?;
        let recovered = store.recover_interrupted_runs()?;
        let settings = settings::SettingsStore::load_or_init(&config);
        let routines = routines::RoutineStore::load_or_init(&config);
        let injection = McpInjectionSpec {
            binary_path: std::env::current_exe().map_err(internal_io)?,
            server_url,
            internal_token: String::new(),
            thread_id: Uuid::nil(),
            cua_binary_path: config
                .computer_use_enabled
                .then(|| config.resolved_cua_bin())
                .flatten(),
            computer_use_enabled: false,
            tool_profile: t3_core::McpToolProfile::Base,
        };
        let limits_cache = Arc::new(limits::UsageLimitsCache::default());
        let coordinator = RunCoordinator::with_tokens_and_limits(
            config.clone(),
            store.clone(),
            injection,
            tokens,
            limits_cache.clone(),
            settings.clone(),
        );
        let state = Self {
            mcp: Arc::new(McpServer::new(coordinator.clone())),
            coordinator,
            daemon_lock,
            store,
            auth,
            config: Arc::new(config),
            settings,
            routines,
            usage_home: std::env::home_dir(),
            usage_cache: Arc::new(Mutex::new(usage::UsageScanCache::default())),
            limits_cache,
            provider_health: Arc::default(),
            routines_cache: Arc::default(),
            workspace_meta_cache: Arc::new(perf_cache::KeyedSwr::new(64)),
            shells: shell::ActiveShells::default(),
            task_board_cache: routes::TaskBoardSnapshotCache::default(),
        };
        Ok((state, recovered))
    }
}

pub async fn serve(config: ServerConfig) -> CoreResult<()> {
    config
        .validate()
        .map_err(|error| CoreError::InvalidArgument(error.to_string()))?;
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(internal_io)?;
    let signal = async {
        #[cfg(unix)]
        {
            tokio::select! {
                result = tokio::signal::ctrl_c() => result,
                _ = terminate.recv() => Ok(()),
            }
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await
    };
    let listener = TcpListener::bind((config.host.as_str(), config.port))
        .await
        .map_err(internal_io)?;
    let public_address = listener.local_addr().map_err(internal_io)?;
    let mcp_listener = if public_address.ip().is_loopback() {
        None
    } else {
        let address = match public_address {
            SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        };
        Some(TcpListener::bind((address, 0)).await.map_err(internal_io)?)
    };
    let mcp_address = mcp_listener
        .as_ref()
        .map(TcpListener::local_addr)
        .transpose()
        .map_err(internal_io)?
        .unwrap_or(public_address);
    let (state, recovered) = ServerState::recover(config, format!("http://{mcp_address}"))?;
    let state = StartupRecovery::new(state, recovered)
        .stop_orphans()
        .await?
        .resume_queued_runs()
        .await?;
    let pruning_store = state.store.clone();
    let _snapshot_pruning = SnapshotPruningTask(tokio::spawn(async move {
        prune_known_project_snapshots(&pruning_store).await;
    }));
    let state_for_prewarm = state.clone();
    let coordinator = state.coordinator.clone();
    let _daemon_lock = state.daemon_lock.clone();
    let _sleep_guard = sleep_guard::spawn(coordinator.clone());
    let (shutdown, stop) = watch::channel(false);
    let public = axum::serve(
        listener,
        router(state.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(wait_for_shutdown(stop.clone()));
    let internal = async move {
        if let Some(listener) = mcp_listener {
            axum::serve(
                listener,
                routes::mcp_router(state).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(wait_for_shutdown(stop))
            .await
        } else {
            wait_for_shutdown(stop).await;
            Ok(())
        }
    };
    let servers = async { tokio::try_join!(async { public.await }, internal).map(|_| ()) };
    tokio::pin!(servers);
    tracing::info!(address = %public_address, "t3d listening");
    prewarm_caches(state_for_prewarm);
    tokio::select! {
        result = &mut servers => {
            coordinator.interrupt_all().await;
            result
        },
        result = signal => {
            shutdown.send_replace(true);
            // Drive both listeners while waiting for providers and in-flight requests.
            let drain = async {
                tokio::time::timeout(Duration::from_secs(5), servers).await.unwrap_or(Ok(()))
            };
            let ((), drained) = tokio::join!(coordinator.interrupt_all(), drain);
            result.and(drained)
        }
    }
    .map_err(internal_io)
}

/// Fills the slow caches in the background so the first UI request after a restart is fast.
fn prewarm_caches(state: ServerState) {
    tokio::spawn(async move {
        let providers = state.coordinator.0.providers.clone();
        let health = state
            .provider_health
            .get(routes::PROVIDER_HEALTH_TTL, false, move || {
                let providers = providers.clone();
                async move { providers.health_all().await }
            });
        let limits = state
            .limits_cache
            .fetch_swr(&state.config, state.usage_home.clone(), false);
        let stats = state.store.db_stats();
        let (store, routines, home) = (
            state.store.clone(),
            state.routines.clone(),
            state.usage_home.clone(),
        );
        let routine_report = state
            .routines_cache
            .get(routes::ROUTINES_TTL, false, move || {
                routes::routines_report(store.clone(), routines.clone(), home.clone())
            });
        let (_, _, _, _) = tokio::join!(health, limits, stats, routine_report);
    });
}

async fn prune_known_project_snapshots(store: &SqliteStore) {
    let projects = match store.list_projects().await {
        Ok(projects) => projects,
        Err(error) => {
            tracing::warn!(%error, "Failed to load projects for snapshot retention");
            return;
        }
    };
    for project in projects {
        if GitManager::is_git_repo(&project.workspace_root).await
            && let Err(error) = GitManager::prune_snapshots(&project.workspace_root).await
        {
            tracing::warn!(project = %project.id, path = %project.workspace_root.display(), %error, "Failed to prune expired worktree snapshots");
        }
    }
}

async fn wait_for_shutdown(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

fn storage_io(error: io::Error) -> CoreError {
    CoreError::Storage(error.to_string())
}

fn internal_io(error: io::Error) -> CoreError {
    CoreError::Internal(error.to_string())
}

pub struct PendingOrphanCleanup;
pub struct OrphansStopped;

/// Typestate wrapper enforcing that orphaned provider processes are stopped
/// before queued runs are resumed.
pub struct StartupRecovery<Stage> {
    state: ServerState,
    orphan_processes: Vec<t3_store::OrphanProcess>,
    _stage: std::marker::PhantomData<Stage>,
}

impl StartupRecovery<PendingOrphanCleanup> {
    pub fn new(state: ServerState, recovered: RecoveredRuns) -> Self {
        Self {
            state,
            orphan_processes: recovered.orphan_processes,
            _stage: std::marker::PhantomData,
        }
    }

    pub async fn stop_orphans(self) -> CoreResult<StartupRecovery<OrphansStopped>> {
        // Keep cleanup targets persisted until process-group termination is confirmed.
        let stopped = resume::stop_orphaned_processes(self.orphan_processes).await;
        for process in stopped {
            self.state.store.clear_orphan_cleanup(process).await?;
        }
        Ok(StartupRecovery {
            state: self.state,
            orphan_processes: Vec::new(),
            _stage: std::marker::PhantomData,
        })
    }
}

struct SnapshotPruningTask(tokio::task::JoinHandle<()>);

impl Drop for SnapshotPruningTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl StartupRecovery<OrphansStopped> {
    pub async fn resume_queued_runs(self) -> CoreResult<ServerState> {
        resume_queued_runs_after_orphan_cleanup(&self.state.coordinator, &self.state.store).await?;
        Ok(self.state)
    }
}

async fn resume_queued_runs_after_orphan_cleanup(
    coordinator: &RunCoordinator,
    store: &SqliteStore,
) -> CoreResult<()> {
    let pending_threads = store
        .threads_with_pending_orphan_processes()
        .await?
        .into_iter()
        .collect();
    coordinator.restore_quota_resumes(&pending_threads).await?;
    coordinator
        .resume_queued_runs_excluding(&pending_threads)
        .await
}

/// Probes health for all configured CLI providers without starting the HTTP server.
pub async fn provider_health(config: &ServerConfig) -> Vec<t3_core::ProviderHealth> {
    t3_providers::ProviderRegistry::from_config(config)
        .health_all()
        .await
}

#[cfg(all(test, unix))]
mod startup_tests {
    use super::*;
    use chrono::Utc;
    use std::{os::unix::process::CommandExt, path::PathBuf};
    use t3_core::{
        InteractionMode, ModelSelection, NewTurnItem, ProviderId, Run, RunStatus, RuntimeMode,
        Store, Thread, ThreadStatus, TurnItemKind,
    };
    use t3_store::QueuedRunInput;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("t3-startup-test-{}", Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn persisted_provider_hold_blocks_queue_before_startup_dispatch() {
        let dir = TempDir::new();
        let config = ServerConfig {
            data_dir: dir.0.join("server"),
            enabled_providers: vec![ProviderId::Mock],
            ..ServerConfig::default()
        };
        let state = ServerState::new(config.clone(), "http://127.0.0.1".into()).unwrap();
        let project = state
            .store
            .create_project("Hold restart".into(), dir.0.clone())
            .await
            .unwrap();
        let now = Utc::now();
        let selection = ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            ..ModelSelection::default()
        };
        let thread = state
            .store
            .create_thread(Thread {
                id: Uuid::new_v4(),
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "Held thread".into(),
                model_selection: selection.clone(),
                runtime_mode: RuntimeMode::AutoAcceptEdits,
                interaction_mode: InteractionMode::Default,
                status: ThreadStatus::Idle,
                worktree_path: None,
                branch: None,
                provider_session_id: None,
                archived: false,
                pinned: false,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        state.coordinator.set_pause_all(true).await.unwrap();
        let run_id = state
            .coordinator
            .send(
                thread.id,
                crate::coordinator::Message {
                    prompt: "queued across restart".into(),
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap();
        let until = now + chrono::Duration::minutes(30);
        state
            .coordinator
            .persist_provider_hold(
                crate::provider_hold::ProviderHold {
                    provider: ProviderId::Mock,
                    model: Some(selection.model),
                    until,
                    reason: "capacity".into(),
                },
                t3_providers::FailureClass::Capacity,
            )
            .await;
        drop(state);

        let (state, recovered) = ServerState::recover(config, "http://127.0.0.1".into()).unwrap();
        let state = StartupRecovery::new(state, recovered)
            .stop_orphans()
            .await
            .unwrap()
            .resume_queued_runs()
            .await
            .unwrap();
        assert!(!state.coordinator.pause_all());
        assert_eq!(
            state.store.list_queued_runs(thread.id).await.unwrap()[0].id,
            run_id
        );
        assert!(!state.coordinator.active().contains_key(&thread.id));
        state
            .coordinator
            .release_provider_hold(ProviderId::Mock)
            .await;
        assert!(
            state
                .store
                .list_active_provider_holds(Utc::now())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            state
                .store
                .list_queued_runs(thread.id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn healthz_responds_while_startup_git_snapshot_prune_is_blocked() {
        let dir = TempDir::new();
        let workspace = dir.0.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&workspace)
                .status()
                .unwrap()
                .success()
        );
        let fifo = dir.0.join("git-config");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(
            workspace.join(".git/config"),
            format!("[include]\n\tpath = {}\n", fifo.display()),
        )
        .unwrap();
        let config = ServerConfig {
            data_dir: dir.0.join("server"),
            host: "127.0.0.1".into(),
            port: std::net::TcpListener::bind(("127.0.0.1", 0))
                .unwrap()
                .local_addr()
                .unwrap()
                .port(),
            ..ServerConfig::default()
        };
        std::fs::create_dir_all(&config.data_dir).unwrap();
        let store = SqliteStore::open(config.db_path(), config.storage.clone()).unwrap();
        store
            .create_project("Blocked Git".into(), workspace)
            .await
            .unwrap();
        drop(store);

        let port = config.port;
        let server = tokio::spawn(serve(config));
        let response = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(response) = reqwest::get(format!("http://127.0.0.1:{port}/healthz")).await
                {
                    break response;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        server.abort();
        assert_eq!(
            response
                .expect("healthz should respond before Git returns")
                .status(),
            reqwest::StatusCode::OK
        );
    }

    #[tokio::test]
    async fn restart_retries_pending_cleanup_after_crash_before_process_stop() {
        let dir = TempDir::new();
        let config = ServerConfig {
            data_dir: dir.0.join("server"),
            port: 0,
            enabled_providers: vec![ProviderId::Mock],
            ..ServerConfig::default()
        };
        std::fs::create_dir_all(&config.data_dir).unwrap();
        let store = SqliteStore::open(config.db_path(), config.storage.clone()).unwrap();
        let project = store
            .create_project("Restart test".into(), dir.0.clone())
            .await
            .unwrap();
        let selection = ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            ..ModelSelection::default()
        };
        let now = Utc::now();
        let thread = store
            .create_thread(Thread {
                id: Uuid::new_v4(),
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "Restart test".into(),
                model_selection: selection.clone(),
                runtime_mode: RuntimeMode::AutoAcceptEdits,
                interaction_mode: InteractionMode::Plan,
                status: ThreadStatus::Idle,
                worktree_path: None,
                branch: None,
                provider_session_id: None,
                archived: false,
                pinned: false,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        let run = Run {
            id: Uuid::new_v4(),
            thread_id: thread.id,
            ordinal: 1,
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            status: RunStatus::Queued,
            prompt: "queued".into(),
            provider_session_id: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: None,
            error_message: None,
            started_at: now,
            completed_at: None,
        };
        let run_id = run.id;
        let _ = store
            .enqueue_run(
                run,
                NewTurnItem {
                    thread_id: thread.id,
                    run_id,
                    kind: TurnItemKind::UserMessage,
                    summary: None,
                    payload: serde_json::json!({"text": "queued"}),
                    searchable_text: None,
                },
                QueuedRunInput {
                    held: false,
                    priority: 0,
                    model_selection: selection.clone(),
                    attachment_ids: Vec::new(),
                    notify_parent: false,
                    wake_depth: 0,
                    mode_ceiling: None,
                    verify_fix_depth: 0,
                    last_verify_signature: None,
                    verify_dead_ends: Vec::new(),
                    fallback_attempts: 0,
                },
            )
            .await
            .unwrap();
        store
            .start_queued_run(run_id, selection.clone(), None)
            .await
            .unwrap();
        store
            .update_thread_session_id(thread.id, "session-1".into())
            .await
            .unwrap();
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30; :"])
            .process_group(0)
            .spawn()
            .unwrap();
        let child_pid = child.id();
        let waiter = std::thread::spawn(move || {
            let mut child = child;
            child.wait().unwrap()
        });
        store
            .record_orphan_process(run_id, child_pid as i32, "Fri Nov 27 13:34:00 2026".into())
            .await
            .unwrap();
        let first_startup = store.recover_interrupted_runs().unwrap();
        assert_eq!(first_startup.resumed, vec![run_id]);
        assert_eq!(first_startup.orphan_processes.len(), 1);
        drop(store); // Simulate a crash after DB recovery but before process cleanup.

        let store = SqliteStore::open(config.db_path(), config.storage).unwrap();
        let next_startup = store.recover_interrupted_runs().unwrap();
        assert_eq!(
            next_startup.orphan_processes,
            first_startup.orphan_processes
        );
        let target = &next_startup.orphan_processes[0];
        #[expect(unsafe_code, reason = "getuid has no preconditions")]
        let uid = unsafe { libc::getuid() };
        let snapshot = format!("{child_pid} {child_pid} {uid} {}", target.start_time);
        let stopped = resume::stop_orphaned_processes_from_snapshot(
            next_startup.orphan_processes.clone(),
            &snapshot,
        )
        .await;
        assert_eq!(stopped, next_startup.orphan_processes);
        store
            .clear_orphan_cleanup(stopped[0].clone())
            .await
            .unwrap();
        assert!(
            store
                .recover_interrupted_runs()
                .unwrap()
                .orphan_processes
                .is_empty()
        );
        assert!(!waiter.join().unwrap().success());
    }

    #[tokio::test]
    async fn unresolved_orphan_holds_back_only_its_thread_from_auto_resume() {
        let dir = TempDir::new();
        let config = ServerConfig {
            data_dir: dir.0.join("server"),
            port: 0,
            enabled_providers: vec![ProviderId::Mock],
            ..ServerConfig::default()
        };
        std::fs::create_dir_all(&config.data_dir).unwrap();
        let store = SqliteStore::open(config.db_path(), config.storage.clone()).unwrap();
        let project = store
            .create_project("Orphan gate test".into(), dir.0.clone())
            .await
            .unwrap();
        let selection = ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            ..ModelSelection::default()
        };
        let now = Utc::now();
        let mut thread_ids = Vec::new();
        let mut run_ids = Vec::new();

        for title in ["orphaned", "recoverable"] {
            let thread_id = Uuid::new_v4();
            let run_id = Uuid::new_v4();
            let thread = store
                .create_thread(Thread {
                    id: thread_id,
                    project_id: project.id,
                    parent_thread_id: None,
                    relationship: None,
                    title: title.into(),
                    model_selection: selection.clone(),
                    runtime_mode: RuntimeMode::AutoAcceptEdits,
                    interaction_mode: InteractionMode::Plan,
                    status: ThreadStatus::Idle,
                    worktree_path: None,
                    branch: None,
                    provider_session_id: None,
                    archived: false,
                    pinned: false,
                    created_at: now,
                    updated_at: now,
                })
                .await
                .unwrap();
            store
                .enqueue_run(
                    Run {
                        id: run_id,
                        thread_id,
                        ordinal: 1,
                        provider: ProviderId::Mock,
                        model: "mock".into(),
                        effort: None,
                        status: RunStatus::Queued,
                        prompt: "queued".into(),
                        provider_session_id: None,
                        input_tokens: None,
                        output_tokens: None,
                        cache_read_tokens: None,
                        cache_creation_tokens: None,
                        reasoning_tokens: None,
                        duration_ms: None,
                        error_message: None,
                        started_at: now,
                        completed_at: None,
                    },
                    NewTurnItem {
                        thread_id,
                        run_id,
                        kind: TurnItemKind::UserMessage,
                        summary: None,
                        payload: serde_json::json!({"text": "queued"}),
                        searchable_text: None,
                    },
                    QueuedRunInput {
                        held: false,
                        priority: 0,
                        model_selection: selection.clone(),
                        attachment_ids: Vec::new(),
                        notify_parent: false,
                        wake_depth: 0,
                        mode_ceiling: None,
                        verify_fix_depth: 0,
                        last_verify_signature: None,
                        verify_dead_ends: Vec::new(),
                        fallback_attempts: 0,
                    },
                )
                .await
                .unwrap();
            store
                .start_queued_run(run_id, selection.clone(), None)
                .await
                .unwrap();
            store
                .update_thread_session_id(thread_id, format!("{title}-session"))
                .await
                .unwrap();
            if title == "orphaned" {
                store
                    .record_orphan_process(run_id, 999_999, "old-process-start".into())
                    .await
                    .unwrap();
            }
            thread_ids.push(thread.id);
            run_ids.push(run_id);
        }

        let recovered = store.recover_interrupted_runs().unwrap();
        assert_eq!(recovered.resumed.len(), 2);
        assert_eq!(recovered.orphan_processes.len(), 1);
        drop(store);

        let state = ServerState::new(config, "http://127.0.0.1".into()).unwrap();
        resume_queued_runs_after_orphan_cleanup(&state.coordinator, &state.store)
            .await
            .unwrap();

        assert_eq!(
            state.store.list_queued_runs(thread_ids[0]).await.unwrap()[0].id,
            run_ids[0],
            "the thread with a pending orphan process must remain queued"
        );
        assert!(
            state
                .store
                .list_queued_runs(thread_ids[1])
                .await
                .unwrap()
                .is_empty(),
            "another recovered thread should still auto-resume"
        );
    }
}
