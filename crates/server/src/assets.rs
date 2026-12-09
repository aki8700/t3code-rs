use axum::{
    extract::Path,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/"]
struct WebAssets;

pub(crate) const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

pub(crate) async fn index() -> Response {
    asset("index.html")
}

pub(crate) async fn task_board() -> Response {
    asset("index.html")
}

pub(crate) async fn named(Path(name): Path<String>) -> Response {
    if name.contains(['/', '\\']) || name.starts_with('.') {
        return StatusCode::NOT_FOUND.into_response();
    }
    asset(&name)
}

pub(crate) async fn js_module(Path(name): Path<String>) -> Response {
    in_folder("js", ".js", &name)
}

pub(crate) async fn stylesheet(Path(name): Path<String>) -> Response {
    in_folder("css", ".css", &name)
}

fn in_folder(folder: &str, extension: &str, name: &str) -> Response {
    if name.contains(['/', '\\']) || name.starts_with('.') || !name.ends_with(extension) {
        return StatusCode::NOT_FOUND.into_response();
    }
    asset(&format!("{folder}/{name}"))
}

fn asset(name: &str) -> Response {
    let Some(file) = WebAssets::get(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = file.data.into_owned().into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(file.metadata.mimetype())
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    response
}

fn is_safe_csp_authority(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

pub(crate) async fn security_headers(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let csp = crate::auth::request_authority(req.headers(), req.uri())
        .filter(|host| is_safe_csp_authority(host.as_str()))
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, middleware, routing::get};
    use http::Request;
    use tower::ServiceExt;

    #[tokio::test]
    async fn security_headers_rejects_semicolon_csp_injection_in_host() {
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(middleware::from_fn(security_headers));

        let safe_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(header::HOST, "127.0.0.1:3000")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let safe_csp = safe_res
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(safe_csp.contains("connect-src 'self' ws://127.0.0.1:3000 wss://127.0.0.1:3000"));

        let injected_res = app
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(header::HOST, "localhost;script-src-elem")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let injected_csp = injected_res
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(injected_csp, CSP);
    }
}
