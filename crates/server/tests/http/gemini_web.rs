use crate::common::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use t3_core::{
    ProviderId, RunStatus, ServerConfig, Store, ThreadStatus, TurnItemKind, WsServerMessage,
};
use t3_server::{ServerState, router};

fn write_ego_fixture(dir: &Path, initial_state: Value) -> (PathBuf, PathBuf) {
    let script_py = dir.join("gemini_web_ego.py");
    std::fs::write(&script_py, include_bytes!("../fixtures/gemini_web_ego.py")).unwrap();

    let state_file = dir.join("ego_state.json");
    std::fs::write(
        &state_file,
        serde_json::to_string_pretty(&initial_state).unwrap(),
    )
    .unwrap();

    let wrapper = dir.join("ego-browser");
    let body = format!(
        "#!/bin/sh\nexport GEMINI_WEB_FIXTURE_STATE=\"{}\"\nexec python3 \"{}\" \"$@\"\n",
        state_file.display(),
        script_py.display()
    );
    std::fs::write(&wrapper, body).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    (wrapper, state_file)
}

fn read_fixture_state(state_file: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(state_file).unwrap()).unwrap()
}

async fn upload_test_png(app: &Router, thread_id: uuid::Uuid) -> Value {
    const BOUNDARY: &str = "gemini-web-image-test";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nsynthetic image fixture";
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"tiny.png\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(PNG);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let response = request(
        app,
        Request::post(format!("/api/attachments?thread_id={thread_id}"))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap()
}

fn gemini_web_config(data_dir: PathBuf, ego_bin: PathBuf) -> ServerConfig {
    let mut cfg = ServerConfig {
        data_dir,
        enabled_providers: vec![ProviderId::Mock, ProviderId::GeminiWeb],
        ..Default::default()
    };
    cfg.providers.ego_browser_bin = Some(ego_bin);
    cfg.providers.gemini_web_poll_ms = Some(20);
    cfg
}

#[tokio::test]
async fn gemini_web_send_persist_restart_and_resume_same_conversation() {
    let tmp = TempDir::new();
    let (ego_bin, state_file) = write_ego_fixture(
        &tmp.0,
        json!({
            "emit_to_stderr": true,
            "next_conversation_url": "https://gemini.google.com/app/conv_abc123",
            "turn_answers": [
                "First Gemini Web answer",
                "Second Gemini Web answer on resumed URL"
            ]
        }),
    );
    let data_dir = tmp.0.join("server");

    // Server instance #1
    let state1 = ServerState::new(
        gemini_web_config(data_dir.clone(), ego_bin.clone()),
        "http://127.0.0.1:3774".into(),
    )
    .unwrap();
    let store1 = state1.store.clone();
    let mut events1 = state1.coordinator.subscribe();
    let app1 = router(state1);

    let providers = json_req(&app1, Method::GET, "/api/providers", None).await;
    let gweb = providers
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider"] == "gemini-web")
        .expect("gemini-web in /api/providers");
    assert_eq!(gweb["available"], true);
    let model_ids: Vec<&str> = gweb["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(model_ids, vec!["auto", "hydrogen", "neon", "carbon"]);
    for model in gweb["models"].as_array().unwrap() {
        let efforts: Vec<&str> = model["effort_levels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e.as_str().unwrap())
            .collect();
        assert_eq!(efforts, vec!["low", "standard", "high"]);
    }

    let thread_id = create_parent(&app1, &tmp.0).await;

    let _ = json_req(
        &app1,
        Method::POST,
        &format!("/api/threads/{thread_id}/messages"),
        Some(json!({
            "prompt": "Turn one question",
            "model_selection": { "provider": "gemini-web", "model": "hydrogen", "effort": "high" }
        })),
    )
    .await;
    wait_for_thread(&mut events1, thread_id, ThreadStatus::Completed).await;

    let items1 = store1.list_turn_items(thread_id, 50, 0).await.unwrap();
    assert!(
        items1
            .iter()
            .any(|i| i.kind == TurnItemKind::AssistantMessage
                && i.payload["text"] == "First Gemini Web answer")
    );
    let thread1 = store1.get_thread(thread_id).await.unwrap();
    assert_eq!(
        thread1.provider_session_id.as_deref(),
        Some("https://gemini.google.com/app/conv_abc123")
    );

    drop(app1);
    drop(events1);
    drop(store1);

    // Server instance #2 on the SAME data_dir (simulating full T3 restart)
    let state2 = ServerState::new(
        gemini_web_config(data_dir, ego_bin),
        "http://127.0.0.1:3774".into(),
    )
    .unwrap();
    let store2 = state2.store.clone();
    let mut events2 = state2.coordinator.subscribe();
    let app2 = router(state2);

    let _ = json_req(
        &app2,
        Method::POST,
        &format!("/api/threads/{thread_id}/messages"),
        Some(json!({
            "prompt": "Turn two follow-up",
            "model_selection": { "provider": "gemini-web", "model": "auto" }
        })),
    )
    .await;
    wait_for_thread(&mut events2, thread_id, ThreadStatus::Completed).await;

    let items2 = store2.list_turn_items(thread_id, 50, 0).await.unwrap();
    assert!(
        items2
            .iter()
            .any(|i| i.kind == TurnItemKind::AssistantMessage
                && i.payload["text"] == "Second Gemini Web answer on resumed URL")
    );

    let fixture_state = read_fixture_state(&state_file);
    let open_calls: Vec<&Value> = fixture_state["calls"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["op"] == "open")
        .collect();
    assert_eq!(open_calls.len(), 2);
    assert_eq!(open_calls[0]["target_url"], "https://gemini.google.com/app");
    assert_eq!(
        open_calls[1]["target_url"],
        "https://gemini.google.com/app/conv_abc123"
    );
    let submit_calls: Vec<&Value> = fixture_state["calls"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["op"] == "submit")
        .collect();
    assert_eq!(submit_calls.len(), 2);
    assert_eq!(submit_calls[0]["model"], "hydrogen");
    assert_eq!(submit_calls[0]["effort"], "high");
}

#[tokio::test]
async fn gemini_web_sends_thread_image_as_a_typed_file_attachment() {
    let tmp = TempDir::new();
    let (ego_bin, state_file) =
        write_ego_fixture(&tmp.0, json!({ "turn_answers": ["Image accepted"] }));
    let state = ServerState::new(
        gemini_web_config(tmp.0.join("server"), ego_bin),
        "http://127.0.0.1:3774".into(),
    )
    .unwrap();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let parent = create_parent(&app, &tmp.0).await;
    let attachment = upload_test_png(&app, parent).await;

    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent}/messages"),
        Some(json!({
            "prompt": "What is in this picture?",
            "attachment_ids": [attachment["id"]],
            "model_selection": { "provider": "gemini-web", "model": "auto" }
        })),
    )
    .await;
    wait_for_thread(&mut events, parent, ThreadStatus::Completed).await;

    let fixture_state = read_fixture_state(&state_file);
    let submit = fixture_state["calls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|call| call["op"] == "submit")
        .unwrap();
    assert_eq!(submit["prompt"], "What is in this picture?");
    assert_eq!(
        submit["images"],
        json!([{
            "name": "image-1.png",
            "mime_type": "image/png",
            "size_bytes": b"\x89PNG\r\n\x1a\nsynthetic image fixture".len()
        }])
    );
}

#[tokio::test]
async fn gemini_web_does_not_submit_when_image_storage_cannot_be_read() {
    let tmp = TempDir::new();
    let (ego_bin, state_file) = write_ego_fixture(&tmp.0, json!({}));
    let state = ServerState::new(
        gemini_web_config(tmp.0.join("server"), ego_bin),
        "http://127.0.0.1:3774".into(),
    )
    .unwrap();
    let store = state.store.clone();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let parent = create_parent(&app, &tmp.0).await;
    let attachment = upload_test_png(&app, parent).await;
    std::fs::remove_file(attachment["storage_path"].as_str().unwrap()).unwrap();

    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent}/messages"),
        Some(json!({
            "prompt": "Describe this missing picture",
            "attachment_ids": [attachment["id"]],
            "model_selection": { "provider": "gemini-web", "model": "auto" }
        })),
    )
    .await;
    wait_for_thread(&mut events, parent, ThreadStatus::Failed).await;

    let runs = store.list_runs(parent).await.unwrap();
    assert!(runs.iter().any(|run| {
        run.error_message
            .as_deref()
            .unwrap_or("")
            .contains("tiny.png")
    }));
    assert!(read_fixture_state(&state_file)["calls"].is_null());
}

#[tokio::test]
async fn gemini_web_reconciles_uncertain_submission_without_duplicate_send() {
    let tmp = TempDir::new();
    let (ego_bin, state_file) = write_ego_fixture(
        &tmp.0,
        json!({
            "submit_error_after_deliver": true,
            "reconciled_answer": "Delivered once and reconciled"
        }),
    );
    let state = ServerState::new(
        gemini_web_config(tmp.0.join("server"), ego_bin),
        "http://127.0.0.1:3774".into(),
    )
    .unwrap();
    let store = state.store.clone();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let parent = create_parent(&app, &tmp.0).await;

    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent}/messages"),
        Some(json!({
            "prompt": "Check reconciliation",
            "model_selection": { "provider": "gemini-web", "model": "fast" }
        })),
    )
    .await;
    wait_for_thread(&mut events, parent, ThreadStatus::Completed).await;

    let items = store.list_turn_items(parent, 50, 0).await.unwrap();
    assert!(
        items
            .iter()
            .any(|i| i.kind == TurnItemKind::AssistantMessage
                && i.payload["text"] == "Delivered once and reconciled")
    );
    let fixture_state = read_fixture_state(&state_file);
    assert_eq!(fixture_state["submit_count"], 1);
}

#[tokio::test]
async fn gemini_web_interrupt_stops_only_matching_conversation() {
    let tmp = TempDir::new();
    let (ego_bin, state_file) = write_ego_fixture(
        &tmp.0,
        json!({
            "hold_responding": true,
            "next_conversation_url": "https://gemini.google.com/app/conv_interrupt_1"
        }),
    );
    let state = ServerState::new(
        gemini_web_config(tmp.0.join("server"), ego_bin),
        "http://127.0.0.1:3774".into(),
    )
    .unwrap();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let parent = create_parent(&app, &tmp.0).await;

    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent}/messages"),
        Some(json!({
            "prompt": "Long streaming response",
            "model_selection": { "provider": "gemini-web", "model": "auto" }
        })),
    )
    .await;

    // The server records the conversation URL after the submit RPC returns and
    // before it starts polling, so the first poll call marks the URL as known.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let state_json = read_fixture_state(&state_file);
            let polled = state_json["calls"]
                .as_array()
                .is_some_and(|calls| calls.iter().any(|c| c["op"] == "poll"));
            if polled {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();

    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent}/interrupt"),
        None,
    )
    .await;

    wait_for_ws_event(&mut events, Duration::from_secs(10), |msg| {
        matches!(
            msg,
            WsServerMessage::RunStatusChanged {
                thread_id,
                status: RunStatus::Cancelled,
                ..
            } if *thread_id == parent
        )
    })
    .await;

    let fixture_state = read_fixture_state(&state_file);
    assert_eq!(fixture_state["stopped_clicked"], true);
    let stop_call = fixture_state["calls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["op"] == "stop")
        .expect("stop RPC recorded");
    assert_eq!(
        stop_call["expected_url"],
        "https://gemini.google.com/app/conv_interrupt_1"
    );
}

#[tokio::test]
async fn gemini_web_surfaces_structured_block_reasons() {
    for (fixture_patch, expected_fragment) in [
        (
            json!({ "fail_submit_error": "Error: A browser permission prompt for notifications has appeared.\nThe user now controls this task space." }),
            "notifications",
        ),
        (json!({ "login_detected": true }), "ログイン"),
        (
            json!({ "usage_limit_text": "You have reached your usage limit" }),
            "利用上限",
        ),
        (
            json!({ "has_editor": false, "dom_issue": "composer editor missing" }),
            "画面要素",
        ),
    ] {
        let tmp = TempDir::new();
        let (ego_bin, _) = write_ego_fixture(&tmp.0, fixture_patch);
        let state = ServerState::new(
            gemini_web_config(tmp.0.join("server"), ego_bin),
            "http://127.0.0.1:3774".into(),
        )
        .unwrap();
        let store = state.store.clone();
        let mut events = state.coordinator.subscribe();
        let app = router(state);
        let parent = create_parent(&app, &tmp.0).await;

        let _ = json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{parent}/messages"),
            Some(json!({
                "prompt": "Blocked check",
                "model_selection": { "provider": "gemini-web", "model": "auto" }
            })),
        )
        .await;
        wait_for_thread(&mut events, parent, ThreadStatus::Failed).await;

        let runs = store.list_runs(parent).await.unwrap();
        let err = runs[0].error_message.as_deref().unwrap_or("");
        assert!(
            err.contains(expected_fragment),
            "expected '{expected_fragment}' in '{err}'"
        );
    }
}

#[tokio::test]
async fn gemini_web_tool_loop_reads_workspace_prevents_replay_and_guards_stale_conversation() {
    let tmp = TempDir::new();
    std::fs::write(tmp.0.join("note.txt"), "secret-workspace-line\n").unwrap();

    let tool_block =
        "確認します。\n```t3-tool\n{\"tool\":\"read_file\",\"args\":{\"path\":\"note.txt\"}}\n```";
    let (ego_bin, state_file) = write_ego_fixture(
        &tmp.0,
        json!({
            "next_conversation_url": "https://gemini.google.com/app/conv_tools",
            "turn_answers": [
                tool_block,
                tool_block
            ],
            "answer_after_tool": "Read note.txt: secret-workspace-line"
        }),
    );

    let state = ServerState::new(
        gemini_web_config(tmp.0.join("server"), ego_bin),
        "http://127.0.0.1:3774".into(),
    )
    .unwrap();
    let store = state.store.clone();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let parent = create_parent(&app, &tmp.0).await;

    // Turn 1: executes read_file tool once and receives final answer
    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent}/messages"),
        Some(json!({
            "prompt": "--tools note.txt を読んで",
            "model_selection": { "provider": "gemini-web", "model": "auto" }
        })),
    )
    .await;
    wait_for_thread(&mut events, parent, ThreadStatus::Completed).await;

    let items = store.list_turn_items(parent, 50, 0).await.unwrap();
    assert!(
        items
            .iter()
            .any(|i| i.kind == TurnItemKind::ToolCall && i.payload["tool"] == "read_file")
    );
    assert!(
        items
            .iter()
            .any(|i| i.kind == TurnItemKind::ToolResult && i.payload["ok"] == true)
    );
    assert!(
        items
            .iter()
            .any(|i| i.kind == TurnItemKind::AssistantMessage
                && i.payload["text"] == "Read note.txt: secret-workspace-line")
    );
    let session = store.gemini_web_session(parent).await.unwrap().unwrap();
    assert_eq!(session.executed_tool_ids.len(), 1);

    // Turn 2: model emits the exact same tool call again -> TurnToolGate skips re-execution
    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent}/messages"),
        Some(json!({
            "prompt": "もう一回",
            "model_selection": { "provider": "gemini-web", "model": "auto" }
        })),
    )
    .await;
    wait_for_thread(&mut events, parent, ThreadStatus::Completed).await;

    let items2 = store.list_turn_items(parent, 50, 0).await.unwrap();
    assert!(
        items2
            .iter()
            .any(|i| i.kind == TurnItemKind::ToolResult && i.payload["skipped"] == true),
        "expected skipped ToolResult on replay"
    );
    let fixture_state = read_fixture_state(&state_file);
    // Turn 1 submitted initial prompt + tool result (2 submits); Turn 2 submitted only prompt (1 submit) = 3 total
    assert_eq!(fixture_state["submit_count"], 3);

    // Scenario B: conversation switches mid-tool-execution -> stale result is dropped!
    let tmp_stale = TempDir::new();
    std::fs::write(tmp_stale.0.join("note.txt"), "stale-check\n").unwrap();
    let (ego_bin_stale, state_file_stale) = write_ego_fixture(
        &tmp_stale.0,
        json!({
            "next_conversation_url": "https://gemini.google.com/app/conv_original",
            "turn_answers": [tool_block],
            "switch_url_after_tool_answer": "https://gemini.google.com/app/conv_other"
        }),
    );
    let state_stale = ServerState::new(
        gemini_web_config(tmp_stale.0.join("server"), ego_bin_stale),
        "http://127.0.0.1:3774".into(),
    )
    .unwrap();
    let mut events_stale = state_stale.coordinator.subscribe();
    let app_stale = router(state_stale);
    let parent_stale = create_parent(&app_stale, &tmp_stale.0).await;

    let _ = json_req(
        &app_stale,
        Method::POST,
        &format!("/api/threads/{parent_stale}/messages"),
        Some(json!({
            "prompt": "--tools note.txt を読んで",
            "model_selection": { "provider": "gemini-web", "model": "auto" }
        })),
    )
    .await;
    wait_for_thread(&mut events_stale, parent_stale, ThreadStatus::Failed).await;

    let stale_state = read_fixture_state(&state_file_stale);
    // Must NOT post the tool result into conv_other (only the initial submit happened)
    assert_eq!(stale_state["submit_count"], 1);
}
