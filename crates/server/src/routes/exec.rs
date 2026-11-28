use super::ApiResult;
use crate::ServerState;
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::post,
};
use serde_json::{Value, json};
use t3_core::CoreError;
use uuid::Uuid;

pub(super) fn router() -> Router<ServerState> {
    Router::new()
        .route("/api/projects/{id}/exec", post(project_exec))
        .route("/api/projects/{id}/exec/stream", post(project_exec_stream))
        .route("/api/threads/{id}/exec", post(thread_exec))
        .route("/api/threads/{id}/exec/stream", post(thread_exec_stream))
        .route("/api/exec/{exec_id}/cancel", post(cancel_exec))
}

async fn thread_exec(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(req): Json<crate::shell::ShellExecRequest>,
) -> ApiResult<Json<crate::shell::ShellExecOutput>> {
    Ok(Json(crate::shell::exec_in_thread(&state, id, req).await?))
}

async fn thread_exec_stream(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(req): Json<crate::shell::ShellExecRequest>,
) -> ApiResult<Json<crate::shell::ShellStreamStart>> {
    let shells = state.shells.clone();
    Ok(Json(
        crate::shell::exec_in_thread_streaming(state, shells, id, req).await?,
    ))
}

async fn project_exec(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(req): Json<crate::shell::ShellExecRequest>,
) -> ApiResult<Json<crate::shell::ShellExecOutput>> {
    Ok(Json(crate::shell::exec_in_project(&state, id, req).await?))
}

async fn project_exec_stream(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(req): Json<crate::shell::ShellExecRequest>,
) -> ApiResult<Json<crate::shell::ShellStreamStart>> {
    let shells = state.shells.clone();
    Ok(Json(
        crate::shell::exec_in_project_streaming(state, shells, id, req).await?,
    ))
}

async fn cancel_exec(
    State(state): State<ServerState>,
    Path(exec_id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    if !state.shells.cancel(exec_id) {
        return Err(CoreError::NotFound("active shell execution".into()).into());
    }
    Ok(Json(json!({"cancelled": true, "exec_id": exec_id})))
}
