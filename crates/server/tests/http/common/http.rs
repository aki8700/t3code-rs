use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
};
use tower::ServiceExt;
use uuid::Uuid;

pub const TOKEN: &str = "test-bearer-token +!%";
pub const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
pub const REMOTE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

pub async fn request(app: &Router, req: Request<Body>) -> Response {
    app.clone().oneshot(req).await.unwrap()
}

pub async fn status(app: &Router, uri: &str, peer: IpAddr, headers: &[(&str, &str)]) -> StatusCode {
    let mut req = Request::builder()
        .uri(uri)
        .extension(ConnectInfo(SocketAddr::new(peer, 49152)));
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    request(app, req.body(Body::empty()).unwrap())
        .await
        .status()
}

pub async fn json_req(app: &Router, method: Method, uri: &str, data: Option<Value>) -> Value {
    let mut req = Request::builder().method(method).uri(uri);
    if data.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let response = request(
        app,
        req.body(data.map_or(Body::empty(), |data| Body::from(data.to_string())))
            .unwrap(),
    )
    .await;
    let status = response.status();
    let body = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    assert!(
        status.is_success(),
        "{uri} returned {status}: {}",
        String::from_utf8_lossy(&body)
    );
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    }
}

pub async fn json_response(
    app: &Router,
    method: Method,
    uri: &str,
    data: Value,
) -> (StatusCode, String) {
    let response = request(
        app,
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(data.to_string()))
            .unwrap(),
    )
    .await;
    let status = response.status();
    let body = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

pub fn jwt(kid: &str, pem: &[u8], claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.into());
    jsonwebtoken::encode(&header, claims, &EncodingKey::from_rsa_pem(pem).unwrap()).unwrap()
}

pub async fn mcp_tool(app: &Router, name: &str, arguments: Value) -> Value {
    let response = json_req(
        app,
        Method::POST,
        "/mcp",
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        })),
    )
    .await;
    assert_ne!(response["result"]["isError"], true, "{response}");
    serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

pub async fn create_parent(app: &Router, workspace: &Path) -> Uuid {
    let project = json_req(
        app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Test", "workspace_root": workspace})),
    )
    .await;
    let thread = json_req(
        app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": project["id"],
            "title": "Parent",
            "model_selection": {"provider": "mock", "model": "mock"}
        })),
    )
    .await;
    assert_eq!(thread["runtime_mode"], "approval-required");
    serde_json::from_value(thread["id"].clone()).unwrap()
}
