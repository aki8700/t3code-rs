use axum::{
    extract::Path,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use flate2::Compression;
use rust_embed::RustEmbed;
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

use crate::compression::{accepts_gzip, gzip};

#[derive(RustEmbed)]
#[folder = "../../web/"]
struct WebAssets;

pub(crate) const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

pub(crate) async fn index(headers: HeaderMap) -> Response {
    asset("index.html", &headers)
}

pub(crate) async fn task_board(headers: HeaderMap) -> Response {
    asset("index.html", &headers)
}

pub(crate) async fn named(Path(name): Path<String>, headers: HeaderMap) -> Response {
    if name.contains(['/', '\\']) || name.starts_with('.') {
        return StatusCode::NOT_FOUND.into_response();
    }
    asset(&name, &headers)
}

pub(crate) async fn js_module(Path(name): Path<String>, headers: HeaderMap) -> Response {
    in_folder("js", ".js", &name, &headers)
}

pub(crate) async fn stylesheet(Path(name): Path<String>, headers: HeaderMap) -> Response {
    in_folder("css", ".css", &name, &headers)
}

fn in_folder(folder: &str, extension: &str, name: &str, headers: &HeaderMap) -> Response {
    if name.contains(['/', '\\']) || name.starts_with('.') || !name.ends_with(extension) {
        return StatusCode::NOT_FOUND.into_response();
    }
    asset(&format!("{folder}/{name}"), headers)
}

/// Compressed copies of the embedded files, built once per asset (the files never change at runtime).
fn gzip_cache() -> &'static Mutex<HashMap<String, Bytes>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Bytes>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn compressible(name: &str) -> bool {
    [".js", ".css", ".html", ".json", ".svg", ".mjs"]
        .iter()
        .any(|extension| name.ends_with(extension))
}

fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|candidate| {
            let candidate = candidate.trim();
            candidate == "*" || candidate.trim_start_matches("W/") == etag
        })
}

fn asset(name: &str, request: &HeaderMap) -> Response {
    let Some(file) = WebAssets::get(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let digest: String = file
        .metadata
        .sha256_hash()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let etag = format!("\"{digest}\"");
    let mime = HeaderValue::from_str(file.metadata.mimetype())
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let mut response = if etag_matches(request, &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else if compressible(name) && file.data.len() >= 512 && accepts_gzip(request) {
        let cached = gzip_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(name)
            .cloned();
        let packed = cached.or_else(|| {
            let packed = Bytes::from(gzip(&file.data, Compression::best())?);
            gzip_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(name.to_owned(), packed.clone());
            Some(packed)
        });
        match packed {
            Some(packed) => {
                let mut response = packed.into_response();
                response
                    .headers_mut()
                    .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                response
            }
            None => file.data.into_owned().into_response(),
        }
    } else {
        file.data.into_owned().into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, mime);
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=0, must-revalidate"),
    );
    headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    response
}

pub(crate) async fn security_headers(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let csp = crate::auth::request_authority(req.headers(), req.uri())
        .and_then(|host| {
            HeaderValue::from_str(&CSP.replace(
                "connect-src 'self'",
                &format!("connect-src 'self' ws://{host} wss://{host}"),
            ))
            .ok()
        })
        .unwrap_or_else(|| HeaderValue::from_static(CSP));
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(csp);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response
}
