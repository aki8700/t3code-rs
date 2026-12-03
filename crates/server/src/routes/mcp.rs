use super::ApiResult;
use crate::ServerState;
use axum::{
    Extension, Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use bytes::Bytes;
use t3_core::{AuthIdentity, AuthMethod, CoreError, InteractionMode, Store};

pub(super) fn router() -> Router<ServerState> {
    Router::new().route("/mcp", post(mcp))
}

async fn mcp(
    State(state): State<ServerState>,
    Extension(identity): Extension<AuthIdentity>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    let response = if identity.method == AuthMethod::InternalMcp {
        let run = state
            .auth
            .active_run(&headers)
            .ok_or_else(|| CoreError::Auth("inactive MCP token".into()))?;
        let mut caller = state.store.get_thread(run.thread_id).await?;
        caller.runtime_mode = caller.runtime_mode.min(run.runtime_mode);
        if run.interaction_mode == InteractionMode::Plan {
            caller.interaction_mode = InteractionMode::Plan;
        }
        state.mcp.handle_scoped_bytes(&body, &caller).await
    } else {
        let thread_id = headers
            .get("x-t3-thread-id")
            .map(|header| {
                header
                    .to_str()
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(|| CoreError::InvalidArgument("invalid X-T3-Thread-Id".into()))
            })
            .transpose()?;
        state.mcp.handle_bytes(&body, thread_id).await
    };
    Ok(match response {
        Some(response) => Json(response).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    })
}
