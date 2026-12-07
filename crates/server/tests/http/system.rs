use crate::common::*;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use t3_core::{
    AuthConfig, ProviderId, Run, RunStatus, ServerConfig, Store, ThreadStatus, TurnItemKind,
    WsServerMessage,
};
use t3_server::{ServerState, router};
use uuid::Uuid;

#[tokio::test]
async fn typst_rejects_blank_and_oversized_source() {
    let tmp = TempDir::new();
    let app = router(tmp.state(AuthConfig::LocalOnly));
    for source in [" ".to_owned(), "x".repeat(16 * 1024 + 1)] {
        let (status, _) = json_response(
            &app,
            Method::POST,
            "/api/render/typst",
            json!({"kind": "inline", "source": source}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires the Typst CLI and macOS sandbox"]
async fn typst_renders_source_with_an_empty_project_root() {
    let tmp = TempDir::new();
    let app = router(tmp.state(AuthConfig::LocalOnly));
    for (kind, source) in [
        ("inline", "frac(a, b)"),
        ("display", "sum_(k=1)^n k = frac(n(n+1), 2)"),
        ("document", "= 見出し\n本文と $sqrt(x)$"),
    ] {
        let result = json_req(
            &app,
            Method::POST,
            "/api/render/typst",
            Some(json!({"kind": kind, "source": source})),
        )
        .await;
        let svg = result["svg"].as_str().unwrap();
        assert!(svg.starts_with("<svg ") && svg.contains("<path"), "{kind}");
    }

    let sentinel = tmp.0.join("outside-typst-project.txt");
    std::fs::write(&sentinel, "outside file fixture").unwrap();
    let path = serde_json::to_string(&sentinel).unwrap();
    let (status, body) = json_response(
        &app,
        Method::POST,
        "/api/render/typst",
        json!({"kind": "document", "source": format!("#read({path})")}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body.contains("outside file fixture"));
}

#[tokio::test]
async fn legacy_antigravity_records_and_settings_do_not_break_read_apis() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let config = state.config.clone();
    let store = state.store.clone();
    let app = router(state);
    let thread_id = create_parent(&app, &tmp.0).await;
    let thread = store.get_thread(thread_id).await.unwrap();
    let board = store.ensure_swarm_board(thread.clone()).await.unwrap();
    let run_id = Uuid::new_v4();
    store
        .create_run(Run {
            id: run_id,
            thread_id,
            ordinal: 1,
            provider: ProviderId::Mock,
            model: "legacy-model".into(),
            effort: None,
            status: RunStatus::Completed,
            prompt: "legacy fixture".into(),
            provider_session_id: Some("legacy-session".into()),
            input_tokens: Some(10),
            output_tokens: Some(5),
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: Some(1),
            error_message: None,
            started_at: chrono::Utc::now(),
            completed_at: Some(chrono::Utc::now()),
        })
        .await
        .unwrap();

    // Model a database and settings file written before the provider was removed.
    t3_store::set_legacy_antigravity_records(&config.db_path(), thread_id, run_id, board.board_id)
        .unwrap();
    std::fs::write(
        config.runtime_settings_path(),
        r#"{"default_model":{"provider":"antigravity","model":"legacy-model"},"antigravity_mcp_enabled":true,"antigravity_quota_probe":true}"#,
    ).unwrap();

    drop(app);
    drop(store);
    let state = ServerState::new(
        ServerConfig {
            data_dir: config.data_dir.clone(),
            enabled_providers: vec![ProviderId::Mock],
            auth: AuthConfig::LocalOnly,
            ..Default::default()
        },
        "http://127.0.0.1:3774".into(),
    )
    .unwrap();
    state.store.get_thread(thread_id).await.unwrap();
    state.store.list_runs(thread_id).await.unwrap();
    let restarted = router(state);
    assert_eq!(
        status(&restarted, "/healthz", LOCAL, &[]).await,
        StatusCode::OK
    );
    let list = json_req(&restarted, Method::GET, "/api/threads", None).await;
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|thread| thread["id"] == thread_id.to_string())
    );
    let detail = json_req(
        &restarted,
        Method::GET,
        &format!("/api/threads/{thread_id}"),
        None,
    )
    .await;
    assert_eq!(
        detail["thread"]["model_selection"]["provider"],
        "antigravity"
    );
    assert_eq!(detail["runs"][0]["provider"], "antigravity");
    let stats = json_req(&restarted, Method::GET, "/api/stats/orch", None).await;
    assert!(!stats.as_array().unwrap().is_empty());
    assert!(
        stats
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["provider"] == "antigravity")
    );
    let settings = json_req(&restarted, Method::GET, "/api/settings", None).await;
    assert_eq!(
        settings["settings"]["default_model"]["provider"],
        "antigravity"
    );
    let patched = json_req(
        &restarted,
        Method::PATCH,
        "/api/settings",
        Some(json!({"follow_up_behavior":"queue"})),
    )
    .await;
    assert_eq!(
        patched["settings"]["default_model"]["provider"],
        "antigravity"
    );
    let persisted = std::fs::read_to_string(config.runtime_settings_path()).unwrap();
    assert!(
        persisted.contains(r#""provider": "antigravity""#),
        "{persisted}"
    );
    let board = json_req(
        &restarted,
        Method::GET,
        &format!("/api/threads/{thread_id}/swarm"),
        None,
    )
    .await;
    assert_eq!(board["members"][0]["provider"], "antigravity");
    assert!(
        board["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|member| member["provider"] == "antigravity")
    );
}

#[tokio::test]
async fn unknown_provider_is_rejected_at_api_and_mcp_input_boundaries() {
    let tmp = TempDir::new();
    let app = router(tmp.state(AuthConfig::LocalOnly));
    let thread_id = create_parent(&app, &tmp.0).await;

    for (method, path, body) in [
        (
            Method::POST,
            "/api/threads".to_owned(),
            json!({"project_id":Uuid::new_v4(),"title":"bad","model_selection":{"provider":"future-provider","model":"model"}}),
        ),
        (
            Method::PATCH,
            "/api/settings".to_owned(),
            json!({"default_model":{"provider":"future-provider","model":"model"}}),
        ),
        (
            Method::PATCH,
            format!("/api/projects/{}", Uuid::new_v4()),
            json!({"default_model":{"provider":"future-provider","model":"model"}}),
        ),
        (
            Method::PATCH,
            format!("/api/threads/{thread_id}"),
            json!({"model_selection":{"provider":"future-provider","model":"model"}}),
        ),
        (
            Method::POST,
            format!("/api/threads/{thread_id}/fork"),
            json!({"target_model":{"provider":"future-provider","model":"model"}}),
        ),
        (
            Method::POST,
            format!("/api/threads/{thread_id}/swarm/workers"),
            json!({"name":"bad","brief":"work","provider":"future-provider"}),
        ),
    ] {
        let (status, body) = json_response(&app, method, &path, body).await;
        assert!(status.is_client_error(), "{path} returned {status}: {body}");
        assert!(body.contains("unknown provider"), "{path}: {body}");
    }

    for (name, arguments) in [
        (
            "swarm_add_worker",
            json!({"thread_id":thread_id,"name":"bad","brief":"work","provider":"future-provider"}),
        ),
        (
            "delegate_task",
            json!({"parent_thread_id":thread_id,"title":"bad","task":"work","provider":"future-provider","model":"model"}),
        ),
        (
            "thread_fork",
            json!({"thread_id":thread_id,"provider":"future-provider","model":"model"}),
        ),
        (
            "thread_fork",
            json!({"thread_id":thread_id,"target_model":{"provider":"future-provider","model":"model"}}),
        ),
    ] {
        let response = json_req(
            &app,
            Method::POST,
            "/mcp",
            Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}})),
        )
        .await;
        assert_eq!(response["result"]["isError"], true, "{name}: {response}");
        assert!(
            response.to_string().contains("unknown provider"),
            "{name}: {response}"
        );
    }
}

#[tokio::test]
async fn mock_rest_mcp_worktrees_handoff_search_compression_and_attachments() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    git(
        &workspace,
        &[
            "-c",
            "user.name=T3 Test",
            "-c",
            "user.email=t3@example.test",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ],
    );
    let state = tmp.state(AuthConfig::LocalOnly);
    #[cfg(unix)]
    let config = state.config.clone();
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &workspace).await;
    let detail_path = format!("/api/threads/{id}");
    let message_path = format!("{detail_path}/messages");
    let result = json_req(
        &app,
        Method::POST,
        &message_path,
        Some(json!({"prompt":"文字起こし [large-output] [rate-limit-once]"})),
    )
    .await;
    assert!(result["run_id"].is_string());
    wait_for_thread_timeout(
        &mut events,
        id,
        ThreadStatus::Completed,
        Duration::from_secs(12),
    )
    .await;
    let stats = json_req(&app, Method::GET, "/api/stats/db", None).await;
    assert!(stats["raw_payload_bytes"].as_u64().unwrap() > 100 * 1024);
    assert!(stats["compression_ratio"].as_f64().unwrap() < 0.1);
    assert_eq!(stats["dedup_blobs_count"], 1);
    let hits = json_req(
        &app,
        Method::GET,
        "/api/search?q=%E6%96%87%E5%AD%97%E8%B5%B7%E3%81%93%E3%81%97",
        None,
    )
    .await;
    assert!(
        hits.as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["thread_id"] == json!(id))
    );
    let pinned = json_req(
        &app,
        Method::PATCH,
        &detail_path,
        Some(json!({"pinned":true})),
    )
    .await;
    assert_eq!(pinned["pinned"], true);
    let fork = json_req(
        &app,
        Method::POST,
        &format!("{detail_path}/fork"),
        Some(json!({"title":"Fork"})),
    )
    .await;
    let fork_id = fork["id"].as_str().unwrap();
    let fork_path = format!("/api/threads/{fork_id}");
    let fork_detail = json_req(&app, Method::GET, &fork_path, None).await;
    assert_eq!(fork["parent_thread_id"], json!(id));
    assert_eq!(fork_detail["items"][0]["kind"], "handoff");
    assert!(
        fork_detail["handoffs"][0]["summary"]
            .as_str()
            .unwrap()
            .contains("文字起こし")
    );
    json_req(
        &app,
        Method::POST,
        &format!("{fork_path}/messages"),
        Some(json!({"prompt":"continue fork"})),
    )
    .await;
    wait_for_thread_timeout(
        &mut events,
        fork_id.parse().unwrap(),
        ThreadStatus::Completed,
        Duration::from_secs(12),
    )
    .await;
    let fork_detail = json_req(&app, Method::GET, &fork_path, None).await;
    assert!(fork_detail["items"].as_array().unwrap().iter().any(|item| {
        item["kind"] == "assistant_message"
            && item["payload"]["text"]
                .as_str()
                .is_some_and(|text| text.contains("Current request:\ncontinue fork"))
    }));

    let child = mcp_tool(
        &app,
        "delegate_task",
        json!({
            "parent_thread_id": id, "title":"Child","task":"child result","provider":"mock",
            "model":"mock", "isolation":"worktree", "base_ref":"HEAD", "mode":"wait"
        }),
    )
    .await;
    assert_eq!(child["status"], "completed");
    assert_eq!(child["summary"], "child result");
    assert!(
        Path::new(child["worktree_path"].as_str().unwrap())
            .join(".git")
            .exists()
    );
    let child_id: Uuid = serde_json::from_value(child["child_thread_id"].clone()).unwrap();
    let mut child_event = false;
    let mut item_event = false;
    while let Ok(event) = events.try_recv() {
        child_event |= matches!(&event, WsServerMessage::SubagentUpdated {
            parent_thread_id, child_thread_id, status: ThreadStatus::Completed
        } if *parent_thread_id == id && *child_thread_id == child_id);
        item_event |= matches!(&event, WsServerMessage::TurnItemAdded { thread_id, item }
            if *thread_id == id && item.kind == TurnItemKind::Subagent);
    }
    assert!(child_event && item_event);
    let detail = json_req(&app, Method::GET, &detail_path, None).await;
    assert!(
        detail["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "subagent" && item["summary"] == "child result")
    );

    json_req(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"auto_resume_limited_threads": false})),
    )
    .await;
    let limited_child = mcp_tool(
        &app,
        "delegate_task",
        json!({
            "parent_thread_id": id, "title":"Limited child","task":"[rate-limit-once]",
            "provider":"mock", "model":"mock", "mode":"wait"
        }),
    )
    .await;
    assert_eq!(limited_child["status"], "rate-limited");
    assert_eq!(
        limited_child["summary"],
        "capacity: provider=mock model=mock reset_at=unknown; re-run on another provider. mock limit"
    );

    let content = format!(
        "--t3\r\nContent-Disposition: form-data; name=\"file\"; filename=\"hello.txt\"\r\nContent-Type: text/plain\r\n\r\nattachment bytes\r\n--t3\r\nContent-Disposition: form-data; name=\"thread_id\"\r\n\r\n{id}\r\n--t3--\r\n"
    );
    let upload = |content| {
        Request::post("/api/attachments")
            .header(header::CONTENT_TYPE, "multipart/form-data; boundary=t3")
            .body(Body::from(content))
            .unwrap()
    };
    let response = request(&app, upload(content.clone())).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let attachment: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(attachment["thread_id"], json!(id));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for (path, mode) in [
            (config.data_dir.clone(), 0o700),
            (config.worktrees_dir(), 0o700),
            (config.attachments_dir(), 0o700),
            (config.db_path(), 0o600),
            (
                PathBuf::from(attachment["storage_path"].as_str().unwrap()),
                0o600,
            ),
        ] {
            assert_eq!(
                path.metadata().unwrap().permissions().mode() & 0o777,
                mode,
                "{path:?}"
            );
        }
    }
    let response = request(
        &app,
        Request::get(format!(
            "/api/attachments/{}",
            attachment["id"].as_str().unwrap()
        ))
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(response.headers()[header::CONTENT_TYPE], "text/plain");
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"hello.txt\"; filename*=UTF-8''hello.txt"
    );
    assert_eq!(
        to_bytes(response.into_body(), 65536)
            .await
            .unwrap()
            .as_ref(),
        b"attachment bytes"
    );
    assert_eq!(
        request(
            &app,
            upload(content.replace("hello.txt", "../traversal.txt"))
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    let models = json_req(&app, Method::GET, "/api/stats/orch", None).await;
    assert_eq!(models[0]["total_runs"], 4);
    assert_eq!(models[0]["completed_runs"], 3);
    assert_eq!(models[0]["total_output_tokens"], 3);
    assert_eq!(models[0]["total_cache_read_tokens"], 0);
    assert_eq!(models[0]["total_cache_creation_tokens"], 0);
    assert_eq!(models[0]["total_reasoning_tokens"], 0);

    let meta = json_req(&app, Method::GET, "/api/meta", None).await;
    assert_eq!(meta["telemetry_enabled"], false);
    assert_eq!(meta["privacy"]["allowed_outbound_urls"], json!([]));
    let index = request(&app, Request::get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(index.status(), StatusCode::OK);
    assert_eq!(index.headers()["x-content-type-options"], "nosniff");
    assert_eq!(index.headers()["referrer-policy"], "no-referrer");
    assert_eq!(index.headers()["x-frame-options"], "DENY");
    assert!(
        index.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    assert_eq!(
        to_bytes(index.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .as_ref(),
        include_bytes!("../../../../web/index.html")
    );
}

#[tokio::test]
async fn usage_route_requires_authentication_and_valid_window() {
    let dir = TempDir::new();
    let app = router(dir.state(AuthConfig::Bearer {
        token: TOKEN.into(),
    }));
    assert_eq!(
        status(&app, "/api/usage?days=7", REMOTE, &[]).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(
            &app,
            "/api/usage?days=2",
            REMOTE,
            &[("authorization", &format!("Bearer {TOKEN}"))],
        )
        .await,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn usage_route_buckets_both_sides_of_jst_midnight() {
    use chrono::{Duration, FixedOffset, Utc};
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let store = state.store.clone();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    let offset = FixedOffset::east_opt(9 * 3600).unwrap();
    let today_jst = Utc::now().with_timezone(&offset).date_naive();
    let midnight = (today_jst - Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(offset)
        .unwrap()
        .to_utc();
    for (ordinal, at, tokens, model) in [
        (1, midnight - Duration::seconds(1), 11, "fixture"),
        (2, midnight, 22, "fixture"),
        (3, midnight, 0, "zero-token-model"),
        (4, midnight, 1, "<synthetic>"),
    ] {
        store
            .create_run(Run {
                id: Uuid::new_v4(),
                thread_id: id,
                ordinal,
                provider: ProviderId::Mock,
                model: model.into(),
                effort: None,
                status: RunStatus::Completed,
                prompt: String::new(),
                provider_session_id: None,
                input_tokens: Some(tokens),
                output_tokens: Some(0),
                cache_read_tokens: None,
                cache_creation_tokens: None,
                reasoning_tokens: None,
                duration_ms: Some(1),
                error_message: None,
                started_at: at,
                completed_at: Some(at),
            })
            .await
            .unwrap();
    }
    let report = json_req(
        &app,
        Method::GET,
        "/api/usage?days=7&tz_offset_mins=540",
        None,
    )
    .await;
    let buckets = report["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 7);
    assert_eq!(buckets[4]["by_provider"]["mock"]["total_tokens"], 11);
    assert_eq!(buckets[5]["by_provider"]["mock"]["total_tokens"], 23);
    assert_eq!(buckets[6]["key"], today_jst.to_string());
    assert!(
        report["window"]["since"]
            .as_str()
            .unwrap()
            .ends_with("T15:00:00Z")
    );
    let models = report["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["provider"] == "mock")
        .map(|row| row["model"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(models, vec!["fixture"]);
}

#[tokio::test]
async fn exclusive_daemon_lock_is_held_by_the_router() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let config = (*state.config).clone();
    let app = router(state);
    let attempt = || ServerState::new(config.clone(), "http://127.0.0.1:3774".into());
    assert!(
        attempt()
            .err()
            .unwrap()
            .to_string()
            .contains("another daemon")
    );
    drop(app);
    assert!(attempt().is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn usage_limits_probes_claude_and_codex_clis_with_cache_and_refresh() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new();
    let claude_counter = tmp.0.join("claude-count");
    let fake_claude = tmp.0.join("fake-claude");
    std::fs::write(
        &fake_claude,
        format!(
            r#"#!/bin/sh
printf '1\n' >> "{}"
read -r _line
printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"t3_limits","response":{{"subscription_type":"pro","rate_limits_available":true,"rate_limits":{{"five_hour":{{"utilization":40,"resets_at":"2026-11-25T08:00:00Z"}},"seven_day":{{"utilization":55,"resets_at":"2026-11-27T00:00:00Z"}}}}}}}}}}'
"#,
            claude_counter.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o700)).unwrap();

    let fake_codex = tmp.0.join("fake-codex");
    let reset_flag = tmp.0.join("codex-reset-applied");
    let idempotency_log = tmp.0.join("codex-idempotency-key");
    std::fs::write(
        &fake_codex,
        format!(
            r#"#!/bin/sh
read -r _init
printf '%s\n' '{{"id":1,"result":{{}}}}'
read -r req
case "$req" in
  *rateLimitResetCredit/consume*)
    printf '%s\n' "$req" > "{}"
    touch "{}"
    printf '%s\n' '{{"id":2,"result":{{"outcome":"reset"}}}}'
    ;;
  *)
    if [ -f "{}" ]; then
      printf '%s\n' '{{"id":2,"result":{{"rateLimits":{{"limitId":"codex","planType":"plus","primary":{{"usedPercent":0,"windowDurationMins":300,"resetsAt":1795593846}},"secondary":{{"usedPercent":0,"windowDurationMins":10080,"resetsAt":1795702939}}}},"rateLimitResetCredits":{{"availableCount":2,"credits":[{{"id":"c2","status":"available","expiresAt":1796163165}}]}}}}}}'
    else
      printf '%s\n' '{{"id":2,"result":{{"rateLimits":{{"limitId":"codex","planType":"plus","primary":{{"usedPercent":100,"windowDurationMins":300,"resetsAt":1795593846}},"secondary":{{"usedPercent":80,"windowDurationMins":10080,"resetsAt":1795702939}}}},"rateLimitResetCredits":{{"availableCount":3,"credits":[{{"id":"c1","status":"available","expiresAt":1796071038}}]}}}}}}'
    fi
    ;;
esac
"#,
            idempotency_log.display(),
            reset_flag.display(),
            reset_flag.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_codex, std::fs::Permissions::from_mode(0o700)).unwrap();

    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Claude, ProviderId::Codex, ProviderId::OpenCode],
        ..Default::default()
    };
    config.providers.claude_bin = fake_claude;
    config.providers.codex_bin = fake_codex;
    let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
    let app = router(state);

    let first = json_req(&app, Method::GET, "/api/usage/limits", None).await;
    let providers = first["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 3);
    assert_eq!(providers[0]["provider"], "claude");
    assert_eq!(providers[0]["status"], "ok");
    assert_eq!(providers[0]["plan"], "Pro");
    assert_eq!(providers[0]["windows"][0]["remaining_percent"], 60.0);
    assert_eq!(providers[0]["windows"][1]["remaining_percent"], 45.0);
    assert_eq!(providers[1]["provider"], "codex");
    assert_eq!(providers[1]["status"], "ok");
    assert_eq!(providers[1]["plan"], "ChatGPT Plus Subscription");
    assert_eq!(providers[1]["windows"][0]["remaining_percent"], 0.0);
    assert_eq!(providers[1]["windows"][1]["remaining_percent"], 20.0);
    assert_eq!(providers[1]["reset_credits"]["available_count"], 3);
    assert_eq!(providers[2]["provider"], "open-code");
    assert_eq!(providers[2]["status"], "unsupported");

    // Cached call should not re-spawn the CLI probe.
    let second = json_req(&app, Method::GET, "/api/usage/limits", None).await;
    assert_eq!(second["checked_at"], first["checked_at"]);
    assert_eq!(
        std::fs::read_to_string(&claude_counter)
            .unwrap()
            .lines()
            .count(),
        1
    );

    // Explicit refresh re-runs the probe.
    let _refreshed = json_req(&app, Method::GET, "/api/usage/limits?refresh=1", None).await;
    assert_eq!(
        std::fs::read_to_string(&claude_counter)
            .unwrap()
            .lines()
            .count(),
        2
    );

    // Redeem Codex reset credit via POST /api/usage/limits/reset-credit.
    let redeemed = json_req(
        &app,
        Method::POST,
        "/api/usage/limits/reset-credit",
        Some(json!({ "provider": "codex" })),
    )
    .await;
    assert_eq!(redeemed["outcome"], "reset");
    assert_eq!(
        redeemed["limits"]["providers"][1]["windows"][0]["remaining_percent"],
        100.0
    );
    assert_eq!(
        redeemed["limits"]["providers"][1]["reset_credits"]["available_count"],
        2
    );
    let logged_req = std::fs::read_to_string(&idempotency_log).unwrap();
    assert!(logged_req.contains("idempotencyKey"));
}

#[tokio::test]
async fn tier5_settings_get_patch_persistence_validation_and_live_meta() {
    let tmp = TempDir::new();
    let make_cfg = || ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Mock, ProviderId::Claude],
        default_model: t3_core::ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            agent: None,
        },
        auth: AuthConfig::LocalOnly,
        ..Default::default()
    };

    {
        let state = ServerState::new(make_cfg(), "http://127.0.0.1:3774".into()).unwrap();
        let app = router(state);

        // Initial GET /api/settings returns defaults and enabled_providers.
        let initial = json_req(&app, Method::GET, "/api/settings", None).await;
        assert_eq!(initial["settings"]["default_model"]["provider"], "mock");
        assert_eq!(initial["settings"]["default_model"]["model"], "mock");
        assert_eq!(initial["settings"]["follow_up_behavior"], "steer");
        assert_eq!(initial["settings"]["verify_max_auto_fixes"], 2);
        assert_eq!(initial["enabled_providers"], json!(["mock", "claude"]));

        // Reject disabled provider atomically without mutating state.
        let bad_provider = request(
            &app,
            Request::builder()
                .method(Method::PATCH)
                .uri("/api/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "default_model": {"provider": "codex", "model": "gpt-6.2-sol"},
                        "verify_max_auto_fixes": 5
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(bad_provider.status(), StatusCode::BAD_REQUEST);

        let after_bad = json_req(&app, Method::GET, "/api/settings", None).await;
        assert_eq!(after_bad["settings"]["default_model"]["provider"], "mock");
        assert_eq!(after_bad["settings"]["verify_max_auto_fixes"], 2);

        // Valid PATCH updates settings live.
        let patched = json_req(
            &app,
            Method::PATCH,
            "/api/settings",
            Some(json!({
                "default_model": {"provider": "claude", "model": "claude-sonnet-5-5", "effort": "medium"},
                "follow_up_behavior": "queue",
                "auto_resume_limited_threads": false,
                "rate_limit_max_retries": 2,
                "fallback_models": [{"provider": "mock", "model": "mock-fallback"}],
                "verify_max_auto_fixes": 4,
            })),
        )
        .await;
        assert_eq!(patched["settings"]["default_model"]["provider"], "claude");
        assert_eq!(
            patched["settings"]["default_model"]["model"],
            "claude-sonnet-5-5"
        );
        assert_eq!(patched["settings"]["follow_up_behavior"], "queue");
        assert_eq!(patched["settings"]["auto_resume_limited_threads"], false);
        assert_eq!(patched["settings"]["rate_limit_max_retries"], 2);
        assert_eq!(patched["settings"]["verify_max_auto_fixes"], 4);
        assert_eq!(patched["enabled_providers"], json!(["mock", "claude"]));

        // GET /api/meta reflects live follow_up_behavior and default_model immediately.
        let meta = json_req(&app, Method::GET, "/api/meta", None).await;
        assert_eq!(meta["follow_up_behavior"], "queue");
        assert_eq!(meta["default_model"]["provider"], "claude");
        assert_eq!(meta["default_model"]["model"], "claude-sonnet-5-5");
        assert_eq!(meta["default_model"]["effort"], "medium");

        // Creating a new thread without explicit model_selection uses the live default_model.
        let proj = json_req(
            &app,
            Method::POST,
            "/api/projects",
            Some(json!({"title": "Live Defaults", "workspace_root": tmp.0})),
        )
        .await;
        let thread = json_req(
            &app,
            Method::POST,
            "/api/threads",
            Some(json!({"project_id": proj["id"], "title": "Default Model Thread"})),
        )
        .await;
        assert_eq!(thread["model_selection"]["provider"], "claude");
        assert_eq!(thread["model_selection"]["model"], "claude-sonnet-5-5");
    }

    // Reopen ServerState from the same data_dir and confirm persistence across restart.
    {
        let reopened = ServerState::new(make_cfg(), "http://127.0.0.1:3774".into()).unwrap();
        let app = router(reopened);

        let persisted = json_req(&app, Method::GET, "/api/settings", None).await;
        assert_eq!(persisted["settings"]["default_model"]["provider"], "claude");
        assert_eq!(
            persisted["settings"]["default_model"]["model"],
            "claude-sonnet-5-5"
        );
        assert_eq!(persisted["settings"]["follow_up_behavior"], "queue");
        assert_eq!(persisted["settings"]["auto_resume_limited_threads"], false);
        assert_eq!(persisted["settings"]["rate_limit_max_retries"], 2);
        assert_eq!(persisted["settings"]["verify_max_auto_fixes"], 4);

        let meta = json_req(&app, Method::GET, "/api/meta", None).await;
        assert_eq!(meta["follow_up_behavior"], "queue");
        assert_eq!(meta["default_model"]["model"], "claude-sonnet-5-5");
    }
}
