use crate::common::*;
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use t3_core::{
    AuthConfig, NewTurnItem, ProviderId, Run, RunStatus, ServerConfig, Store, ThreadStatus,
    TurnItemKind, WsServerMessage,
};
use t3_server::{ServerState, router};
use uuid::Uuid;

#[tokio::test]
async fn rest_delegation_respects_runtime_and_plan_permissions() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let project = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({
            "title":"Test", "workspace_root":tmp.0
        })),
    )
    .await;
    let parent = json_req(&app, Method::POST, "/api/threads", Some(json!({
        "project_id":project["id"], "title":"Plan", "model_selection":{"provider":"mock","model":"mock"},
        "interaction_mode":"plan", "runtime_mode":"auto-accept-edits"
    }))).await;
    let id = parent["id"].as_str().unwrap();
    let path = format!("/api/threads/{id}/delegate");
    let spec = |runtime, interaction| {
        json!({
            "parent_thread_id":id, "title":"Child", "task":"fixture",
            "model_selection":{"provider":"mock","model":"mock"}, "isolation":"shared",
            "runtime_mode":runtime, "interaction_mode":interaction
        })
    };
    for (runtime, interaction) in [("full-access", "plan"), ("approval-required", "default")] {
        let response = request(
            &app,
            Request::post(&path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(spec(runtime, interaction).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let children = json_req(&app, Method::GET, "/api/threads", None).await;
    assert_eq!(children.as_array().unwrap().len(), 1);
    let child = json_req(
        &app,
        Method::POST,
        &path,
        Some(spec("approval-required", "plan")),
    )
    .await;
    assert_eq!(child["thread"]["runtime_mode"], "approval-required");
    assert_eq!(child["thread"]["interaction_mode"], "plan");
    // the web client suppresses OS notifications for threads that list a parent
    let listed = json_req(&app, Method::GET, "/api/threads", None).await;
    for thread in listed.as_array().unwrap() {
        let is_child = thread["id"] == child["thread"]["id"];
        let expected = if is_child { json!(id) } else { Value::Null };
        assert_eq!(thread["parent_thread_id"], expected);
    }
    wait_for_thread(
        &mut events,
        serde_json::from_value(child["thread"]["id"].clone()).unwrap(),
        ThreadStatus::Completed,
    )
    .await;
}

#[tokio::test]
async fn fork_handoff_keeps_recent_failures_and_redacts_credentials() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let store = state.store.clone();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    let now = chrono::Utc::now();
    let secret = "sk-fixture_0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    for (ordinal, status, error) in [
        (
            1,
            RunStatus::Failed,
            Some(format!("Build failed using {secret}")),
        ),
        (2, RunStatus::Cancelled, None),
        (
            3,
            RunStatus::RateLimited,
            Some("Retry quota exhausted".into()),
        ),
        (4, RunStatus::Completed, None),
    ] {
        let run_id = Uuid::new_v4();
        store
            .create_run(Run {
                id: run_id,
                thread_id: id,
                ordinal,
                provider: ProviderId::Mock,
                model: "mock".into(),
                effort: None,
                status,
                prompt: "Finish migration".into(),
                provider_session_id: None,
                input_tokens: None,
                output_tokens: None,
                cache_read_tokens: None,
                cache_creation_tokens: None,
                reasoning_tokens: None,
                duration_ms: None,
                error_message: error,
                started_at: now,
                completed_at: Some(now),
            })
            .await
            .unwrap();
        if ordinal == 4 {
            store
                .append_turn_item(NewTurnItem {
                    thread_id: id,
                    run_id,
                    kind: TurnItemKind::ToolResult,
                    summary: Some("migration tool".into()),
                    payload: json!({"error": {"message": "Missing migration directory"}}),
                    searchable_text: None,
                })
                .await
                .unwrap();
            store
                .append_turn_item(NewTurnItem {
                    thread_id: id,
                    run_id,
                    kind: TurnItemKind::UserMessage,
                    summary: None,
                    payload: json!({"text": format!("{} {secret}", "a".repeat(336))}),
                    searchable_text: None,
                })
                .await
                .unwrap();
        }
    }
    let fork = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/fork"),
        Some(json!({})),
    )
    .await;
    let fork_id = fork["id"].as_str().unwrap();
    let fork_detail = json_req(&app, Method::GET, &format!("/api/threads/{fork_id}"), None).await;
    let summary = fork_detail["handoffs"][0]["summary"].as_str().unwrap();
    let (_, errors) = summary.split_once("## Unresolved / Recent Errors").unwrap();
    assert!(errors.contains("Build failed using [REDACTED]"));
    assert!(errors.contains("interrupted") && errors.contains("Finish migration"));
    assert!(errors.contains("Retry quota exhausted"));
    assert!(errors.contains("Missing migration directory"));
    assert!(!fork_detail.to_string().contains("sk-fixture"));
}

#[tokio::test]
async fn run_without_provider_session_gets_previous_context_handoff() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt":"Remember the earlier migration constraints."})),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({
            "prompt": "Continue the migration.",
            "model_selection": {"provider": "mock", "model": "mock-2"}
        })),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    let reply = detail["items"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|item| item["kind"] == "assistant_message")
        .and_then(|item| item["payload"]["text"].as_str())
        .unwrap();
    assert!(reply.contains("Context from the previous run:"));
    assert!(reply.contains("Remember the earlier migration constraints."));
    assert!(reply.contains("Current request:\nContinue the migration."));
}

#[tokio::test]
async fn patch_thread_modes_and_walk_turn_item_pages() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    let path = format!("/api/threads/{id}");
    let patched = json_req(
        &app,
        Method::PATCH,
        &path,
        Some(json!({
            "runtime_mode":"auto-accept-edits","interaction_mode":"plan"
        })),
    )
    .await;
    assert_eq!(patched["runtime_mode"], "auto-accept-edits");
    assert_eq!(patched["interaction_mode"], "plan");
    json_req(
        &app,
        Method::POST,
        &format!("{path}/messages"),
        Some(json!({"prompt":"fixture"})),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;

    let full = json_req(&app, Method::GET, &path, None).await;
    let detail = json_req(&app, Method::GET, &format!("{path}?limit=2"), None).await;
    let items = detail["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(detail["has_more"], true);
    assert_eq!(
        detail["total_items"],
        full["items"].as_array().unwrap().len()
    );
    assert_eq!(detail["thread"]["interaction_mode"], "plan");
    let cursor = &items[0]["ordinal"];
    let older = json_req(
        &app,
        Method::GET,
        &format!("{path}?limit=2&before_ordinal={cursor}"),
        None,
    )
    .await;
    assert_eq!(older["items"].as_array().unwrap().len(), 2);
    assert!(older["items"][1]["ordinal"].as_i64() < cursor.as_i64());
    let oldest = json_req(
        &app,
        Method::GET,
        &format!(
            "{path}?limit=2&before_ordinal={}",
            older["items"][0]["ordinal"]
        ),
        None,
    )
    .await;
    assert_eq!(oldest["has_more"], false);
    assert_eq!(oldest["items"][0]["kind"], "user_message");
}

#[cfg(unix)]
#[tokio::test]
async fn internal_mcp_token_is_revoked_as_soon_as_run_finishes() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new();
    let driver = tmp.0.join("fixture-codex");
    std::fs::write(
        &driver,
        r#"#!/bin/sh
umask 077
cat > /dev/null
printf '%s' "$T3_MCP_TOKEN" > mcp-token
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"active"}}'
while [ ! -f release ]; do sleep 0.02; done
printf '%s\n' '{"type":"turn.completed"}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Mock, ProviderId::Codex],
        ..Default::default()
    };
    config.providers.codex_bin = driver;
    let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({
            "prompt":"fixture","model_selection":{"provider":"codex","model":"fixture"}
        })),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(events.recv().await.unwrap(), WsServerMessage::Delta { thread_id, .. } if thread_id == id) {
                break;
            }
        }
    }).await.unwrap();
    let token = std::fs::read_to_string(tmp.0.join("mcp-token")).unwrap();
    let call = |thread_id: Uuid| {
        request(
            &app,
            Request::post("/mcp")
                .extension(ConnectInfo(SocketAddr::new(LOCAL, 49152)))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("x-t3-thread-id", thread_id.to_string())
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
                ))
                .unwrap(),
        )
    };
    assert_eq!(call(id).await.status(), StatusCode::OK);
    assert_eq!(
        call(Uuid::new_v4()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    std::fs::write(tmp.0.join("release"), []).unwrap();
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    assert_eq!(call(id).await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn thread_detail_returns_context_and_items_breakdown() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let providers = json_req(&app, Method::GET, "/api/providers", None).await;
    let mock_models = providers
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider"] == "mock")
        .unwrap()["models"]
        .as_array()
        .unwrap();
    assert_eq!(mock_models[0]["context_window"], 200_000);

    let id = create_parent(&app, &tmp.0).await;
    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({ "prompt": "context panel check" })),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    assert_eq!(detail["thread"]["status"], "completed");
    let ctx = &detail["context"];
    assert_eq!(ctx["context_window"], 200_000);
    assert_eq!(ctx["source"], "live");
    assert_eq!(ctx["used_tokens"], 2);
    assert_eq!(ctx["total_input_tokens"], 1);
    assert_eq!(ctx["total_output_tokens"], 1);
    let breakdown = ctx["items_breakdown"].as_array().unwrap();
    assert!(
        breakdown
            .iter()
            .any(|b| b["kind"] == "user_message" && b["count"].as_u64().unwrap() >= 1)
    );
    assert!(
        breakdown
            .iter()
            .any(|b| b["kind"] == "assistant_message" && b["count"].as_u64().unwrap() >= 1)
    );

    // Drop in-memory live context to simulate restart; stored DB context must survive.
    drop(app);
    let reopened = tmp.state(AuthConfig::LocalOnly);
    let app2 = router(reopened);
    let after_restart = json_req(&app2, Method::GET, &format!("/api/threads/{id}"), None).await;
    assert_eq!(after_restart["context"]["source"], "stored");
    assert_eq!(after_restart["context"]["used_tokens"], 2);
    assert_eq!(after_restart["context"]["context_window"], 200_000);

    // Embedded ES modules under /js/{name} serve .js files and reject traversal/non-js paths.
    let js_ok = request(
        &app2,
        Request::get("/js/util.js").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(js_ok.status(), StatusCode::OK);
    let js_bad = request(
        &app2,
        Request::get("/js/..%2Findex.html")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(js_bad.status(), StatusCode::NOT_FOUND);
    let js_non = request(
        &app2,
        Request::get("/js/util.txt").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(js_non.status(), StatusCode::NOT_FOUND);
    let css_ok = request(
        &app2,
        Request::get("/css/tokens.css").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(css_ok.status(), StatusCode::OK);
    assert_eq!(css_ok.headers()[header::CONTENT_TYPE], "text/css");
    for bad in ["/css/..%2Findex.html", "/css/tokens.js"] {
        let css_bad = request(&app2, Request::get(bad).body(Body::empty()).unwrap()).await;
        assert_eq!(css_bad.status(), StatusCode::NOT_FOUND, "{bad}");
    }
}

#[tokio::test]
async fn checkpoints_git_actions_and_queue_endpoints_work() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    std::fs::write(workspace.join("a.txt"), "initial\n").unwrap();
    git(&workspace, &["add", "a.txt"]);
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
    let id = create_parent(&app, &workspace).await;

    let msg = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt": "checkpoint run"})),
    )
    .await;
    let run_id = msg["run_id"].as_str().unwrap();
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;

    let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    assert!(
        detail["checkpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(run_id))
    );

    // Mutate file & add untracked file, then rollback to pre-run checkpoint.
    std::fs::write(workspace.join("a.txt"), "mutated\n").unwrap();
    std::fs::write(workspace.join("extra.txt"), "temp\n").unwrap();
    let rb = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/runs/{run_id}/rollback"),
        Some(json!({})),
    )
    .await;
    assert_eq!(rb["ok"], true);
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "initial\n"
    );
    assert!(!workspace.join("extra.txt").exists());

    // Stage, discard, and commit endpoints.
    std::fs::write(workspace.join("a.txt"), "discard-me\n").unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/git/discard"),
        Some(json!({"path": "a.txt"})),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "initial\n"
    );
    std::fs::write(workspace.join("a.txt"), "committed\n").unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/git/stage"),
        Some(json!({"path": "a.txt"})),
    )
    .await;
    let committed = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/git/commit"),
        Some(json!({"message": "update a.txt"})),
    )
    .await;
    assert!(committed["sha"].as_str().unwrap().len() >= 7);

    // Queue list & individual cancel while a slow run is active.
    let _slow = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt": "[slow] active turn"})),
    )
    .await;
    let queued = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt": "queued follow-up", "behavior": "queue"})),
    )
    .await;
    let q_id = queued["run_id"].as_str().unwrap();
    let q_list = json_req(&app, Method::GET, &format!("/api/threads/{id}/queue"), None).await;
    assert!(
        q_list
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"].as_str() == Some(q_id))
    );
    let del = request(
        &app,
        Request::delete(format!("/api/threads/{id}/queue/{q_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
    let _ = request(
        &app,
        Request::post(format!("/api/threads/{id}/interrupt"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
}

#[tokio::test]
async fn tier5_thread_export_markdown_headers_and_credential_redaction() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let store = state.store.clone();
    let app = router(state);

    let thread_id = create_parent(&app, &tmp.0).await;
    let run_id = Uuid::new_v4();
    let now = chrono::Utc::now();
    let sk_secret = "sk-fixture_0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let ghp_secret = "ghp_1234567890abcdef1234";
    let bearer_secret = "Bearer abcdefgh012345._~+/-";

    store
        .create_run(Run {
            id: run_id,
            thread_id,
            ordinal: 1,
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            status: RunStatus::Completed,
            prompt: "Export test".into(),
            provider_session_id: None,
            input_tokens: Some(120),
            output_tokens: Some(45),
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: Some(300),
            error_message: Some(format!("transient auth warning {ghp_secret}")),
            started_at: now,
            completed_at: Some(now),
        })
        .await
        .unwrap();

    store
        .append_turn_item(NewTurnItem {
            thread_id,
            run_id,
            kind: TurnItemKind::UserMessage,
            summary: Some("user prompt".into()),
            payload: json!({"text": format!("Please rotate {sk_secret}")}),
            searchable_text: None,
        })
        .await
        .unwrap();
    store
        .append_turn_item(NewTurnItem {
            thread_id,
            run_id,
            kind: TurnItemKind::AssistantMessage,
            summary: Some("assistant reply".into()),
            payload: json!({"text": format!("Checked header {bearer_secret} and completed.")}),
            searchable_text: None,
        })
        .await
        .unwrap();

    let response = request(
        &app,
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/threads/{thread_id}/export"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/markdown; charset=utf-8")
    );
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("attachment; filename=\"thread-{thread_id}.md\"").as_str())
    );

    let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let md = String::from_utf8(body.to_vec()).unwrap();
    assert!(md.starts_with("# Parent\n"));
    assert!(md.contains("- **Runs**: 1"));
    assert!(md.contains("- **Total Tokens**: 165 (120 input / 45 output)"));
    assert!(md.contains("Please rotate [REDACTED]"));
    assert!(md.contains("Checked header [REDACTED] and completed."));
    assert!(md.contains("transient auth warning [REDACTED]"));
    assert!(!md.contains(sk_secret));
    assert!(!md.contains(ghp_secret));
    assert!(!md.contains(bearer_secret));

    // Missing thread returns 404.
    let missing = request(
        &app,
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/threads/{}/export", Uuid::new_v4()))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mcp_tool_profile_defaults_to_base_and_promotes_only_via_user_action() {
    let tmp = TempDir::new();
    let app = router(tmp.state(AuthConfig::LocalOnly));
    let id = create_parent(&app, &tmp.0).await;

    let initial = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    assert_eq!(initial["mcp_tool_profile"], "base");
    assert_eq!(initial["computer_use_enabled"], false);

    let scoped_mcp = |payload: Value| {
        let app = app.clone();
        async move {
            let response = request(
                &app,
                axum::http::Request::post("/mcp")
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .header("x-t3-thread-id", id.to_string())
                    .body(axum::body::Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            serde_json::from_slice::<Value>(&body).unwrap()
        }
    };

    let base_list = scoped_mcp(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).await;
    let base_tools: Vec<&str> = base_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        base_tools,
        vec!["code_index", "code_slice", "code_grep", "code_diff"]
    );

    let denied = scoped_mcp(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {"name": "delegate_task", "arguments": {}}
    }))
    .await;
    assert_eq!(denied["result"]["isError"], true);
    assert!(
        denied["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not available in base profile")
    );

    // Failed tool call must not self-promote the thread.
    let still_base = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    assert_eq!(still_base["mcp_tool_profile"], "base");

    // Explicit user PATCH promotes the thread to orchestrator and persists computer_use_enabled.
    json_req(
        &app,
        Method::PATCH,
        &format!("/api/threads/{id}"),
        Some(json!({"mcp_tool_profile": "orchestrator", "computer_use_enabled": true})),
    )
    .await;
    let promoted = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    assert_eq!(promoted["mcp_tool_profile"], "orchestrator");
    assert_eq!(promoted["computer_use_enabled"], true);

    let orch_list = scoped_mcp(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"})).await;
    assert_eq!(orch_list["result"]["tools"].as_array().unwrap().len(), 22);
}

#[tokio::test]
async fn thread_read_caps_serialized_json_at_8192_bytes_and_refetches_full_item() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let store = state.store.clone();
    let app = router(state);

    let thread_id = create_parent(&app, &tmp.0).await;
    let run_id = Uuid::new_v4();
    let now = chrono::Utc::now();
    store
        .create_run(Run {
            id: run_id,
            thread_id,
            ordinal: 1,
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            status: RunStatus::Completed,
            prompt: "large thread fixture".into(),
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

    let mut inserted_ids = Vec::new();
    for i in 0..50 {
        let (kind, payload) = match i % 3 {
            0 => (
                TurnItemKind::CommandExecution,
                json!({
                    "command": format!("cargo test case-{i}"),
                    "exit_code": 101,
                    "output": format!(
                        "HEAD-{i}\n{}error[E0308]: mismatch-{i}\n{}TAIL-{i}",
                        "ビルドログ出力です。".repeat(80),
                        "テスト実行中です。".repeat(80),
                    ),
                }),
            ),
            1 => (
                TurnItemKind::ToolResult,
                json!({
                    "status": "ok",
                    "output": format!("TOOL-HEAD-{i} {} TOOL-TAIL-{i}", "日本語ペイロード。".repeat(160)),
                }),
            ),
            _ => (
                TurnItemKind::AssistantMessage,
                json!({
                    "text": format!("MSG-HEAD-{i} {} MSG-TAIL-{i}", "マルチバイト応答本文。".repeat(150)),
                }),
            ),
        };
        let item = store
            .append_turn_item(NewTurnItem {
                thread_id,
                run_id,
                kind,
                summary: Some(format!("item {i}")),
                payload,
                searchable_text: None,
            })
            .await
            .unwrap();
        inserted_ids.push(item.id);
    }

    // Raw MCP response text for thread_read must be valid JSON <= 8,192 bytes.
    let rpc = json_req(
        &app,
        Method::POST,
        "/mcp",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "thread_read",
                "arguments": {"thread_id": thread_id, "limit": 50}
            }
        })),
    )
    .await;
    assert_ne!(rpc["result"]["isError"], true, "{rpc}");
    let raw_text = rpc["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        raw_text.len() <= 8_192,
        "serialized thread_read exceeded 8192 bytes: {} bytes",
        raw_text.len()
    );
    let parsed: Value = serde_json::from_str(raw_text).unwrap();
    assert_eq!(parsed["truncated"], true);
    assert_eq!(parsed["total_items"], 50);
    assert!(parsed["original_bytes"].as_u64().unwrap() > 8_192);
    let returned_items = parsed["items"].as_array().unwrap();
    assert!(!returned_items.is_empty());
    for item in returned_items {
        assert!(
            item["payload"].is_object(),
            "payload must remain valid JSON object: {item}"
        );
    }
    let next_cursor = parsed["next_before_ordinal"]
        .as_i64()
        .expect("expected next_before_ordinal cursor");

    // Paging backward with before_ordinal also respects the 8,192-byte cap.
    let page2_rpc = json_req(
        &app,
        Method::POST,
        "/mcp",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "thread_read",
                "arguments": {
                    "thread_id": thread_id,
                    "limit": 20,
                    "before_ordinal": next_cursor
                }
            }
        })),
    )
    .await;
    assert_ne!(page2_rpc["result"]["isError"], true, "{page2_rpc}");
    let page2_text = page2_rpc["result"]["content"][0]["text"].as_str().unwrap();
    assert!(page2_text.len() <= 8_192);
    let page2: Value = serde_json::from_str(page2_text).unwrap();
    assert!(
        page2["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["ordinal"].as_i64().unwrap() < next_cursor)
    );

    // Refetching an omitted/truncated item by item_id returns its full untruncated payload.
    let full_item = mcp_tool(
        &app,
        "thread_read",
        json!({"thread_id": thread_id, "item_id": inserted_ids[0]}),
    )
    .await;
    assert_eq!(full_item["truncated"], false);
    assert_eq!(full_item["items"].as_array().unwrap().len(), 1);
    let output = full_item["items"][0]["payload"]["output"].as_str().unwrap();
    assert!(output.contains("HEAD-0"));
    assert!(output.contains("error[E0308]: mismatch-0"));
    assert!(output.contains("TAIL-0"));
    assert!(output.len() > 4_000);
}
