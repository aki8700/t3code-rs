use crate::common::*;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use flate2::read::GzDecoder;
use serde_json::Value;
use std::io::Read;
use t3_core::{AuthConfig, NewTurnItem, ProviderId, Run, RunStatus, Store, TurnItemKind};
use t3_server::router;
use uuid::Uuid;

async fn get(
    app: &axum::Router,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut req = Request::builder().method(Method::GET).uri(uri);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let response = request(app, req.body(Body::empty()).unwrap()).await;
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 32 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, headers, body)
}

fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut out).unwrap();
    out
}

async fn seed_runs(store: &t3_store::SqliteStore, thread: Uuid, runs: usize) -> Vec<Uuid> {
    let now = chrono::Utc::now();
    let mut ids = Vec::new();
    for ordinal in 1..=runs as i64 {
        let id = Uuid::new_v4();
        store
            .create_run(Run {
                id,
                thread_id: thread,
                ordinal,
                provider: ProviderId::Mock,
                model: "mock".into(),
                effort: None,
                status: RunStatus::Completed,
                prompt: format!("prompt {ordinal} {}", "x".repeat(500)),
                provider_session_id: None,
                input_tokens: Some(100),
                output_tokens: Some(10),
                cache_read_tokens: None,
                cache_creation_tokens: None,
                reasoning_tokens: None,
                duration_ms: Some(1000),
                error_message: None,
                started_at: now,
                completed_at: Some(now),
            })
            .await
            .unwrap();
        store
            .append_turn_item(NewTurnItem {
                thread_id: thread,
                run_id: id,
                kind: TurnItemKind::AssistantMessage,
                summary: None,
                payload: serde_json::json!({"text": format!("answer {ordinal}")}),
                searchable_text: None,
            })
            .await
            .unwrap();
        ids.push(id);
    }
    ids
}

#[tokio::test]
async fn compact_detail_keeps_thread_totals_but_ships_only_page_runs() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let store = state.store.clone();
    let app = router(state);
    let thread = create_parent(&app, &tmp.0).await;
    let ids = seed_runs(&store, thread, 6).await;

    let (status, _, body) = get(&app, &format!("/api/threads/{thread}"), &[]).await;
    assert_eq!(status, StatusCode::OK);
    let full: Value = serde_json::from_slice(&body).unwrap();

    let (status, _, body) = get(
        &app,
        &format!("/api/threads/{thread}?limit=2&compact=1"),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let compact: Value = serde_json::from_slice(&body).unwrap();

    // Only the runs of the two newest items are shipped, and without their prompts.
    let shipped: Vec<&str> = compact["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["id"].as_str().unwrap())
        .collect();
    assert_eq!(shipped, vec![ids[4].to_string(), ids[5].to_string()]);
    assert!(
        compact["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["prompt"] == "")
    );
    assert!(
        full["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["prompt"] != "")
    );
    // Thread-wide numbers do not shrink with the page.
    assert_eq!(compact["context"]["runs_count"], 6);
    assert_eq!(full["context"]["runs_count"], 6);
    for key in [
        "total_input_tokens",
        "total_output_tokens",
        "total_duration_ms",
        "estimated_cost_usd",
    ] {
        assert_eq!(compact["context"][key], full["context"][key], "{key}");
    }
    assert_eq!(
        compact["context"]["run_costs"].as_object().unwrap().len(),
        2
    );
    assert_eq!(compact["total_items"], 6);
    assert_eq!(compact["has_more"], true);

    // The older page names only its own runs and costs.
    let first_ordinal = compact["items"][0]["ordinal"].as_i64().unwrap();
    let (status, _, body) = get(
        &app,
        &format!("/api/threads/{thread}?before_ordinal={first_ordinal}&limit=2&compact=1"),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let older: Value = serde_json::from_slice(&body).unwrap();
    let older_runs: Vec<&str> = older["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["id"].as_str().unwrap())
        .collect();
    assert_eq!(older_runs, vec![ids[2].to_string(), ids[3].to_string()]);
    assert_eq!(older["run_costs"].as_object().unwrap().len(), 2);
    assert_eq!(older["has_more"], true);
}

#[tokio::test]
async fn api_json_is_gzipped_only_for_clients_that_accept_it() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let store = state.store.clone();
    let app = router(state);
    let thread = create_parent(&app, &tmp.0).await;
    seed_runs(&store, thread, 8).await;
    let uri = format!("/api/threads/{thread}");

    let (_, plain_headers, plain) = get(&app, &uri, &[]).await;
    assert!(!plain_headers.contains_key(header::CONTENT_ENCODING));

    let (status, headers, packed) = get(&app, &uri, &[("accept-encoding", "gzip")]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_ENCODING], "gzip");
    assert!(packed.len() < plain.len());
    let before: Value = serde_json::from_slice(&plain).unwrap();
    let after: Value = serde_json::from_slice(&gunzip(&packed)).unwrap();
    assert_eq!(before["runs"], after["runs"]);

    // `gzip;q=0` means "not acceptable".
    let (_, headers, _) = get(&app, &uri, &[("accept-encoding", "gzip;q=0")]).await;
    assert!(!headers.contains_key(header::CONTENT_ENCODING));
}

#[tokio::test]
async fn thread_list_etag_changes_only_when_the_store_changes() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let app = router(state);
    create_parent(&app, &tmp.0).await;
    let uri = "/api/threads?include_archived=true&limit=500";

    let (status, headers, body) = get(&app, uri, &[]).await;
    assert_eq!(status, StatusCode::OK);
    let etag = headers[header::ETAG].to_str().unwrap().to_owned();
    assert!(!body.is_empty());

    let (status, headers, body) = get(&app, uri, &[("if-none-match", &etag)]).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert_eq!(headers[header::ETAG].to_str().unwrap(), etag);
    assert!(body.is_empty());

    // Any write moves the validator, so a stale client gets the new list.
    create_parent(&app, &tmp.0).await;
    let (status, headers, _) = get(&app, uri, &[("if-none-match", &etag)]).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(headers[header::ETAG].to_str().unwrap(), etag);
}

#[tokio::test]
async fn embedded_assets_have_etags_and_a_cached_gzip_form() {
    let tmp = TempDir::new();
    let app = router(tmp.state(AuthConfig::LocalOnly));

    let (status, headers, plain) = get(&app, "/js/effects.js", &[]).await;
    assert_eq!(status, StatusCode::OK);
    let etag = headers[header::ETAG].to_str().unwrap().to_owned();
    assert!(!headers.contains_key(header::CONTENT_ENCODING));

    let (status, headers, packed) =
        get(&app, "/js/effects.js", &[("accept-encoding", "gzip, br")]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_ENCODING], "gzip");
    assert_eq!(headers[header::ETAG].to_str().unwrap(), etag);
    assert!(packed.len() < plain.len() / 2);
    assert_eq!(gunzip(&packed), plain);

    let (status, headers, body) = get(
        &app,
        "/js/effects.js",
        &[("if-none-match", &etag), ("accept-encoding", "gzip")],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert_eq!(headers[header::ETAG].to_str().unwrap(), etag);
    assert!(body.is_empty());
}

#[tokio::test]
async fn providers_and_routines_are_served_from_cache_with_refresh_override() {
    let tmp = TempDir::new();
    let app = router(tmp.state(AuthConfig::LocalOnly));
    let first = json_req(&app, Method::GET, "/api/providers", None).await;
    let second = json_req(&app, Method::GET, "/api/providers", None).await;
    let forced = json_req(&app, Method::GET, "/api/providers?refresh=true", None).await;
    assert_eq!(first, second);
    assert_eq!(first, forced);
    assert_eq!(first[0]["provider"], "mock");
    let routines = json_req(&app, Method::GET, "/api/routines", None).await;
    assert!(routines["items"].is_array());
}
