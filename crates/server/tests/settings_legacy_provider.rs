#![allow(clippy::unwrap_used, clippy::expect_used)]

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
async fn legacy_antigravity_fallback_models_survive_settings_edits_while_new_unknown_is_rejected() {
    let tmp = TempDir::new();
    let data_dir = tmp.0.join("server");
    std::fs::create_dir_all(&data_dir).unwrap();
    let cfg = ServerConfig {
        data_dir,
        enabled_providers: vec![ProviderId::Mock, ProviderId::Claude],
        auth: AuthConfig::LocalOnly,
        ..Default::default()
    };
    let legacy = json!({"provider": "antigravity", "model": "legacy-model"});
    let mock_entry = json!({"provider": "mock", "model": "mock-a"});
    let claude_entry = json!({"provider": "claude", "model": "claude-sonnet-5-5"});
    std::fs::write(
        cfg.runtime_settings_path(),
        json!({"fallback_models": [legacy, mock_entry]}).to_string(),
    )
    .unwrap();

    let state = ServerState::new(cfg.clone(), "http://127.0.0.1:3774".into()).unwrap();
    let app = router(state);

    // Reorder fallback_models while keeping the legacy unknown provider entry.
    let (status, body) = send_json(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"fallback_models": [mock_entry, legacy]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reordered: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        reordered["settings"]["fallback_models"],
        json!([mock_entry, legacy])
    );

    // Add a valid provider entry alongside the legacy unknown provider entry.
    let (status, body) = send_json(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"fallback_models": [mock_entry, legacy, claude_entry]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let added: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        added["settings"]["fallback_models"],
        json!([mock_entry, legacy, claude_entry])
    );

    // Delete a different entry while preserving the legacy unknown provider entry.
    let (status, body) = send_json(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"fallback_models": [legacy, claude_entry]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let deleted: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        deleted["settings"]["fallback_models"],
        json!([legacy, claude_entry])
    );
    let persisted = std::fs::read_to_string(cfg.runtime_settings_path()).unwrap();
    assert!(
        persisted.contains(r#""provider": "antigravity""#),
        "{persisted}"
    );

    // Adding a brand-new unknown provider, a different model under the unknown provider,
    // or duplicating the existing unknown entry must be rejected.
    for (payload, message) in [
        (
            json!({"fallback_models": [legacy, {"provider": "future-provider", "model": "model"}]}),
            "unknown provider",
        ),
        (
            json!({"fallback_models": [legacy, {"provider": "antigravity", "model": "new-model"}]}),
            "fallback provider 'antigravity' is not enabled",
        ),
        (
            json!({"fallback_models": [legacy, legacy]}),
            "fallback provider 'antigravity' is not enabled",
        ),
    ] {
        let (status, resp) = send_json(&app, Method::PATCH, "/api/settings", Some(payload)).await;
        assert!(status.is_client_error(), "returned {status}: {resp}");
        assert!(resp.contains(message), "{resp}");
    }

    let (status, body) = send_json(&app, Method::GET, "/api/settings", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        after["settings"]["fallback_models"],
        json!([legacy, claude_entry])
    );
}
