use crate::common::*;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::path::PathBuf;
use t3_core::{AuthConfig, AuthMethod, SequencedWsServerMessage, WsServerMessage};
use t3_server::router;
use uuid::Uuid;

async fn read_json(response: axum::response::Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|err| {
        panic!(
            "expected JSON body for status {status}, got {:?}: {err}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value)
}

#[tokio::test]
async fn rest_errors_use_unified_api_error_envelope() {
    let tmp = TempDir::new();
    let bearer_app = router(tmp.state(AuthConfig::Bearer {
        token: TOKEN.into(),
    }));

    // 401 Unauthorized from auth middleware
    let (status, body) = read_json(
        request(
            &bearer_app,
            Request::get("/api/meta").body(Body::empty()).unwrap(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "unauthorized");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // 404 Not Found
    let local_tmp = TempDir::new();
    let local_app = router(local_tmp.state(AuthConfig::LocalOnly));
    let (status, body) = read_json(
        request(
            &local_app,
            Request::get(format!("/api/threads/{}", Uuid::new_v4()))
                .body(Body::empty())
                .unwrap(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
    assert!(body["error"]["message"].is_string());

    // 400 Invalid Argument
    let (status, body) = read_json(
        request(
            &local_app,
            Request::post("/api/projects")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"title": "   ", "workspace_root": local_tmp.0}).to_string(),
                ))
                .unwrap(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid_argument");

    // 503 Service Unavailable from task-board with relative helper path
    let tb_test = TestApp::with_config(|cfg, _| {
        cfg.task_board_helper = Some(PathBuf::from("relative/helper.sh"));
    });
    let (status, body) = read_json(
        request(
            &tb_test.app,
            Request::get("/api/task-board").body(Body::empty()).unwrap(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "service_unavailable");
    assert!(body["error"]["message"].is_string());

    // 413 Payload Too Large from attachment upload
    let boundary = "t3contractboundary";
    let mut multipart = Vec::new();
    multipart.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart.resize(multipart.len() + 25 * 1024 * 1024 + 1, b'x');
    multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let (status, body) = read_json(
        request(
            &local_app,
            Request::post("/api/attachments")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(multipart))
                .unwrap(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["error"]["code"], "payload_too_large");
    assert!(body["error"]["message"].is_string());
}

#[tokio::test]
async fn creation_and_deletion_status_codes_and_pagination_clamping() {
    let tmp = TempDir::new();
    let app = router(tmp.state(AuthConfig::LocalOnly));

    // POST /api/projects -> 201 Created
    let (status, project) = read_json(
        request(
            &app,
            Request::post("/api/projects")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"title": "Contract", "workspace_root": tmp.0}).to_string(),
                ))
                .unwrap(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let project_id = project["id"].as_str().unwrap();

    // POST /api/threads -> 201 Created
    let (status, thread) = read_json(
        request(
            &app,
            Request::post("/api/threads")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "project_id": project_id,
                        "title": "Contract Thread",
                        "model_selection": {"provider": "mock", "model": "mock"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap();

    // POST /api/threads/{id}/fork -> 201 Created
    let (status, _forked) = read_json(
        request(
            &app,
            Request::post(format!("/api/threads/{thread_id}/fork"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"title": "Forked"}).to_string()))
                .unwrap(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Pagination boundary clamping: limit=0 and limit=9999 succeed and return valid arrays/objects
    let threads_zero = json_req(&app, Method::GET, "/api/threads?limit=0", None).await;
    assert_eq!(threads_zero.as_array().unwrap().len(), 1);
    let threads_large = json_req(&app, Method::GET, "/api/threads?limit=9999", None).await;
    assert!(threads_large.as_array().unwrap().len() >= 2);

    let search_zero = json_req(&app, Method::GET, "/api/search?q=Contract&limit=0", None).await;
    assert!(search_zero.is_array());
    let search_large = json_req(&app, Method::GET, "/api/search?q=Contract&limit=9999", None).await;
    assert!(search_large.is_array());

    let detail_zero = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{thread_id}?limit=0"),
        None,
    )
    .await;
    assert!(detail_zero["items"].is_array());
    let detail_large = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{thread_id}?limit=9999"),
        None,
    )
    .await;
    assert!(detail_large["items"].is_array());

    // DELETE /api/projects/{id} -> 204 No Content
    let del = request(
        &app,
        Request::delete(format!("/api/projects/{project_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
}

#[test]
fn ws_sequenced_envelope_includes_seq_and_type() {
    let msg = SequencedWsServerMessage {
        seq: 42,
        message: WsServerMessage::Hello {
            server_version: "0.1.0".into(),
            telemetry_enabled: false,
            auth_method: AuthMethod::LocalOnly,
        },
    };
    let value = serde_json::to_value(&msg).unwrap();
    assert_eq!(value["seq"], 42);
    assert_eq!(value["type"], "hello");
}
