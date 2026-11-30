use super::http::{create_parent, json_req};
use axum::{Router, http::Method};
use serde_json::json;
use std::{path::Path, time::Duration};
use t3_core::{ThreadStatus, WsServerMessage};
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
            let event = events.recv().await.unwrap();
            if let WsServerMessage::ThreadStatusChanged {
                thread_id: id,
                status: seen,
            } = event
                && id == thread_id
            {
                seen_statuses.push(seen);
                if seen == status {
                    break;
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
        while !matches!(
            events.recv().await.unwrap(),
            WsServerMessage::Delta { thread_id, channel, .. }
                if thread_id == id && channel == "assistant"
        ) {}
    })
    .await
    .unwrap();
}
