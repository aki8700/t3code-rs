//! SQLite-backed persistence and recovery store for t3code-rs.

use std::{
    collections::HashSet,
    error::Error,
    fmt::{Display, Write},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Params, Row, TransactionBehavior, params, types::Type,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use t3_core::{
    Attachment, ContextHandoff, CoreError, CoreResult, DbStats, FinishRunOutcome, InteractionMode,
    ModelSelection, NewTurnItem, Project, ProviderHold, ProviderId, RoutineRunRecord, Run,
    RunStatus, RunTrigger, RuntimeMode, SearchHit, StorageConfig, Store, Thread, ThreadStatus,
    TurnItem,
};
use uuid::Uuid;

pub const SCHEMA_VERSION: i64 = 2;

const PREVIEW_BYTES: usize = 64 * 1024;
const READER_COUNT: usize = 4;
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(30);
const ORPHAN_BLOBS: &str = "NOT EXISTS (
    SELECT 1 FROM turn_items WHERE blob_hash = blob_store.hash
)";

mod gc;
mod items;
mod prune;
mod queries;
mod queue;
mod recovery;
mod rows;
mod store;
mod swarm;
#[cfg(test)]
mod tests;

pub use gc::{DaemonLock, GcReport, acquire_daemon_lock};
pub use queries::{
    LocalRunRecord, LocalRunTokens, StoredThreadContext, TestWriteBlocker, ThreadItemBreakdown,
    corrupt_test_thread_and_run_status, count_held_until_notices_for_run,
    count_swarm_messages_for_run, count_swarm_messages_without_run_matching,
    count_system_swarm_notices_for_run, insert_test_rate_limited_run, list_run_statuses_and_starts,
    orchestration_stats, read_local_runs, set_thread_provider_session_id,
};
pub use queue::{
    FinishRunParams, FinishedRunOutcome, FollowupRunParams, QueuedRun, QueuedRunInput,
    VerifyDeadEnd,
};
pub use recovery::{INTERRUPTED_BY_RESTART, OrphanProcess, RecoveredRuns};

#[cfg(unix)]
use gc::lock_directory;
use items::*;
use rows::*;

#[derive(Clone)]
pub struct SqliteStore {
    connections: Arc<StoreConnections>,
    storage_cfg: StorageConfig,
}

struct StoreConnections {
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next_reader: AtomicUsize,
    _checkpoint: Option<WalCheckpoint>,
    _storage_lock: Option<File>,
}

impl StoreConnections {
    fn reader(&self) -> &Mutex<Connection> {
        if self.readers.is_empty() {
            return &self.writer;
        }
        let index = self.next_reader.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        &self.readers[index]
    }
}

struct WalCheckpoint {
    stop: Arc<(Mutex<bool>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl WalCheckpoint {
    fn start(path: &Path) -> CoreResult<Self> {
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(storage_error)?;
        connection
            .execute_batch("PRAGMA busy_timeout = 5000; PRAGMA synchronous = NORMAL;")
            .map_err(storage_error)?;
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("t3-wal-checkpoint".into())
            .spawn(move || {
                let (lock, wake) = &*signal;
                loop {
                    let stopping = lock.lock().unwrap_or_else(|error| error.into_inner());
                    let (stopping, _) = wake
                        .wait_timeout_while(stopping, CHECKPOINT_INTERVAL, |stop| !*stop)
                        .unwrap_or_else(|error| error.into_inner());
                    let shutdown = *stopping;
                    drop(stopping);
                    if let Err(error) = connection.execute_batch("PRAGMA wal_checkpoint(PASSIVE)") {
                        tracing::warn!(%error, "SQLite WAL checkpoint failed");
                    }
                    if shutdown {
                        break;
                    }
                }
            })
            .map_err(storage_error)?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for WalCheckpoint {
    fn drop(&mut self) {
        let (lock, wake) = &*self.stop;
        *lock.lock().unwrap_or_else(|error| error.into_inner()) = true;
        wake.notify_one();
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!("SQLite WAL checkpoint thread panicked");
        }
    }
}

fn schema_mismatch_error(db_path: Option<&Path>, found: i64) -> CoreError {
    let location = db_path
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ":memory:".to_owned());
    CoreError::Storage(format!(
        "database schema generation mismatch at {location}: found user_version={found}, \
         expected {SCHEMA_VERSION}. The existing database was left untouched. \
         Move/rename it or specify a new --data-dir to start with a fresh database."
    ))
}

fn inspect_existing_schema_version(db_path: &Path) -> CoreResult<()> {
    let meta = match fs::metadata(db_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(storage_error(err)),
    };
    if meta.len() == 0 {
        return Ok(());
    }
    let ro = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(storage_error)?;
    let found: i64 = ro
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(storage_error)?;
    let user_tables: i64 = ro
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    if found == SCHEMA_VERSION || (found == 0 && user_tables == 0) {
        Ok(())
    } else {
        Err(schema_mismatch_error(Some(db_path), found))
    }
}

impl SqliteStore {
    pub fn open(db_path: impl AsRef<Path>, storage_cfg: StorageConfig) -> CoreResult<Self> {
        let db_path = std::path::absolute(db_path.as_ref()).map_err(storage_error)?;
        // Policy B: inspect existing DB read-only BEFORE acquiring/creating/chmod/WAL
        // so an incompatible v0/v1/future DB file is left byte-for-byte untouched.
        inspect_existing_schema_version(&db_path)?;
        #[cfg(unix)]
        let storage_lock = {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let lock = lock_directory(&db_path)?;
            // The daemon holds a shared lock across attachment file and row creation.
            lock.try_lock_shared()
                .map_err(io::Error::from)
                .map_err(storage_error)?;
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&db_path)
                .map_err(storage_error)?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(storage_error)?;
            Some(lock)
        };
        #[cfg(not(unix))]
        let storage_lock = None;
        let connection = Connection::open(&db_path).map_err(storage_error)?;
        Self::initialize(connection, storage_cfg, Some(&db_path), storage_lock)
    }

    pub fn open_in_memory(storage_cfg: StorageConfig) -> CoreResult<Self> {
        let connection = Connection::open_in_memory().map_err(storage_error)?;
        Self::initialize(connection, storage_cfg, None, None)
    }

    fn initialize(
        mut connection: Connection,
        storage_cfg: StorageConfig,
        db_path: Option<&Path>,
        storage_lock: Option<File>,
    ) -> CoreResult<Self> {
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(storage_error)?;
        if db_path.is_some() {
            let mode: String = connection
                .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
                .map_err(storage_error)?;
            if mode != "wal" {
                return Err(storage_error(format!(
                    "SQLite did not enable WAL (mode: {mode})"
                )));
            }
        }
        connection
            .execute_batch(
                "PRAGMA synchronous=NORMAL;
                 PRAGMA foreign_keys=ON;
                 PRAGMA temp_store=MEMORY;",
            )
            .map_err(storage_error)?;
        immediate_tx(&mut connection, |transaction| {
            let found: i64 = transaction
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .map_err(storage_error)?;
            let user_tables: i64 = transaction
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
                    [],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            if found == SCHEMA_VERSION {
                return Ok(());
            }
            if found == 0 && user_tables == 0 {
                transaction
                    .execute_batch(include_str!("schema.sql"))
                    .map_err(storage_error)?;
                transaction
                    .pragma_update(None, "user_version", SCHEMA_VERSION)
                    .map_err(storage_error)?;
                return Ok(());
            }
            Err(schema_mismatch_error(db_path, found))
        })?;
        let mut readers = Vec::new();
        let checkpoint = if let Some(path) = db_path {
            readers.reserve_exact(READER_COUNT);
            for _ in 0..READER_COUNT {
                let reader = Connection::open_with_flags(
                    path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .map_err(storage_error)?;
                reader
                    .execute_batch(
                        "PRAGMA busy_timeout = 5000;
                         PRAGMA query_only = ON;
                         PRAGMA cache_size = -8000;
                         PRAGMA temp_store = MEMORY;",
                    )
                    .map_err(storage_error)?;
                readers.push(Mutex::new(reader));
            }
            Some(WalCheckpoint::start(path)?)
        } else {
            None
        };
        Ok(Self {
            connections: Arc::new(StoreConnections {
                writer: Mutex::new(connection),
                readers,
                next_reader: AtomicUsize::new(0),
                _checkpoint: checkpoint,
                _storage_lock: storage_lock,
            }),
            storage_cfg,
        })
    }

    pub async fn gemini_app_session(
        &self,
        thread: Uuid,
    ) -> CoreResult<Option<(String, String, String)>> {
        self.with_reader(move |connection| {
            connection.query_row(
                "SELECT conversation_id, model, effort FROM gemini_app_sessions WHERE thread_id = ?1",
                [thread.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).optional().map_err(storage_error)
        }).await
    }

    pub async fn bind_gemini_app_session(
        &self,
        thread: Uuid,
        conversation: String,
        model: String,
        effort: String,
    ) -> CoreResult<()> {
        self.with_writer(move |connection| {
            connection.execute(
                "INSERT INTO gemini_app_sessions (thread_id, conversation_id, model, effort) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(thread_id) DO UPDATE SET conversation_id = excluded.conversation_id,
                 model = excluded.model, effort = excluded.effort",
                rusqlite::params![thread.to_string(), conversation, model, effort],
            ).map_err(storage_error)?;
            Ok(())
        }).await
    }

    async fn with_writer<T, F>(&self, operation: F) -> CoreResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> CoreResult<T> + Send + 'static,
    {
        let connections = Arc::clone(&self.connections);
        tokio::task::spawn_blocking(move || {
            let mut connection = lock_connection(&connections.writer)?;
            operation(&mut connection)
        })
        .await
        .map_err(storage_error)?
    }

    async fn with_reader<T, F>(&self, operation: F) -> CoreResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> CoreResult<T> + Send + 'static,
    {
        let connections = Arc::clone(&self.connections);
        tokio::task::spawn_blocking(move || {
            let connection = lock_connection(connections.reader())?;
            operation(&connection)
        })
        .await
        .map_err(storage_error)?
    }

    pub async fn update_project(
        &self,
        id: Uuid,
        title: Option<String>,
        default_model: Option<Option<ModelSelection>>,
        instructions: Option<Option<String>>,
        verify_command: Option<Option<String>>,
    ) -> CoreResult<Project> {
        self.with_writer(move |connection| {
            immediate_tx(connection, |transaction| {
                let current = query_required(
                    transaction,
                    "SELECT id, title, workspace_root, default_model, instructions, verify_command,
                            created_at, updated_at FROM projects WHERE id = ?1",
                    "project",
                    id,
                    project_row,
                )?;
                let title = title.unwrap_or(current.title);
                let default_model = default_model.unwrap_or(current.default_model);
                let instructions = instructions
                    .map(preserved_nonblank_optional)
                    .unwrap_or(current.instructions);
                let verify_command = verify_command
                    .map(trimmed_optional)
                    .unwrap_or(current.verify_command);
                let updated_at = Utc::now();
                transaction
                    .execute(
                        "UPDATE projects SET title = ?2, default_model = ?3, instructions = ?4,
                        verify_command = ?5, updated_at = ?6 WHERE id = ?1",
                        params![
                            id.to_string(),
                            title,
                            default_model.as_ref().map(encode).transpose()?,
                            instructions,
                            verify_command,
                            timestamp(updated_at),
                        ],
                    )
                    .map_err(storage_error)?;
                Ok(Project {
                    title,
                    default_model,
                    instructions,
                    verify_command,
                    updated_at,
                    ..current
                })
            })
        })
        .await
    }
}
