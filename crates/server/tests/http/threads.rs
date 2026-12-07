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
async fn thread_diff_handles_unmanaged_and_broken_workspaces() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let app = router(state);
    let unmanaged = tmp.0.join("unmanaged");
    std::fs::create_dir(&unmanaged).unwrap();
    let unmanaged_id = create_parent(&app, &unmanaged).await;
    let (status, body) = json_response(
        &app,
        Method::GET,
        &format!("/api/threads/{unmanaged_id}/diff"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let summary: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(summary["git_managed"], false);
    assert_eq!(summary["files"], json!([]));

    std::fs::remove_dir(&unmanaged).unwrap();
    let (status, _) = json_response(
        &app,
        Method::GET,
        &format!("/api/threads/{unmanaged_id}/diff"),
        Value::Null,
    )
    .await;
    assert_ne!(status, StatusCode::OK);

    let broken = tmp.0.join("broken");
    std::fs::create_dir(&broken).unwrap();
    std::fs::write(broken.join(".git"), "not a gitdir").unwrap();
    let broken_id = create_parent(&app, &broken).await;
    let (status, _) = json_response(
        &app,
        Method::GET,
        &format!("/api/threads/{broken_id}/diff"),
        Value::Null,
    )
    .await;
    assert_ne!(status, StatusCode::OK);

    let repo = tmp.0.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    let repo_id = create_parent(&app, &repo).await;
    let (status, body) = json_response(
        &app,
        Method::GET,
        &format!("/api/threads/{repo_id}/diff"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let summary: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(summary["git_managed"], true);
    assert_eq!(summary["clean"], true);
}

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

#[cfg(unix)]
#[tokio::test]
async fn antigravity_opt_in_injects_run_token_and_revokes_it_on_completion() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new();
    let driver = tmp.0.join("fixture-agy");
    std::fs::write(
        &driver,
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = --version ]; then printf '%s\n' 'agy 1.5.20'; exit 0; fi
test -n "${T3_SERVER_URL:-}"
test -n "${T3_THREAD_ID:-}"
test -n "${T3_MCP_TOKEN:-}"
printf '%s' "$T3_MCP_TOKEN" > mcp-token
printf '%s\n' '{"event":"init","conversation_id":"fixture-agy"}'
printf '%s\n' '{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"agent_response","text_delta":"active"}}'
while [ ! -f release ]; do sleep 0.02; done
printf '%s\n' '{"event":"result","result":{"conversation_id":"fixture-agy","status":"SUCCESS","response":"complete"}}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Mock, ProviderId::Antigravity],
        ..Default::default()
    };
    config.providers.antigravity_bin = driver;
    let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let defaults = json_req(&app, Method::GET, "/api/settings", None).await;
    assert_eq!(defaults["settings"]["antigravity_mcp_enabled"], false);
    let enabled = json_req(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"antigravity_mcp_enabled":true})),
    )
    .await;
    assert_eq!(enabled["settings"]["antigravity_mcp_enabled"], true);
    let id = create_parent(&app, &tmp.0).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({
            "prompt":"fixture",
            "model_selection":{"provider":"antigravity","model":"gemini-4-hydrogen-medium"}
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
    let call = || {
        request(
            &app,
            Request::post("/mcp")
                .extension(ConnectInfo(SocketAddr::new(LOCAL, 49152)))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("x-t3-thread-id", id.to_string())
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
                ))
                .unwrap(),
        )
    };
    assert_eq!(call().await.status(), StatusCode::OK);
    std::fs::write(tmp.0.join("release"), []).unwrap();
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    assert_eq!(call().await.status(), StatusCode::UNAUTHORIZED);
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

    std::fs::write(workspace.join("a.txt"), "mutated\n").unwrap();
    std::fs::write(workspace.join("extra.txt"), "temp\n").unwrap();
    let rollback = format!("/api/threads/{id}/runs/{run_id}/rollback");
    let preview = json_req(&app, Method::GET, &format!("{rollback}/preview"), None).await;
    for path in ["a.txt", "extra.txt"] {
        assert!(
            preview
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["path"] == path)
        );
    }
    json_req(
        &app,
        Method::POST,
        &rollback,
        Some(json!({"paths":["a.txt"]})),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "initial\n"
    );
    assert!(workspace.join("extra.txt").exists());

    let rb = json_req(&app, Method::POST, &rollback, None).await;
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
