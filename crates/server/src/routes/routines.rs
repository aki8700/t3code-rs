use super::ApiResult;
use crate::ServerState;
use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};
use t3_core::Store;

pub(super) fn router() -> Router<ServerState> {
    Router::new()
        .route("/api/routines", axum::routing::get(status))
        .route("/api/routines/mark", post(mark))
}

async fn status(State(state): State<ServerState>) -> ApiResult<Json<Value>> {
    let projects = state.store.list_projects().await?;
    let threads = state.store.list_threads(None, false, 500).await?;
    let report = crate::routines::evaluate_routines(
        state.routines.clone(),
        projects,
        threads,
        state.usage_home.clone(),
    )
    .await;
    Ok(Json(json!(report)))
}

async fn mark(
    State(state): State<ServerState>,
    Json(req): Json<crate::routines::MarkRoutineRequest>,
) -> ApiResult<Json<Value>> {
    let projects = state.store.list_projects().await?;
    let threads = state.store.list_threads(None, false, 500).await?;
    let report = crate::routines::mark_routine(
        state.routines.clone(),
        req,
        projects,
        threads,
        state.usage_home.clone(),
    )
    .await?;
    Ok(Json(json!(report)))
}
