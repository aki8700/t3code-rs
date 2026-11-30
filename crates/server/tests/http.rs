use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use t3_core::{
    AuthConfig, NewTurnItem, ProviderId, Run, RunStatus, ServerConfig, Store, ThreadStatus,
    TurnItemKind, WsServerMessage,
};
use t3_server::{ServerState, router};
use tokio::{net::TcpListener, sync::broadcast};
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-bearer-token +!%";
const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const REMOTE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("t3-server-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn state(&self, auth: AuthConfig) -> ServerState {
        ServerState::new(
            ServerConfig {
                data_dir: self.0.join("server"),
                enabled_providers: vec![ProviderId::Mock],
                auth,
                ..Default::default()
            },
            "http://127.0.0.1:3774".into(),
        )
        .unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn request(app: &Router, req: Request<Body>) -> Response {
    app.clone().oneshot(req).await.unwrap()
}

async fn status(app: &Router, uri: &str, peer: IpAddr, headers: &[(&str, &str)]) -> StatusCode {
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

async fn json_req(app: &Router, method: Method, uri: &str, data: Option<Value>) -> Value {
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

#[tokio::test]
async fn bearer_tailscale_and_local_peer_checks() {
    let dir = TempDir::new();
    let app = router(dir.state(AuthConfig::Bearer {
        token: TOKEN.into(),
    }));
    assert_eq!(
        status(
            &app,
            "/api/meta",
            REMOTE,
            &[("authorization", &format!("Bearer {TOKEN}"))]
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        status(
            &app,
            "/api/meta?token=test-bearer-token%20%2B!%25",
            REMOTE,
            &[]
        )
        .await,
        StatusCode::UNAUTHORIZED
    );
    for headers in [&[][..], &[("authorization", "Bearer invalid")][..]] {
        assert_eq!(
            status(&app, "/api/meta", LOCAL, headers).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(status(&app, "/healthz", REMOTE, &[]).await, StatusCode::OK);

    drop(app);
    let app = router(dir.state(AuthConfig::Tailscale {
        allowed_logins: vec!["dev@example.test".into()],
    }));
    let headers = &[
        ("tailscale-user-login", "dev@example.test"),
        ("host", "dev.example.ts.net:3774"),
    ];
    for host in ["evil.example:3774", "ts.net", "bad..ts.net", "127.0.0.2"] {
        assert_eq!(
            status(&app, "/api/meta", LOCAL, &[headers[0], ("host", host)]).await,
            StatusCode::UNAUTHORIZED
        );
    }
    for host in ["localhost:3774", "127.0.0.1", "[::1]:3774"] {
        assert_eq!(
            status(&app, "/api/meta", LOCAL, &[headers[0], ("host", host)]).await,
            StatusCode::OK
        );
    }
    assert_eq!(
        status(&app, "/api/meta", LOCAL, headers).await,
        StatusCode::OK
    );
    assert_eq!(
        status(&app, "/api/meta", "::1".parse().unwrap(), headers).await,
        StatusCode::OK
    );
    assert_eq!(
        status(&app, "/api/meta", REMOTE, headers).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(&app, "/api/meta", LOCAL, &[]).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(
            &app,
            "/api/meta",
            LOCAL,
            &[("tailscale-user-login", "other@example.test")]
        )
        .await,
        StatusCode::UNAUTHORIZED
    );

    drop(app);
    let app = router(dir.state(AuthConfig::LocalOnly));
    assert_eq!(
        status(&app, "/api/meta", REMOTE, &[]).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(status(&app, "/api/meta", LOCAL, &[]).await, StatusCode::OK);
    assert_eq!(
        status(
            &app,
            "/api/meta",
            LOCAL,
            &[
                ("origin", "https://external.example"),
                ("host", "localhost:3774")
            ]
        )
        .await,
        StatusCode::UNAUTHORIZED
    );
}

#[test]
fn tailscale_requires_an_explicit_login_allowlist() {
    let cfg = ServerConfig {
        auth: AuthConfig::Tailscale {
            allowed_logins: vec![],
        },
        ..Default::default()
    };
    assert!(cfg.validate().is_err());
}

fn jwt(kid: &str, pem: &[u8], claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.into());
    jsonwebtoken::encode(&header, claims, &EncodingKey::from_rsa_pem(pem).unwrap()).unwrap()
}

const FIRST_PEM: &[u8] = include_bytes!("fixtures/first.test.pem");
const ROTATED_PEM: &[u8] = include_bytes!("fixtures/rotated.test.pem");

#[tokio::test]
async fn cloudflare_rs256_header_cookie_websocket_and_rotation() {
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let jwks = Router::new().route("/certs", axum::routing::get(move || {
        let request_no = requests.fetch_add(1, Ordering::SeqCst);
        async move {
            let (kid, n) = if request_no == 0 {
                ("first", include_str!("fixtures/first.modulus"))
            } else {
                ("rotated", include_str!("fixtures/rotated.modulus"))
            };
            axum::Json(json!({"keys":[{"kid":kid,"kty":"RSA","use":"sig","alg":"RS256","n":n,"e":"AQAB"}]}))
        }
    }));
    let listener = TcpListener::bind((LOCAL, 0)).await.unwrap();
    let url = format!("http://{}/certs", listener.local_addr().unwrap());
    let jwks_task = tokio::spawn(async move { axum::serve(listener, jwks).await.unwrap() });
    let tmp = TempDir::new();
    let app = router(tmp.state(AuthConfig::CloudflareAccess {
        team_domain: "example.cloudflareaccess.com".into(),
        audience: "t3-audience".into(),
        allowed_emails: vec!["test@example.test".into()],
        jwks_url_override: Some(url),
    }));
    // JWT validation uses the wall clock even when the Tokio JWKS clock advances.
    // Leave the not-yet-valid token well outside the 60-second leeway through network I/O.
    let now = jsonwebtoken::get_current_timestamp();
    let claims = json!({"sub":"test-subject","email":"TEST@EXAMPLE.TEST",
        "aud":["another-audience","t3-audience"],"exp":now+7200,"nbf":now-1,"iss":"https://issuer.example.test"});
    let token = jwt("first", FIRST_PEM, &claims);
    assert_eq!(
        status(
            &app,
            "/api/meta",
            REMOTE,
            &[("cf-access-jwt-assertion", &token)]
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        status(
            &app,
            "/api/meta",
            REMOTE,
            &[(
                "cookie",
                &format!("other=x; CF_Authorization={token}; more=y")
            )]
        )
        .await,
        StatusCode::OK
    );

    let listener = TcpListener::bind((LOCAL, 0)).await.unwrap();
    let server_url = format!("http://{}", listener.local_addr().unwrap());
    let web_app = app.clone();
    let server_task = tokio::spawn(async move {
        axum::serve(
            listener,
            web_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let upgrade = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{server_url}/ws"))
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("origin", &server_url)
        .header("cookie", format!("CF_Authorization={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(count.load(Ordering::SeqCst), 1);

    let (head, original_sig) = token.rsplit_once('.').unwrap();
    let mut signature = URL_SAFE_NO_PAD.decode(original_sig).unwrap();
    signature[0] ^= 1;
    let tampered = format!("{head}.{}", URL_SAFE_NO_PAD.encode(signature));
    let none = format!(
        "{}.{}.",
        URL_SAFE_NO_PAD.encode(br#"{"alg":"none","kid":"first"}"#),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let mut invalid = vec![tampered, none];
    for (key, value) in [
        ("aud", json!("wrong")),
        ("exp", json!(now - 61)),
        ("nbf", json!(now + 3600)),
        ("email", json!("blocked@example.test")),
    ] {
        let mut claims = claims.clone();
        claims[key] = value;
        invalid.push(jwt("first", FIRST_PEM, &claims));
    }
    for token in &invalid {
        assert_eq!(
            status(
                &app,
                "/api/meta",
                REMOTE,
                &[("cf-access-jwt-assertion", token)]
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        status(&app, "/api/meta", REMOTE, &[]).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let rotated = jwt("rotated", ROTATED_PEM, &claims);
    for token in [&rotated, &jwt("unknown", ROTATED_PEM, &claims)] {
        assert_eq!(
            status(
                &app,
                "/api/meta",
                REMOTE,
                &[("cf-access-jwt-assertion", token)]
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    advance_jwks_cooldown().await;
    assert_eq!(
        status(
            &app,
            "/api/meta",
            REMOTE,
            &[("cf-access-jwt-assertion", &rotated)]
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(count.load(Ordering::SeqCst), 2);
    server_task.abort();
    jwks_task.abort();
}

async fn advance_jwks_cooldown() {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::time::resume();
}

#[tokio::test]
async fn cloudflare_retries_a_failed_jwks_fetch_only_after_cooldown() {
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (fetch_started, release_fetch) = (started.clone(), release.clone());
    let jwks = Router::new().route(
        "/certs",
        axum::routing::get(move || {
            let request_no = requests.fetch_add(1, Ordering::SeqCst);
            let (started, release) = (fetch_started.clone(), release_fetch.clone());
            async move {
                if request_no == 0 {
                    started.notify_one();
                    release.notified().await;
                    return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(Value::Null));
                }
                (
                    StatusCode::OK,
                    axum::Json(json!({"keys":[{
                        "kid":"first", "kty":"RSA", "alg":"RS256",
                        "n":include_str!("fixtures/first.modulus"), "e":"AQAB"
                    }]})),
                )
            }
        }),
    );
    let listener = TcpListener::bind((LOCAL, 0)).await.unwrap();
    let url = format!("http://{}/certs", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, jwks).await.unwrap() });
    let tmp = TempDir::new();
    let app = router(tmp.state(AuthConfig::CloudflareAccess {
        team_domain: "example.cloudflareaccess.com".into(),
        audience: "fixture".into(),
        allowed_emails: vec![],
        jwks_url_override: Some(url),
    }));
    let claims = json!({"aud":"fixture", "exp":jsonwebtoken::get_current_timestamp()+7200});
    let token = jwt("first", FIRST_PEM, &claims);
    let headers = &[("cf-access-jwt-assertion", token.as_str())];
    let (first_app, first_token) = (app.clone(), token.clone());
    let mut first = tokio::spawn(async move {
        status(
            &first_app,
            "/api/meta",
            REMOTE,
            &[("cf-access-jwt-assertion", &first_token)],
        )
        .await
    });
    tokio::select! {
        () = started.notified() => {}
        result = &mut first => panic!("first request finished before the fixture received it: {result:?}"),
    }
    // The fixture only releases the first fetch after the competing request returns.
    // The fetch's own timeout also makes a blocked competitor fail this assertion.
    let competing = tokio::select! {
        biased;
        result = &mut first => panic!("first fetch finished before the competing request: {result:?}"),
        status = status(&app, "/api/meta", REMOTE, headers) => status,
    };
    assert_eq!(competing, StatusCode::UNAUTHORIZED);
    release.notify_one();
    assert_eq!(first.await.unwrap(), StatusCode::UNAUTHORIZED);
    for _ in 0..3 {
        assert_eq!(
            status(&app, "/api/meta", REMOTE, headers).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    advance_jwks_cooldown().await;
    assert_eq!(
        status(&app, "/api/meta", REMOTE, headers).await,
        StatusCode::OK
    );
    assert_eq!(count.load(Ordering::SeqCst), 2);
    task.abort();
}

fn git(path: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(path)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn wait_for_thread(
    events: &mut tokio::sync::broadcast::Receiver<WsServerMessage>,
    thread_id: Uuid,
    status: ThreadStatus,
) {
    wait_for_thread_timeout(events, thread_id, status, Duration::from_secs(5)).await;
}

async fn wait_for_thread_timeout(
    events: &mut tokio::sync::broadcast::Receiver<WsServerMessage>,
    thread_id: Uuid,
    status: ThreadStatus,
    timeout: Duration,
) {
    let mut seen_statuses = Vec::new();
    let result = tokio::time::timeout(timeout, async {
        loop {
            let event = events.recv().await.unwrap();
            if let WsServerMessage::ThreadStatusChanged {
                thread_id: id,
                status: seen,
            } = event
                && id == thread_id
            {
                seen_statuses.push(seen);
                if seen == status {
                    break;
                }
            }
        }
    })
    .await;
    assert!(
        result.is_ok(),
        "timed out after {timeout:?} waiting for {status:?} on {thread_id}; seen statuses: {seen_statuses:?}"
    );
}

async fn mcp_tool(app: &Router, name: &str, arguments: Value) -> Value {
    let response = json_req(app, Method::POST, "/mcp", Some(json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments},
    }))).await;
    assert_ne!(response["result"]["isError"], true, "{response}");
    serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

async fn create_parent(app: &Router, workspace: &Path) -> Uuid {
    let project = json_req(
        app,
        Method::POST,
        "/api/projects",
        Some(json!({"title":"Test","workspace_root":workspace})),
    )
    .await;
    let thread = json_req(app, Method::POST, "/api/threads", Some(json!({
        "project_id":project["id"],"title":"Parent","model_selection":{"provider":"mock","model":"mock"}
    }))).await;
    assert_eq!(thread["runtime_mode"], "approval-required");
    serde_json::from_value(thread["id"].clone()).unwrap()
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
    let db = rusqlite::Connection::open(config.db_path()).unwrap();
    db.execute(
        "UPDATE threads SET model_selection = ?2 WHERE id = ?1",
        rusqlite::params![
            thread_id.to_string(),
            r#"{"provider":"antigravity","model":"legacy-model"}"#
        ],
    )
    .unwrap();
    db.execute(
        "UPDATE runs SET provider = ?2 WHERE id = ?1",
        rusqlite::params![run_id.to_string(), r#""antigravity""#],
    )
    .unwrap();
    db.execute(
        "UPDATE swarm_members SET provider = ?2 WHERE board_id = ?1",
        rusqlite::params![board.board_id.to_string(), r#""antigravity""#],
    )
    .unwrap();
    drop(db);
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
async fn rest_delegation_respects_runtime_and_plan_permissions() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let project = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({
            "title":"Test", "workspace_root":tmp.0
        })),
    )
    .await;
    let parent = json_req(&app, Method::POST, "/api/threads", Some(json!({
        "project_id":project["id"], "title":"Plan", "model_selection":{"provider":"mock","model":"mock"},
        "interaction_mode":"plan", "runtime_mode":"auto-accept-edits"
    }))).await;
    let id = parent["id"].as_str().unwrap();
    let path = format!("/api/threads/{id}/delegate");
    let spec = |runtime, interaction| {
        json!({
            "parent_thread_id":id, "title":"Child", "task":"fixture",
            "model_selection":{"provider":"mock","model":"mock"}, "isolation":"shared",
            "runtime_mode":runtime, "interaction_mode":interaction
        })
    };
    for (runtime, interaction) in [("full-access", "plan"), ("approval-required", "default")] {
        let response = request(
            &app,
            Request::post(&path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(spec(runtime, interaction).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let children = json_req(&app, Method::GET, "/api/threads", None).await;
    assert_eq!(children.as_array().unwrap().len(), 1);
    let child = json_req(
        &app,
        Method::POST,
        &path,
        Some(spec("approval-required", "plan")),
    )
    .await;
    assert_eq!(child["thread"]["runtime_mode"], "approval-required");
    assert_eq!(child["thread"]["interaction_mode"], "plan");
    // the web client suppresses OS notifications for threads that list a parent
    let listed = json_req(&app, Method::GET, "/api/threads", None).await;
    for thread in listed.as_array().unwrap() {
        let is_child = thread["id"] == child["thread"]["id"];
        let expected = if is_child { json!(id) } else { Value::Null };
        assert_eq!(thread["parent_thread_id"], expected);
    }
    wait_for_thread(
        &mut events,
        serde_json::from_value(child["thread"]["id"].clone()).unwrap(),
        ThreadStatus::Completed,
    )
    .await;
}

#[tokio::test]
async fn fork_handoff_keeps_recent_failures_and_redacts_credentials() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let store = state.store.clone();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    let now = chrono::Utc::now();
    let secret = "sk-fixture_0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    for (ordinal, status, error) in [
        (
            1,
            RunStatus::Failed,
            Some(format!("Build failed using {secret}")),
        ),
        (2, RunStatus::Cancelled, None),
        (
            3,
            RunStatus::RateLimited,
            Some("Retry quota exhausted".into()),
        ),
        (4, RunStatus::Completed, None),
    ] {
        let run_id = Uuid::new_v4();
        store
            .create_run(Run {
                id: run_id,
                thread_id: id,
                ordinal,
                provider: ProviderId::Mock,
                model: "mock".into(),
                effort: None,
                status,
                prompt: "Finish migration".into(),
                provider_session_id: None,
                input_tokens: None,
                output_tokens: None,
                cache_read_tokens: None,
                cache_creation_tokens: None,
                reasoning_tokens: None,
                duration_ms: None,
                error_message: error,
                started_at: now,
                completed_at: Some(now),
            })
            .await
            .unwrap();
        if ordinal == 4 {
            store
                .append_turn_item(NewTurnItem {
                    thread_id: id,
                    run_id,
                    kind: TurnItemKind::ToolResult,
                    summary: Some("migration tool".into()),
                    payload: json!({"error": {"message": "Missing migration directory"}}),
                    searchable_text: None,
                })
                .await
                .unwrap();
            store
                .append_turn_item(NewTurnItem {
                    thread_id: id,
                    run_id,
                    kind: TurnItemKind::UserMessage,
                    summary: None,
                    payload: json!({"text": format!("{} {secret}", "a".repeat(336))}),
                    searchable_text: None,
                })
                .await
                .unwrap();
        }
    }
    let fork = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/fork"),
        Some(json!({})),
    )
    .await;
    let fork_id = fork["id"].as_str().unwrap();
    let fork_detail = json_req(&app, Method::GET, &format!("/api/threads/{fork_id}"), None).await;
    let summary = fork_detail["handoffs"][0]["summary"].as_str().unwrap();
    let (_, errors) = summary.split_once("## Unresolved / Recent Errors").unwrap();
    assert!(errors.contains("Build failed using [REDACTED]"));
    assert!(errors.contains("interrupted") && errors.contains("Finish migration"));
    assert!(errors.contains("Retry quota exhausted"));
    assert!(errors.contains("Missing migration directory"));
    assert!(!fork_detail.to_string().contains("sk-fixture"));
}

#[tokio::test]
async fn run_without_provider_session_gets_previous_context_handoff() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt":"Remember the earlier migration constraints."})),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({
            "prompt": "Continue the migration.",
            "model_selection": {"provider": "mock", "model": "mock-2"}
        })),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    let reply = detail["items"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|item| item["kind"] == "assistant_message")
        .and_then(|item| item["payload"]["text"].as_str())
        .unwrap();
    assert!(reply.contains("Context from the previous run:"));
    assert!(reply.contains("Remember the earlier migration constraints."));
    assert!(reply.contains("Current request:\nContinue the migration."));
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
    assert_eq!(response.status(), StatusCode::OK);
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
        include_bytes!("../../../web/index.html")
    );
}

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

/// Starts a slow run on a new thread and returns once the provider is replying.
async fn start_slow_run(
    app: &Router,
    events: &mut broadcast::Receiver<WsServerMessage>,
    workspace: &Path,
) -> Uuid {
    let id = create_parent(app, workspace).await;
    json_req(
        app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt": "[slow] original request"})),
    )
    .await;
    wait_for_delta(events, id).await;
    id
}

async fn wait_for_delta(events: &mut broadcast::Receiver<WsServerMessage>, id: Uuid) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(
            events.recv().await.unwrap(),
            WsServerMessage::Delta { thread_id, channel, .. }
                if thread_id == id && channel == "assistant"
        ) {}
    })
    .await
    .unwrap();
}

/// A graceful shutdown leaves the run in flight, so the next server resumes it once, as after a
/// crash. A second shutdown during the resumed run cancels it.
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
async fn patch_thread_modes_and_walk_turn_item_pages() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    let path = format!("/api/threads/{id}");
    let patched = json_req(
        &app,
        Method::PATCH,
        &path,
        Some(json!({
            "runtime_mode":"auto-accept-edits","interaction_mode":"plan"
        })),
    )
    .await;
    assert_eq!(patched["runtime_mode"], "auto-accept-edits");
    assert_eq!(patched["interaction_mode"], "plan");
    json_req(
        &app,
        Method::POST,
        &format!("{path}/messages"),
        Some(json!({"prompt":"fixture"})),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;

    let full = json_req(&app, Method::GET, &path, None).await;
    let detail = json_req(&app, Method::GET, &format!("{path}?limit=2"), None).await;
    let items = detail["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(detail["has_more"], true);
    assert_eq!(
        detail["total_items"],
        full["items"].as_array().unwrap().len()
    );
    assert_eq!(detail["thread"]["interaction_mode"], "plan");
    let cursor = &items[0]["ordinal"];
    let older = json_req(
        &app,
        Method::GET,
        &format!("{path}?limit=2&before_ordinal={cursor}"),
        None,
    )
    .await;
    assert_eq!(older["items"].as_array().unwrap().len(), 2);
    assert!(older["items"][1]["ordinal"].as_i64() < cursor.as_i64());
    let oldest = json_req(
        &app,
        Method::GET,
        &format!(
            "{path}?limit=2&before_ordinal={}",
            older["items"][0]["ordinal"]
        ),
        None,
    )
    .await;
    assert_eq!(oldest["has_more"], false);
    assert_eq!(oldest["items"][0]["kind"], "user_message");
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
async fn attachment_download_sanitizes_and_encodes_stored_filename() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let bytes = b"legacy attachment";
    let hash = blake3::hash(bytes).to_hex().to_string();
    let path = state.config.attachments_dir().join(&hash);
    std::fs::create_dir_all(state.config.attachments_dir()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let id = Uuid::new_v4();
    state
        .store
        .save_attachment(t3_core::Attachment {
            id,
            thread_id: None,
            filename: "報告\r\n\"/\\file.txt".into(),
            mime_type: "text/plain".into(),
            size_bytes: bytes.len() as u64,
            blake3_hash: hash,
            storage_path: path,
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let app = router(state);
    let response = request(
        &app,
        Request::get(format!("/api/attachments/{id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"_______file.txt\"; filename*=UTF-8''%E5%A0%B1%E5%91%8A_____file.txt"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn internal_mcp_token_is_revoked_as_soon_as_run_finishes() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new();
    let driver = tmp.0.join("fixture-codex");
    std::fs::write(
        &driver,
        r#"#!/bin/sh
umask 077
cat > /dev/null
printf '%s' "$T3_MCP_TOKEN" > mcp-token
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"active"}}'
while [ ! -f release ]; do sleep 0.02; done
printf '%s\n' '{"type":"turn.completed"}'
"#,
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
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({
            "prompt":"fixture","model_selection":{"provider":"codex","model":"fixture"}
        })),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(events.recv().await.unwrap(), WsServerMessage::Delta { thread_id, .. } if thread_id == id) {
                break;
            }
        }
    }).await.unwrap();
    let token = std::fs::read_to_string(tmp.0.join("mcp-token")).unwrap();
    let call = |thread_id: Uuid| {
        request(
            &app,
            Request::post("/mcp")
                .extension(ConnectInfo(SocketAddr::new(LOCAL, 49152)))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header("x-t3-thread-id", thread_id.to_string())
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
                ))
                .unwrap(),
        )
    };
    assert_eq!(call(id).await.status(), StatusCode::OK);
    assert_eq!(
        call(Uuid::new_v4()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    std::fs::write(tmp.0.join("release"), []).unwrap();
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    assert_eq!(call(id).await.status(), StatusCode::UNAUTHORIZED);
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

// A coordinator without MCP emits T3_SWARM_ACTION lines that run after its turn.
// Calls up to `failing_turns` emit a worktree worker (fails: the workspace is not
// a git repository) followed by a plain post.
#[cfg(unix)]
async fn swarm_text_action_fixture(tmp: &TempDir, failing_turns: u32) -> (Router, Uuid) {
    swarm_fixture(
        tmp,
        &format!(
            r#"#!/bin/sh
IFS= read -r prompt
n=$(cat calls 2>/dev/null || echo 0); n=$((n + 1)); echo "$n" > calls
marker=$(printf '%s' "$prompt" | grep -o 'T3_SWARM_ACTION [0-9a-f-]*' | head -n 1)
if [ "$n" -le {failing_turns} ]; then
  text='planned\n'"$marker"' {{\"tool\":\"swarm_add_worker\",\"name\":\"w1\",\"brief\":\"x\",\"isolation\":\"worktree\"}}\n'"$marker"' {{\"tool\":\"swarm_post_message\",\"text\":\"after-failure\"}}'
else
  text="noted"
fi
printf '{{"type":"result","subtype":"success","result":"%s"}}\n' "$text"
"#
        ),
    )
    .await
}

#[cfg(unix)]
async fn swarm_fixture(tmp: &TempDir, script: &str) -> (Router, Uuid) {
    let (app, id, _) = swarm_fixture_with_events(tmp, script).await;
    (app, id)
}

#[cfg(unix)]
async fn swarm_fixture_with_events(
    tmp: &TempDir,
    script: &str,
) -> (Router, Uuid, broadcast::Receiver<WsServerMessage>) {
    use std::os::unix::fs::PermissionsExt;
    let driver = tmp.0.join("fixture-claude");
    std::fs::write(&driver, script).unwrap();
    std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Mock, ProviderId::Claude],
        ..Default::default()
    };
    config.providers.claude_bin = driver;
    let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
    let events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &tmp.0).await;
    (app, id, events)
}

#[cfg(unix)]
async fn start_swarm(app: &Router, id: Uuid) {
    json_req(
        app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({
            "prompt":"/swarm split the work",
            "model_selection":{"provider":"claude","model":"fixture"}
        })),
    )
    .await;
}

// One failing action must not fail the turn or drop later actions, and the
// coordinator (whose turn already ended) must be woken with the error.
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
    let (app, id) = swarm_text_action_fixture(&tmp, u32::MAX).await;
    start_swarm(&app, id).await;
    wait_for_runs(&app, id, 2).await;
    let mut last = 0;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let calls: u32 = std::fs::read_to_string(tmp.0.join("calls"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        if calls == last && calls > 1 {
            break;
        }
        last = calls;
    }
    if !(2..=10).contains(&last) {
        let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
        panic!("coordinator woken {last} times; runs={}", detail["runs"]);
    }
}

// A coordinator that keeps re-waking a worker which never reports must stop at the
// wake depth limit, and the held-back wake must be visible on the board.
#[cfg(unix)]
#[tokio::test]
async fn silent_worker_retry_loop_stops_at_the_wake_depth_limit_and_says_so() {
    let tmp = TempDir::new();
    let (app, id) = swarm_fixture(
        &tmp,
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
    start_swarm(&app, id).await;
    let calls = settled_calls(&tmp).await;
    assert!((3..=10).contains(&calls), "providers ran {calls} times");
    let messages = mcp_tool(
        &app,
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
    let tmp = TempDir::new();
    let (app, id) = swarm_fixture(
        &tmp,
        r#"#!/bin/sh
IFS= read -r prompt
case "$prompt" in *"first"*) sleep 1 ;; esac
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
    for text in ["@coordinator first", "@coordinator second"] {
        mcp_tool(
            &app,
            "swarm_post_message",
            json!({"thread_id":worker["thread_id"],"text":text}),
        )
        .await;
    }
    let detail = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let detail = wait_for_runs(&app, id, 3).await;
            if detail["runs"][2]["status"] == "completed" {
                return detail;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("queued wake did not complete");
    assert_eq!(detail["runs"][1]["status"], "completed");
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
    let tmp = TempDir::new();
    let (app, id) = swarm_fixture(
        &tmp,
        r#"#!/bin/sh
IFS= read -r prompt
echo x >> calls
case "$prompt" in
  *"Unread swarm board posts"*)
    echo x >> wake_calls
    if [ "$(wc -l < wake_calls)" -eq 1 ]; then
      touch first-wake-started
      while [ ! -f release-wake ]; do sleep 0.01; done
    fi
    echo boom >&2; exit 1 ;;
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
        json!({"thread_id":id,"name":"w1","brief":"check","provider":"mock","model":"mock"}),
    )
    .await;
    mcp_tool(
        &app,
        "swarm_post_message",
        json!({"thread_id":worker["thread_id"],"text":"@coordinator post-0"}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !tmp.0.join("first-wake-started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first wake did not start");
    for index in 1..20 {
        mcp_tool(
            &app,
            "swarm_post_message",
            json!({"thread_id":worker["thread_id"],"text":format!("@coordinator post-{index}")}),
        )
        .await;
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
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
    std::fs::write(tmp.0.join("release-wake"), "ready").unwrap();
    let calls = settled_calls(&tmp).await;
    assert!(
        calls <= 4,
        "failed multi-batch wakes caused {calls} provider calls"
    );
    let wake_calls = std::fs::read_to_string(tmp.0.join("wake_calls")).unwrap();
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
    let tmp = TempDir::new();
    let (app, id) = swarm_fixture(
        &tmp,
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
    start_swarm(&app, id).await;
    assert_eq!(
        settled_calls(&tmp).await,
        2,
        "the woken coordinator ran into the limit"
    );
    let detail = wait_for_runs(&app, id, 2).await;
    let runs = detail["runs"].as_array().unwrap();
    assert_eq!(runs[1]["status"], "queued", "{}", runs[1]);
}

#[cfg(unix)]
async fn settled_calls(tmp: &TempDir) -> usize {
    let mut last = 0;
    let mut stable = 0;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let calls =
            std::fs::read_to_string(tmp.0.join("calls")).map_or(0, |calls| calls.lines().count());
        stable = if calls == last && calls > 1 {
            stable + 1
        } else {
            0
        };
        last = calls;
        if stable == 4 {
            break;
        }
    }
    last
}

#[cfg(unix)]
async fn wait_for_runs(app: &Router, id: Uuid, count: usize) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let detail = json_req(app, Method::GET, &format!("/api/threads/{id}"), None).await;
            let runs = detail["runs"].as_array().unwrap();
            if runs.len() >= count && runs.iter().all(|run| run["status"] != "running") {
                return detail;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("swarm runs did not finish")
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

    // Local mock server for Antigravity retrieveUserQuotaSummary
    let agy_listener = tokio::net::TcpListener::bind((LOCAL, 0)).await.unwrap();
    let agy_addr = agy_listener.local_addr().unwrap();
    let agy_app = axum::Router::new().route(
        "/v1internal:retrieveUserQuotaSummary",
        axum::routing::post(|| async {
            axum::Json(json!({
                "groups": [
                    {
                        "displayName": "Gemini Models",
                        "buckets": [
                            { "bucketId": "gemini-weekly", "window": "weekly", "remainingFraction": 0.8, "description": "used", "resetTime": "2026-12-01T08:28:09Z" },
                            { "bucketId": "gemini-5h", "window": "5h", "remainingFraction": 0.58, "description": "used", "resetTime": "2026-11-25T08:00:23Z" }
                        ]
                    },
                    {
                        "displayName": "Claude and GPT models",
                        "buckets": [
                            { "bucketId": "3p-5h", "window": "5h", "remainingFraction": 1.0 },
                            { "bucketId": "3p-weekly", "window": "weekly", "remainingFraction": 1.0 }
                        ]
                    }
                ]
            }))
        }),
    );
    let agy_task = tokio::spawn(async move {
        let _ = axum::serve(agy_listener, agy_app).await;
    });

    let agy_dir = tmp.0.join("agy-data");
    std::fs::create_dir_all(&agy_dir).unwrap();
    let future_expiry = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    std::fs::write(
        agy_dir.join("antigravity-oauth-token"),
        json!({ "token": { "access_token": "fixture-token", "expiry": future_expiry } })
            .to_string(),
    )
    .unwrap();

    let mut config = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![
            ProviderId::Claude,
            ProviderId::Codex,
            ProviderId::Antigravity,
            ProviderId::OpenCode,
        ],
        antigravity_quota_probe: true,
        ..Default::default()
    };
    config.providers.claude_bin = fake_claude;
    config.providers.codex_bin = fake_codex;
    config.providers.antigravity_data_dir = Some(agy_dir);
    config.providers.antigravity_quota_endpoints = Some(vec![format!("http://{agy_addr}")]);
    let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
    let app = router(state);

    let first = json_req(&app, Method::GET, "/api/usage/limits", None).await;
    let providers = first["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 4);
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
    assert_eq!(providers[2]["provider"], "antigravity");
    assert_eq!(providers[2]["status"], "ok");
    assert_eq!(providers[2]["source"], "antigravity-api");
    assert_eq!(providers[2]["windows"].as_array().unwrap().len(), 4);
    assert_eq!(providers[2]["windows"][0]["label"], "Gemini · 5-hour");
    assert_eq!(providers[2]["windows"][0]["remaining_percent"], 58.0);
    assert_eq!(providers[2]["windows"][1]["label"], "Gemini · Weekly");
    assert_eq!(providers[2]["windows"][1]["remaining_percent"], 80.0);
    assert_eq!(
        providers[2]["windows"][2]["label"],
        "Claude & GPT (shared) · 5-hour"
    );
    assert_eq!(providers[3]["provider"], "open-code");
    assert_eq!(providers[3]["status"], "unsupported");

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
    agy_task.abort();
}

#[tokio::test]
async fn thread_detail_returns_context_and_items_breakdown() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let providers = json_req(&app, Method::GET, "/api/providers", None).await;
    let mock_models = providers
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider"] == "mock")
        .unwrap()["models"]
        .as_array()
        .unwrap();
    assert_eq!(mock_models[0]["context_window"], 200_000);

    let id = create_parent(&app, &tmp.0).await;
    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({ "prompt": "context panel check" })),
    )
    .await;
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    assert_eq!(detail["thread"]["status"], "completed");
    let ctx = &detail["context"];
    assert_eq!(ctx["context_window"], 200_000);
    assert_eq!(ctx["source"], "live");
    assert_eq!(ctx["used_tokens"], 2);
    assert_eq!(ctx["total_input_tokens"], 1);
    assert_eq!(ctx["total_output_tokens"], 1);
    let breakdown = ctx["items_breakdown"].as_array().unwrap();
    assert!(
        breakdown
            .iter()
            .any(|b| b["kind"] == "user_message" && b["count"].as_u64().unwrap() >= 1)
    );
    assert!(
        breakdown
            .iter()
            .any(|b| b["kind"] == "assistant_message" && b["count"].as_u64().unwrap() >= 1)
    );

    // Drop in-memory live context to simulate restart; stored DB context must survive.
    drop(app);
    let reopened = tmp.state(AuthConfig::LocalOnly);
    let app2 = router(reopened);
    let after_restart = json_req(&app2, Method::GET, &format!("/api/threads/{id}"), None).await;
    assert_eq!(after_restart["context"]["source"], "stored");
    assert_eq!(after_restart["context"]["used_tokens"], 2);
    assert_eq!(after_restart["context"]["context_window"], 200_000);

    // Embedded ES modules under /js/{name} serve .js files and reject traversal/non-js paths.
    let js_ok = request(
        &app2,
        Request::get("/js/util.js").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(js_ok.status(), StatusCode::OK);
    let js_bad = request(
        &app2,
        Request::get("/js/..%2Findex.html")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(js_bad.status(), StatusCode::NOT_FOUND);
    let js_non = request(
        &app2,
        Request::get("/js/util.txt").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(js_non.status(), StatusCode::NOT_FOUND);
    let css_ok = request(
        &app2,
        Request::get("/css/tokens.css").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(css_ok.status(), StatusCode::OK);
    assert_eq!(css_ok.headers()[header::CONTENT_TYPE], "text/css");
    for bad in ["/css/..%2Findex.html", "/css/tokens.js"] {
        let css_bad = request(&app2, Request::get(bad).body(Body::empty()).unwrap()).await;
        assert_eq!(css_bad.status(), StatusCode::NOT_FOUND, "{bad}");
    }
}

#[tokio::test]
async fn shell_exec_runs_in_thread_and_project_and_records_history() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let project = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Shell Test", "workspace_root": tmp.0})),
    )
    .await;
    let project_id = project["id"].as_str().unwrap();

    // Project-level exec runs in workspace and disables telemetry.
    let proj_res = json_req(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/exec"),
        Some(json!({"command": "printf '%s:%s' \"$DO_NOT_TRACK\" \"$T3CODE_TELEMETRY_ENABLED\""})),
    )
    .await;
    assert_eq!(proj_res["exit_code"], 0);
    assert_eq!(proj_res["stdout"], "1:false");
    assert_eq!(proj_res["timed_out"], false);

    // Empty command returns 400.
    let bad = request(
        &app,
        Request::post(format!("/api/projects/{project_id}/exec"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"command":"   "}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Thread-level exec persists a CommandExecution item in the thread timeline.
    let thread = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": project_id,
            "title": "Shell Thread",
            "model_selection": {"provider": "mock", "model": "mock"}
        })),
    )
    .await;
    let thread_id = thread["id"].as_str().unwrap();
    let thr_res = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{thread_id}/exec"),
        Some(json!({"command": "echo hello-shell && echo err-line >&2"})),
    )
    .await;
    assert_eq!(thr_res["exit_code"], 0);
    assert!(thr_res["stdout"].as_str().unwrap().contains("hello-shell"));
    assert!(thr_res["stderr"].as_str().unwrap().contains("err-line"));
    assert!(thr_res["item_id"].is_string());

    let detail = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{thread_id}"),
        None,
    )
    .await;
    let items = detail["items"].as_array().unwrap();
    assert!(items.iter().any(|it| {
        it["kind"] == "command_execution"
            && it["payload"]["source"] == "user_shell"
            && it["payload"]["output"]
                .as_str()
                .unwrap_or("")
                .contains("hello-shell")
    }));

    // Timeout and backgrounded descendants must terminate cleanly without hanging.
    let to_res = json_req(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/exec"),
        Some(json!({"command": "sleep 10 & sleep 10", "timeout_secs": 1})),
    )
    .await;
    assert_eq!(to_res["timed_out"], true);
    assert!(to_res["exit_code"].is_null());

    // Shell exec in a thread must not disrupt subsequent AI run session continuity.
    let _ = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{thread_id}/messages"),
        Some(json!({"prompt": "after shell"})),
    )
    .await;
    wait_for_thread(
        &mut events,
        thread_id.parse().unwrap(),
        ThreadStatus::Completed,
    )
    .await;
    let after = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{thread_id}"),
        None,
    )
    .await;
    assert_eq!(after["thread"]["status"], "completed");
}

#[tokio::test]
async fn checkpoints_git_actions_and_queue_endpoints_work() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    std::fs::write(workspace.join("a.txt"), "initial\n").unwrap();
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

    let state = tmp.state(AuthConfig::LocalOnly);
    let mut events = state.coordinator.subscribe();
    let app = router(state);
    let id = create_parent(&app, &workspace).await;

    let msg = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt": "checkpoint run"})),
    )
    .await;
    let run_id = msg["run_id"].as_str().unwrap();
    wait_for_thread(&mut events, id, ThreadStatus::Completed).await;

    let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    assert!(
        detail["checkpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(run_id))
    );

    // Mutate file & add untracked file, then rollback to pre-run checkpoint.
    std::fs::write(workspace.join("a.txt"), "mutated\n").unwrap();
    std::fs::write(workspace.join("extra.txt"), "temp\n").unwrap();
    let rb = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/runs/{run_id}/rollback"),
        Some(json!({})),
    )
    .await;
    assert_eq!(rb["ok"], true);
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "initial\n"
    );
    assert!(!workspace.join("extra.txt").exists());

    // Stage, discard, and commit endpoints.
    std::fs::write(workspace.join("a.txt"), "discard-me\n").unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/git/discard"),
        Some(json!({"path": "a.txt"})),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "initial\n"
    );
    std::fs::write(workspace.join("a.txt"), "committed\n").unwrap();
    json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/git/stage"),
        Some(json!({"path": "a.txt"})),
    )
    .await;
    let committed = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/git/commit"),
        Some(json!({"message": "update a.txt"})),
    )
    .await;
    assert!(committed["sha"].as_str().unwrap().len() >= 7);

    // Queue list & individual cancel while a slow run is active.
    let _slow = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt": "[slow] active turn"})),
    )
    .await;
    let queued = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{id}/messages"),
        Some(json!({"prompt": "queued follow-up", "behavior": "queue"})),
    )
    .await;
    let q_id = queued["run_id"].as_str().unwrap();
    let q_list = json_req(&app, Method::GET, &format!("/api/threads/{id}/queue"), None).await;
    assert!(
        q_list
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"].as_str() == Some(q_id))
    );
    let del = request(
        &app,
        Request::delete(format!("/api/threads/{id}/queue/{q_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
    let _ = request(
        &app,
        Request::post(format!("/api/threads/{id}/interrupt"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
}

#[tokio::test]
async fn project_patch_workspace_meta_and_instructions_injection() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("ws");
    std::fs::create_dir_all(workspace.join(".claude/commands")).unwrap();
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(
        workspace.join(".claude/commands/deploy.md"),
        "# Deploy helper\nDeploys safely\n",
    )
    .unwrap();
    std::fs::write(workspace.join("src/main.rs"), "fn main() {}\n").unwrap();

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

#[tokio::test]
async fn tier4_streaming_shell_cancel_monitor_and_worktree_merge_routes() {
    let tmp = TempDir::new();
    let workspace = tmp.0.join("repo");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    std::fs::write(workspace.join("base.txt"), "base\n").unwrap();
    git(&workspace, &["add", "base.txt"]);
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

    let proj = json_req(
        &app,
        Method::POST,
        "/api/projects",
        Some(json!({"title": "Tier4 Proj", "workspace_root": workspace})),
    )
    .await;
    let project_id = proj["id"].as_str().unwrap();

    let parent = json_req(
        &app,
        Method::POST,
        "/api/threads",
        Some(json!({
            "project_id": project_id,
            "title": "Parent",
            "model_selection": {"provider": "mock", "model": "mock"},
            "runtime_mode": "full-access"
        })),
    )
    .await;
    let parent_id: Uuid = parent["id"].as_str().unwrap().parse().unwrap();

    // 1. Streaming shell in thread emits ShellOutput + ShellFinished and persists 1 TurnItem.
    let started = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent_id}/exec/stream"),
        Some(json!({"command": "echo stream-ok"})),
    )
    .await;
    let exec_id: Uuid = started["exec_id"].as_str().unwrap().parse().unwrap();
    let mut saw_chunk = false;
    let mut saw_finished = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_finished {
        if let Ok(Ok(msg)) = tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
            match msg {
                WsServerMessage::ShellOutput {
                    exec_id: id, chunk, ..
                } if id == exec_id && chunk.contains("stream-ok") => {
                    saw_chunk = true;
                }
                WsServerMessage::ShellFinished {
                    exec_id: id,
                    exit_code,
                    cancelled,
                    item_id,
                    ..
                } if id == exec_id => {
                    assert_eq!(exit_code, Some(0));
                    assert!(!cancelled);
                    assert!(item_id.is_some());
                    saw_finished = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_chunk, "expected ShellOutput chunk");
    assert!(saw_finished, "expected ShellFinished event");

    // 2. Streaming project shell can be cancelled via POST /api/exec/{exec_id}/cancel.
    let slow_shell = json_req(
        &app,
        Method::POST,
        &format!("/api/projects/{project_id}/exec/stream"),
        Some(json!({"command": "sleep 10", "timeout_secs": 20})),
    )
    .await;
    let slow_exec_id: Uuid = slow_shell["exec_id"].as_str().unwrap().parse().unwrap();
    let mon = json_req(&app, Method::GET, "/api/monitor", None).await;
    assert!(mon["active_shells"].as_u64().unwrap() >= 1);
    let cancel = json_req(
        &app,
        Method::POST,
        &format!("/api/exec/{slow_exec_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(cancel["cancelled"], true);
    let mut saw_cancelled = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_cancelled {
        if let Ok(Ok(WsServerMessage::ShellFinished {
            exec_id: id,
            cancelled,
            ..
        })) = tokio::time::timeout(Duration::from_secs(2), events.recv()).await
            && id == slow_exec_id
        {
            assert!(cancelled);
            saw_cancelled = true;
        }
    }
    assert!(saw_cancelled, "expected cancelled ShellFinished event");

    // 3. Worktree child thread HTTP diff + merge endpoints.
    let delegated = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent_id}/delegate"),
        Some(json!({
            "parent_thread_id": parent_id,
            "title": "Child Feature",
            "task": "prepare feature",
            "model_selection": {"provider": "mock", "model": "mock"},
            "runtime_mode": "full-access",
            "interaction_mode": "default",
            "isolation": "worktree"
        })),
    )
    .await;
    let child_id: Uuid = delegated["thread"]["id"].as_str().unwrap().parse().unwrap();
    let child_wt = std::path::PathBuf::from(
        delegated["thread"]["worktree_path"]
            .as_str()
            .expect("child worktree"),
    );
    wait_for_thread(&mut events, child_id, ThreadStatus::Completed).await;

    std::fs::write(child_wt.join("feature.txt"), "hello from worktree\n").unwrap();
    git(&child_wt, &["add", "feature.txt"]);
    git(
        &child_wt,
        &[
            "-c",
            "user.name=T3 Test",
            "-c",
            "user.email=t3@example.test",
            "commit",
            "-qm",
            "add feature",
        ],
    );

    let child_diff = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{parent_id}/children/{child_id}/diff"),
        None,
    )
    .await;
    assert!(
        child_diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "feature.txt")
    );

    let merged = json_req(
        &app,
        Method::POST,
        &format!("/api/threads/{parent_id}/children/{child_id}/merge"),
        Some(json!({"cleanup": true})),
    )
    .await;
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["cleaned_up"], true);
    assert_eq!(
        std::fs::read_to_string(workspace.join("feature.txt")).unwrap(),
        "hello from worktree\n"
    );

    // 4. Thread detail includes compaction_econ payload.
    let detail = json_req(
        &app,
        Method::GET,
        &format!("/api/threads/{parent_id}"),
        None,
    )
    .await;
    assert!(detail["context"]["compaction"]["utilization_pct"].is_f64());
    assert!(detail["context"]["compaction"]["recommended"].is_boolean());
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
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let app = router(state);
    let parent_id = create_parent(&app, &tmp.0).await;

    json_req(
        &app,
        Method::PUT,
        "/api/pause-all",
        Some(json!({"paused":true})),
    )
    .await;
    let wait_app = app.clone();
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
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut waiting)
            .await
            .is_err(),
        "a Wait delegation held by Pause all must remain pending"
    );
    mcp_tool(&app, "pause_all", json!({"paused":false})).await;
    let resumed = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed["status"], "completed");
    assert_eq!(resumed["summary"], "wait for the pause to lift");
}

#[tokio::test]
async fn pause_all_keeps_waiting_delegation_open_across_fallback_followup() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new();
    let fake_claude = tmp.0.join("fake-claude-fallback");
    std::fs::write(
        &fake_claude,
        r#"#!/bin/sh
IFS= read -r line
sleep 1
printf '%s\n' '{"type":"error","error":{"type":"usage_limit","message":"You have hit your weekly usage limit","reset_at":"2030-01-01T00:00:00Z"}}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut cfg = ServerConfig {
        data_dir: tmp.0.join("server"),
        enabled_providers: vec![ProviderId::Claude, ProviderId::Mock],
        fallback_models: vec![t3_core::ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            agent: None,
        }],
        verify_max_auto_fixes: 1,
        auth: AuthConfig::LocalOnly,
        ..Default::default()
    };
    cfg.providers.claude_bin = fake_claude;
    let state = ServerState::new(cfg, "http://127.0.0.1:3774".into()).unwrap();
    let app = router(state);
    let parent_id = create_parent(&app, &tmp.0).await;

    let wait_app = app.clone();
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

    let child_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let threads = json_req(&app, Method::GET, "/api/threads", None).await;
            if let Some(thread) = threads.as_array().unwrap().iter().find(|thread| {
                thread["parent_thread_id"] == json!(parent_id)
                    && thread["title"] == "Verify follow-up wait child"
            }) {
                let id: Uuid = serde_json::from_value(thread["id"].clone()).unwrap();
                if thread["status"] == "running" {
                    break id;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("delegated child should start");
    json_req(
        &app,
        Method::PUT,
        "/api/pause-all",
        Some(json!({"paused":true})),
    )
    .await;

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let detail =
                json_req(&app, Method::GET, &format!("/api/threads/{child_id}"), None).await;
            if detail["runs"].as_array().unwrap().len() == 2
                && detail["runs"][1]["status"] == "queued"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the verify follow-up should remain queued while paused");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut waiting)
            .await
            .is_err(),
        "Wait must cover the queued verify follow-up"
    );

    mcp_tool(&app, "pause_all", json!({"paused":false})).await;
    let result = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["status"], "completed");
}

#[cfg(unix)]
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
        assert_eq!(initial["settings"]["antigravity_mcp_enabled"], false);
        assert_eq!(initial["settings"]["antigravity_quota_probe"], false);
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
                "antigravity_mcp_enabled": true,
                "antigravity_quota_probe": true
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
        assert_eq!(patched["settings"]["antigravity_mcp_enabled"], true);
        assert_eq!(patched["settings"]["antigravity_quota_probe"], true);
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
        assert_eq!(persisted["settings"]["antigravity_mcp_enabled"], true);
        assert_eq!(persisted["settings"]["antigravity_quota_probe"], true);

        let meta = json_req(&app, Method::GET, "/api/meta", None).await;
        assert_eq!(meta["follow_up_behavior"], "queue");
        assert_eq!(meta["default_model"]["model"], "claude-sonnet-5-5");
    }
}

#[tokio::test]
async fn tier5_thread_export_markdown_headers_and_credential_redaction() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let store = state.store.clone();
    let app = router(state);

    let thread_id = create_parent(&app, &tmp.0).await;
    let run_id = Uuid::new_v4();
    let now = chrono::Utc::now();
    let sk_secret = "sk-fixture_0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let ghp_secret = "ghp_1234567890abcdef1234";
    let bearer_secret = "Bearer abcdefgh012345._~+/-";

    store
        .create_run(Run {
            id: run_id,
            thread_id,
            ordinal: 1,
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            status: RunStatus::Completed,
            prompt: "Export test".into(),
            provider_session_id: None,
            input_tokens: Some(120),
            output_tokens: Some(45),
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: Some(300),
            error_message: Some(format!("transient auth warning {ghp_secret}")),
            started_at: now,
            completed_at: Some(now),
        })
        .await
        .unwrap();

    store
        .append_turn_item(NewTurnItem {
            thread_id,
            run_id,
            kind: TurnItemKind::UserMessage,
            summary: Some("user prompt".into()),
            payload: json!({"text": format!("Please rotate {sk_secret}")}),
            searchable_text: None,
        })
        .await
        .unwrap();
    store
        .append_turn_item(NewTurnItem {
            thread_id,
            run_id,
            kind: TurnItemKind::AssistantMessage,
            summary: Some("assistant reply".into()),
            payload: json!({"text": format!("Checked header {bearer_secret} and completed.")}),
            searchable_text: None,
        })
        .await
        .unwrap();

    let response = request(
        &app,
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/threads/{thread_id}/export"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/markdown; charset=utf-8")
    );
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok()),
        Some(format!("attachment; filename=\"thread-{thread_id}.md\"").as_str())
    );

    let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let md = String::from_utf8(body.to_vec()).unwrap();
    assert!(md.starts_with("# Parent\n"));
    assert!(md.contains("- **Runs**: 1"));
    assert!(md.contains("- **Total Tokens**: 165 (120 input / 45 output)"));
    assert!(md.contains("Please rotate [REDACTED]"));
    assert!(md.contains("Checked header [REDACTED] and completed."));
    assert!(md.contains("transient auth warning [REDACTED]"));
    assert!(!md.contains(sk_secret));
    assert!(!md.contains(ghp_secret));
    assert!(!md.contains(bearer_secret));

    // Missing thread returns 404.
    let missing = request(
        &app,
        Request::builder()
            .method(Method::GET)
            .uri(format!("/api/threads/{}/export", Uuid::new_v4()))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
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
async fn resumed_antigravity_runs_store_their_own_share_of_session_usage() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new();
    let driver = tmp.0.join("fixture-agy");
    let calls = tmp.0.join("agy-calls");
    // agy reports the conversation's running total in `result.usage`.
    std::fs::write(
        &driver,
        format!(
            r#"#!/bin/sh
echo x >> '{calls}'
n=$(wc -l < '{calls}' | tr -d ' ')
if [ "$n" = 1 ]; then input=100; output=10; else input=250; output=30; fi
printf '%s\n' '{{"event":"init","conversation_id":"agy-cumulative-1","init":{{"model":"fixture"}}}}'
printf '{{"event":"result","result":{{"conversation_id":"agy-cumulative-1","status":"SUCCESS","response":"ok","usage":{{"input_tokens":%s,"output_tokens":%s}}}}}}\n' "$input" "$output"
"#,
            calls = calls.display()
        ),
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
    let id = create_parent(&app, &tmp.0).await;
    for prompt in ["first", "second"] {
        json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/messages"),
            Some(json!({
                "prompt": prompt,
                "model_selection": {"provider": "antigravity", "model": "fixture"}
            })),
        )
        .await;
        wait_for_thread(&mut events, id, ThreadStatus::Completed).await;
    }
    let runs = store.list_runs(id).await.unwrap();
    let usage: Vec<_> = runs
        .iter()
        .filter(|run| run.provider == ProviderId::Antigravity)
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
            (Some("agy-cumulative-1"), Some(100), Some(10)),
            (Some("agy-cumulative-1"), Some(150), Some(20)),
        ]
    );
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
    let tmp = TempDir::new();
    let cua = tmp.0.join("fixture-cua.py");
    std::fs::write(&cua, include_bytes!("fixtures/gemini_cua.py")).unwrap();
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
async fn quota_coordinator_runs(manual: bool) -> Vec<Value> {
    let tmp = TempDir::new();
    let (app, id, mut events) = swarm_fixture_with_events(&tmp, r#"#!/bin/sh
IFS= read -r prompt
if test -e limited-once; then
    printf '%s\n' '{"type":"result","subtype":"success","result":"done"}'
else
    touch limited-once
    reset=$(( $(date +%s) + 3 ))
    printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":%s,"rateLimitType":"five_hour"}}\n' "$reset"
fi
"#).await;
    json_req(
        &app,
        Method::PATCH,
        "/api/settings",
        Some(json!({"rate_limit_max_retries":0})),
    )
    .await;
    start_swarm(&app, id).await;
    wait_for_runs(&app, id, 1).await;
    if manual {
        json_req(
            &app,
            Method::POST,
            &format!("/api/threads/{id}/messages"),
            Some(json!({"prompt":"manual continuation"})),
        )
        .await;
    }
    wait_for_thread_timeout(
        &mut events,
        id,
        ThreadStatus::Completed,
        Duration::from_secs(15),
    )
    .await;
    let detail = json_req(&app, Method::GET, &format!("/api/threads/{id}"), None).await;
    let runs = detail["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["status"], "rate-limited");
    assert_eq!(runs[1]["status"], "completed");
    let started = runs[1]["started_at"]
        .as_str()
        .unwrap()
        .parse::<chrono::DateTime<chrono::Utc>>()
        .unwrap();
    let reset = runs[0]["error_message"]
        .as_str()
        .unwrap()
        .rsplit_once("reset_at: ")
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse::<i64>()
        .unwrap();
    assert!(started.timestamp() >= reset);
    runs.clone()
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
