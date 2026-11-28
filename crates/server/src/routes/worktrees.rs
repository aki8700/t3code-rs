use super::ApiResult;
use crate::ServerState;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use t3_core::DiffSummary;
use uuid::Uuid;

pub(super) fn router() -> Router<ServerState> {
    Router::new()
        .route("/api/threads/{id}/git/stage", post(git_stage))
        .route("/api/threads/{id}/git/discard", post(git_discard))
        .route("/api/threads/{id}/git/commit", post(git_commit))
        .route("/api/threads/{id}/diff", get(diff))
        .route(
            "/api/threads/{id}/children/{child_id}/diff",
            get(child_worktree_diff),
        )
        .route(
            "/api/threads/{id}/children/{child_id}/merge",
            post(merge_child_worktree),
        )
}

#[derive(Deserialize)]
struct GitPathInput {
    path: String,
}

#[derive(Deserialize)]
struct GitCommitInput {
    message: String,
}

async fn git_stage(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(input): Json<GitPathInput>,
) -> ApiResult<Json<Value>> {
    state.coordinator.git_stage(id, &input.path).await?;
    Ok(Json(json!({"ok": true})))
}

async fn git_discard(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(input): Json<GitPathInput>,
) -> ApiResult<Json<Value>> {
    state.coordinator.git_discard(id, &input.path).await?;
    Ok(Json(json!({"ok": true})))
}

async fn git_commit(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(input): Json<GitCommitInput>,
) -> ApiResult<Json<Value>> {
    let sha = state.coordinator.git_commit(id, &input.message).await?;
    Ok(Json(json!({"sha": sha})))
}

#[derive(Deserialize)]
struct DiffQuery {
    ignore_whitespace: Option<bool>,
}

async fn diff(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Query(query): Query<DiffQuery>,
) -> ApiResult<Json<DiffSummary>> {
    Ok(Json(
        state
            .coordinator
            .diff(id, query.ignore_whitespace.unwrap_or(true))
            .await?,
    ))
}

async fn child_worktree_diff(
    State(state): State<ServerState>,
    Path((id, child_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<DiffQuery>,
) -> ApiResult<Json<DiffSummary>> {
    Ok(Json(
        state
            .coordinator
            .child_worktree_diff(id, child_id, query.ignore_whitespace.unwrap_or(true))
            .await?,
    ))
}

#[derive(Deserialize, Default)]
struct MergeChildRequest {
    commit_message: Option<String>,
    cleanup: Option<bool>,
}

async fn merge_child_worktree(
    State(state): State<ServerState>,
    Path((id, child_id)): Path<(Uuid, Uuid)>,
    body: Option<Json<MergeChildRequest>>,
) -> ApiResult<Json<t3_mcp::TaskMergeResult>> {
    let input = body.map(|Json(v)| v).unwrap_or_default();
    Ok(Json(
        state
            .coordinator
            .merge_child_worktree(
                id,
                child_id,
                input.commit_message,
                input.cleanup.unwrap_or(true),
            )
            .await?,
    ))
}
