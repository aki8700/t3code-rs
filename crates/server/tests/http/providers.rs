use crate::common::*;
use axum::http::Method;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use t3_core::{
    NewTurnItem, ProviderId, RunStatus, ServerConfig, Store, ThreadStatus, TurnItemKind,
    WsServerMessage,
};
use t3_server::{ServerState, router};
use uuid::Uuid;

/// Writes the transcript Claude keeps for `session`, so the pre-resume check accepts it.
fn claude_transcript(home: &Path, workspace: &Path, session: &str) {
    let workspace = std::fs::canonicalize(workspace).unwrap();
    let project: String = workspace
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let dir = home.join(".claude").join("projects").join(project);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{session}.jsonl")),
        "{\"type\":\"user\",\"uuid\":\"fixture-message\"}\n",
    )
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_fake_cli_answers_normal_and_swarm_worker_runs() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new();
    let driver = tmp.0.join("fixture-agy");
    std::fs::write(
        &driver,
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = --version ]; then
  printf '%s\n' 'agy 1.5.20'
  exit 0
fi
printf '%s\n' "$*" >> agy-argv.txt
case " $* " in *" --output-format stream-json "*) ;; *) exit 21 ;; esac
case " $* " in
  *" --model gemini-4-hydrogen-medium "*) ;;
  *" --model gemini-4-neon "*) case " $* " in *" --effort xhigh "*) ;; *) exit 28 ;; esac ;;
  *" --model gemini-pro-orchestrator-neon "*) case " $* " in *" --effort "*) exit 27 ;; esac ;;
  *) exit 22 ;;
esac
case " $* " in *" --mode default "*) ;; *) exit 25 ;; esac
if [ "${T3_MCP_TOKEN+x}" = x ]; then exit 26; fi
case " $* " in *" --print "*) ;; *) exit 23 ;; esac
printf '%s\n' '{"event":"init","conversation_id":"fixture-agy"}'
printf '%s\n' '{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"agent_response","text_delta":"agy fake answer"}}'
printf '%s\n' '{"event":"result","result":{"conversation_id":"fixture-agy","status":"SUCCESS","response":"agy fake answer","usage":{"input_tokens":7,"output_tokens":4}}}'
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
    let store = state.store.clone();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let providers = json_req(&app, Method::GET, "/api/providers", None).await;
    let agy = providers
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["provider"] == "antigravity")
        .unwrap();
    assert_eq!(agy["available"], true);
    assert!(
        agy["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model["id"] == "gemini-4-hydrogen-medium")
    );
    let model_ids = agy["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        model_ids,
        [
            "gemini-4-hydrogen-medium",
            "gemini-4-carbon-medium",
            "gemini-4-neon-high",
            "gemini-pro-orchestrator-neon",
            "gemini-pro-orchestrator-neon-hydrogen"
        ]
    );
    assert!(agy["models"].as_array().unwrap().iter().any(|model| {
        model["id"] == "gemini-pro-orchestrator-neon"
            && model["label"] == "Orchestrator (Neon)"
            && model["effort_levels"].as_array().unwrap().is_empty()
    }));
    let models = agy["models"].as_array().unwrap();
    assert!(
        models
            .iter()
            .all(|model| model["context_window"] == 512_000)
    );
    for (id, default, levels) in [
        (
            "gemini-4-hydrogen-medium",
            "medium",
            &["low", "medium", "high", "xhigh"][..],
        ),
        (
            "gemini-4-carbon-medium",
            "medium",
            &["low", "medium", "high"][..],
        ),
        (
            "gemini-4-neon-high",
            "high",
            &["low", "medium", "high", "xhigh"][..],
        ),
    ] {
        let model = models.iter().find(|model| model["id"] == id).unwrap();
        assert_eq!(model["effort_levels"], json!(levels), "{id}");
        assert_eq!(model["default_effort"], default, "{id}");
    }
    let project = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title":"Antigravity fixture", "workspace_root":tmp.0})),
    )
    .await;
    let thread = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id":project["id"],
            "title":"Antigravity API fixture",
            "model_selection":{"provider":"antigravity","model":"gemini-4-neon-high"}
        })),
    )
    .await;
    let thread_id: Uuid = serde_json::from_value(thread["id"].clone()).unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{thread_id}/messages"),
        Some(json!({
            "prompt":"answer through agy",
            "model_selection":{"provider":"antigravity","model":"gemini-4-neon-high","effort":"xhigh"}
        })),
    )
    .await;
    wait_for_thread(&mut events, thread_id, ThreadStatus::Completed).await;
    let runs = store.list_runs(thread_id).await.unwrap();
    assert_eq!(runs[0].provider, ProviderId::Antigravity);
    assert_eq!(runs[0].effort.as_deref(), Some("xhigh"));
    let items = store.list_turn_items(thread_id, 100, 0).await.unwrap();
    assert!(
        items
            .iter()
            .any(|item| item.payload["text"] == "agy fake answer")
    );

    let parent = create_parent(&app, &tmp.0).await;
    let member = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent}/swarm/workers"),
        Some(json!({
            "name":"agy-worker",
            "brief":"answer through the official CLI fixture",
            "provider":"antigravity",
            "model":"gemini-pro-orchestrator-neon",
            "isolation":"shared"
        })),
    )
    .await;
    let worker_id: Uuid = serde_json::from_value(member["thread_id"].clone()).unwrap();
    wait_for_thread(&mut events, worker_id, ThreadStatus::Completed).await;
    let runs = store.list_runs(worker_id).await.unwrap();
    assert_eq!(runs[0].provider, ProviderId::Antigravity);
    let items = store.list_turn_items(worker_id, 100, 0).await.unwrap();
    assert!(
        items
            .iter()
            .any(|item| item.payload["text"] == "agy fake answer")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn claude_follow_up_resumes_only_a_session_with_a_transcript() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new();
    let driver = tmp.0.join("fixture-claude");
    std::fs::write(
        &driver,
        r#"#!/bin/sh
set -eu
IFS= read -r line
printf '%s\n' "$line" >> stdin.jsonl
printf '%s\n' "$*" >> argv.txt
printf '%s\n' '{"type":"system","subtype":"init","session_id":"fixture-session"}'
printf '%s\n' '{"type":"result","subtype":"success","result":"fixture complete"}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Claude],
        ..Default::default()
    };
    config.providers.claude_bin = driver;
    let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
    let home = tmp.0.join("home");
    state.coordinator.set_session_home(Some(home.clone()));
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let project = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Resume fixture", "workspace_root": tmp.0})),
    )
    .await;
    json_req(
        &app,
        Method::PATCH,
        &format!("/api/projects/{}", project["id"].as_str().unwrap()),
        Some(json!({"instructions": "Project instruction fixture."})),
    )
    .await;
    let thread = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": project["id"],
            "title": "Resume fixture",
            "model_selection": {"provider": "claude", "model": "fixture"}
        })),
    )
    .await;
    let id = thread["id"].as_str().unwrap();
    let id: Uuid = id.parse().unwrap();
    for prompt in ["first", "second"] {
        json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/messages"),
            Some(json!({"prompt": prompt})),
        )
        .await;
        wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    }
    claude_transcript(&home, &tmp.0, "fixture-session");
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt": "third"})),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;

    let argv = std::fs::read_to_string(tmp.0.join("argv.txt")).unwrap();
    let argv: Vec<_> = argv.lines().collect();
    assert!(!argv[0].contains("--resume"));
    // No transcript: the stored session is not passed on, and the new session gets the
    // project instructions and a handoff of the previous run.
    assert!(!argv[1].contains("--resume"), "{}", argv[1]);
    assert!(argv[2].contains("--resume fixture-session"), "{}", argv[2]);
    let input = std::fs::read_to_string(tmp.0.join("stdin.jsonl")).unwrap();
    let messages: Vec<Value> = input
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let second = messages[1]["message"]["content"].as_str().unwrap();
    assert!(second.starts_with("Project instructions:\nProject instruction fixture."));
    assert!(second.contains("Context from the previous run:"));
    assert!(second.ends_with("Current request:\nsecond"));
    assert_eq!(messages[2]["message"]["content"], "third");
}

#[cfg(unix)]
#[tokio::test]
async fn t3_74_http_handoff_capture() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    let driver = tmp.0.join("fixture-claude");
    let capture = tmp.0.join("inputs.jsonl");
    std::fs::write(
        &driver,
        format!(
            r#"#!/bin/sh
set -eu
IFS= read -r line
printf '%s\n' "$line" >> "{}"
printf '%s\n' "$*" >> "{}"
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"fixture-session"}}'
printf '%s\n' '{{"type":"result","subtype":"success","result":"fixture complete"}}'
"#,
            capture.display(),
            tmp.0.join("argv.txt").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();

    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Claude],
        ..Default::default()
    };
    config.providers.claude_bin = driver.clone();
    let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
    let home = tmp.0.join("home");
    state.coordinator.set_session_home(Some(home.clone()));
    let store = state.store.clone();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let project = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title":"T3-74 capture", "workspace_root":workspace})),
    )
    .await;
    let pid = project["id"].as_str().unwrap();
    json_req(
        &app,
        Method::PATCH,
        &format!("/api/projects/{pid}"),
        Some(json!({"instructions":"日本語で回答し、制約を維持する。"})),
    )
    .await;

    // A native resume must send only the new request, with no handoff prefix.
    let native = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id":pid, "title":"T3-74 native", "model_selection":{"provider":"claude","model":"fixture"}
        })),
    )
    .await;
    let native_id: Uuid = native["id"].as_str().unwrap().parse().unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{native_id}/messages"),
        Some(json!({"prompt":"native first"})),
    )
    .await;
    wait_for_thread(&mut events, native_id, ThreadStatus::Completed).await;
    claude_transcript(&home, &workspace, "fixture-session");
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{native_id}/messages"),
        Some(json!({"prompt":"native continuation"})),
    )
    .await;
    wait_for_thread(&mut events, native_id, ThreadStatus::Completed).await;
    let native_lines: Vec<Value> = std::fs::read_to_string(&capture)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let native_content = native_lines[1]["message"]["content"].as_str().unwrap();
    assert_eq!(native_content, "native continuation");
    assert!(!native_content.contains("Context from the previous run:"));
    assert!(
        std::fs::read_to_string(tmp.0.join("argv.txt"))
            .unwrap_or_default()
            .contains("--resume fixture-session")
    );

    for (kind, repeated) in [("repeat", true), ("control", false)] {
        for branch in ["model-switch", "missing-session"] {
            if branch == "missing-session" {
                let physical_workspace = std::fs::canonicalize(&workspace).unwrap();
                let project_key: String = physical_workspace
                    .to_string_lossy()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect();
                let _ = std::fs::remove_dir_all(
                    home.join(".claude").join("projects").join(project_key),
                );
            }
            let thread = json_req(
                &app,
                Method::POST,
                "/api/threads",
                Some(json!({
                    "project_id":pid, "title":format!("T3-74 {kind} {branch}"),
                    "model_selection":{"provider":"claude","model":"fixture"}
                })),
            )
            .await;
            let id: Uuid = thread["id"].as_str().unwrap().parse().unwrap();
            json_req(
                &app,
                Method::POST,
                &format!("/api/threads/{id}/messages"),
                Some(json!({"prompt":"fixed conversation starts"})),
            )
            .await;
            wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
            let prior_run = store
                .list_runs(id)
                .await
                .unwrap()
                .into_iter()
                .next()
                .unwrap();

            // Seed identical older history rows. The same fixed conversation and final turn
            // are queued over HTTP, and the fake CLI input is captured below.
            for n in 0..110 {
                store
                    .append_turn_item(NewTurnItem {
                        thread_id: id,
                        run_id: prior_run.id,
                        kind: TurnItemKind::AssistantMessage,
                        summary: None,
                        payload: json!({"text":format!("OLD_{n}")}),
                        searchable_text: None,
                    })
                    .await
                    .unwrap();
            }
            for n in 0..20 {
                store.append_turn_item(NewTurnItem {
                    thread_id:id, run_id:prior_run.id, kind:TurnItemKind::FileChange,
                    summary:None, payload:json!({"path":if repeated {"src/repeated.rs".to_owned()} else {format!("src/change-{n}.rs")}}), searchable_text:None,
                }).await.unwrap();
                store.append_turn_item(NewTurnItem {
                    thread_id:id, run_id:prior_run.id, kind:TurnItemKind::CommandExecution,
                    summary:None, payload:json!({"command":if repeated {"cargo verify".to_owned()} else {format!("cargo verify-{n}")}, "exit_code":0}), searchable_text:None,
                }).await.unwrap();
            }
            for (kind, payload) in [
                (
                    TurnItemKind::UserMessage,
                    json!({"text":format!("日本語のタスクと制約。USER_HEAD {} USER_TAIL", "制約です。".repeat(180))}),
                ),
                (
                    TurnItemKind::AssistantMessage,
                    json!({"text":"LATEST_ASSISTANT"}),
                ),
                (
                    TurnItemKind::ToolResult,
                    json!({"status":"failed", "error":"LATEST_ERROR_154 [REDACTED]"}),
                ),
                (
                    TurnItemKind::CommandExecution,
                    json!({"command":"cargo test --workspace", "exit_code":101}),
                ),
                (
                    TurnItemKind::CommandExecution,
                    json!({"command":"cargo test --workspace", "exit_code":0}),
                ),
            ] {
                store
                    .append_turn_item(NewTurnItem {
                        thread_id: id,
                        run_id: prior_run.id,
                        kind,
                        summary: None,
                        payload,
                        searchable_text: None,
                    })
                    .await
                    .unwrap();
            }

            for prompt in [
                "Task: preserve the Japanese request. Constraint: keep USER_HEAD and USER_TAIL in context.",
                "Task: continue the same migration. Constraint: preserve the Japanese request and prior decisions.",
                "Task: verify the migration. Constraint: keep all requirements intact.",
            ] {
                json_req(
                    &app,
                    Method::POST,
                    &format!("/api/threads/{id}/messages"),
                    Some(json!({"prompt":prompt})),
                )
                .await;
                wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
            }
            let before = std::fs::read_to_string(&capture).unwrap().lines().count();
            let mut message = json!({"prompt":"最新の制約に従って続ける"});
            if branch == "model-switch" {
                message["model_selection"] =
                    json!({"provider":"claude", "model":"fixture-switched"});
            }
            json_req(
                &app,
                Method::POST,
                &format!("/api/threads/{id}/messages"),
                Some(message),
            )
            .await;
            wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
            let lines: Vec<Value> = std::fs::read_to_string(&capture)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let content = lines[before]["message"]["content"].as_str().unwrap();
            assert!(
                content.contains("Context from the previous run:"),
                "{kind}/{branch}: {content}"
            );
            assert!(content.contains("Current request:\n最新の制約に従って続ける"));
            let args = std::fs::read_to_string(tmp.0.join("argv.txt")).unwrap();
            let final_args = args.lines().nth(before).unwrap();
            assert!(
                !final_args.contains("--resume"),
                "{kind}/{branch}: {final_args}"
            );
            if branch == "model-switch" {
                assert!(final_args.contains("fixture-switched"), "{final_args}");
            }
            println!(
                "T3_T74_HTTP {kind}/{branch} {}",
                serde_json::to_string(content).unwrap()
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn claude_pstack_slash_keeps_first_turn_context_and_native_resume() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new();
    let driver = tmp.0.join("fixture-claude");
    std::fs::write(
        &driver,
        r#"#!/bin/sh
set -eu
IFS= read -r line
printf '%s\n' "$line" >> stdin.jsonl
printf '%s\n' "$*" >> argv.txt
printf '%s\n' '{"type":"system","subtype":"init","session_id":"fixture-session"}'
printf '%s\n' '{"type":"result","subtype":"success","result":"fixture complete"}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Claude],
        ..Default::default()
    };
    config.providers.claude_bin = driver;
    let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
    let home = tmp.0.join("home");
    claude_transcript(&home, &tmp.0, "fixture-session");
    state.coordinator.set_session_home(Some(home));
    let mut events = state.coordinator.subscribe();
    let store = state.store.clone();
    let app = router(state);
    let project = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({
            "title": "Pstack fixture",
            "workspace_root": tmp.0
        })),
    )
    .await;
    json_req(
        &app,
        Method::PATCH,
        &format!("/api/projects/{}", project["id"].as_str().unwrap()),
        Some(json!({"instructions": "Project instruction fixture."})),
    )
    .await;
    let parent = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": project["id"],
            "title": "Parent fixture",
            "model_selection": {"provider": "claude", "model": "fixture"}
        })),
    )
    .await;
    let fork = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{}/fork", parent["id"].as_str().unwrap()),
        Some(json!({"handoff_summary": "Prior thread fixture."})),
    )
    .await;
    let id: Uuid = fork["id"].as_str().unwrap().parse().unwrap();
    let attachment_id = Uuid::new_v4();
    let attachment_path = tmp.0.join("notes.txt");
    let notes = b"Fixture notes.";
    std::fs::write(&attachment_path, notes).unwrap();
    store
        .save_attachment(t3_core::Attachment {
            id: attachment_id,
            thread_id: Some(id),
            filename: "notes.txt".into(),
            mime_type: "text/plain".into(),
            size_bytes: notes.len() as u64,
            blake3_hash: blake3::hash(notes).to_hex().to_string(),
            storage_path: attachment_path.clone(),
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let help = "/pstack:poteto-help Which skill handles a synthetic task?";
    let mode = "/pstack:poteto-mode Explain the fixture.";
    let verify = "/verify-t3code Check persistence";
    let playbook = "/pstack:create-verification-skill Inspect this fixture";
    for body in [
        json!({"prompt": help, "attachment_ids": [attachment_id]}),
        json!({"prompt": mode}),
        json!({"prompt": "Continue the conversation."}),
        json!({"prompt": verify, "attachment_ids": [attachment_id]}),
        json!({"prompt": playbook, "attachment_ids": [attachment_id]}),
    ] {
        json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/messages"),
            Some(body),
        )
        .await;
        wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    }

    let input = std::fs::read_to_string(tmp.0.join("stdin.jsonl")).unwrap();
    let messages: Vec<Value> = input
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let first = &messages[0]["message"]["content"];
    assert_eq!(first[1], json!({"type": "text", "text": help}), "{first}");
    let context = first[0]["text"].as_str().unwrap();
    assert!(context.contains("Project instructions:\nProject instruction fixture."));
    assert!(context.contains("Context from the previous thread:\nPrior thread fixture."));
    assert!(context.contains(&format!(
        "Attachments (file paths):\n- {}",
        attachment_path.display()
    )));
    assert_eq!(messages[1]["message"]["content"], mode);
    assert_eq!(
        messages[2]["message"]["content"],
        "Continue the conversation."
    );
    for (message, command) in messages[3..].iter().zip([verify, playbook]) {
        let content = &message["message"]["content"];
        assert_eq!(content[1]["text"], command);
        assert!(content[0]["text"].as_str().unwrap().contains("notes.txt"));
    }
    let argv = std::fs::read_to_string(tmp.0.join("argv.txt")).unwrap();
    let mut argv = argv.lines();
    assert!(!argv.next().unwrap().contains("--resume"));
    assert!(argv.next().unwrap().contains("--resume fixture-session"));
    assert!(argv.next().unwrap().contains("--resume fixture-session"));
}

#[cfg(unix)]
#[cfg(unix)]
#[tokio::test]
async fn a_failed_model_override_holds_that_model_and_not_the_threads_own() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    let fake_claude = tmp.0.join("fake-claude");
    std::fs::write(
        &fake_claude,
        r#"#!/bin/sh
IFS= read -r line
printf '%s\n' '{"type":"result","subtype":"error","is_error":true,"result":"Haiku usage limit reached"}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut cfg = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Claude, ProviderId::Mock],
        auto_resume_limited_threads: false,
        rate_limit_max_retries: 0,
        ..Default::default()
    };
    cfg.providers.claude_bin = fake_claude;
    let state = ServerState::new(cfg, "http://127.0.0.1:3774".into()).unwrap();
    let store = state.store.clone();
    let app = router(state);
    let project = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Override", "workspace_root": workspace})),
    )
    .await;
    let thread = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": project["id"],
            "title": "Opus thread",
            "model_selection": {"provider": "claude", "model": "claude-opus-5-5"},
        })),
    )
    .await;
    let id: Uuid = thread["id"].as_str().unwrap().parse().unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({
            "prompt": "hello",
            "model_selection": {"provider": "claude", "model": "claude-haiku-5-5"},
        })),
    )
    .await;
    let detail = wait_for_runs(&app, id, 1).await;
    assert_eq!(detail["runs"][0]["model"], "claude-haiku-5-5");
    let holds = store
        .list_active_provider_holds(chrono::Utc::now())
        .await
        .unwrap();
    let models: Vec<_> = holds.iter().map(|hold| hold.model.as_deref()).collect();
    assert_eq!(models, [Some("claude-haiku-5-5")]);
}

#[tokio::test]
async fn limited_provider_holds_queued_runs_until_reset_while_other_providers_dispatch() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    let reset_at = chrono::Utc::now().timestamp() + 6;
    let fake_claude = tmp.0.join("fake-claude-hold");
    let count_file = tmp.0.join("claude-runs.txt");
    std::fs::write(
        &fake_claude,
        format!(
            r#"#!/bin/sh
IFS= read -r line
printf 'run\n' >> "{count}"
case "$line" in
  *quota-trigger*)
    printf '%s\n' '{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","resetsAt":{reset_at}}}}}'
    exit 0
    ;;
  *)
    printf '%s\n' '{{"type":"system","session_id":"sess-ok"}}'
    printf '%s\n' '{{"type":"result","subtype":"success","result":"done"}}'
    exit 0
    ;;
esac
"#,
            count = count_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    let claude_runs = || {
        std::fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count()
    };

    let mut cfg = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Claude, ProviderId::Mock],
        auto_resume_limited_threads: false,
        ..Default::default()
    };
    cfg.providers.claude_bin = fake_claude;
    let state = ServerState::new(cfg, "http://127.0.0.1:3774".into()).unwrap();
    let app = router(state);
    let proj = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Hold Proj", "workspace_root": workspace})),
    )
    .await;
    let pid = proj["id"].as_str().unwrap();
    let thread = |title: &'static str, provider: &'static str, model: &'static str| {
        let app = app.clone();
        let pid = pid.to_owned();
        async move {
            let thread = json_req(
                &app,
                Method::POST,
                "/api/threads",
                Some(json!({
                    "project_id": pid,
                    "title": title,
                    "model_selection": {"provider": provider, "model": model},
                })),
            )
            .await;
            thread["id"].as_str().unwrap().parse::<Uuid>().unwrap()
        }
    };
    let send = |id: Uuid, prompt: &'static str| {
        let app = app.clone();
        async move {
            json_req(
                &app,
                Method::POST,
                &format!("/api/threads/{id}/messages"),
                Some(json!({"prompt": prompt})),
            )
            .await;
        }
    };

    let limited = thread("Limited", "claude", "claude-opus-5-5").await;
    send(limited, "quota-trigger please").await;
    let detail = wait_for_runs(&app, limited, 1).await;
    assert_eq!(detail["runs"][0]["status"], "rate-limited");
    assert_eq!(
        detail["runs"][0]["error_message"],
        format!("capacity: rate_limit_event (reset_at: {reset_at})")
    );
    assert_eq!(claude_runs(), 1);

    let held = thread("Held", "claude", "claude-opus-5-5").await;
    send(held, "next task").await;
    let other = thread("Other provider", "mock", "mock").await;
    send(other, "independent task").await;
    let detail = wait_for_runs(&app, other, 1).await;
    assert_eq!(detail["runs"][0]["status"], "completed");

    let detail = json_req(&app, Method::GET, &format!("/api/threads/{held}"), None).await;
    assert_eq!(detail["runs"][0]["status"], "queued");
    assert_eq!(detail["thread"]["status"], "rate-limited");
    let notices = detail["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "system_notice" && item["payload"]["held_until"].is_string())
        .count();
    assert_eq!(notices, 1, "the held run shows why it waits, once");
    assert_eq!(claude_runs(), 1, "the held run must not reach the CLI");

    let detail = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let detail = json_req(&app, Method::GET, &format!("/api/threads/{held}"), None).await;
            if detail["runs"][0]["status"] == "completed" {
                return detail;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("held run did not dispatch after reset_at");
    assert!(chrono::Utc::now().timestamp() >= reset_at);
    assert_eq!(detail["thread"]["status"], "completed");
    assert_eq!(claude_runs(), 2);
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{limited}"), None).await;
    assert_eq!(detail["runs"][0]["status"], "rate-limited");
}

#[cfg(unix)]
#[tokio::test]
async fn tier4_verify_autofix_loop_and_quota_fallback() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    std::fs::write(workspace.join("a.txt"), "v0\n").unwrap();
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

    // Fake Claude CLI:
    // - On prompt containing "quota-trigger": emits a weekly quota RateLimited error with no side effects.
    // - On normal prompt: modifies a.txt (triggering git tree diff) without creating ok.txt.
    // - On verify auto-fix prompt (contains "verify command"): creates ok.txt so verify_command passes!
    let fake_claude = tmp.0.join("fake-claude-t4");
    let count_file = tmp.0.join("claude-runs.txt");
    std::fs::write(
        &fake_claude,
        format!(
            r#"#!/bin/sh
IFS= read -r line
printf 'run\n' >> "{count}"
case "$line" in
  *quota-trigger*)
    printf '%s\n' '{{"type":"error","error":{{"type":"usage_limit","message":"You have hit your weekly usage limit","reset_at":"2030-01-01T00:00:00Z"}}}}'
    exit 0
    ;;
  *"verify command"*)
    printf 'fixed\n' > ok.txt
    printf '%s\n' '{{"type":"system","session_id":"sess-fix"}}'
    printf '%s\n' '{{"type":"result","subtype":"success","result":"fixed ok.txt"}}'
    exit 0
    ;;
  *)
    printf 'v1\n' > a.txt
    printf '%s\n' '{{"type":"system","session_id":"sess-1"}}'
    printf '%s\n' '{{"type":"result","subtype":"success","result":"edited a.txt"}}'
    exit 0
    ;;
esac
"#,
            count = count_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o700)).unwrap();

    let mut cfg = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Claude, ProviderId::Mock],
        verify_max_auto_fixes: 2,
        fallback_models: vec![t3_core::ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            agent: None,
        }],
        ..Default::default()
    };
    cfg.providers.claude_bin = fake_claude;
    let state = ServerState::new(cfg, "http://127.0.0.1:3774".into()).unwrap();
    let mut events = state.coordinator.subscribe();
    let app = router(state);

    let proj = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Verify Proj", "workspace_root": workspace})),
    )
    .await;
    let pid = proj["id"].as_str().unwrap();
    json_req(
        &app,
        Method::PATCH,
        &format!("/api/projects/{pid}"),
        Some(json!({"verify_command": "test -f ok.txt"})),
    )
    .await;

    // 1. Verify auto-fix loop: run 1 mutates a.txt (fails verify), auto-fix run 2 creates ok.txt and succeeds!
    let thread = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": pid,
            "title": "AutoFix Thread",
            "model_selection": {"provider": "claude", "model": "claude-sonnet-4-5"},
            "runtime_mode": "full-access"
        })),
    )
    .await;
    let tid: Uuid = thread["id"].as_str().unwrap().parse().unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{tid}/messages"),
        Some(json!({"prompt": "edit a.txt"})),
    )
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline && !workspace.join("ok.txt").exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        workspace.join("ok.txt").exists(),
        "auto-fix loop should have created ok.txt"
    );
    // Wait until the auto-fix run settles to Completed.
    let mut detail = Value::Null;
    for _ in 0..60 {
        detail = json_req(&app, Method::GET, &format!("/api/threads/{tid}"), None).await;
        if detail["runs"].as_array().unwrap().len() >= 2
            && detail["thread"]["status"] == "completed"
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(detail["thread"]["status"], "completed");
    assert_eq!(detail["runs"].as_array().unwrap().len(), 2);

    // 2. Quota-exhausted automatic provider fallback: Claude hits weekly limit -> falls back to Mock!
    let fb_thread = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": pid,
            "title": "Fallback Thread",
            "model_selection": {"provider": "claude", "model": "claude-sonnet-4-5"},
            "runtime_mode": "full-access"
        })),
    )
    .await;
    let fb_tid: Uuid = fb_thread["id"].as_str().unwrap().parse().unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{fb_tid}/messages"),
        Some(json!({"prompt": "quota-trigger please answer"})),
    )
    .await;
    wait_for_thread(&mut events, fb_tid, ThreadStatus::Completed).await;
    let fb_detail = json_req(&app, Method::GET, &format!("/api/threads/{fb_tid}"), None).await;
    let fb_runs = fb_detail["runs"].as_array().unwrap();
    assert_eq!(fb_runs.len(), 2);
    assert_eq!(fb_runs[0]["status"], "rate-limited");
    assert_eq!(
        fb_runs[0]["error_message"],
        "usage_limit: You have hit your weekly usage limit (reset_at: 2030-01-01T00:00:00Z)"
    );
    assert_eq!(fb_runs[1]["provider"], "mock");
    assert_eq!(fb_runs[1]["status"], "completed");
}

#[cfg(unix)]
#[tokio::test]
async fn verify_auto_fix_escalates_on_same_result_twice_and_tracks_dead_ends() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new();
    let workspace = tmp.0.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&workspace)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    std::fs::write(workspace.join("a.txt"), "init\n").unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=T3",
        "-c",
        "user.email=t3@example.test",
        "commit",
        "-qm",
        "init",
    ]);

    // Fake Claude CLI mutates `a.txt` differently on every run (so post_tree changes each time!),
    // while the verify command emits the exact same error message (with a different elapsed duration).
    // Even though verify_max_auto_fixes=4, the loop MUST escalate after run 2 (same-result-twice).
    let fake_claude = tmp.0.join("fake-claude-same-err");
    let count_file = tmp.0.join("runs.txt");
    let prompts_file = tmp.0.join("prompts.log");
    std::fs::write(
        &fake_claude,
        format!(
            r#"#!/bin/sh
IFS= read -r line
printf 'run\n' >> "{count}"
printf '%s\n' "$line" >> "{prompts}"
n=$(wc -l < "{count}" | tr -d ' ')
printf 'attempt-%s\n' "$n" > a.txt
printf '%s\n' '{{"type":"system","session_id":"sess-repeat"}}'
printf '%s\n' '{{"type":"result","subtype":"success","result":"tried fix"}}'
exit 0
"#,
            count = count_file.display(),
            prompts = prompts_file.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o700)).unwrap();

    let mut cfg = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Claude],
        verify_max_auto_fixes: 4,
        ..Default::default()
    };
    cfg.providers.claude_bin = fake_claude;
    let state = ServerState::new(cfg, "http://127.0.0.1:3774".into()).unwrap();
    let app = router(state);

    let proj = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "SameResult Proj", "workspace_root": workspace})),
    )
    .await;
    let pid = proj["id"].as_str().unwrap();
    // Emit identical error message with varying elapsed duration (`0.1s` vs `0.2s` etc.)
    let verify_cmd = format!(
        "n=$(wc -l < \"{}\" | tr -d ' '); echo \"error[E0308]: mismatched types in 0.${{n}}s\" >&2; exit 1",
        count_file.display()
    );
    json_req(
        &app,
        Method::PATCH,
        &format!("/api/projects/{pid}"),
        Some(json!({"verify_command": verify_cmd})),
    )
    .await;

    let thread = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": pid,
            "title": "SameResult Thread",
            "model_selection": {"provider": "claude", "model": "claude-sonnet-4-5"},
            "runtime_mode": "full-access"
        })),
    )
    .await;
    let tid: Uuid = thread["id"].as_str().unwrap().parse().unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{tid}/messages"),
        Some(json!({"prompt": "edit a.txt"})),
    )
    .await;

    let mut detail = Value::Null;
    for _ in 0..80 {
        detail = json_req(&app, Method::GET, &format!("/api/threads/{tid}"), None).await;
        if detail["thread"]["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(detail["thread"]["status"], "failed");
    // Run 1 fails verify -> schedules auto-fix attempt 1 (Run 2).
    // Run 2 mutates a.txt differently but hits the same normalized verify error -> escalates immediately!
    // Total runs must be 2 (NOT 5).
    let runs = detail["runs"].as_array().unwrap();
    assert_eq!(
        runs.len(),
        2,
        "expected same-result-twice escalation at run 2, got {} runs",
        runs.len()
    );
    assert!(
        runs[1]["error_message"]
            .as_str()
            .unwrap_or("")
            .contains("repeated the same failure"),
        "expected escalation error message, got: {:?}",
        runs[1]["error_message"]
    );
    let items = detail["items"].as_array().unwrap();
    assert!(
        items.iter().any(|it| {
            it["kind"] == "system_notice" && it["payload"]["reason"] == "same_result_twice"
        }),
        "expected same_result_twice system_notice"
    );
    let prompts = std::fs::read_to_string(&prompts_file).unwrap();
    assert!(prompts.contains("EXPECTED  exit_code=0, timed_out=false"));
    assert!(prompts.contains("SAW       exit_code=Some(1), timed_out=false"));
}

#[cfg(unix)]
#[tokio::test]
async fn resumed_codex_runs_store_the_session_file_delta_not_turn_totals() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new();
    let home = tmp.0.join("home");
    let sessions = home.join(".codex/sessions/2026/11/26");
    std::fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-2026-11-26T10-00-00-codex-cumulative-1.jsonl");
    let driver = tmp.0.join("fixture-codex");
    // `turn.completed` carries the session's running total, as live codex does on resume.
    std::fs::write(
        &driver,
        format!(
            r#"#!/bin/sh
cat > /dev/null
if [ -f '{rollout}' ]; then input=1000; output=100; else input=400; output=40;
  printf '%s\n' '{{"type":"session_meta","payload":{{"id":"codex-cumulative-1"}}}}' > '{rollout}'; fi
printf '{{"type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":%s,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":%s,"reasoning_output_tokens":0,"total_tokens":0}}}}}}}}\n' "$input" "$output" >> '{rollout}'
printf '%s\n' '{{"type":"thread.started","thread_id":"codex-cumulative-1"}}'
printf '{{"type":"turn.completed","usage":{{"input_tokens":%s,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":%s,"reasoning_output_tokens":0}}}}\n' "$input" "$output"
"#,
            rollout = rollout.display()
        ),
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
    state.coordinator.set_session_home(Some(home));
    let store = state.store.clone();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    for prompt in ["first", "second"] {
        json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/messages"),
            Some(json!({
                "prompt": prompt,
                "model_selection": {"provider": "codex", "model": "fixture"}
            })),
        )
        .await;
        wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    }
    let runs = store.list_runs(id).await.unwrap();
    let usage: Vec<_> = runs
        .iter()
        .filter(|run| run.provider == ProviderId::Codex)
        .map(|run| {
            (
                run.provider_session_id.as_deref(),
                run.input_tokens,
                run.output_tokens,
            )
        })
        .collect();
    assert_eq!(
        usage,
        [
            (Some("codex-cumulative-1"), Some(400), Some(40)),
            (Some("codex-cumulative-1"), Some(600), Some(60)),
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn gemini_app_workers_queue_and_report_full_thread_answers() {
    use std::os::unix::fs::PermissionsExt;
    t3_server::gemini_app::WAIT_DIVISOR.store(25, std::sync::atomic::Ordering::Relaxed);
    let tmp = TempDir::new();
    let cua = tmp.0.join("fixture-cua.py");
    std::fs::write(&cua, include_bytes!("../fixtures/gemini_cua.py")).unwrap();
    std::fs::set_permissions(&cua, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut cfg = ServerConfig {
        data_dir: tmp.0.join("server"),
        computer_use_enabled: true,
        enabled_providers: vec![ProviderId::Mock],
        ..Default::default()
    };
    cfg.providers.cua_bin = Some(cua.clone());
    let state = ServerState::new(cfg, "http://127.0.0.1:3774".into()).unwrap();
    let store = state.store.clone();
    let coordinator = state.coordinator.clone();
    let mut events = coordinator.subscribe();
    let app = router(state);
    let parent = create_parent(&app, &tmp.0).await;
    let brief = format!("---\n{}", "長".repeat(4400));
    let mut ids = Vec::new();
    for name in ["one", "two"] {
        let member = json_req(&app, Method::POST, &format!("/api/threads/{parent}/swarm/workers"),
            Some(json!({"name":name,"brief":brief,"provider":"gemini-app","model":"hydrogen","effort":"app","isolation":"worktree"}))).await;
        ids.push(serde_json::from_value::<Uuid>(member["thread_id"].clone()).unwrap());
    }
    let mut completed = std::collections::HashSet::new();
    tokio::time::timeout(Duration::from_secs(110), async {
        while completed.len() < ids.len() {
            if let WsServerMessage::RunStatusChanged {
                thread_id,
                status,
                error,
                ..
            } = events.recv().await.unwrap()
                && ids.contains(&thread_id)
                && status != RunStatus::Queued
            {
                assert_eq!(status, RunStatus::Completed, "{error:?}");
                completed.insert(thread_id);
            }
        }
    })
    .await
    .unwrap();
    let board = store
        .get_swarm_board_by_thread(parent)
        .await
        .unwrap()
        .unwrap();
    for (id, name) in ids.iter().copied().zip(["one", "two"]) {
        let worker = store.get_thread(id).await.unwrap();
        assert!(worker.worktree_path.is_none());
        let runs = store.list_runs(id).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].provider, ProviderId::GeminiApp);
        let items = store.list_turn_items(id, 100, 0).await.unwrap();
        assert!(
            items
                .iter()
                .any(|item| item.payload["text"] == format!("{} @all", "回答".repeat(4000)))
        );
        let report = board.messages.iter().find(|m| m.sender == name).unwrap();
        assert_eq!(report.mentions, ["coordinator"]);
        assert!(report.text.len() <= 4096 && report.text.starts_with("@coordinator [done] 回答"));
    }
    let followup = "@two 次の資料を確認してください";
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent}/swarm/messages"),
        Some(json!({"text":followup})),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(65), async {
        loop {
            if let WsServerMessage::RunStatusChanged {
                thread_id,
                status,
                error,
                ..
            } = events.recv().await.unwrap()
                && thread_id == ids[1]
                && status != RunStatus::Queued
            {
                assert_eq!(status, RunStatus::Completed, "{error:?}");
                break;
            }
        }
    })
    .await
    .unwrap();
    let ax: Value =
        serde_json::from_slice(&std::fs::read(cua.with_extension("json")).unwrap()).unwrap();
    assert_eq!(ax["submitted"], json!([brief, brief, followup]));
    coordinator.interrupt_all().await;
}
