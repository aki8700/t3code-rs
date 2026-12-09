use super::http::{create_parent, json_req};
use axum::{Router, http::Method};
use serde_json::{Value, json};
use std::{future::Future, path::Path, time::Duration};
use t3_core::{DeltaChannel, ThreadStatus, WsServerMessage};
use tokio::sync::broadcast;
use uuid::Uuid;

pub async fn wait_for_thread(
    events: &mut broadcast::Receiver<WsServerMessage>,
    thread_id: Uuid,
    status: ThreadStatus,
) {
    wait_for_thread_timeout(events, thread_id, status, Duration::from_secs(5)).await;
}

pub async fn wait_for_thread_timeout(
    events: &mut broadcast::Receiver<WsServerMessage>,
    thread_id: Uuid,
    status: ThreadStatus,
    timeout: Duration,
) {
    let mut seen_statuses = Vec::new();
    let result = tokio::time::timeout(timeout, async {
        loop {
            match events.recv().await {
                Ok(WsServerMessage::ThreadStatusChanged {
                    thread_id: id,
                    status: seen,
                }) if id == thread_id => {
                    seen_statuses.push(seen);
                    if seen == status {
                        break;
                    }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("event stream closed waiting for {status:?} on {thread_id}");
                }
            }
        }
    })
    .await;
    assert!(
        result.is_ok(),
        "timed out after {timeout:?} waiting for {status:?} on {thread_id}; seen statuses: {seen_statuses:?}"
    );
}

pub async fn wait_for_ws_event<F>(
    events: &mut broadcast::Receiver<WsServerMessage>,
    timeout: Duration,
    mut predicate: F,
) -> WsServerMessage
where
    F: FnMut(&WsServerMessage) -> bool,
{
    tokio::time::timeout(timeout, async {
        loop {
            match events.recv().await {
                Ok(event) if predicate(&event) => return event,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("event stream closed before matching WebSocket event arrived");
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out after {timeout:?} waiting for WebSocket event"))
}

pub async fn wait_for_swarm_message(
    app: &Router,
    events: &mut broadcast::Receiver<WsServerMessage>,
    thread_id: Uuid,
    needle: &str,
    timeout: Duration,
) {
    tokio::time::timeout(timeout, async {
        loop {
            let board = json_req(
                app,
                Method::GET,
                &format!("/api/threads/{thread_id}/swarm"),
                None,
            )
            .await;
            let found = board["messages"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["text"]
                        .as_str()
                        .is_some_and(|text| text.contains(needle))
                })
            });
            if found {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(50), events.recv()).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("timed out after {timeout:?} waiting for swarm message containing {needle:?}")
    });
}

pub async fn wait_for_runs_settled(
    app: &Router,
    events: &mut broadcast::Receiver<WsServerMessage>,
    thread_id: Uuid,
    count: usize,
) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let detail =
                json_req(app, Method::GET, &format!("/api/threads/{thread_id}"), None).await;
            let runs = detail["runs"].as_array().unwrap();
            if runs.len() >= count
                && runs
                    .iter()
                    .all(|run| !matches!(run["status"].as_str(), Some("running" | "queued")))
            {
                return detail;
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), async {
                loop {
                    match events.recv().await {
                        Ok(
                            WsServerMessage::RunStatusChanged { thread_id: id, .. }
                            | WsServerMessage::ThreadStatusChanged { thread_id: id, .. },
                        ) if id == thread_id => break,
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            })
            .await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("thread {thread_id} did not settle {count} run(s)"))
}

#[cfg(unix)]
pub async fn wait_for_file(path: &Path, timeout: Duration) {
    tokio::time::timeout(timeout, async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out after {timeout:?} waiting for file {}",
            path.display()
        )
    });
}

#[cfg(unix)]
pub fn shell_wait_for_file(path: &str) -> String {
    format!(
        "_w=0; while [ ! -f {path} ]; do _w=$((_w + 1)); [ \"$_w\" -ge 1000 ] && exit 1; sleep 0.01; done"
    )
}

pub async fn assert_future_pending<F>(future: &mut F, message: &str)
where
    F: Future + Unpin,
{
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::select! {
        biased;
        _ = &mut *future => panic!("{message}"),
        _ = std::future::ready(()) => {}
    }
}

/// Starts a slow run on a new thread and returns once the provider is replying.
pub async fn start_slow_run(
    app: &Router,
    events: &mut broadcast::Receiver<WsServerMessage>,
    workspace: &Path,
) -> Uuid {
    let id = create_parent(app, workspace).await;
    json_req(
        app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt": "[slow] original request"})),
    )
    .await;
    wait_for_delta(events, id).await;
    id
}

pub async fn wait_for_delta(events: &mut broadcast::Receiver<WsServerMessage>, id: Uuid) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(WsServerMessage::Delta {
                    thread_id,
                    channel: DeltaChannel::Assistant,
                    ..
                }) if thread_id == id => break,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("event stream closed waiting for assistant delta on {id}");
                }
            }
        }
    })
    .await
    .unwrap();
}
