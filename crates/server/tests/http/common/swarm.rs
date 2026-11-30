use super::app::TempDir;
use super::http::{create_parent, json_req};
use super::wait::wait_for_thread_timeout;
use axum::{Router, http::Method};
use serde_json::{Value, json};
use std::time::Duration;
use t3_core::{ProviderId, ServerConfig, ThreadStatus, WsServerMessage};
use t3_server::{ServerState, router};
use tokio::sync::broadcast;
use uuid::Uuid;

// A coordinator without MCP emits T3_SWARM_ACTION lines that run after its turn.
// Calls up to `failing_turns` emit a worktree worker (fails: the workspace is not
// a git repository) followed by a plain post.
#[cfg(unix)]
pub async fn swarm_text_action_fixture(tmp: &TempDir, failing_turns: u32) -> (Router, Uuid) {
    swarm_fixture(
        tmp,
        &format!(
            r#"#!/bin/sh
IFS= read -r prompt
n=$(cat calls 2>/dev/null || echo 0); n=$((n + 1)); echo "$n" > calls
marker=$(printf '%s' "$prompt" | grep -o 'T3_SWARM_ACTION [0-9a-f-]*' | head -n 1)
if [ "$n" -le {failing_turns} ]; then
  text='planned\n'"$marker"' {{\"tool\":\"swarm_add_worker\",\"name\":\"w1\",\"brief\":\"x\",\"isolation\":\"worktree\"}}\n'"$marker"' {{\"tool\":\"swarm_post_message\",\"text\":\"after-failure\"}}'
else
  text="noted"
fi
printf '{{"type":"result","subtype":"success","result":"%s"}}\n' "$text"
"#
        ),
    )
    .await
}

#[cfg(unix)]
pub async fn swarm_fixture(tmp: &TempDir, script: &str) -> (Router, Uuid) {
    let (app, id, _) = swarm_fixture_with_events(tmp, script).await;
    (app, id)
}

#[cfg(unix)]
pub async fn swarm_fixture_with_events(
    tmp: &TempDir,
    script: &str,
) -> (Router, Uuid, broadcast::Receiver<WsServerMessage>) {
    use std::os::unix::fs::PermissionsExt;
    let driver = tmp.0.join("fixture-claude");
    std::fs::write(&driver, script).unwrap();
    std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Mock, ProviderId::Claude],
        ..Default::default()
    };
    config.providers.claude_bin = driver;
    let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
    let events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    (app, id, events)
}

#[cfg(unix)]
pub async fn start_swarm(app: &Router, id: Uuid) {
    json_req(
        app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({
            "prompt": "/swarm split the work",
            "model_selection": {"provider": "claude", "model": "fixture"}
        })),
    )
    .await;
}

#[cfg(unix)]
pub async fn settled_calls(tmp: &TempDir) -> usize {
    let mut last = 0;
    let mut stable = 0;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let calls =
            std::fs::read_to_string(tmp.0.join("calls")).map_or(0, |calls| calls.lines().count());
        stable = if calls == last && calls > 1 {
            stable + 1
        } else {
            0
        };
        last = calls;
        if stable == 4 {
            break;
        }
    }
    last
}

#[cfg(unix)]
pub async fn wait_for_runs(app: &Router, id: Uuid, count: usize) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let detail = json_req(app, Method::GET, &format!("/api/threads/{id}"), None).await;
            let runs = detail["runs"].as_array().unwrap();
            if runs.len() >= count && runs.iter().all(|run| run["status"] != "running") {
                return detail;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("swarm runs did not finish")
}

#[cfg(unix)]
pub async fn quota_coordinator_runs(manual: bool) -> Vec<Value> {
    let tmp = TempDir::new();
    let (app, id, mut events) = swarm_fixture_with_events(
        &tmp,
        r#"#!/bin/sh
IFS= read -r prompt
if test -e limited-once; then
    printf '%s\n' '{"type":"result","subtype":"success","result":"done"}'
else
    touch limited-once
    reset=$(( $(date +%s) + 3 ))
    printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":%s,"rateLimitType":"five_hour"}}\n' "$reset"
fi
"#,
    )
    .await;
    json_req(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"rate_limit_max_retries": 0})),
    )
    .await;
    start_swarm(&app, id).await;
    wait_for_runs(&app, id, 1).await;
    if manual {
        json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/messages"),
            Some(json!({"prompt": "manual continuation"})),
        )
        .await;
    }
    wait_for_thread_timeout(
        &mut events,
        id,
        ThreadStatus::Completed,
        Duration::from_secs(15),
    )
    .await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    let runs = detail["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["status"], "rate-limited");
    assert_eq!(runs[1]["status"], "completed");
    let started = runs[1]["started_at"]
        .as_str()
        .unwrap()
        .parse::<chrono::DateTime<chrono::Utc>>()
        .unwrap();
    let reset = runs[0]["error_message"]
        .as_str()
        .unwrap()
        .rsplit_once("reset_at: ")
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse::<i64>()
        .unwrap();
    assert!(started.timestamp() >= reset);
    runs.clone()
}
