//! Messages sent after a Claude answer while its background tasks still run.
#![cfg(unix)]

use crate::common::*;
use axum::http::Method;
use serde_json::{Value, json};
use std::time::Duration;
use t3_core::{Store, ThreadStatus, TurnItemKind, WsServerMessage};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(10);

/// Shell helpers that print the stream-json lines the Claude CLI emits.
const CLI: &str = r#"#!/bin/sh
if [ "${1:-}" = --version ]; then echo 'claude 2.1.0'; exit 0; fi
say() { printf '%s\n' "$1"; }
answer() {
    say '{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start"}}'
    say '{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"'"$1"'"}}}'
    say '{"type":"result","subtype":"success","result":"'"$1"'","usage":{"input_tokens":10,"output_tokens":1}}'
}
background() { say '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","task_type":"local_bash"}]}'; }
idle() { say '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'; }
IFS= read -r prompt
"#;

fn message(prompt: &str) -> Value {
    json!({"prompt": prompt, "model_selection": {"provider": "claude", "model": "fixture"}})
}

async fn send(app: &TestApp, id: Uuid, body: Value) -> Value {
    app.json(
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(body),
    )
    .await["run_id"]
        .clone()
}

async fn detail(app: &TestApp, id: Uuid) -> Value {
    app.json(Method::GET, &format!("/api/threads/{id}"), None)
        .await
}

async fn wait_for_answer(app: &mut TestApp, text: &str) {
    wait_for_ws_event(&mut app.events, WAIT, |event| {
        matches!(event, WsServerMessage::TurnItemAdded { item, .. }
            if item.kind == TurnItemKind::AssistantMessage && item.payload["text"] == text)
    })
    .await;
}

#[tokio::test]
async fn followup_reaches_the_same_run_and_keeps_the_conversation_order() {
    let (mut app, id) = TestApp::with_claude_script(&format!(
        "{CLI}background\nanswer ANSWER1\nIFS= read -r next || exit 0\nidle\nanswer ANSWER2\n\
         if IFS= read -r extra; then exit 17; fi\n"
    ))
    .await;
    let first = send(&app, id, message("question 1")).await;
    wait_for_answer(&mut app, "ANSWER1").await;
    let between = detail(&app, id).await;
    assert_eq!(between["runs"][0]["status"], "running");
    assert_eq!(between["live"]["assistant"], "", "{}", between["live"]);

    let second = send(&app, id, message("question 2")).await;
    assert_eq!(first, second, "the follow-up must reach the open process");
    let detail = wait_for_runs_settled(&app.app, &mut app.events, id, 1).await;
    assert_eq!(detail["runs"].as_array().unwrap().len(), 1);
    assert_eq!(detail["runs"][0]["status"], "completed");
    assert_eq!(detail["runs"][0]["input_tokens"], 20);
    let conversation: Vec<_> = detail["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| (item["kind"].as_str().unwrap(), item["payload"].clone()))
        .map(|(kind, payload)| format!("{kind}:{}", payload["text"].as_str().unwrap()))
        .collect();
    assert_eq!(
        conversation,
        [
            "user_message:question 1",
            "assistant_message:ANSWER1",
            "user_message:question 2",
            "assistant_message:ANSWER2",
        ]
    );
}

#[tokio::test]
async fn followup_that_needs_a_new_process_is_queued() {
    for change in ["runtime", "interaction", "model", "attachment"] {
        let (mut app, id) = TestApp::with_claude_script(&format!(
            "{CLI}[ -e started ] && {{ answer SECOND; exit 0; }}\ntouch started\n\
             background\nanswer FIRST\n{}\nidle\nanswer DONE\n\
             if IFS= read -r extra; then exit 17; fi\n",
            shell_wait_for_file("release")
        ))
        .await;
        let first = send(&app, id, message("question 1")).await;
        wait_for_answer(&mut app, "FIRST").await;
        let mut next = message("question 2");
        let patch = match change {
            "runtime" => Some(json!({"runtime_mode": "full-access"})),
            "interaction" => Some(json!({"interaction_mode": "plan"})),
            "model" => {
                next["model_selection"]["model"] = json!("other");
                None
            }
            _ => {
                let attachment = Uuid::new_v4();
                let path = app.dir.0.join("note.txt");
                std::fs::write(&path, "note").unwrap();
                app.state
                    .store
                    .save_attachment(t3_core::Attachment {
                        id: attachment,
                        thread_id: Some(id),
                        filename: "note.txt".into(),
                        mime_type: "text/plain".into(),
                        size_bytes: 4,
                        blake3_hash: blake3::hash(b"note").to_hex().to_string(),
                        storage_path: path,
                        created_at: chrono::Utc::now(),
                    })
                    .await
                    .unwrap();
                next["attachment_ids"] = json!([attachment]);
                None
            }
        };
        if let Some(patch) = patch {
            app.json(Method::PATCH, &format!("/api/threads/{id}"), Some(patch))
                .await;
        }
        let second = send(&app, id, next).await;
        assert_ne!(first, second, "{change} change must not be steered");
        std::fs::write(app.dir.0.join("release"), "").unwrap();
        let detail = wait_for_runs_settled(&app.app, &mut app.events, id, 2).await;
        for run in detail["runs"].as_array().unwrap() {
            assert_eq!(run["status"], "completed", "{change}: {run}");
        }
    }
}

#[tokio::test]
async fn stop_ends_a_run_that_waits_for_background_tasks() {
    let (mut app, id) =
        TestApp::with_claude_script(&format!("{CLI}background\nanswer ANSWER1\nsleep 60\n")).await;
    send(&app, id, message("question 1")).await;
    wait_for_answer(&mut app, "ANSWER1").await;
    app.json(Method::POST, &format!("/api/threads/{id}/interrupt"), None)
        .await;
    let detail = wait_for_runs_settled(&app.app, &mut app.events, id, 1).await;
    assert_eq!(detail["runs"][0]["status"], "cancelled");
}

#[tokio::test]
async fn delegated_child_gets_stdin_eof_at_its_first_answer() {
    let (mut app, parent) = TestApp::with_claude_script(&format!(
        "{CLI}background\nanswer CHILD\nif IFS= read -r extra; then exit 17; fi\n"
    ))
    .await;
    let started = app
        .mcp_tool(
            "delegate_task",
            json!({
                "parent_thread_id": parent, "title": "Child", "task": "work",
                "provider": "claude", "model": "fixture", "isolation": "shared"
            }),
        )
        .await;
    let child: Uuid = serde_json::from_value(started["child_thread_id"].clone()).unwrap();
    wait_for_thread_timeout(&mut app.events, child, ThreadStatus::Completed, WAIT).await;
}

#[tokio::test]
async fn swarm_actions_of_an_earlier_answer_survive_a_later_one() {
    let tmp = TempDir::new();
    let (app, id, mut events) = swarm_fixture_with_events(
        &tmp,
        &format!(
            r#"{CLI}
[ -e started ] && {{ answer noted; exit 0; }}
touch started
marker=$(printf '%s' "$prompt" | grep -o 'T3_SWARM_ACTION [0-9a-f-]*' | head -n 1)
background
answer 'planned\n'"$marker"' {{\"tool\":\"swarm_post_message\",\"text\":\"from-first-answer\"}}'
idle
answer finished
if IFS= read -r extra; then exit 17; fi
"#
        ),
    )
    .await;
    start_swarm(&app, id).await;
    wait_for_swarm_message(&app, &mut events, id, "from-first-answer", WAIT).await;
}
