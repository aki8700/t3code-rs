use crate::common::*;
use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::json;
use std::time::Duration;
use t3_core::{AuthConfig, ThreadStatus, WsServerMessage};
use t3_server::router;
use uuid::Uuid;

#[tokio::test]
async fn shell_exec_runs_in_thread_and_project_and_records_history() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let project = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Shell Test", "workspace_root": tmp.0})),
    )
    .await;
    let project_id = project["id"].as_str().unwrap();

    // Project-level exec runs in workspace and disables telemetry.
    let proj_res = json_req(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/exec"),
        Some(json!({"command": "printf '%s:%s' \"$DO_NOT_TRACK\" \"$T3CODE_TELEMETRY_ENABLED\""})),
    )
    .await;
    assert_eq!(proj_res["exit_code"], 0);
    assert_eq!(proj_res["stdout"], "1:false");
    assert_eq!(proj_res["timed_out"], false);

    // Empty command returns 400.
    let bad = request(
        &app,
        Request::post(format!("/api/projects/{project_id}/exec"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"command":"   "}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Thread-level exec persists a CommandExecution item in the thread timeline.
    let thread = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": project_id,
            "title": "Shell Thread",
            "model_selection": {"provider": "mock", "model": "mock"}
        })),
    )
    .await;
    let thread_id = thread["id"].as_str().unwrap();
    let thr_res = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{thread_id}/exec"),
        Some(json!({"command": "echo hello-shell && echo err-line >&2"})),
    )
    .await;
    assert_eq!(thr_res["exit_code"], 0);
    assert!(thr_res["stdout"].as_str().unwrap().contains("hello-shell"));
    assert!(thr_res["stderr"].as_str().unwrap().contains("err-line"));
    assert!(thr_res["item_id"].is_string());

    let detail = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{thread_id}"),
        None,
    )
    .await;
    let items = detail["items"].as_array().unwrap();
    assert!(items.iter().any(|it| {
        it["kind"] == "command_execution"
            && it["payload"]["source"] == "user_shell"
            && it["payload"]["output"]
                .as_str()
                .unwrap_or("")
                .contains("hello-shell")
    }));

    // Timeout and backgrounded descendants must terminate cleanly without hanging.
    let to_res = json_req(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/exec"),
        Some(json!({"command": "sleep 10 & sleep 10", "timeout_secs": 1})),
    )
    .await;
    assert_eq!(to_res["timed_out"], true);
    assert!(to_res["exit_code"].is_null());

    // Shell exec in a thread must not disrupt subsequent AI run session continuity.
    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{thread_id}/messages"),
        Some(json!({"prompt": "after shell"})),
    )
    .await;
    wait_for_thread(
        &mut events,
        thread_id.parse().unwrap(),
        ThreadStatus::Completed,
    )
    .await;
    let after = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{thread_id}"),
        None,
    )
    .await;
    assert_eq!(after["thread"]["status"], "completed");
}

#[tokio::test]
async fn tier4_streaming_shell_cancel_monitor_and_worktree_merge_routes() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    std::fs::write(workspace.join("base.txt"), "base\n").unwrap();
    git(&workspace, &["add", "base.txt"]);
    git(
        &workspace,
        &[
            "-c",
            "user.name=T3 Test",
            "-c",
            "user.email=t3@example.test",
            "commit",
            "-qm",
            "init",
        ],
    );

    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);

    let proj = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Tier4 Proj", "workspace_root": workspace})),
    )
    .await;
    let project_id = proj["id"].as_str().unwrap();

    let parent = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": project_id,
            "title": "Parent",
            "model_selection": {"provider": "mock", "model": "mock"},
            "runtime_mode": "full-access"
        })),
    )
    .await;
    let parent_id: Uuid = parent["id"].as_str().unwrap().parse().unwrap();

    // 1. Streaming shell in thread emits ShellOutput + ShellFinished and persists 1 TurnItem.
    let started = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent_id}/exec/stream"),
        Some(json!({"command": "echo stream-ok"})),
    )
    .await;
    let exec_id: Uuid = started["exec_id"].as_str().unwrap().parse().unwrap();
    let mut saw_chunk = false;
    let mut saw_finished = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_finished {
        if let Ok(Ok(msg)) = tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
            match msg {
                WsServerMessage::ShellOutput {
                    exec_id: id, chunk, ..
                } if id == exec_id && chunk.contains("stream-ok") => {
                    saw_chunk = true;
                }
                WsServerMessage::ShellFinished {
                    exec_id: id,
                    exit_code,
                    cancelled,
                    item_id,
                    ..
                } if id == exec_id => {
                    assert_eq!(exit_code, Some(0));
                    assert!(!cancelled);
                    assert!(item_id.is_some());
                    saw_finished = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_chunk, "expected ShellOutput chunk");
    assert!(saw_finished, "expected ShellFinished event");

    // 2. Streaming project shell can be cancelled via POST /api/exec/{exec_id}/cancel.
    let slow_shell = json_req(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/exec/stream"),
        Some(json!({"command": "sleep 10", "timeout_secs": 20})),
    )
    .await;
    let slow_exec_id: Uuid = slow_shell["exec_id"].as_str().unwrap().parse().unwrap();
    let mon = json_req(&app, Method::GET, "/api/monitor", None).await;
    assert!(mon["active_shells"].as_u64().unwrap() >= 1);
    let cancel_res = request(
        &app,
        Request::post(format!("/api/exec/{slow_exec_id}/cancel"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(cancel_res.status(), StatusCode::NO_CONTENT);
    let mut saw_cancelled = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_cancelled {
        if let Ok(Ok(WsServerMessage::ShellFinished {
            exec_id: id,
            cancelled,
            ..
        })) = tokio::time::timeout(Duration::from_secs(2), events.recv()).await
            && id == slow_exec_id
        {
            assert!(cancelled);
            saw_cancelled = true;
        }
    }
    assert!(saw_cancelled, "expected cancelled ShellFinished event");

    // 3. Worktree child thread HTTP diff + merge endpoints.
    let delegated = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent_id}/delegate"),
        Some(json!({
            "parent_thread_id": parent_id,
            "title": "Child Feature",
            "task": "prepare feature",
            "model_selection": {"provider": "mock", "model": "mock"},
            "runtime_mode": "full-access",
            "interaction_mode": "default",
            "isolation": "worktree"
        })),
    )
    .await;
    let child_id: Uuid = delegated["thread"]["id"].as_str().unwrap().parse().unwrap();
    let child_wt = std::path::PathBuf::from(
        delegated["thread"]["worktree_path"]
            .as_str()
            .expect("child worktree"),
    );
    wait_for_thread(&mut events, child_id, ThreadStatus::Completed).await;

    std::fs::write(child_wt.join("feature.txt"), "hello from worktree\n").unwrap();
    git(&child_wt, &["add", "feature.txt"]);
    git(
        &child_wt,
        &[
            "-c",
            "user.name=T3 Test",
            "-c",
            "user.email=t3@example.test",
            "commit",
            "-qm",
            "add feature",
        ],
    );

    let child_diff = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{parent_id}/children/{child_id}/diff"),
        None,
    )
    .await;
    assert!(
        child_diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "feature.txt")
    );

    let merged = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent_id}/children/{child_id}/merge"),
        Some(json!({"cleanup": true})),
    )
    .await;
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["cleaned_up"], true);
    assert_eq!(
        std::fs::read_to_string(workspace.join("feature.txt")).unwrap(),
        "hello from worktree\n"
    );

    // 4. Thread detail includes compaction_econ payload.
    let detail = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{parent_id}"),
        None,
    )
    .await;
    assert!(detail["context"]["compaction"]["utilization_pct"].is_f64());
    assert!(detail["context"]["compaction"]["recommended"].is_boolean());
}
