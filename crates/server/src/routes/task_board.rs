use std::{
    path::Path,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{process::Command, sync::Mutex, time::timeout};

use crate::ServerState;

const SNAPSHOT_CACHE_TTL: Duration = Duration::from_secs(2);

type SnapshotResult = Result<Snapshot, &'static str>;

#[derive(Clone, Default)]
pub(crate) struct TaskBoardSnapshotCache(Arc<Mutex<Option<CachedSnapshot>>>);

struct CachedSnapshot {
    fetched_at: Instant,
    result: SnapshotResult,
}

#[derive(Clone, Deserialize, Serialize)]
struct Snapshot {
    url: String,
    cards: Vec<Card>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Card {
    id: String,
    state: CardState,
    owner: String,
    title: String,
    url: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum CardState {
    Todo,
    Active,
    Review,
    Done,
}

pub(super) fn router() -> Router<ServerState> {
    Router::new().route("/api/task-board", get(snapshot))
}

async fn snapshot(State(state): State<ServerState>) -> Response {
    let Some(helper) = &state.config.task_board_helper else {
        return (StatusCode::OK, Json(json!({"configured": false}))).into_response();
    };
    if !helper.is_absolute() {
        return unavailable("タスクボードのヘルパーは絶対パスで指定してください。");
    }

    match load_snapshot(helper, &state.task_board_cache).await {
        Ok(data) => Json(data).into_response(),
        Err(message) => unavailable(message),
    }
}

async fn load_snapshot(helper: &Path, cache: &TaskBoardSnapshotCache) -> SnapshotResult {
    let mut cached = cache.0.lock().await;
    if let Some(snapshot) = cached.as_ref()
        && snapshot.fetched_at.elapsed() < SNAPSHOT_CACHE_TTL
    {
        return snapshot.result.clone();
    }

    let mut command = Command::new(helper);
    command
        .args(["list", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let result = match timeout(Duration::from_secs(15), command.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            match serde_json::from_slice::<Snapshot>(&output.stdout) {
                Ok(data) => Ok(data),
                Err(_) => Err("タスクボードの応答形式を読み取れませんでした。"),
            }
        }
        _ => Err("タスクボードを取得できませんでした。時間をおいて更新してください。"),
    };
    *cached = Some(CachedSnapshot {
        fetched_at: Instant::now(),
        result: result.clone(),
    });
    result
}

fn unavailable(message: &str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": message})),
    )
        .into_response()
}

#[cfg(all(test, unix))]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

    use tokio::task::JoinSet;

    use super::{TaskBoardSnapshotCache, load_snapshot};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("t3-task-board-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn concurrent_snapshot_reads_launch_helper_once() {
        let temp = TempDir::new();
        let count = temp.0.join("count");
        let helper = temp.0.join("helper.sh");
        fs::write(&helper, format!(
            "#!/bin/sh\nprintf x >> '{}'\nsleep 0.2\nprintf '%s' '{{\"url\":\"https://github.com/example/board/issues\",\"cards\":[]}}'\n",
            count.display()
        )).unwrap();
        let mut permissions = fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&helper, permissions).unwrap();

        let cache = TaskBoardSnapshotCache::default();
        let mut tasks = JoinSet::new();
        for _ in 0..8 {
            let helper = helper.clone();
            let cache = cache.clone();
            tasks.spawn(async move { load_snapshot(&helper, &cache).await.unwrap() });
        }
        while let Some(result) = tasks.join_next().await {
            assert!(result.unwrap().cards.is_empty());
        }
        assert_eq!(fs::read_to_string(&count).unwrap().len(), 1);
        tokio::time::sleep(Duration::from_millis(2100)).await;
        load_snapshot(&helper, &cache).await.unwrap();
        assert_eq!(fs::read_to_string(&count).unwrap().len(), 2);
    }
}
