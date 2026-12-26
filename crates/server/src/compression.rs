//! Gzip for JSON API responses and embedded web assets.

use axum::{
    body::HttpBody,
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::Response,
};
use bytes::Bytes;
use flate2::{Compression, write::GzEncoder};
use std::io::Write;

const MIN_COMPRESS_BYTES: usize = 1024;
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// Bodies above this are compressed off the async workers.
const BLOCKING_THRESHOLD: usize = 128 * 1024;

pub(crate) fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| {
            let mut pieces = part.trim().split(';');
            pieces
                .next()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case("gzip"))
                && !pieces.any(|param| {
                    let param = param.trim().replace(' ', "");
                    param.eq_ignore_ascii_case("q=0") || param.eq_ignore_ascii_case("q=0.0")
                })
        })
}

pub(crate) fn gzip(data: &[u8], level: Compression) -> Option<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(data.len() / 4 + 64), level);
    encoder.write_all(data).ok()?;
    encoder.finish().ok()
}

fn compressible_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.starts_with("application/json") || value.starts_with("text/markdown")
        })
}

/// Compresses buffered JSON responses for clients that accept gzip.
pub(crate) async fn gzip_response(req: Request, next: Next) -> Response {
    let wants_gzip = accepts_gzip(req.headers());
    let response = next.run(req).await;
    if !wants_gzip
        || !response.status().is_success()
        || response.headers().contains_key(header::CONTENT_ENCODING)
        || !compressible_type(response.headers())
        || response.body().size_hint().lower() > MAX_BODY_BYTES as u64
    {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        parts.status = StatusCode::INTERNAL_SERVER_ERROR;
        return Response::from_parts(parts, Body::empty());
    };
    if bytes.len() < MIN_COMPRESS_BYTES {
        return Response::from_parts(parts, Body::from(bytes));
    }
    let compressed = if bytes.len() >= BLOCKING_THRESHOLD {
        let input = bytes.clone();
        tokio::task::spawn_blocking(move || gzip(&input, Compression::fast()))
            .await
            .ok()
            .flatten()
    } else {
        gzip(&bytes, Compression::fast())
    };
    let Some(compressed) = compressed.filter(|out| out.len() < bytes.len()) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    parts
        .headers
        .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(Bytes::from(compressed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(value: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_str(value).unwrap(),
        );
        map
    }

    #[tokio::test]
    async fn an_unreadable_body_is_an_error_and_not_an_empty_success() {
        use tower::ServiceExt;
        let app = axum::Router::new()
            .route(
                "/",
                axum::routing::get(|| async {
                    let broken =
                        futures_util::stream::iter([Err::<Bytes, _>(std::io::Error::other("cut"))]);
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        Body::from_stream(broken),
                    )
                }),
            )
            .layer(axum::middleware::from_fn(gzip_response));
        let request = Request::get("/")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn accept_encoding_parsing() {
        assert!(accepts_gzip(&headers("gzip, deflate, br")));
        assert!(accepts_gzip(&headers("deflate, GZIP;q=0.5")));
        assert!(!accepts_gzip(&headers("gzip;q=0")));
        assert!(!accepts_gzip(&headers("br")));
        assert!(!accepts_gzip(&HeaderMap::new()));
    }
}
