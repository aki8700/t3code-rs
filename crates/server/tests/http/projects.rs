use crate::common::*;
use axum::http::Method;
use serde_json::json;
use t3_core::{AuthConfig, ProviderId, Run, RunStatus, Store, ThreadStatus};
use t3_server::router;
use uuid::Uuid;

/// The global skills folder is in the real home, so a failed test must not leave files there.
struct RemoveOnDrop(std::path::PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn project_patch_workspace_meta_and_instructions_injection() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("ws");
    std::fs::create_dir_all(workspace.join(".claude/commands")).unwrap();
    std::fs::create_dir_all(workspace.join(".claude/skills/project-skill")).unwrap();
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(
        workspace.join(".claude/commands/deploy.md"),
        "# Deploy helper\nDeploys safely\n",
    )
    .unwrap();
    std::fs::write(
        workspace.join(".claude/skills/project-skill/SKILL.md"),
        "---\ndescription: project skill\n---\n",
    )
    .unwrap();
    std::fs::write(workspace.join("src/main.rs"), "fn main() {}\n").unwrap();

    let home = std::env::home_dir().unwrap();
    let global_name = format!("global-{}", Uuid::new_v4());
    let global_skill = home.join(".agents/skills").join(&global_name);
    let _cleanup = RemoveOnDrop(global_skill.clone());
    std::fs::create_dir_all(&global_skill).unwrap();
    std::fs::write(
        global_skill.join("SKILL.md"),
        "---\ndescription: global skill\n---\n",
    )
    .unwrap();

    let state = tmp.state(AuthConfig::LocalOnly);
    let store = state.store.clone();
    let mut events = state.coordinator.subscribe();
    let app = router(state);

    let proj = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Meta Proj", "workspace_root": workspace})),
    )
    .await;
    let pid = proj["id"].as_str().unwrap();

    let updated = json_req(
        &app,
        Method::PATCH,
        &format!("/api/projects/{pid}"),
        Some(json!({
            "title": "Meta Proj v2",
            "instructions": "  Always respond in Japanese.\n  ",
            "verify_command": "echo ok"
        })),
    )
    .await;
    assert_eq!(updated["title"], "Meta Proj v2");
    assert_eq!(updated["instructions"], "  Always respond in Japanese.\n  ");
    assert_eq!(updated["verify_command"], "echo ok");

    let meta = json_req(
        &app,
        Method::GET,
        &format!("/api/projects/{pid}/workspace-meta"),
        None,
    )
    .await;
    assert!(
        meta["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "deploy")
    );
    assert!(meta["commands"].as_array().unwrap().iter().any(|c| {
        c["name"] == "project-skill" && c["source"] == ".claude/skills/project-skill/SKILL.md"
    }));
    assert!(meta["commands"].as_array().unwrap().iter().any(|c| {
        c["name"] == global_name
            && c["source"] == format!("~/.agents/skills/{global_name}/SKILL.md")
    }));
    assert!(
        meta["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "src/main.rs")
    );

    // First turn in a new thread receives the project instructions prefix.
    let thread = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": pid,
            "title": "Instructions Check",
            "model_selection": {"provider": "mock", "model": "mock"}
        })),
    )
    .await;
    let tid: Uuid = thread["id"].as_str().unwrap().parse().unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{tid}/messages"),
        Some(json!({"prompt": "say hi"})),
    )
    .await;
    wait_for_thread(&mut events, tid, ThreadStatus::Completed).await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{tid}"), None).await;
    let reply = detail["items"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|item| item["kind"] == "assistant_message")
        .and_then(|item| item["payload"]["text"].as_str())
        .unwrap();
    assert!(reply.contains("Project instructions:\n  Always respond in Japanese.\n  "));

    // Native resume should reuse provider context without sending the instructions again.
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{tid}/messages"),
        Some(json!({"prompt": "continue naturally"})),
    )
    .await;
    wait_for_thread(&mut events, tid, ThreadStatus::Completed).await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{tid}"), None).await;
    let replies: Vec<_> = detail["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "assistant_message")
        .filter_map(|item| item["payload"]["text"].as_str())
        .collect();
    assert_eq!(replies.len(), 2);
    assert!(!replies[1].contains("Project instructions:"));
    assert!(replies[1].contains("continue naturally"));

    // A model switch starts a fresh provider session and must keep instructions
    // ahead of the previous-run handoff and current request.
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{tid}/messages"),
        Some(json!({
            "prompt": "continue after switching models",
            "model_selection": {"provider": "mock", "model": "mock-2"}
        })),
    )
    .await;
    wait_for_thread(&mut events, tid, ThreadStatus::Completed).await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{tid}"), None).await;
    let reply = detail["items"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|item| item["kind"] == "assistant_message")
        .and_then(|item| item["payload"]["text"].as_str())
        .unwrap();
    assert!(reply.starts_with("Project instructions:\n  Always respond in Japanese.\n  "));
    assert!(reply.contains("Context from the previous run:"));
    assert_eq!(reply.matches("Context from the previous run:").count(), 1);
    assert!(reply.contains("Current request:\ncontinue after switching models"));

    // A prior completed run without a provider session also starts fresh.
    store
        .create_run(Run {
            id: Uuid::new_v4(),
            thread_id: tid,
            ordinal: 4,
            provider: ProviderId::Mock,
            model: "mock-2".into(),
            effort: None,
            status: RunStatus::Completed,
            prompt: "synthetic prior run without a session".into(),
            provider_session_id: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: None,
            error_message: None,
            started_at: chrono::Utc::now(),
            completed_at: Some(chrono::Utc::now()),
        })
        .await
        .unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{tid}/messages"),
        Some(json!({"prompt": "continue without a provider session"})),
    )
    .await;
    wait_for_thread(&mut events, tid, ThreadStatus::Completed).await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{tid}"), None).await;
    let reply = detail["items"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|item| item["kind"] == "assistant_message")
        .and_then(|item| item["payload"]["text"].as_str())
        .unwrap();
    assert!(reply.starts_with("Project instructions:\n  Always respond in Japanese.\n  "));
    assert!(reply.contains("Context from the previous run:"));
    assert!(reply.contains("Current request:\ncontinue without a provider session"));
}
