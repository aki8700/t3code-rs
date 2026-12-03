use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::path::PathBuf;
use t3_core::{AuthConfig, ProviderId, ServerConfig};
use t3_server::{ServerState, router};
use tower::ServiceExt;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("t3-settings-legacy-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    data: Option<Value>,
) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(uri);
    if data.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let response = app
        .clone()
        .oneshot(
            req.body(data.map_or(Body::empty(), |d| Body::from(d.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn antigravity_fallback_models_work_when_enabled_and_unknown_or_disabled_are_rejected() {
    let tmp = TempDir::new();
    let data_dir = tmp.0.join("server");
    std::fs::create_dir_all(&data_dir).unwrap();
    let disabled_cfg = ServerConfig {
        data_dir: data_dir.clone(),
        enabled_providers: vec![ProviderId::Mock, ProviderId::Claude],
        auth: AuthConfig::LocalOnly,
        ..Default::default()
    };
    let antigravity = json!({"provider": "antigravity", "model": "gemini-3-flash"});
    let mock_entry = json!({"provider": "mock", "model": "mock-a"});
    let claude_entry = json!({"provider": "claude", "model": "claude-sonnet-5-5"});
    let initial_raw = json!({"fallback_models": [antigravity, mock_entry]}).to_string();
    std::fs::write(disabled_cfg.runtime_settings_path(), &initial_raw).unwrap();

    // Policy B: disabled provider in runtime_settings.json fails startup without modifying the file.
    let err = ServerState::new(disabled_cfg.clone(), "http://127.0.0.1:3774".into())
        .err()
        .expect("disabled fallback provider must fail Policy B startup");
    assert!(
        err.to_string()
            .contains("fallback provider 'antigravity' is not enabled"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(disabled_cfg.runtime_settings_path()).unwrap(),
        initial_raw
    );

    let cfg = ServerConfig {
        data_dir,
        enabled_providers: vec![
            ProviderId::Mock,
            ProviderId::Claude,
            ProviderId::Antigravity,
        ],
        auth: AuthConfig::LocalOnly,
        ..Default::default()
    };
    let state = ServerState::new(cfg.clone(), "http://127.0.0.1:3774".into()).unwrap();
    let app = router(state);

    let (status, body) = send_json(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"fallback_models": [mock_entry, antigravity]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reordered: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        reordered["settings"]["fallback_models"],
        json!([mock_entry, antigravity])
    );

    let (status, body) = send_json(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"fallback_models": [antigravity, claude_entry]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let updated: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        updated["settings"]["fallback_models"],
        json!([antigravity, claude_entry])
    );

    // Unknown provider is rejected at API boundary.
    let (status, resp) = send_json(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"fallback_models": [antigravity, {"provider": "future-provider", "model": "model"}]})),
    )
    .await;
    assert!(status.is_client_error(), "returned {status}: {resp}");
    assert!(resp.contains("unknown provider"), "{resp}");

    let (status, body) = send_json(&app, Method::GET, "/api/settings", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        after["settings"]["fallback_models"],
        json!([antigravity, claude_entry])
    );
}
