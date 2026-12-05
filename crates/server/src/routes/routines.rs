use super::ApiResult;
use crate::ServerState;
use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};
use t3_core::Store;
use t3_store::SqliteStore;

pub(super) fn router() -> Router<ServerState> {
    Router::new()
        .route("/api/routines", axum::routing::get(status))
        .route("/api/routines/mark", post(mark))
}

/// Evaluates the routine report from the store; shared by the route and the startup prewarm.
pub(crate) async fn routines_report(
    store: SqliteStore,
    routines: crate::routines::RoutineStore,
    home: Option<std::path::PathBuf>,
) -> Result<crate::routines::RoutinesReport, String> {
    let (projects, threads) =
        tokio::join!(store.list_projects(), store.list_threads(None, false, 500));
    match (projects, threads) {
        (Ok(projects), Ok(threads)) => {
            Ok(crate::routines::evaluate_routines(routines, projects, threads, home).await)
        }
        (Err(error), _) | (_, Err(error)) => Err(error.to_string()),
    }
}

async fn status(State(state): State<ServerState>) -> ApiResult<Json<Value>> {
    let store = state.store.clone();
    let routines = state.routines.clone();
    let home = state.usage_home.clone();
    let report = state
        .routines_cache
        .get(super::ROUTINES_TTL, false, move || {
            routines_report(store.clone(), routines.clone(), home.clone())
        })
        .await;
    match report {
        Ok(report) => Ok(Json(json!(report))),
        Err(message) => {
            state.routines_cache.invalidate();
            Err(t3_core::CoreError::Storage(message).into())
        }
    }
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
    state.routines_cache.invalidate();
    Ok(Json(json!(report)))
}
