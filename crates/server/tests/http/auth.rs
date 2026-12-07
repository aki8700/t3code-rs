use crate::common::*;
use axum::{Router, http::StatusCode};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use t3_core::{AuthConfig, ServerConfig};
use t3_server::router;
use tokio::net::TcpListener;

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

const FIRST_PEM: &[u8] = include_bytes!("../fixtures/first.test.pem");

const ROTATED_PEM: &[u8] = include_bytes!("../fixtures/rotated.test.pem");

#[tokio::test]
async fn cloudflare_rs256_header_cookie_websocket_and_rotation() {
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let jwks = Router::new().route("/certs", axum::routing::get(move || {
        let request_no = requests.fetch_add(1, Ordering::SeqCst);
        async move {
            let (kid, n) = if request_no == 0 {
                ("first", include_str!("../fixtures/first.modulus"))
            } else {
                ("rotated", include_str!("../fixtures/rotated.modulus"))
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
                        "n":include_str!("../fixtures/first.modulus"), "e":"AQAB"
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
