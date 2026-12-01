use crate::common::*;
use axum::{Router, http::Method};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use t3_core::{AuthConfig, RunStatus, ServerConfig, ThreadStatus, WsServerMessage};
use t3_server::router;
use tokio::sync::broadcast;
use uuid::Uuid;

#[tokio::test]
async fn swarm_mock_workers_post_results_and_wake_the_coordinator() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    let thread = format!("/api/threads/{id}");
    let swarm = format!("{thread}/swarm");
    assert_eq!(json_req(&app, Method::GET, &swarm, None).await, Value::Null);
    json_req(
        &app,
        Method::PATCH,
        &thread,
        Some(json!({"interaction_mode":"plan"})),
    )
    .await;
    json_req(
        &app,
        Method::POST,
        &format!("{thread}/messages"),
        Some(json!({"prompt":"/swarm Review the fixture"})),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    let before = mcp_tool(&app, "swarm_status", json!({"thread_id":id})).await;
    assert_eq!(before["board_id"].as_str().unwrap().len(), 36);
    assert!(before.get("messages").is_none());
    let rejected = json_req(&app, Method::POST, "/mcp", Some(json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"swarm_add_worker","arguments":{"thread_id":id,"name":"unsafe","brief":"check","isolation":"worktree"}
        }
    }))).await;
    assert_eq!(rejected["result"]["isError"], true);
    // MockDriver echoes the prompt. The test sends each participant's MCP calls
    // over the same tool endpoint used by the external providers.
    let worker = mcp_tool(&app, "swarm_add_worker", json!({
        "thread_id":id,"name":"reviewer","brief":"Review the fixture","provider":"mock","model":"mock",
    })).await;
    assert_eq!(worker["brief_chars"], 18);
    assert!(worker.get("brief").is_none());
    let worker_id: Uuid = serde_json::from_value(worker["thread_id"].clone()).unwrap();
    let worker_path = format!("/api/threads/{worker_id}");
    wait_for_thread(&mut events, worker_id, ThreadStatus::Completed).await;
    let worker_detail = json_req(&app, Method::GET, &worker_path, None).await;
    assert_eq!(worker_detail["thread"]["parent_thread_id"], json!(id));
    assert_eq!(worker_detail["thread"]["interaction_mode"], "plan");
    assert!(
        worker_detail["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| {
                item["kind"] == "assistant_message"
                    && item["payload"]["text"].as_str().is_some_and(|text| {
                        text.contains("swarm_post_message") && text.contains("Review the fixture")
                    })
            })
    );
    let note = json_req(
        &app,
        Method::POST,
        &format!("{swarm}/messages"),
        Some(json!({"text":"Fixture context from the user"})),
    )
    .await;
    let done = mcp_tool(
        &app,
        "swarm_post_message",
        json!({
            "thread_id":worker_id,"text":"@coordinator [done] Fixture checked",
        }),
    )
    .await;
    assert_eq!(done["woken"], json!(["coordinator"]));
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    let messages = mcp_tool(
        &app,
        "swarm_read_board",
        json!({
            "thread_id":worker_id,
        }),
    )
    .await;
    assert_eq!(messages.as_array().unwrap().len(), 2);
    assert_eq!(messages[0]["sender"], "user");
    assert_eq!(messages[1]["sender"], "reviewer");
    assert_eq!(messages[1]["mentions"], json!(["coordinator"]));
    let after_note = mcp_tool(
        &app,
        "swarm_read_board",
        json!({
            "thread_id":worker_id, "since_seq":note["head_seq"], "limit":1,
        }),
    )
    .await;
    assert_eq!(after_note.as_array().unwrap().len(), 1);
    assert_eq!(after_note[0]["sender"], "reviewer");
    let detail = json_req(&app, Method::GET, &thread, None).await;
    assert_eq!(detail["runs"].as_array().unwrap().len(), 2);
    let prompt = detail["runs"][1]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Fixture context from the user"));
    assert!(prompt.contains("@coordinator [done] Fixture checked"));
    let board = json_req(&app, Method::GET, &format!("{worker_path}/swarm"), None).await;
    assert_eq!(board["board_id"], before["board_id"]);
    assert_eq!(board["members"][0]["last_read_seq"], done["seq"]);
    assert_eq!(board["members"][1]["state"], "waiting");
    let killed = mcp_tool(
        &app,
        "swarm_kill_worker",
        json!({"thread_id":id,"name":"reviewer"}),
    )
    .await;
    assert_eq!(killed["state"], "killed");
    assert!(killed.get("members").is_none());
    json_req(
        &app,
        Method::POST,
        &format!("{swarm}/messages"),
        Some(json!({"text":"@reviewer Please check again"})),
    )
    .await;
    let detail = json_req(&app, Method::GET, &worker_path, None).await;
    assert_eq!(detail["runs"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn killing_rate_limited_swarm_worker_clears_thread_status() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    let thread = format!("/api/threads/{id}");
    json_req(
        &app,
        Method::PATCH,
        &thread,
        Some(json!({"interaction_mode":"plan"})),
    )
    .await;
    json_req(
        &app,
        Method::POST,
        &format!("{thread}/messages"),
        Some(json!({"prompt":"/swarm inspect workers"})),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;

    let worker = mcp_tool(
        &app,
        "swarm_add_worker",
        json!({"thread_id":id,"name":"limited","brief":"[rate-limit-once]","provider":"mock","model":"mock"}),
    )
    .await;
    let worker_id: Uuid = serde_json::from_value(worker["thread_id"].clone()).unwrap();
    wait_for_thread(&mut events, worker_id, ThreadStatus::RateLimited).await;
    let limited = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{worker_id}"),
        None,
    )
    .await;
    assert_eq!(limited["thread"]["status"], "rate-limited");

    let killed = mcp_tool(
        &app,
        "swarm_kill_worker",
        json!({"thread_id":id,"name":"limited"}),
    )
    .await;
    assert_eq!(killed["state"], "killed");
    let after = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{worker_id}"),
        None,
    )
    .await;
    assert_eq!(after["thread"]["status"], "interrupted");
}

#[tokio::test]
async fn swarm_mcp_status_and_reader_return_compact_truncated_messages() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt":"/swarm inspect board"})),
    )
    .await;

    let long_text = "x".repeat(2_500);
    let mut first_post = Value::Null;
    for index in 0..21 {
        let text = if index == 0 {
            long_text.clone()
        } else {
            format!("post {index}")
        };
        let post = mcp_tool(
            &app,
            "swarm_post_message",
            json!({"thread_id":id,"text":text}),
        )
        .await;
        assert!(post.to_string().len() < 500, "{post}");
        if index == 0 {
            first_post = post;
        }
    }

    let status = mcp_tool(&app, "swarm_status", json!({"thread_id":id})).await;
    assert_eq!(status["message_count"], 21);
    assert!(status.get("messages").is_none());
    assert_eq!(status["worktrees"], json!([]));
    assert_eq!(status["overlaps"], json!([]));
    assert_eq!(
        status["members"][0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["last_read_seq", "model", "name", "provider", "state"]
    );
    let messages = mcp_tool(
        &app,
        "swarm_read_board",
        json!({"thread_id":id,"since_seq":0}),
    )
    .await;
    let messages = messages.as_array().unwrap();
    assert_eq!(messages.len(), 20);
    assert_eq!(messages[0]["text"].as_str().unwrap().len(), 2_000);
    assert_eq!(messages[0]["truncated"], true);

    let full = mcp_tool(
        &app,
        "swarm_read_board",
        json!({"thread_id":id,"seq":first_post["seq"]}),
    )
    .await;
    assert_eq!(full[0]["text"], long_text);
    assert_eq!(full[0]["truncated"], false);
}

#[tokio::test]
async fn swarm_status_counts_killed_members_and_lists_only_live_members() {
    let tmp = TempDir::new();
    git(&tmp.0, &["init", "-q", "--initial-branch=main"]);
    git(&tmp.0, &["config", "user.name", "T3 Test"]);
    git(&tmp.0, &["config", "user.email", "t3@example.test"]);
    std::fs::write(tmp.0.join("base.txt"), "initial\n").unwrap();
    git(&tmp.0, &["add", "."]);
    git(&tmp.0, &["commit", "-qm", "initial"]);
    let app = router(tmp.state(AuthConfig::LocalOnly));
    let id = create_parent(&app, &tmp.0).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt":"/swarm inspect members"})),
    )
    .await;
    wait_for_runs(&app, id, 1).await;

    for name in ["live", "killed-one", "killed-two"] {
        mcp_tool(
            &app,
            "swarm_add_worker",
            json!({"thread_id":id,"name":name,"brief":"check","provider":"mock","model":"mock","isolation":"worktree"}),
        )
        .await;
    }
    for name in ["killed-one", "killed-two"] {
        mcp_tool(
            &app,
            "swarm_kill_worker",
            json!({"thread_id":id,"name":name}),
        )
        .await;
    }

    let status = mcp_tool(&app, "swarm_status", json!({"thread_id":id})).await;
    assert_eq!(status["killed_count"], 2);
    let members = status["members"].as_array().unwrap();
    assert_eq!(members.len(), 2, "{members:?}");
    assert!(members.iter().any(|member| member["name"] == "coordinator"));
    assert!(members.iter().any(|member| member["name"] == "live"));
    assert!(!members.iter().any(|member| member["state"] == "killed"));
    assert!(
        status["worktrees"]
            .as_array()
            .unwrap()
            .iter()
            .all(
                |worktree| worktree["worker"] != "killed-one" && worktree["worker"] != "killed-two"
            )
    );
}

#[tokio::test]
async fn task_and_swarm_status_report_worktree_clashes_and_behind_counts() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir_all(&workspace).unwrap();
    git(&workspace, &["init", "-q", "--initial-branch=main"]);
    git(&workspace, &["config", "user.name", "T3 Test"]);
    git(&workspace, &["config", "user.email", "t3@example.test"]);
    std::fs::write(workspace.join("base.txt"), "initial\n").unwrap();
    git(&workspace, &["add", "."]);
    git(&workspace, &["commit", "-qm", "initial"]);

    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let parent_id = create_parent(&app, &workspace).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent_id}/messages"),
        Some(json!({"prompt":"/swarm inspect worktree clashes"})),
    )
    .await;
    wait_for_thread(&mut events, parent_id, ThreadStatus::Completed).await;

    let add_worker = |name: &str, isolation: &str| {
        mcp_tool(
            &app,
            "swarm_add_worker",
            json!({
                "thread_id":parent_id,"name":name,"brief":"inspect","provider":"mock",
                "model":"mock","isolation":isolation,
            }),
        )
    };
    let swarm_a = add_worker("swarm-a", "worktree").await;
    let swarm_b = add_worker("swarm-b", "worktree").await;
    let _shared = add_worker("shared", "shared").await;
    let swarm_ids = [swarm_a["thread_id"].clone(), swarm_b["thread_id"].clone()]
        .map(|value| serde_json::from_value::<Uuid>(value).unwrap());
    for worker_id in swarm_ids {
        wait_for_thread(&mut events, worker_id, ThreadStatus::Completed).await;
    }
    let worker_path = |id: Uuid| format!("/api/threads/{id}");
    let mut swarm_paths = Vec::new();
    for id in swarm_ids {
        let detail = json_req(&app, Method::GET, &worker_path(id), None).await;
        swarm_paths.push(PathBuf::from(
            detail["thread"]["worktree_path"].as_str().unwrap(),
        ));
    }

    let task_a = mcp_tool(
        &app,
        "delegate_task",
        json!({
            "parent_thread_id":parent_id,"title":"task-a","task":"inspect","provider":"mock",
            "model":"mock","isolation":"worktree","mode":"wait"
        }),
    )
    .await;
    let task_b = mcp_tool(
        &app,
        "delegate_task",
        json!({
            "parent_thread_id":parent_id,"title":"task-b","task":"inspect","provider":"mock",
            "model":"mock","isolation":"worktree","mode":"wait"
        }),
    )
    .await;
    let task_ids = [task_a["task_id"].clone(), task_b["task_id"].clone()]
        .map(|value| serde_json::from_value::<Uuid>(value).unwrap());
    let task_paths = [
        task_a["worktree_path"].as_str().unwrap(),
        task_b["worktree_path"].as_str().unwrap(),
    ]
    .map(PathBuf::from);

    std::fs::write(workspace.join("base-progress.txt"), "advanced\n").unwrap();
    git(&workspace, &["add", "."]);
    git(&workspace, &["commit", "-qm", "advance base"]);
    std::fs::write(swarm_paths[0].join("shared-swarm.txt"), "worker a\n").unwrap();
    git(&swarm_paths[0], &["add", "."]);
    git(&swarm_paths[0], &["commit", "-qm", "swarm a"]);
    std::fs::write(swarm_paths[0].join("dirty-a.txt"), "dirty\n").unwrap();
    std::fs::write(swarm_paths[1].join("shared-swarm.txt"), "worker b\n").unwrap();
    std::fs::write(swarm_paths[1].join("dirty-b.txt"), "dirty\n").unwrap();
    std::fs::write(task_paths[0].join("shared-task.txt"), "task a\n").unwrap();
    git(&task_paths[0], &["add", "."]);
    git(&task_paths[0], &["commit", "-qm", "task a"]);
    std::fs::write(task_paths[1].join("shared-task.txt"), "task b\n").unwrap();

    let swarm = mcp_tool(&app, "swarm_status", json!({"thread_id":parent_id})).await;
    assert_eq!(swarm["worktrees"].as_array().unwrap().len(), 2);
    for worker in swarm["worktrees"].as_array().unwrap() {
        assert_eq!(worker["behind"], 1);
        assert!(
            worker["changed_files"]
                .as_array()
                .unwrap()
                .contains(&json!("shared-swarm.txt"))
        );
    }
    let clash = swarm["overlaps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|overlap| overlap["file"] == "shared-swarm.txt")
        .unwrap();
    assert_eq!(clash["workers"], json!(["swarm-a", "swarm-b"]));
    let from_worker = mcp_tool(&app, "swarm_status", json!({"thread_id":swarm_ids[0]})).await;
    assert_eq!(from_worker["board_id"], swarm["board_id"]);
    assert_eq!(from_worker["overlaps"], swarm["overlaps"]);

    let task = mcp_tool(&app, "task_status", json!({"task_id":task_ids[0]})).await;
    assert_eq!(task["worktree"]["behind"], 1);
    assert!(
        task["worktree"]["changed_files"]
            .as_array()
            .unwrap()
            .contains(&json!("shared-task.txt"))
    );
    let clash = task["overlaps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|overlap| overlap["file"] == "shared-task.txt")
        .unwrap();
    assert_eq!(clash["workers"], json!(["task-a", "task-b"]));
}

#[tokio::test]
async fn coordinator_wake_prompt_excludes_posts_from_the_coordinator() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt":"/swarm coordinate"})),
    )
    .await;

    let worker = mcp_tool(
        &app,
        "swarm_add_worker",
        json!({"thread_id":id,"name":"reviewer","brief":"Review the fixture"}),
    )
    .await;
    let worker_id: Uuid = serde_json::from_value(worker["thread_id"].clone()).unwrap();
    let worker_path = format!("/api/threads/{worker_id}");
    let detail = json_req(&app, Method::GET, &worker_path, None).await;
    assert_eq!(detail["runs"].as_array().unwrap().len(), 1);

    let own_post = "coordinator private context that must not be replayed";
    mcp_tool(
        &app,
        "swarm_post_message",
        json!({"thread_id":id,"text":own_post}),
    )
    .await;
    mcp_tool(
        &app,
        "swarm_post_message",
        json!({"thread_id":worker_id,"text":"@coordinator [done] Fixture checked"}),
    )
    .await;

    let detail = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
            let runs = detail["runs"].as_array().unwrap();
            if runs.len() >= 2 && runs.iter().all(|run| run["status"] != "running") {
                break detail;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("coordinator wake did not finish");
    let prompt = detail["runs"][1]["prompt"].as_str().unwrap();
    assert!(prompt.contains("@coordinator [done] Fixture checked"));
    assert!(
        !prompt.contains(own_post),
        "coordinator's own post was replayed"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn failed_swarm_text_action_is_reported_to_the_coordinator() {
    let tmp = TempDir::new();
    let (app, id) = swarm_text_action_fixture(&tmp, 1).await;
    start_swarm(&app, id).await;
    let detail = wait_for_runs(&app, id, 2).await;
    let runs = detail["runs"].as_array().unwrap();
    assert_eq!(runs[0]["status"], "completed", "{}", runs[0]);
    let messages = mcp_tool(
        &app,
        "swarm_read_board",
        json!({"thread_id":id,"since_seq":0}),
    )
    .await;
    let messages = messages.as_array().unwrap();
    assert!(
        messages.iter().any(|m| m["text"] == "after-failure"),
        "{messages:?}"
    );
    let notice = messages
        .iter()
        .find(|m| m["sender"] == "system")
        .unwrap_or_else(|| panic!("{messages:?}"));
    assert_eq!(notice["mentions"], json!(["coordinator"]));
    let text = notice["text"].as_str().unwrap();
    assert!(text.contains("swarm_add_worker w1"), "{text}");
    assert!(text.contains(&tmp.0.display().to_string()), "{text}");
    assert!(
        runs[1]["prompt"]
            .as_str()
            .unwrap()
            .contains("swarm_add_worker w1")
    );
}

// A coordinator that repeats the same failing action must stop being woken.
#[cfg(unix)]
#[tokio::test]
async fn repeated_failing_swarm_action_stops_at_the_wake_depth_limit() {
    let tmp = TempDir::new();
    let (app, id, mut events) = swarm_text_action_fixture_with_events(&tmp, u32::MAX).await;
    start_swarm(&app, id).await;
    wait_for_ws_event(&mut events, Duration::from_secs(15), |event| {
        matches!(
            event,
            WsServerMessage::SwarmUpdated { board, .. }
                if board
                    .messages
                    .iter()
                    .any(|message| message.text.contains("wake depth limit"))
        )
    })
    .await;
    let detail = wait_for_runs_settled(&app, &mut events, id, 2).await;
    let calls: u32 = std::fs::read_to_string(tmp.0.join("calls"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        (2..=10).contains(&calls),
        "coordinator woken {calls} times; runs={}",
        detail["runs"]
    );
}

// A coordinator that keeps re-waking a worker which never reports must stop at the
// wake depth limit, and the held-back wake must be visible on the board.
#[cfg(unix)]
#[tokio::test]
async fn silent_worker_retry_loop_stops_at_the_wake_depth_limit_and_says_so() {
    let (mut test_app, id) = TestApp::with_claude_script(
        r#"#!/bin/sh
IFS= read -r prompt
echo x >> calls
marker=$(printf '%s' "$prompt" | grep -o 'T3_SWARM_ACTION [0-9a-f-]*' | head -n 1)
case "$prompt" in
  *"You are coordinator."*)
    if [ -f added ]; then
      text="$marker"' {\"tool\":\"swarm_post_message\",\"text\":\"@w1 retry\"}'
    else
      touch added
      text="$marker"' {\"tool\":\"swarm_add_worker\",\"name\":\"w1\",\"brief\":\"x\"}'
    fi ;;
  *) text="nothing to report" ;;
esac
printf '{"type":"result","subtype":"success","result":"%s"}\n' "$text"
"#,
    )
    .await;
    start_swarm(&test_app.app, id).await;
    wait_for_ws_event(&mut test_app.events, Duration::from_secs(15), |event| {
        matches!(
            event,
            WsServerMessage::SwarmUpdated { board, .. }
                if board
                    .messages
                    .iter()
                    .any(|message| message.text.contains("wake depth limit"))
        )
    })
    .await;
    wait_for_runs_settled(&test_app.app, &mut test_app.events, id, 2).await;
    let calls = std::fs::read_to_string(test_app.dir.0.join("calls"))
        .map_or(0, |calls| calls.lines().count());
    assert!((3..=10).contains(&calls), "providers ran {calls} times");
    let messages = test_app
        .mcp_tool(
            "swarm_read_board",
            json!({"thread_id":id,"since_seq":0,"limit":200}),
        )
        .await;
    let held = messages
        .as_array()
        .unwrap()
        .iter()
        .find(|m| {
            m["text"]
                .as_str()
                .is_some_and(|text| text.contains("wake depth limit"))
        })
        .unwrap_or_else(|| panic!("{messages}"));
    assert_eq!(held["sender"], "system");
    assert_eq!(held["mentions"], json!([]));
    assert!(
        held["text"].as_str().unwrap().contains("not woken: w1"),
        "{held}"
    );
}

// A wake run that fails must leave its posts unread so the next wake redelivers them,
// and a wake that completes must not deliver its posts again.
#[cfg(unix)]
#[tokio::test]
async fn failed_wake_run_redelivers_its_posts_on_the_next_wake() {
    let tmp = TempDir::new();
    let (app, id) = swarm_fixture(
        &tmp,
        r#"#!/bin/sh
IFS= read -r prompt
case "$prompt" in
  *"Unread swarm board posts"*)
    if [ ! -f failed ]; then touch failed; echo "boom" >&2; exit 1; fi ;;
esac
printf '{"type":"result","subtype":"success","result":"noted"}\n'
"#,
    )
    .await;
    start_swarm(&app, id).await;
    wait_for_runs(&app, id, 1).await;
    let worker = mcp_tool(
        &app,
        "swarm_add_worker",
        json!({
            "thread_id":id,"name":"w1","brief":"check","provider":"mock","model":"mock",
        }),
    )
    .await;
    let worker_id = worker["thread_id"].clone();
    let post = |text: &'static str| {
        let app = app.clone();
        let worker_id = worker_id.clone();
        async move {
            mcp_tool(
                &app,
                "swarm_post_message",
                json!({"thread_id":worker_id,"text":text}),
            )
            .await
        }
    };
    post("@coordinator [done] first").await;
    let detail = wait_for_runs(&app, id, 2).await;
    assert_ne!(
        detail["runs"][1]["status"], "completed",
        "{}",
        detail["runs"][1]
    );
    post("@coordinator second").await;
    let detail = wait_for_runs(&app, id, 3).await;
    let run = &detail["runs"][2];
    assert_eq!(run["status"], "completed", "{run}");
    let prompt = run["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("[done] first") && prompt.contains("second"),
        "{prompt}"
    );
    let third = post("@coordinator third").await;
    let detail = wait_for_runs(&app, id, 4).await;
    let prompt = detail["runs"][3]["prompt"].as_str().unwrap();
    assert!(prompt.contains("third"), "{prompt}");
    assert!(
        !prompt.contains("first") && !prompt.contains("second"),
        "{prompt}"
    );
    let board = json_req(&app, Method::GET, &format!("/api/threads/{id}/swarm"), None).await;
    assert_eq!(board["members"][0]["last_read_seq"], third["seq"]);
}

#[cfg(unix)]
#[tokio::test]
async fn queued_wake_after_failure_replays_and_acks_all_unread_posts() {
    let tmp = TempDir::new();
    let (app, id) = swarm_fixture(
        &tmp,
        r#"#!/bin/sh
IFS= read -r prompt
case "$prompt" in
  *"Unread swarm board posts"*)
    n=$(cat wake_calls 2>/dev/null || echo 0); n=$((n + 1)); echo "$n" > wake_calls
    if [ "$n" -eq 1 ]; then
      touch first-wake-started
      while [ ! -f release-first-wake ]; do sleep 0.01; done
      echo "boom" >&2
      exit 1
    fi ;;
esac
printf '{"type":"result","subtype":"success","result":"noted"}\n'
"#,
    )
    .await;
    start_swarm(&app, id).await;
    wait_for_runs(&app, id, 1).await;
    let worker = mcp_tool(
        &app,
        "swarm_add_worker",
        json!({
            "thread_id":id,"name":"w1","brief":"check","provider":"mock","model":"mock",
        }),
    )
    .await;
    let worker_id = worker["thread_id"].clone();
    let post = |text: &'static str| {
        let app = app.clone();
        let worker_id = worker_id.clone();
        async move {
            mcp_tool(
                &app,
                "swarm_post_message",
                json!({"thread_id":worker_id,"text":text}),
            )
            .await
        }
    };

    post("@coordinator first").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !tmp.0.join("first-wake-started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first wake did not start");
    post("@coordinator second").await;
    let third = post("@coordinator third").await;
    std::fs::write(tmp.0.join("release-first-wake"), "ready").unwrap();

    let detail = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
            let runs = detail["runs"].as_array().unwrap();
            if runs.len() >= 3
                && runs
                    .iter()
                    .all(|run| !matches!(run["status"].as_str(), Some("running" | "queued")))
            {
                break detail;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("queued wakes did not finish");
    let runs = detail["runs"].as_array().unwrap();
    let wakes = runs
        .iter()
        .filter(|run| run["status"] != "cancelled")
        .filter(|run| {
            run["prompt"]
                .as_str()
                .unwrap()
                .contains("Unread swarm board posts")
        })
        .collect::<Vec<_>>();
    assert_eq!(wakes.len(), 2, "{runs:?}");
    assert_eq!(wakes[0]["status"], "failed");
    assert_eq!(wakes[1]["status"], "completed");
    let prompt = wakes[1]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("first") && prompt.contains("second") && prompt.contains("third"),
        "{prompt}"
    );
    let board = json_req(&app, Method::GET, &format!("/api/threads/{id}/swarm"), None).await;
    assert_eq!(board["members"][0]["last_read_seq"], third["seq"]);
}

// A wake queued behind a running wake gets only the posts the running one lacks.
#[cfg(unix)]
#[tokio::test]
async fn wake_queued_behind_a_running_wake_skips_its_posts() {
    let wait_release = shell_wait_for_file("release-first-wake");
    let script = format!(
        r#"#!/bin/sh
IFS= read -r prompt
case "$prompt" in *"first"*) touch first-wake-started; {wait_release} ;; esac
printf '{{"type":"result","subtype":"success","result":"noted"}}\n'
"#
    );
    let (mut test_app, id) = TestApp::with_claude_script(&script).await;
    start_swarm(&test_app.app, id).await;
    wait_for_runs_settled(&test_app.app, &mut test_app.events, id, 1).await;
    let worker = test_app
        .mcp_tool(
            "swarm_add_worker",
            json!({
                "thread_id":id,"name":"w1","brief":"check","provider":"mock","model":"mock",
            }),
        )
        .await;
    test_app
        .mcp_tool(
            "swarm_post_message",
            json!({"thread_id":worker["thread_id"],"text":"@coordinator first"}),
        )
        .await;
    wait_for_file(
        &test_app.dir.0.join("first-wake-started"),
        Duration::from_secs(5),
    )
    .await;
    test_app
        .mcp_tool(
            "swarm_post_message",
            json!({"thread_id":worker["thread_id"],"text":"@coordinator second"}),
        )
        .await;
    std::fs::write(test_app.dir.0.join("release-first-wake"), "ready").unwrap();
    let detail = wait_for_runs_settled(&test_app.app, &mut test_app.events, id, 3).await;
    assert_eq!(detail["runs"][1]["status"], "completed");
    assert_eq!(detail["runs"][2]["status"], "completed");
    let prompt = detail["runs"][2]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("second") && !prompt.contains("first"),
        "{prompt}"
    );
}

// Posts that arrive while the member is busy share one queued wake, and its completion
// acknowledges all of them.
#[cfg(unix)]
#[tokio::test]
async fn posts_arriving_during_a_running_wake_share_one_queued_wake() {
    let tmp = TempDir::new();
    let (app, id) = swarm_fixture(
        &tmp,
        r#"#!/bin/sh
IFS= read -r prompt
case "$prompt" in *"first"*) touch first-wake-started; while [ ! -f release-first-wake ]; do sleep 0.01; done ;; esac
printf '{"type":"result","subtype":"success","result":"noted"}\n'
"#,
    )
    .await;
    start_swarm(&app, id).await;
    wait_for_runs(&app, id, 1).await;
    let worker = mcp_tool(
        &app,
        "swarm_add_worker",
        json!({
            "thread_id":id,"name":"w1","brief":"check","provider":"mock","model":"mock",
        }),
    )
    .await;
    let post = |text: &str| {
        mcp_tool(
            &app,
            "swarm_post_message",
            json!({"thread_id":worker["thread_id"],"text":text}),
        )
    };
    post("@coordinator first").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !tmp.0.join("first-wake-started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first wake did not start");
    for text in ["@coordinator second", "@coordinator third"] {
        post(text).await;
    }
    let last = post("@coordinator fourth").await;
    std::fs::write(tmp.0.join("release-first-wake"), "ready").unwrap();
    let detail = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
            let runs = detail["runs"].as_array().unwrap();
            if runs
                .iter()
                .all(|run| !matches!(run["status"].as_str(), Some("running" | "queued")))
                && runs
                    .iter()
                    .filter(|run| run["status"] == "completed")
                    .count()
                    >= 3
            {
                break detail;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("wakes did not finish");
    let wakes = detail["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|run| run["status"] == "completed")
        .filter(|run| {
            run["prompt"]
                .as_str()
                .unwrap()
                .contains("Unread swarm board posts")
        })
        .collect::<Vec<_>>();
    assert_eq!(wakes.len(), 2, "{detail}");
    let prompt = wakes[1]["prompt"].as_str().unwrap();
    assert!(
        !prompt.contains("first")
            && prompt.contains("second")
            && prompt.contains("third")
            && prompt.contains("fourth"),
        "{prompt}"
    );
    // The wake cursor is acknowledged after the run is persisted as completed, so a
    // single board read can still see the previous cursor. Wait for the acknowledgement
    // explicitly instead of depending on the timing between the two writes.
    let board = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let board =
                json_req(&app, Method::GET, &format!("/api/threads/{id}/swarm"), None).await;
            if board["members"][0]["last_read_seq"] == last["seq"] {
                return board;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("wake completion did not acknowledge the last post");
    assert_eq!(board["members"][0]["last_read_seq"], last["seq"]);
}

// Coalescing a queued wake rewrites its prompt in place without any run-status change, so
// the server must announce it on the target thread (here the coordinator, which `@coordinator`
// wakes): an open tab would otherwise keep the stale queued prompt.
#[cfg(unix)]
#[tokio::test]
async fn coalescing_a_queued_wake_in_place_emits_resync_for_the_target_thread() {
    use tokio::sync::broadcast::error::TryRecvError;
    let tmp = TempDir::new();
    let (app, id, mut events) = swarm_fixture_with_events(
        &tmp,
        r#"#!/bin/sh
IFS= read -r prompt
case "$prompt" in *"first"*) touch first-wake-started; while [ ! -f release-first-wake ]; do sleep 0.01; done ;; esac
printf '{"type":"result","subtype":"success","result":"noted"}\n'
"#,
    )
    .await;
    start_swarm(&app, id).await;
    wait_for_runs(&app, id, 1).await;
    let worker = mcp_tool(
        &app,
        "swarm_add_worker",
        json!({
            "thread_id":id,"name":"w1","brief":"check","provider":"mock","model":"mock",
        }),
    )
    .await;
    let post = |text: &str| {
        mcp_tool(
            &app,
            "swarm_post_message",
            json!({"thread_id":worker["thread_id"],"text":text}),
        )
    };
    post("@coordinator first").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !tmp.0.join("first-wake-started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first wake did not start");
    // "second" creates the queued wake; "third" rewrites its prompt in place.
    post("@coordinator second").await;
    while !matches!(
        events.try_recv(),
        Err(TryRecvError::Empty | TryRecvError::Closed)
    ) {}
    post("@coordinator third").await;
    let resynced = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(WsServerMessage::Resync { thread_id }) if thread_id == Some(id) => {
                    break true;
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break false,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        resynced,
        "in-place coalesce did not emit Resync for the target thread"
    );
    // The reloaded state must already carry the coalesced prompt the event points at.
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    let queued_prompt = detail["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["status"] == "queued")
        .and_then(|run| run["prompt"].as_str())
        .unwrap_or_default();
    assert!(queued_prompt.contains("third"), "{detail}");
    std::fs::write(tmp.0.join("release-first-wake"), "ready").unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn coalescing_a_queued_wake_keeps_its_position_before_a_user_followup() {
    let tmp = TempDir::new();
    let (app, id) = swarm_fixture(
        &tmp,
        r#"#!/bin/sh
IFS= read -r prompt
case "$prompt" in
  *"/swarm"*) touch coordinator-started; while [ ! -f release-coordinator ]; do sleep 0.01; done ;;
esac
printf '{"type":"result","subtype":"success","result":"noted"}\n'
"#,
    )
    .await;
    start_swarm(&app, id).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !tmp.0.join("coordinator-started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("coordinator did not start");
    let worker = mcp_tool(
        &app,
        "swarm_add_worker",
        json!({"thread_id":id,"name":"w1","brief":"check","provider":"mock","model":"mock"}),
    )
    .await;
    for index in 0..20 {
        mcp_tool(
            &app,
            "swarm_post_message",
            json!({"thread_id":worker["thread_id"],"text":format!("@coordinator report-{index}")}),
        )
        .await;
    }
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt":"user follow-up","behavior":"queue"})),
    )
    .await;
    mcp_tool(
        &app,
        "swarm_post_message",
        json!({"thread_id":worker["thread_id"],"text":"@coordinator report-after-user"}),
    )
    .await;
    std::fs::write(tmp.0.join("release-coordinator"), "ready").unwrap();
    let detail = wait_for_runs(&app, id, 3).await;
    let runs = detail["runs"].as_array().unwrap();
    let queued_wakes = runs
        .iter()
        .filter(|run| {
            run["prompt"]
                .as_str()
                .unwrap()
                .contains("Unread swarm board posts")
        })
        .collect::<Vec<_>>();
    let user = runs
        .iter()
        .find(|run| run["prompt"] == "user follow-up")
        .unwrap();
    assert!(
        queued_wakes.len() >= 2,
        "multi-batch wakes were not queued: {runs:?}"
    );
    assert!(
        queued_wakes
            .iter()
            .all(|wake| wake["ordinal"].as_u64() < user["ordinal"].as_u64()),
        "{runs:?}"
    );
    let prompts = queued_wakes
        .iter()
        .map(|wake| wake["prompt"].as_str().unwrap())
        .collect::<String>();
    assert!(
        prompts.contains("report-0")
            && prompts.contains("report-19")
            && prompts.contains("report-after-user"),
        "{prompts}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn repeated_failed_first_batch_does_not_redeliver_more_than_once() {
    let wait_release = shell_wait_for_file("release-wake");
    let script = format!(
        r#"#!/bin/sh
IFS= read -r prompt
echo x >> calls
case "$prompt" in
  *"Unread swarm board posts"*)
    echo x >> wake_calls
    if [ "$(wc -l < wake_calls)" -eq 1 ]; then
      touch first-wake-started
      {wait_release}
    fi
    echo boom >&2; exit 1 ;;
esac
printf '{{"type":"result","subtype":"success","result":"noted"}}\n'
"#
    );
    let (mut test_app, id) = TestApp::with_claude_script(&script).await;
    start_swarm(&test_app.app, id).await;
    wait_for_runs_settled(&test_app.app, &mut test_app.events, id, 1).await;
    let worker = test_app
        .mcp_tool(
            "swarm_add_worker",
            json!({"thread_id":id,"name":"w1","brief":"check","provider":"mock","model":"mock"}),
        )
        .await;
    test_app
        .mcp_tool(
            "swarm_post_message",
            json!({"thread_id":worker["thread_id"],"text":"@coordinator post-0"}),
        )
        .await;
    wait_for_file(
        &test_app.dir.0.join("first-wake-started"),
        Duration::from_secs(5),
    )
    .await;
    for index in 1..20 {
        test_app
            .mcp_tool(
                "swarm_post_message",
                json!({"thread_id":worker["thread_id"],"text":format!("@coordinator post-{index}")}),
            )
            .await;
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let detail = test_app
                .json(Method::GET, &format!("/api/threads/{id}"), None)
                .await;
            let queued = detail["runs"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|run| {
                    run["status"] == "queued"
                        && run["prompt"]
                            .as_str()
                            .unwrap()
                            .contains("Unread swarm board posts")
                })
                .count();
            if queued >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("multiple wake batches were not queued");
    std::fs::write(test_app.dir.0.join("release-wake"), "ready").unwrap();
    wait_for_runs_settled(&test_app.app, &mut test_app.events, id, 3).await;
    let calls = std::fs::read_to_string(test_app.dir.0.join("calls"))
        .map_or(0, |calls| calls.lines().count());
    assert!(
        calls <= 4,
        "failed multi-batch wakes caused {calls} provider calls"
    );
    let wake_calls = std::fs::read_to_string(test_app.dir.0.join("wake_calls")).unwrap();
    assert!(wake_calls.lines().count() <= 6, "{wake_calls}");
}

#[tokio::test]
async fn oversized_swarm_post_error_says_to_pass_a_file_reference() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt":"/swarm inspect board"})),
    )
    .await;
    let response = json_req(
        &app,
        Method::POST,
        "/mcp",
        Some(json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"swarm_post_message","arguments":{"thread_id":id,"text":"x".repeat(4_097)}
            }
        })),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]
            .to_string()
            .contains("write the details to a file"),
        "{response}"
    );
}

// A worker that ends on a provider limit must record the hold before it wakes the
// coordinator, so a coordinator on the same provider is held instead of run into it.
#[cfg(unix)]
#[tokio::test]
async fn worker_limit_holds_the_same_provider_coordinator_before_waking_it() {
    let (mut test_app, id) = TestApp::with_claude_script(
        r#"#!/bin/sh
IFS= read -r prompt
echo x >> calls
marker=$(printf '%s' "$prompt" | grep -o 'T3_SWARM_ACTION [0-9a-f-]*' | head -n 1)
case "$prompt" in
  *"You are coordinator."*)
    text="$marker"' {\"tool\":\"swarm_add_worker\",\"name\":\"w1\",\"brief\":\"x\"}'
    printf '{"type":"result","subtype":"success","result":"%s"}\n' "$text" ;;
  *)
    reset=$(( $(date +%s) + 3600 ))
    printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":%s,"rateLimitType":"five_hour"}}\n' "$reset" ;;
esac
"#,
    )
    .await;
    start_swarm(&test_app.app, id).await;
    wait_for_ws_event(&mut test_app.events, Duration::from_secs(10), |event| {
        matches!(
            event,
            WsServerMessage::RunStatusChanged {
                thread_id,
                status: RunStatus::Queued,
                ..
            } if *thread_id == id
        )
    })
    .await;
    let detail = wait_for_runs(&test_app.app, id, 2).await;
    let runs = detail["runs"].as_array().unwrap();
    assert_eq!(runs[1]["status"], "queued", "{}", runs[1]);
    let calls = std::fs::read_to_string(test_app.dir.0.join("calls"))
        .map_or(0, |calls| calls.lines().count());
    assert_eq!(calls, 2, "the woken coordinator ran into the limit");
}

#[cfg(unix)]
#[tokio::test]
async fn swarm_quota_reset_resumes_the_coordinator_or_yields_to_a_manual_run() {
    let (automatic, manual) =
        tokio::join!(quota_coordinator_runs(false), quota_coordinator_runs(true));
    assert!(
        automatic[1]["prompt"]
            .as_str()
            .unwrap()
            .contains("swarm_read_board")
    );
    assert!(
        automatic[1]["prompt"]
            .as_str()
            .unwrap()
            .contains("split the work")
    );
    assert_eq!(manual[1]["prompt"], "manual continuation");
}

#[cfg(unix)]
#[tokio::test]
async fn swarm_oversize_action_identifies_the_report_for_retry() {
    const DRIVER: &str = r#"#!/usr/bin/env python3
import json
import re
import sys
from pathlib import Path

prompt = sys.stdin.readline()
response = "noted"
if "t313-retry-only" in prompt:
    text = "@coordinator [done] result: synthetic summary verified: fixture blockers: none files: synthetic-result.md"
elif "Your swarm brief from coordinator:" in prompt:
    text = Path("t313-payload.txt").read_text(encoding="utf-8")
else:
    text = None
if text is not None:
    marker = re.search(r"T3_SWARM_ACTION [0-9a-f-]{36}", prompt).group(0)
    response = marker + " " + json.dumps({"tool": "swarm_post_message", "text": text}, ensure_ascii=False)
print(json.dumps({"type": "result", "subtype": "success", "result": response}, ensure_ascii=False))
"#;

    for bytes in [4_096, 4_097] {
        let tmp = TempDir::new();
        let prefix = "@coordinator [done] result: ";
        let suffix = " verified: fixture blockers: none files: synthetic-tail.md";
        let padding = bytes - prefix.len() - suffix.len();
        let payload = format!(
            "{prefix}{}{}{suffix}",
            "長".repeat(padding / 3),
            "x".repeat(padding % 3),
        );
        assert_eq!(payload.len(), bytes);
        assert!(payload.chars().count() < 1_500);
        std::fs::write(tmp.0.join("t313-payload.txt"), &payload).unwrap();

        let (app, id) = swarm_fixture(&tmp, DRIVER).await;
        start_swarm(&app, id).await;
        wait_for_runs(&app, id, 1).await;
        let worker = mcp_tool(
            &app,
            "swarm_add_worker",
            json!({
                "thread_id": id, "name": "actionworker", "brief": "Synthetic boundary probe",
                "provider": "claude", "model": "fixture", "isolation": "shared"
            }),
        )
        .await;
        let worker_id = worker["thread_id"]
            .as_str()
            .unwrap()
            .parse::<Uuid>()
            .unwrap();
        let worker_detail = wait_for_runs(&app, worker_id, 1).await;
        assert_eq!(worker_detail["runs"][0]["status"], "completed");
        let coordinator_detail = wait_for_runs(&app, id, 2).await;
        let board = json_req(&app, Method::GET, &format!("/api/threads/{id}/swarm"), None).await;
        let messages = board["messages"].as_array().unwrap();
        let posts: Vec<_> = messages
            .iter()
            .filter(|message| message["sender"] == "actionworker")
            .collect();
        let failure = messages.iter().find(|message| {
            message["sender"] == "system"
                && message["text"]
                    .as_str()
                    .unwrap()
                    .contains("Swarm action(s)")
        });

        if bytes <= 4_096 {
            assert_eq!(posts.len(), 1);
            assert_eq!(posts[0]["text"], payload);
            assert!(failure.is_none());
            println!("{bytes} bytes: full action post accepted");
            continue;
        }

        assert!(posts.is_empty());
        let notice = failure.expect("coordinator should receive a failure notice");
        assert_eq!(notice["mentions"], json!(["coordinator"]));
        let notice_text = notice["text"].as_str().unwrap();
        let run_id = worker_detail["runs"][0]["id"].as_str().unwrap();
        for expected in ["actionworker", run_id, "4097", "4096", "shortened resend"] {
            assert!(
                notice_text.contains(expected),
                "missing {expected} in {notice_text}"
            );
        }
        assert!(!notice_text.contains("synthetic-tail.md"));
        assert!(
            coordinator_detail["runs"][1]["prompt"]
                .as_str()
                .unwrap()
                .contains(run_id)
        );
        assert!(messages.iter().all(|message| {
            !message["text"]
                .as_str()
                .unwrap()
                .contains("synthetic-tail.md")
        }));
        assert!(
            worker_detail["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| {
                    item["kind"] == "assistant_message"
                        && item["payload"]["text"].as_str().unwrap().contains(&payload)
                })
        );
        let worker_after_notice = wait_for_runs(&app, worker_id, 1).await;
        assert_eq!(worker_after_notice["runs"].as_array().unwrap().len(), 1);
        println!("{bytes} bytes: coordinator notified only, original retained in worker thread");

        json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/swarm/messages"),
            Some(json!({"text": "@actionworker t313-retry-only"})),
        )
        .await;
        let retried = wait_for_runs(&app, worker_id, 2).await;
        assert_eq!(retried["runs"][1]["status"], "completed");
        let board = json_req(&app, Method::GET, &format!("/api/threads/{id}/swarm"), None).await;
        let posts: Vec<_> = board["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["sender"] == "actionworker")
            .collect();
        assert_eq!(posts.len(), 1);
        assert_eq!(
            posts[0]["text"],
            "@coordinator [done] result: synthetic summary verified: fixture blockers: none files: synthetic-result.md",
        );
        println!("manual wake: one shortened action accepted");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn swarm_worker_reports_and_silent_end_notices_stay_bound_to_each_run() {
    async fn completed_runs(app: &Router, thread_id: Uuid, count: usize) -> Value {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let detail =
                    json_req(app, Method::GET, &format!("/api/threads/{thread_id}"), None).await;
                let runs = detail["runs"].as_array().unwrap();
                if runs.len() >= count && runs.iter().all(|run| run["status"] == "completed") {
                    return detail;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await;
        match result {
            Ok(detail) => detail,
            Err(_) => {
                let detail =
                    json_req(app, Method::GET, &format!("/api/threads/{thread_id}"), None).await;
                panic!("thread {thread_id} did not reach {count} completed runs: {detail}");
            }
        }
    }

    let tmp = TempDir::new();
    let (app, coordinator) = swarm_fixture(
        &tmp,
        r#"#!/bin/sh
IFS= read -r prompt
marker=$(printf '%s' "$prompt" | grep -o 'T3_SWARM_ACTION [0-9a-f-]*' | head -n 1)
if printf '%s' "$prompt" | grep -q 'You are coordinator.'; then
    echo coordinator >> calls
    if test ! -e added-worker; then
        touch added-worker
        text="$marker"' {\"tool\":\"swarm_add_worker\",\"name\":\"w1\",\"brief\":\"complete each assigned run\",\"provider\":\"claude\",\"model\":\"fixture\"}'
    else
        text='coordinator checked the board'
    fi
else
    n=$(cat worker-calls 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" > worker-calls
    case "$n" in
      1) text="$marker"' {\"tool\":\"swarm_post_message\",\"text\":\"@coordinator [done] report from run one\"}' ;;
      2) text='run two ended without a report' ;;
      *) text="$marker"' {\"tool\":\"swarm_post_message\",\"text\":\"@coordinator [done] report from run three\"}' ;;
    esac
fi
printf '{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"%s\"}\n' "$text"
"#,
    )
    .await;
    start_swarm(&app, coordinator).await;
    let _ = completed_runs(&app, coordinator, 1).await;
    let board = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{coordinator}/swarm"),
        None,
    )
    .await;
    let worker = board["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["name"] == "w1")
        .unwrap();
    let worker_id: Uuid = serde_json::from_value(worker["thread_id"].clone()).unwrap();

    let first_worker = completed_runs(&app, worker_id, 1).await;
    let first_run: Uuid = serde_json::from_value(first_worker["runs"][0]["id"].clone()).unwrap();
    let coordinator_detail = completed_runs(&app, coordinator, 2).await;
    assert_eq!(coordinator_detail["runs"].as_array().unwrap().len(), 2);

    let second_wake = mcp_tool(
        &app,
        "swarm_post_message",
        json!({"thread_id":coordinator,"text":"@w1 second assigned run; do not report"}),
    )
    .await;
    assert_eq!(second_wake["woken"], json!(["w1"]));
    let second_worker = completed_runs(&app, worker_id, 2).await;
    let second_run: Uuid = serde_json::from_value(second_worker["runs"][1]["id"].clone()).unwrap();
    let coordinator_detail = completed_runs(&app, coordinator, 3).await;
    assert_eq!(coordinator_detail["runs"].as_array().unwrap().len(), 3);

    let late = mcp_tool(
        &app,
        "swarm_post_message",
        json!({"thread_id":worker_id,"text":"@coordinator delayed report after run two ended"}),
    )
    .await;
    assert_eq!(late["woken"], json!(["coordinator"]));
    let coordinator_detail = completed_runs(&app, coordinator, 4).await;
    assert_eq!(coordinator_detail["runs"].as_array().unwrap().len(), 4);

    let third_wake = mcp_tool(
        &app,
        "swarm_post_message",
        json!({"thread_id":coordinator,"text":"@w1 same worker name, new assigned run"}),
    )
    .await;
    assert_eq!(third_wake["woken"], json!(["w1"]));
    let third_worker = completed_runs(&app, worker_id, 3).await;
    let third_run: Uuid = serde_json::from_value(third_worker["runs"][2]["id"].clone()).unwrap();
    let coordinator_detail = completed_runs(&app, coordinator, 5).await;
    assert_eq!(coordinator_detail["runs"].as_array().unwrap().len(), 5);

    let config = ServerConfig {
        data_dir: tmp.0.join("server"),
        ..Default::default()
    };
    let db = rusqlite::Connection::open(config.db_path()).unwrap();
    let board_id: String = board["board_id"].as_str().unwrap().to_owned();
    let run_posts = |sender: &str, run_id: Uuid| -> i64 {
        db.query_row(
            "SELECT count(*) FROM swarm_messages WHERE board_id=?1 AND sender=?2 AND sender_run_id=?3",
            rusqlite::params![board_id, sender, run_id.to_string()],
            |row| row.get(0),
        )
        .unwrap()
    };
    let run_notices = |run_id: Uuid| -> i64 {
        db.query_row(
            "SELECT count(*) FROM swarm_messages WHERE board_id=?1 AND sender='system' AND sender_run_id=?2",
            rusqlite::params![board_id, run_id.to_string()],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!(
        run_posts("w1", first_run),
        1,
        "first report is tied to its run"
    );
    assert_eq!(
        run_notices(first_run),
        0,
        "a run that reported has no silent notice"
    );
    assert_eq!(
        run_notices(second_run),
        1,
        "the silent end creates one notice"
    );
    assert_eq!(
        run_posts("w1", second_run),
        0,
        "the delayed post cannot rewrite run two"
    );
    assert_eq!(
        run_posts("w1", third_run),
        1,
        "the same member's next report uses run three"
    );
    assert_eq!(
        run_notices(third_run),
        0,
        "run three's report suppresses only its own notice"
    );
    let late_posts_without_run: i64 = db
        .query_row(
            "SELECT count(*) FROM swarm_messages WHERE board_id=?1 AND sender='w1'
             AND sender_run_id IS NULL AND instr(text,'delayed report after run two ended')>0",
            [&board_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        late_posts_without_run, 1,
        "a post after the run ended has no run identity"
    );
    let calls = std::fs::read_to_string(tmp.0.join("calls")).unwrap();
    assert_eq!(
        calls.lines().filter(|role| *role == "coordinator").count(),
        5
    );
    assert_eq!(third_worker["runs"].as_array().unwrap().len(), 3);
    drop(db);
}

#[cfg(unix)]
#[tokio::test]
async fn resumed_swarm_status_queries_and_named_wakes_use_the_live_board() {
    async fn completed_runs(app: &Router, thread_id: Uuid, count: usize) -> Value {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let detail =
                    json_req(app, Method::GET, &format!("/api/threads/{thread_id}"), None).await;
                let runs = detail["runs"].as_array().unwrap();
                if runs.len() >= count
                    && runs[..count].iter().all(|run| run["status"] == "completed")
                {
                    return detail;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("the expected runs should complete")
    }

    async fn wait_for_completed(app: &Router, thread_id: Uuid) -> Value {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let detail =
                    json_req(app, Method::GET, &format!("/api/threads/{thread_id}"), None).await;
                if detail["runs"]
                    .as_array()
                    .is_some_and(|runs| runs.last().is_some_and(|run| run["status"] == "completed"))
                {
                    return detail;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("the worker run should complete")
    }

    async fn settled_runs(app: &Router, thread_id: Uuid) -> Value {
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut stable_count = None;
            let mut stable_reads = 0;
            loop {
                let detail =
                    json_req(app, Method::GET, &format!("/api/threads/{thread_id}"), None).await;
                let runs = detail["runs"].as_array().unwrap();
                let settled = detail["thread"]["status"] == "completed"
                    && detail["queue"].as_array().is_none_or(Vec::is_empty)
                    && detail["live"].is_null();
                if settled && stable_count == Some(runs.len()) {
                    stable_reads += 1;
                    if stable_reads == 3 {
                        return detail;
                    }
                } else {
                    stable_count = settled.then_some(runs.len());
                    stable_reads = 0;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("no queued wake should remain")
    }

    let tmp = TempDir::new();
    let (app, coordinator) = swarm_fixture(
        &tmp,
        "#!/bin/sh\nIFS= read -r prompt\nprintf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"checked\"}'\n",
    )
    .await;
    start_swarm(&app, coordinator).await;
    let _ = completed_runs(&app, coordinator, 1).await;

    let mut worker_ids = Vec::new();
    for index in 0..18 {
        let name = format!("worker-{index:02}");
        let worker = mcp_tool(
            &app,
            "swarm_add_worker",
            json!({
                "thread_id":coordinator,
                "name":name,
                "brief":"wait for a named wake",
                "provider":"mock",
                "model":"mock"
            }),
        )
        .await;
        worker_ids.push(serde_json::from_value::<Uuid>(worker["thread_id"].clone()).unwrap());
    }
    for worker_id in &worker_ids {
        let _ = wait_for_completed(&app, *worker_id).await;
    }
    let mut status_requeries = 0;
    for turn in 0..10 {
        let status = mcp_tool(&app, "swarm_status", json!({"thread_id":coordinator})).await;
        status_requeries += 1;
        assert_eq!(status["members"].as_array().unwrap().len(), 19);
        let post = mcp_tool(
            &app,
            "swarm_post_message",
            json!({
                "thread_id":worker_ids[0],
                "text":format!("@coordinator resumed fixture turn {turn}")
            }),
        )
        .await;
        assert_eq!(post["woken"], json!(["coordinator"]));
        let _ = completed_runs(&app, coordinator, turn + 2).await;
    }
    assert_eq!(
        status_requeries, 10,
        "counted successful calls through swarm_status"
    );
    eprintln!(
        "T3-73 mock swarm: 10 coordinator resumes, {status_requeries} live swarm_status calls"
    );
    let named_worker_before = settled_runs(&app, worker_ids[7]).await;
    let named_worker_runs_before = named_worker_before["runs"].as_array().unwrap().len();
    let untouched_worker_before = settled_runs(&app, worker_ids[6]).await;
    let untouched_worker_runs_before = untouched_worker_before["runs"].as_array().unwrap().len();

    let destination = mcp_tool(
        &app,
        "swarm_post_message",
        json!({
            "thread_id":worker_ids[0],
            "text":"@worker-07 check this specific assignment"
        }),
    )
    .await;
    assert_eq!(destination["woken"], json!(["worker-07"]));
    let named_worker = settled_runs(&app, worker_ids[7]).await;
    let named_runs = named_worker["runs"].as_array().unwrap();
    assert!(named_runs.len() > named_worker_runs_before);
    assert_eq!(named_runs.last().unwrap()["status"], "completed");
    assert!(
        named_runs.last().unwrap()["prompt"]
            .as_str()
            .unwrap()
            .contains(&format!(
                "#{} worker-00: @worker-07 check this specific assignment",
                destination["seq"]
            ))
    );
    let untouched_worker = settled_runs(&app, worker_ids[6]).await;
    assert_eq!(
        untouched_worker["runs"].as_array().unwrap().len(),
        untouched_worker_runs_before
    );
}
