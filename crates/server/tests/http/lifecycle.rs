use crate::common::*;
use axum::http::Method;
use serde_json::json;
use std::time::Duration;
use t3_core::{
    AuthConfig, ProviderId, RunStatus, ServerConfig, Store, ThreadStatus, TurnItemKind,
    WsServerMessage,
};
use t3_server::{ServerState, router};
use uuid::Uuid;

#[tokio::test]
async fn restart_recovers_stale_running_and_rate_limited_runs() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let cfg = state.config.clone();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let mut threads = Vec::new();
    for _ in 0..4 {
        let id = create_parent(&app, &tmp.0).await;
        json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/messages"),
            Some(json!({"prompt":"fixture"})),
        )
        .await;
        wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
        threads.push(id);
    }
    drop(app);
    {
        let db = rusqlite::Connection::open(cfg.db_path()).unwrap();
        for (id, status) in threads.iter().zip(["running", "rate-limited"]) {
            let id = id.to_string();
            let status = json!(status).to_string();
            db.execute(
                "UPDATE threads SET status = ?1 WHERE id = ?2",
                [&status, &id],
            )
            .unwrap();
            db.execute(
                "UPDATE runs SET status = ?1, completed_at = NULL WHERE thread_id = ?2",
                [&status, &id],
            )
            .unwrap();
        }
        // A run that ended rate limited is not in flight.
        let ended = threads[3].to_string();
        let limited = json!("rate-limited").to_string();
        db.execute(
            "UPDATE threads SET status = ?1 WHERE id = ?2",
            [&limited, &ended],
        )
        .unwrap();
        db.execute(
            "UPDATE runs SET status = ?1 WHERE thread_id = ?2",
            [&limited, &ended],
        )
        .unwrap();
    }
    let app = router(tmp.state(AuthConfig::LocalOnly));
    for (i, id) in threads.into_iter().enumerate() {
        let response = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
        let (thread_status, run_status) = match i {
            0 | 1 => ("interrupted", "cancelled"),
            2 => ("completed", "completed"),
            _ => ("rate-limited", "rate-limited"),
        };
        assert_eq!(response["thread"]["status"], thread_status);
        assert_eq!(response["runs"][0]["status"], run_status);
        assert!(response["runs"][0]["completed_at"].is_string());
    }
}

/// A crash leaves the run in flight: the first server's runtime goes away without letting the
/// run finish, and a new server on the same data directory resumes the run's session.
#[test]
fn restart_resumes_an_interrupted_run_with_its_session() {
    let tmp = TempDir::new();
    let crashed = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (thread_id, run_id) = crashed.block_on(async {
        let state = tmp.state(AuthConfig::LocalOnly);
        let mut events = state.coordinator.subscribe();
        let app = router(state);
        let id = create_parent(&app, &tmp.0).await;
        let run = json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/messages"),
            Some(json!({"prompt": "[slow] original request"})),
        )
        .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !matches!(
                events.recv().await.unwrap(),
                WsServerMessage::Delta { thread_id, .. } if thread_id == id
            ) {}
        })
        .await
        .unwrap();
        let run_id: Uuid = run["run_id"].as_str().unwrap().parse().unwrap();
        (id, run_id)
    });
    crashed.shutdown_background();
    // The mock names a new session after the run, so give the provider session a distinct id to
    // tell a resume apart from a new session.
    rusqlite::Connection::open(tmp.0.join("server").join("state.sqlite"))
        .unwrap()
        .execute(
            "UPDATE threads SET provider_session_id = 'crashed-session' WHERE id = ?1",
            [thread_id.to_string()],
        )
        .unwrap();

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let state = tmp.state(AuthConfig::LocalOnly);
        let coordinator = state.coordinator.clone();
        let mut events = coordinator.subscribe();
        let app = router(state);
        let path = format!("/api/threads/{thread_id}");
        let detail = json_req(&app, Method::GET, &path, None).await;
        assert_eq!(detail["runs"][0]["status"], "queued");
        coordinator.resume_queued_runs().await.unwrap();
        wait_for_thread(&mut events, thread_id, ThreadStatus::Completed).await;

        let detail = json_req(&app, Method::GET, &path, None).await;
        let runs = detail["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0]["id"], run_id.to_string());
        assert_eq!(runs[0]["status"], "completed");
        assert_eq!(runs[0]["provider_session_id"], "crashed-session");
        let items = detail["items"].as_array().unwrap();
        let reply = items
            .iter()
            .rfind(|item| item["kind"] == "assistant_message")
            .and_then(|item| item["payload"]["text"].as_str())
            .unwrap();
        assert!(
            reply.starts_with("The harness restarted and interrupted your previous turn."),
            "{reply}"
        );
        assert!(!reply.contains("original request"), "{reply}");
        assert!(!reply.contains("Project instructions:") && !reply.contains("Context from"));
        assert!(items.iter().any(|item| {
            item["kind"] == "system_notice"
                && item["payload"]["prompt"]
                    .as_str()
                    .is_some_and(|p| p == reply)
        }));
    });
}

#[test]
fn graceful_shutdown_resumes_the_interrupted_run_only_once() {
    let tmp = TempDir::new();
    let first = tokio::runtime::Runtime::new().unwrap();
    let thread_id = first.block_on(async {
        let state = tmp.state(AuthConfig::LocalOnly);
        let coordinator = state.coordinator.clone();
        let mut events = coordinator.subscribe();
        let app = router(state);
        let id = start_slow_run(&app, &mut events, &tmp.0).await;
        coordinator.interrupt_all().await;
        let path = format!("/api/threads/{id}");
        let detail = json_req(&app, Method::GET, &path, None).await;
        assert_eq!(detail["runs"][0]["status"], "running");
        assert!(detail["runs"][0]["completed_at"].is_null());
        // The partial reply is kept.
        assert!(
            detail["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["kind"] == "assistant_message")
        );
        id
    });
    drop(first);

    let second = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    second.block_on(async {
        let state = tmp.state(AuthConfig::LocalOnly);
        let coordinator = state.coordinator.clone();
        let app = router(state);
        let path = format!("/api/threads/{thread_id}");
        let detail = json_req(&app, Method::GET, &path, None).await;
        assert_eq!(detail["runs"][0]["status"], "queued");
        // The resumed turn ends at once. On this single-threaded runtime it has not run yet
        // when the shutdown arrives.
        coordinator.resume_queued_runs().await.unwrap();
        coordinator.interrupt_all().await;
        let detail = json_req(&app, Method::GET, &path, None).await;
        assert_eq!(detail["runs"][0]["status"], "running");
    });
    drop(second);

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let state = tmp.state(AuthConfig::LocalOnly);
        let app = router(state);
        let path = format!("/api/threads/{thread_id}");
        let detail = json_req(&app, Method::GET, &path, None).await;
        assert_eq!(detail["runs"].as_array().unwrap().len(), 1);
        assert_eq!(detail["runs"][0]["status"], "cancelled");
        assert_eq!(
            detail["runs"][0]["error_message"],
            "Interrupted by server restart"
        );
    });
}

/// A run the user cancelled stays cancelled, even when the shutdown arrives before it settles.
#[test]
fn user_cancelled_run_is_not_resumed_after_shutdown() {
    let tmp = TempDir::new();
    let first = tokio::runtime::Runtime::new().unwrap();
    let threads = first.block_on(async {
        let state = tmp.state(AuthConfig::LocalOnly);
        let coordinator = state.coordinator.clone();
        let mut events = coordinator.subscribe();
        let app = router(state);
        let settled = start_slow_run(&app, &mut events, &tmp.0).await;
        coordinator.interrupt(settled).await.unwrap();
        let racing = start_slow_run(&app, &mut events, &tmp.0).await;
        let (cancelled, ()) =
            tokio::join!(coordinator.interrupt(racing), coordinator.interrupt_all());
        cancelled.unwrap();
        [settled, racing]
    });
    drop(first);

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let state = tmp.state(AuthConfig::LocalOnly);
        let coordinator = state.coordinator.clone();
        let app = router(state);
        coordinator.resume_queued_runs().await.unwrap();
        for id in threads {
            let path = format!("/api/threads/{id}");
            let detail = json_req(&app, Method::GET, &path, None).await;
            assert_eq!(detail["thread"]["status"], "interrupted");
            assert_eq!(detail["runs"][0]["status"], "cancelled");
            assert_eq!(detail["runs"][0]["error_message"], "Interrupted");
        }
    });
}

/// Edits made before the crash must still be verified and rolled back by the resumed run,
/// even when the resumed turn changes nothing further.
#[cfg(unix)]
#[test]
fn resumed_run_verifies_and_rolls_back_edits_made_before_the_restart() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    std::fs::write(workspace.join("a.txt"), "before\n").unwrap();

    let crashed = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (thread_id, run_id) = crashed.block_on(async {
        let state = tmp.state(AuthConfig::LocalOnly);
        let mut events = state.coordinator.subscribe();
        let app = router(state);
        let id = create_parent(&app, &workspace).await;
        let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
        let project = detail["thread"]["project_id"].as_str().unwrap();
        json_req(
            &app,
            Method::PATCH,
            &format!("/api/projects/{project}"),
            Some(json!({"verify_command": "grep -q before a.txt"})),
        )
        .await;
        let run = json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/messages"),
            Some(json!({"prompt": "[slow] edit a.txt"})),
        )
        .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !matches!(
                events.recv().await.unwrap(),
                WsServerMessage::Delta { thread_id, .. } if thread_id == id
            ) {}
        })
        .await
        .unwrap();
        let run_id: Uuid = run["run_id"].as_str().unwrap().parse().unwrap();
        (id, run_id)
    });
    crashed.shutdown_background();
    // The interrupted turn's edit.
    std::fs::write(workspace.join("a.txt"), "broken\n").unwrap();

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let state = tmp.state(AuthConfig::LocalOnly);
        let coordinator = state.coordinator.clone();
        let mut events = coordinator.subscribe();
        let app = router(state);
        coordinator.resume_queued_runs().await.unwrap();
        let status = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let WsServerMessage::RunStatusChanged {
                    run_id: id, status, ..
                } = events.recv().await.unwrap()
                    && id == run_id
                    && status != RunStatus::Queued
                {
                    break status;
                }
            }
        })
        .await
        .unwrap();
        let path = format!("/api/threads/{thread_id}");
        let detail = json_req(&app, Method::GET, &path, None).await;
        assert!(
            detail["items"].as_array().unwrap().iter().any(|item| {
                item["run_id"] == run_id.to_string() && item["payload"]["source"] == "verify_hook"
            }),
            "the resumed run ({status:?}) skipped verify_command"
        );
        // Let the auto-fix follow-up end so it cannot touch the workspace during rollback.
        wait_for_thread(&mut events, thread_id, ThreadStatus::Failed).await;
        coordinator.rollback_run(thread_id, run_id).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
            "before\n"
        );
    });
}

#[tokio::test]
async fn task_status_reports_the_latest_follow_up_run() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    std::fs::write(workspace.join("tracked.txt"), "before\n").unwrap();
    git(&workspace, &["add", "tracked.txt"]);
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
    let parent_id = create_parent(&app, &workspace).await;
    let parent = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{parent_id}"),
        None,
    )
    .await;
    let project_id = parent["thread"]["project_id"].as_str().unwrap();
    json_req(
        &app,
        Method::PATCH,
        &format!("/api/projects/{project_id}"),
        Some(json!({
            "verify_command": "test -e task-status-verify-marker || (touch task-status-verify-marker && false)"
        })),
    )
    .await;
    json_req(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"verify_max_auto_fixes": 0})),
    )
    .await;

    let started = mcp_tool(
        &app,
        "delegate_task",
        json!({
            "parent_thread_id":parent_id,"title":"Retry task","task":"[slow] first attempt",
            "provider":"mock","model":"mock"
        }),
    )
    .await;
    let task_id: Uuid = serde_json::from_value(started["task_id"].clone()).unwrap();
    let child_id: Uuid = serde_json::from_value(started["child_thread_id"].clone()).unwrap();
    let first_run_id: Uuid = serde_json::from_value(started["run_id"].clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(events.recv().await.unwrap(), WsServerMessage::Delta { thread_id, .. } if thread_id == child_id) {
                break;
            }
        }
    })
    .await
    .unwrap();
    std::fs::write(workspace.join("tracked.txt"), "trigger verify\n").unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let WsServerMessage::RunStatusChanged {
                thread_id,
                run_id,
                status: RunStatus::Failed,
                ..
            } = events.recv().await.unwrap()
                && thread_id == child_id
                && run_id == first_run_id
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    let failed = mcp_tool(&app, "task_status", json!({"task_id":task_id})).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["run_id"], first_run_id.to_string());

    let sent = mcp_tool(
        &app,
        "thread_send",
        json!({"thread_id":child_id,"prompt":"[slow] second attempt succeeded"}),
    )
    .await;
    let second_run_id = sent["run_id"].clone();
    assert_ne!(first_run_id.to_string(), second_run_id.as_str().unwrap());

    let in_progress = mcp_tool(&app, "task_status", json!({"task_id":task_id})).await;
    assert_eq!(in_progress["status"], "running");
    assert_eq!(in_progress["run_id"], second_run_id);

    let second_run_id: Uuid = serde_json::from_value(second_run_id.clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let WsServerMessage::RunStatusChanged {
                thread_id,
                run_id,
                status: RunStatus::Completed,
                ..
            } = events.recv().await.unwrap()
                && thread_id == child_id
                && run_id == second_run_id
            {
                break;
            }
        }
    })
    .await
    .unwrap();

    let completed = mcp_tool(&app, "task_status", json!({"task_id":task_id})).await;
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["run_id"], second_run_id.to_string());
    assert!(
        completed["summary"]
            .as_str()
            .unwrap()
            .contains("second attempt succeeded")
    );
}

#[tokio::test]
async fn queue_and_delegated_cancellation() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    let path = format!("/api/threads/{id}");
    let messages = format!("{path}/messages");
    let first = json_req(
        &app,
        Method::POST,
        &messages,
        Some(json!({"prompt":"[slow]"})),
    )
    .await;
    let queued = json_req(
        &app,
        Method::POST,
        &messages,
        Some(json!({"prompt":"queued","behavior":"queue"})),
    )
    .await;
    let busy = json_req(&app, Method::GET, &path, None).await;
    assert_eq!(busy["runs"][1]["status"], "queued");
    assert!(
        busy["items"].as_array().unwrap().iter().any(|item| {
            item["run_id"] == queued["run_id"] && item["payload"]["text"] == "queued"
        })
    );
    let first_run_id: Uuid = serde_json::from_value(first["run_id"].clone()).unwrap();
    let followed_up = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let WsServerMessage::RunStatusChanged {
                thread_id,
                run_id,
                status: RunStatus::Completed,
                followup,
                ..
            } = events.recv().await.unwrap()
                && thread_id == id
                && run_id == first_run_id
            {
                break followup;
            }
        }
    })
    .await
    .unwrap();
    assert!(followed_up);
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    let detail = json_req(&app, Method::GET, &path, None).await;
    assert_eq!(detail["runs"][0]["id"], first["run_id"]);
    assert_eq!(detail["runs"][1]["id"], queued["run_id"]);

    let child = mcp_tool(
        &app,
        "delegate_task",
        json!({
            "parent_thread_id":id,"title":"Cancel","task":"[slow]","provider":"mock","model":"mock",
        }),
    )
    .await;
    assert_eq!(child["status"], "running");
    let child = mcp_tool(&app, "task_cancel", json!({"task_id": child["task_id"]})).await;
    assert_eq!(child["status"], "interrupted");
    let status = mcp_tool(&app, "task_status", json!({"task_id": child["task_id"]})).await;
    assert_eq!(status["status"], "interrupted");
    let detail = json_req(
        &app,
        Method::GET,
        &format!(
            "/api/threads/{}",
            child["child_thread_id"].as_str().unwrap()
        ),
        None,
    )
    .await;
    assert_eq!(detail["runs"][0]["status"], "cancelled");
}

#[tokio::test]
async fn pause_all_holds_delegated_runs_but_keeps_user_messages_dispatchable() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let parent_id = create_parent(&app, &tmp.0).await;

    assert_eq!(
        json_req(&app, Method::GET, "/api/pause-all", None).await["paused"],
        false
    );
    assert_eq!(
        json_req(
            &app,
            Method::PUT,
            "/api/pause-all",
            Some(json!({"paused":true})),
        )
        .await["paused"],
        true
    );
    let delegated = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent_id}/delegate"),
        Some(json!({
            "parent_thread_id": parent_id,
            "title": "Held child",
            "task": "unattended work",
            "model_selection": {"provider":"mock","model":"mock"},
            "runtime_mode": "approval-required",
            "interaction_mode": "default",
            "isolation": "shared"
        })),
    )
    .await;
    let child_id: Uuid = serde_json::from_value(delegated["thread"]["id"].clone()).unwrap();
    let held = json_req(&app, Method::GET, &format!("/api/threads/{child_id}"), None).await;
    assert_eq!(held["runs"][0]["status"], "queued");
    assert_eq!(
        held["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(
                |item| item["kind"] == "system_notice" && item["payload"]["reason"] == "pause_all"
            )
            .count(),
        1
    );

    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{child_id}/messages"),
        Some(json!({"prompt":"direct user message"})),
    )
    .await;
    wait_for_thread(&mut events, child_id, ThreadStatus::Completed).await;
    let after_user = json_req(&app, Method::GET, &format!("/api/threads/{child_id}"), None).await;
    assert_eq!(after_user["runs"][0]["status"], "queued");
    assert_eq!(after_user["runs"][1]["status"], "completed");

    mcp_tool(
        &app,
        "thread_send",
        json!({"thread_id": child_id, "prompt":"agent initiated message"}),
    )
    .await;
    let after_agent = json_req(&app, Method::GET, &format!("/api/threads/{child_id}"), None).await;
    assert_eq!(after_agent["runs"][2]["status"], "queued");

    assert_eq!(
        mcp_tool(&app, "pause_all", json!({"paused":false})).await,
        false
    );
    wait_for_thread(&mut events, child_id, ThreadStatus::Completed).await;
    wait_for_thread(&mut events, child_id, ThreadStatus::Completed).await;
    let resumed = json_req(&app, Method::GET, &format!("/api/threads/{child_id}"), None).await;
    assert_eq!(resumed["runs"][0]["status"], "completed");
    assert_eq!(resumed["runs"][2]["status"], "completed");
}

#[tokio::test]
async fn pause_all_waiting_delegation_does_not_return_an_idle_empty_result() {
    let mut test_app = TestApp::new();
    let parent_id = test_app.create_parent().await;

    test_app
        .json(Method::PUT, "/api/pause-all", Some(json!({"paused":true})))
        .await;
    let wait_app = test_app.app.clone();
    let mut waiting = tokio::spawn(async move {
        mcp_tool(
            &wait_app,
            "delegate_task",
            json!({
                "parent_thread_id": parent_id,
                "title":"Paused wait child",
                "task":"wait for the pause to lift",
                "provider":"mock",
                "model":"mock",
                "isolation":"shared",
                "mode":"wait"
            }),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let threads = test_app.json(Method::GET, "/api/threads", None).await;
            if let Some(child_id) = threads.as_array().unwrap().iter().find_map(|thread| {
                (thread["parent_thread_id"] == json!(parent_id)
                    && thread["title"] == "Paused wait child")
                    .then(|| thread["id"].as_str().unwrap().to_owned())
            }) {
                let detail = test_app
                    .json(Method::GET, &format!("/api/threads/{child_id}"), None)
                    .await;
                if detail["runs"]
                    .as_array()
                    .is_some_and(|runs| !runs.is_empty() && runs[0]["status"] == "queued")
                {
                    break;
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(25), test_app.events.recv()).await;
        }
    })
    .await
    .expect("paused wait child should be queued");
    assert_future_pending(
        &mut waiting,
        "a Wait delegation held by Pause all must remain pending",
    )
    .await;
    test_app
        .mcp_tool("pause_all", json!({"paused":false}))
        .await;
    let resumed = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed["status"], "completed");
    assert_eq!(resumed["summary"], "wait for the pause to lift");
}

#[cfg(unix)]
#[tokio::test]
async fn pause_all_keeps_waiting_delegation_open_across_fallback_followup() {
    use std::os::unix::fs::PermissionsExt;

    let wait_release = shell_wait_for_file("release-fallback");
    let script = format!(
        r#"#!/bin/sh
IFS= read -r line
touch fallback-started
{wait_release}
printf '%s\n' '{{"type":"error","error":{{"type":"usage_limit","message":"You have hit your weekly usage limit","reset_at":"2030-01-01T00:00:00Z"}}}}'
"#
    );
    let mut test_app = TestApp::with_config(|cfg, workspace| {
        let fake_claude = workspace.join("fake-claude-fallback");
        std::fs::write(&fake_claude, &script).unwrap();
        std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o700)).unwrap();
        cfg.enabled_providers = vec![ProviderId::Claude, ProviderId::Mock];
        cfg.fallback_models = vec![t3_core::ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            agent: None,
        }];
        cfg.verify_max_auto_fixes = 1;
        cfg.providers.claude_bin = fake_claude;
    });
    let parent_id = test_app.create_parent().await;

    let wait_app = test_app.app.clone();
    let mut waiting = tokio::spawn(async move {
        mcp_tool(
            &wait_app,
            "delegate_task",
            json!({
                "parent_thread_id": parent_id,
                "title":"Verify follow-up wait child",
                "task":"[quota-trigger] initial attempt",
                "provider":"claude",
                "model":"mock",
                "isolation":"shared",
                "mode":"wait"
            }),
        )
        .await
    });

    wait_for_file(
        &test_app.dir.0.join("fallback-started"),
        Duration::from_secs(5),
    )
    .await;
    let threads = test_app.json(Method::GET, "/api/threads", None).await;
    let child_id: Uuid = threads
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| {
            thread["parent_thread_id"] == json!(parent_id)
                && thread["title"] == "Verify follow-up wait child"
        })
        .map(|thread| serde_json::from_value(thread["id"].clone()).unwrap())
        .expect("delegated child should exist");
    test_app
        .json(Method::PUT, "/api/pause-all", Some(json!({"paused":true})))
        .await;
    std::fs::write(test_app.dir.0.join("release-fallback"), "ready").unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let detail = test_app
                .json(Method::GET, &format!("/api/threads/{child_id}"), None)
                .await;
            if detail["runs"].as_array().unwrap().len() == 2
                && detail["runs"][1]["status"] == "queued"
            {
                break;
            }
            let _ = tokio::time::timeout(Duration::from_millis(25), test_app.events.recv()).await;
        }
    })
    .await
    .expect("the verify follow-up should remain queued while paused");
    assert_future_pending(&mut waiting, "Wait must cover the queued verify follow-up").await;

    test_app
        .mcp_tool("pause_all", json!({"paused":false}))
        .await;
    let result = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["status"], "completed");
}

#[cfg(unix)]
#[tokio::test]
async fn restart_restores_quota_hold_before_dispatching_queued_runs() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new();
    let count_file = tmp.0.join("claude-calls");
    let reset_file = tmp.0.join("reset-at");
    let script = format!(
        r#"#!/bin/sh
model=
while test "$#" -gt 0; do
    if test "$1" = "--model"; then model=$2; shift 2; else shift; fi
done
IFS= read -r prompt
printf '%s\n' "$model" >> '{}'
if test ! -f '{}'; then
    reset=$(( $(date +%s) + 12 ))
    printf '%s\n' "$reset" > '{}'
else
    reset=$(cat '{}')
fi
if test "$model" = "claude-opus-5-5" && test "$(grep -c '^claude-opus-5-5$' '{}')" -eq 1; then
    message='Opus limit'
elif test "$model" = "claude-haiku-5-5" && test "$(grep -c '^claude-haiku-5-5$' '{}')" -eq 1; then
    message='Haiku limit'
else
    printf '%s\n' '{{"type":"result","subtype":"success","result":"done"}}'
    exit 0
fi
printf '{{"type":"rate_limit_event","message":"%s","rate_limit_info":{{"status":"rejected","resetsAt":%s,"rateLimitType":"five_hour"}}}}\n' "$message" "$reset"
"#,
        count_file.display(),
        reset_file.display(),
        reset_file.display(),
        reset_file.display(),
        count_file.display(),
        count_file.display()
    );
    let fake_claude = tmp.0.join("fixture-claude");
    std::fs::write(&fake_claude, script).unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    let claude_calls = || {
        std::fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count()
    };
    let opus_calls = || {
        std::fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .filter(|model| *model == "claude-opus-5-5")
            .count()
    };

    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        host: "127.0.0.1".into(),
        port: 0,
        enabled_providers: vec![ProviderId::Mock, ProviderId::Claude],
        ..Default::default()
    };
    config.providers.claude_bin = fake_claude;
    let state = ServerState::new(config.clone(), "http://127.0.0.1:3774".into()).unwrap();
    let app = router(state);
    let workspace = tmp.0.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let id = create_parent(&app, &workspace).await;
    json_req(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({
            "rate_limit_max_retries":0,
            "auto_resume_limited_threads":false
        })),
    )
    .await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({
            "prompt":"Opus limit trigger",
            "model_selection":{"provider":"claude","model":"claude-opus-5-5"}
        })),
    )
    .await;
    let detail = wait_for_runs(&app, id, 1).await;
    let reset: i64 = detail["runs"][0]["error_message"]
        .as_str()
        .unwrap()
        .rsplit_once("reset_at: ")
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap();
    assert_eq!(opus_calls(), 1);

    let swarm_workspace = tmp.0.join("swarm-workspace");
    std::fs::create_dir(&swarm_workspace).unwrap();
    let swarm_thread = create_parent(&app, &swarm_workspace).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{swarm_thread}/messages"),
        Some(json!({
            "prompt":"/swarm verify the quota end notice",
            "model_selection":{"provider":"claude","model":"claude-haiku-5-5"}
        })),
    )
    .await;
    let swarm_limited = wait_for_runs(&app, swarm_thread, 1).await;
    assert_eq!(swarm_limited["runs"][0]["status"], "rate-limited");
    let swarm_limited_run_id = swarm_limited["runs"][0]["id"].as_str().unwrap().to_owned();

    let held_workspace = tmp.0.join("held-workspace");
    std::fs::create_dir(&held_workspace).unwrap();
    let held = create_parent(&app, &held_workspace).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{held}/messages"),
        Some(json!({
            "prompt":"queued claude task",
            "model_selection":{"provider":"claude","model":"claude-opus-5-5"}
        })),
    )
    .await;
    let held_detail = wait_for_runs(&app, held, 1).await;
    assert_eq!(held_detail["runs"][0]["status"], "queued");
    let held_run_id = held_detail["runs"][0]["id"].as_str().unwrap().to_owned();

    let independent_workspace = tmp.0.join("independent-workspace");
    std::fs::create_dir(&independent_workspace).unwrap();
    let independent = create_parent(&app, &independent_workspace).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{independent}/messages"),
        Some(json!({
            "prompt":"independent mock task",
            "model_selection":{"provider":"mock","model":"mock"}
        })),
    )
    .await;
    let independent_detail = wait_for_runs(&app, independent, 1).await;
    assert_eq!(independent_detail["runs"][0]["status"], "completed");
    let other_model_workspace = tmp.0.join("other-model-workspace");
    std::fs::create_dir(&other_model_workspace).unwrap();
    let other_model = create_parent(&app, &other_model_workspace).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{other_model}/messages"),
        Some(json!({
            "prompt":"independent Sonnet task",
            "model_selection":{"provider":"claude","model":"claude-sonnet-5-5"}
        })),
    )
    .await;
    let other_model_detail = wait_for_runs(&app, other_model, 1).await;
    assert_eq!(other_model_detail["runs"][0]["status"], "completed");
    let older_limit_workspace = tmp.0.join("older-limit-workspace");
    std::fs::create_dir(&older_limit_workspace).unwrap();
    let older_limit_thread = create_parent(&app, &older_limit_workspace).await;
    drop(app);

    let db = rusqlite::Connection::open(config.db_path()).unwrap();
    let older_reset = reset - 3;
    let older_ended = chrono::Utc::now();
    db.execute(
        "INSERT INTO runs (id,thread_id,ordinal,provider,model,status,prompt,error_message,started_at,completed_at)
         VALUES (?1,?2,1,?3,?4,?5,'older quota fixture',?6,?7,?7)",
        rusqlite::params![
            Uuid::new_v4().to_string(),
            older_limit_thread.to_string(),
            json!(ProviderId::Claude).to_string(),
            "claude-opus-5-5",
            json!(RunStatus::RateLimited).to_string(),
            format!("capacity: Opus limit (reset_at: {older_reset})"),
            older_ended.to_rfc3339(),
        ],
    )
    .unwrap();
    let swarm_notice_count = || {
        db.query_row(
            "SELECT count(*) FROM swarm_messages WHERE sender='system' AND sender_run_id=?1",
            [&swarm_limited_run_id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(
        swarm_notice_count(),
        1,
        "one Swarm end notice exists before restart"
    );
    let runs = |thread_id: Uuid| {
        let mut stmt = db
            .prepare("SELECT status,started_at FROM runs WHERE thread_id=?1 ORDER BY ordinal")
            .unwrap();
        stmt.query_map([thread_id.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    };

    let mut server = tokio::spawn(t3_server::serve(config));
    let target = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let mock = &runs(independent)[0];
            let queued = &runs(held)[0];
            if mock.0 == "\"completed\"" && chrono::Utc::now().timestamp() >= reset - 1 {
                break (mock.clone(), queued.clone());
            }
            if server.is_finished() {
                panic!("restarted serve exited early: {:?}", (&mut server).await);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("the restarted server remains available until the reset");
    assert_eq!(target.0.0, "\"completed\"");
    assert_eq!(
        target.1.0, "\"queued\"",
        "the hold is restored before queue dispatch"
    );
    assert_eq!(opus_calls(), 1, "Opus must not start before its reset");
    assert_eq!(
        swarm_notice_count(),
        1,
        "restart preserves the single end notice"
    );
    let resumed = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let rows = runs(held);
            if rows.len() == 1 && rows[0].0 == "\"completed\"" {
                break rows[0].1.parse::<chrono::DateTime<chrono::Utc>>().unwrap();
            }
            assert!(!server.is_finished());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the queued Claude task resumes after reset");
    assert!(
        resumed.timestamp() >= reset,
        "queued run started before reset_at"
    );
    assert_eq!(
        claude_calls(),
        4,
        "Haiku, Sonnet, and resumed Opus ran once each"
    );
    assert_eq!(
        opus_calls(),
        2,
        "the queued Opus task starts once after reset"
    );
    let notices: i64 = db
        .query_row(
            "SELECT count(*) FROM turn_items WHERE run_id=?1 AND kind=?2
             AND json_type(payload_text,'$.held_until')='text'",
            rusqlite::params![held_run_id, json!(TurnItemKind::SystemNotice).to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        notices, 1,
        "the non-Swarm wait notice is stored exactly once"
    );
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn busy_sqlite_on_finish_keeps_notified_memory_and_db_consistent() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let config = state.config.clone();
    let store = state.store.clone();
    let coordinator = state.coordinator.clone();
    let mut events = coordinator.subscribe();
    let app = router(state);

    let thread_id = create_parent(&app, &tmp.0).await;
    let first = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{thread_id}/messages"),
        Some(json!({"prompt": "[slow] hold during finish"})),
    )
    .await;
    let run_id: Uuid = serde_json::from_value(first["run_id"].clone()).unwrap();
    let queued = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{thread_id}/messages"),
        Some(json!({"prompt": "queued follow-up", "behavior": "queue"})),
    )
    .await;
    let queued_followup_id: Uuid = serde_json::from_value(queued["run_id"].clone()).unwrap();

    // The mock emits assistant deltas after its tool items have been persisted.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                events.recv().await.unwrap(),
                WsServerMessage::Delta { thread_id: id, run_id: event_run_id, channel, .. }
                    if id == thread_id && event_run_id == run_id && channel == "assistant"
            ) {
                break;
            }
        }
    })
    .await
    .expect("slow run did not emit an assistant delta");

    // Hold a separate SQLite write transaction so finish_run_and_thread hits SQLITE_BUSY.
    let blocker = rusqlite::Connection::open(config.db_path()).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let mut saw_persist_error = false;
    let mut saw_terminal_run_event = false;
    let mut saw_terminal_thread_event = false;
    tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            match events.recv().await.unwrap() {
                WsServerMessage::Error { message }
                    if message.contains("Could not persist completion")
                        && message.contains(&run_id.to_string()) =>
                {
                    saw_persist_error = true;
                    break;
                }
                WsServerMessage::RunStatusChanged {
                    thread_id: id,
                    run_id: event_run_id,
                    status,
                    ..
                } if id == thread_id
                    && event_run_id == run_id
                    && matches!(
                        status,
                        RunStatus::Completed
                            | RunStatus::Failed
                            | RunStatus::Cancelled
                            | RunStatus::RateLimited
                    ) =>
                {
                    saw_terminal_run_event = true;
                    break;
                }
                WsServerMessage::ThreadStatusChanged {
                    thread_id: id,
                    status,
                } if id == thread_id
                    && matches!(
                        status,
                        ThreadStatus::Completed
                            | ThreadStatus::Failed
                            | ThreadStatus::Interrupted
                            | ThreadStatus::RateLimited
                    ) =>
                {
                    saw_terminal_thread_event = true;
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for persist failure error event");

    blocker.execute_batch("ROLLBACK;").unwrap();
    drop(blocker);

    assert!(
        saw_persist_error,
        "expected WsServerMessage::Error on persist failure"
    );
    assert!(
        !saw_terminal_run_event,
        "terminal RunStatusChanged must not be emitted when finish_run_and_thread fails"
    );
    assert!(
        !saw_terminal_thread_event,
        "terminal ThreadStatusChanged must not be emitted when finish_run_and_thread fails"
    );

    let snapshot = coordinator.monitor_snapshot(0).await.unwrap();
    assert!(
        snapshot
            .active_runs
            .iter()
            .any(|run| run.thread_id == thread_id && run.run_id == run_id),
        "in-memory active run must remain registered while DB stays Running: {:?}",
        snapshot.active_runs
    );

    let db_thread = store.get_thread(thread_id).await.unwrap();
    assert_eq!(db_thread.status, ThreadStatus::Running);
    let db_runs = store.list_runs(thread_id).await.unwrap();
    assert_eq!(db_runs.len(), 2);
    assert_eq!(db_runs[0].id, run_id);
    assert_eq!(db_runs[0].status, RunStatus::Running);
    assert!(db_runs[0].completed_at.is_none());
    assert_eq!(db_runs[1].id, queued_followup_id);
    assert_eq!(db_runs[1].status, RunStatus::Queued);
}
