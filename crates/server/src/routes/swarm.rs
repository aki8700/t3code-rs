use super::ApiResult;
use crate::ServerState;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use t3_core::{CoreError, Store, SwarmBoardSnapshot, SwarmMember, SwarmWorkerSpec};
use uuid::Uuid;

pub(super) fn router() -> Router<ServerState> {
    Router::new()
        .route("/api/threads/{id}/swarm", get(swarm_board))
        .route("/api/threads/{id}/swarm/workers", post(swarm_add_worker))
        .route("/api/threads/{id}/swarm/messages", post(swarm_message))
        .route(
            "/api/threads/{id}/swarm/workers/{name}/kill",
            post(swarm_kill),
        )
}

async fn swarm_board(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Option<SwarmBoardSnapshot>>> {
    Ok(Json(state.coordinator.get_board(id).await?))
}

#[derive(Deserialize)]
struct SwarmPost {
    text: String,
}

async fn swarm_message(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(input): Json<SwarmPost>,
) -> ApiResult<Json<SwarmBoardSnapshot>> {
    Ok(Json(
        state
            .coordinator
            .post_message(id, Some("user"), input.text)
            .await?,
    ))
}

async fn swarm_add_worker(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(spec): Json<SwarmWorkerSpec>,
) -> ApiResult<(StatusCode, Json<SwarmMember>)> {
    let thread = state.store.get_thread(id).await?;
    if thread.archived {
        return Err(CoreError::InvalidArgument("thread is archived".into()).into());
    }
    state.coordinator.ensure_board(&thread).await?;
    Ok((
        StatusCode::CREATED,
        Json(state.coordinator.add_worker(id, spec, false).await?),
    ))
}

async fn swarm_kill(
    State(state): State<ServerState>,
    Path((id, name)): Path<(Uuid, String)>,
) -> ApiResult<Json<SwarmBoardSnapshot>> {
    Ok(Json(state.coordinator.kill_worker(id, &name, false).await?))
}
