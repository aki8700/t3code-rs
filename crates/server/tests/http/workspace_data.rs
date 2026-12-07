use crate::common::*;
use axum::http::{Method, StatusCode};
use serde_json::json;
use t3_core::{
    InteractionMode, MemoryKind, NewTurnItem, NotificationItem, RunStatus, Store, ThreadStatus,
    TurnItemKind,
};
use t3_mcp::{CanvasPutInput, MemoryRecallInput, MemorySaveInput, OrchestratorBackend};
use uuid::Uuid;

#[tokio::test]
async fn queue_actions_update_priority_hold_and_withdrawal() {
    let test = TestApp::new();
    let id = create_parent(&test.app, &test.dir.0).await;
    let queue = format!("/api/threads/{id}/queue");
    let mut events = test.state.coordinator.subscribe();
    let sent = json_req(
        &test.app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt":"fixture"})),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    test.state.coordinator.set_pause_all(true).await.unwrap();
    let template = test.state.store.list_runs(id).await.unwrap().remove(0);
    let mut ids = Vec::new();
    for _ in 0..2 {
        let run_id = Uuid::new_v4();
        let input = serde_json::from_value(json!({
            "model_selection": {"provider": "mock", "model": "mock"},
            "attachment_ids": [], "notify_parent": false, "wake_depth": 0
        }))
        .unwrap();
        test.state
            .store
            .enqueue_run(
                t3_core::Run {
                    id: run_id,
                    status: RunStatus::Queued,
                    ..template.clone()
                },
                NewTurnItem {
                    thread_id: id,
                    run_id,
                    kind: TurnItemKind::UserMessage,
                    summary: None,
                    payload: json!({"text":"fixture"}),
                    searchable_text: None,
                },
                input,
            )
            .await
            .unwrap();
        ids.push(run_id);
    }
    let path = format!("{queue}/{}/action", ids[1]);
    for (action, held) in [("hold", true), ("unhold", false), ("promote", false)] {
        let result = json_req(
            &test.app,
            Method::POST,
            &path,
            Some(json!({"action":action})),
        )
        .await;
        let run = result
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["id"] == ids[1].to_string())
            .unwrap();
        assert_eq!(run["held"], held);
        if action == "promote" {
            assert_eq!(result[0]["id"], ids[1].to_string());
            assert!(run["priority"].as_i64().unwrap() > 0);
        }
    }
    let result = json_req(
        &test.app,
        Method::POST,
        &path,
        Some(json!({"action":"withdraw"})),
    )
    .await;
    assert_eq!(result.as_array().unwrap().len(), 1);
    let conflict = format!("{queue}/{}/action", sent["run_id"].as_str().unwrap());
    assert_eq!(
        json_response(
            &test.app,
            Method::POST,
            &conflict,
            json!({"action":"withdraw"})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn memory_and_canvas_share_rest_and_mcp_storage() {
    let test = TestApp::new();
    let id = create_parent(&test.app, &test.dir.0).await;
    let backend = &test.state.coordinator;
    let mut caller = test.state.store.get_thread(id).await.unwrap();
    assert_eq!(
        backend.workspace_root(&caller).await.unwrap(),
        std::fs::canonicalize(&test.dir.0).unwrap()
    );
    caller.interaction_mode = InteractionMode::Plan;
    assert!(!backend.can_edit_workspace(&caller).await.unwrap());

    let entry = json_req(
        &test.app,
        Method::POST,
        "/api/memory",
        Some(json!({"content":"first test memory", "kind":"daily"})),
    )
    .await;
    let entry_id = entry["id"].as_str().unwrap();
    assert_eq!(entry["mem_key"], entry_id);
    let saved = backend
        .memory_save(
            id,
            MemorySaveInput {
                scope: Some("global".into()),
                kind: Some(MemoryKind::Note),
                key: "test-memory".into(),
                content: "second test memory".into(),
                confidence: None,
            },
        )
        .await
        .unwrap();
    let hits = backend
        .memory_recall(
            id,
            MemoryRecallInput {
                scope: Some("global".into()),
                query: Some("test memory".into()),
                kind: Some(MemoryKind::Daily),
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(hits[0].entry.id.to_string(), entry_id);
    let hits = json_req(&test.app, Method::GET, "/api/memory?kind=note", None).await;
    assert_eq!(hits[0]["entry"]["id"], saved.id.to_string());
    let project_saved = backend
        .memory_save(
            id,
            MemorySaveInput {
                scope: None,
                kind: Some(MemoryKind::Core),
                key: "project-memory".into(),
                content: "project scoped memory".into(),
                confidence: None,
            },
        )
        .await
        .unwrap();
    let all_hits = json_req(&test.app, Method::GET, "/api/memory", None).await;
    assert!(
        all_hits
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["entry"]["id"] == project_saved.id.to_string()),
        "GET /api/memory without ?scope= should include project-scoped MCP memories"
    );
    assert!(backend.memory_forget(id, project_saved.id).await.unwrap());
    json_req(
        &test.app,
        Method::DELETE,
        &format!("/api/memory/{entry_id}"),
        None,
    )
    .await;
    assert!(backend.memory_forget(id, saved.id).await.unwrap());

    let canvas = format!("/api/threads/{id}/canvas");
    let path = format!("{canvas}/frame");
    let first = json_req(
        &test.app,
        Method::PUT,
        &path,
        Some(json!({"title":"Diagram","content":"initial","x":12})),
    )
    .await;
    assert_eq!(first["x"], 12.0);
    let updated = backend
        .canvas_put(
            id,
            CanvasPutInput {
                frame_id: "frame".into(),
                title: "Changed".into(),
                mime_type: None,
                content: "updated".into(),
                x: None,
                y: None,
                w: None,
                h: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        backend.canvas_list(id).await.unwrap(),
        std::slice::from_ref(&updated)
    );
    let response = json_req(&test.app, Method::GET, &path, None).await;
    assert_eq!(response["frame"]["revision"], updated.revision);
    assert_eq!(response["content"], "updated");
    assert_eq!(
        json_req(&test.app, Method::GET, &canvas, None)
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    json_req(&test.app, Method::DELETE, &path, None).await;
    assert!(!backend.canvas_delete(id, "frame".into()).await.unwrap());
    assert_eq!(
        status(&test.app, &path, LOCAL, &[]).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn notifications_are_deduplicated_and_paginated() {
    let mut test = TestApp::new();
    let id = create_parent(&test.app, &test.dir.0).await;
    let result = json_req(
        &test.app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt":"fixture"})),
    )
    .await;
    wait_for_thread(&mut test.events, id, ThreadStatus::Completed).await;
    let items = json_req(&test.app, Method::GET, "/api/notifications?limit=1", None).await;
    let item: NotificationItem = serde_json::from_value(items[0].clone()).unwrap();
    assert!(item.dedupe_key.contains(result["run_id"].as_str().unwrap()));
    assert_eq!(item.kind, "run_completed");
    assert!(
        test.state
            .store
            .record_notification(item.clone())
            .await
            .unwrap()
            .is_none()
    );
    let path = format!("/api/notifications?since_seq={}", item.seq);
    assert_eq!(
        json_req(&test.app, Method::GET, &path, None).await,
        json!([])
    );
}
