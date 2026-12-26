use super::{ApiResult, clamp_page_limit};
use crate::{ServerState, VERSION, audit_privacy, ws};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use t3_core::{
    AuthIdentity, DbStats, OrchModelStat, ProviderHealth, RuntimeSettingsPatch, SearchHit, Store,
    TELEMETRY_ENABLED, ThreadRunCounts,
};

use t3_mcp::OrchestratorBackend;

pub(super) fn router() -> Router<ServerState> {
    Router::new()
        .route("/api/meta", get(meta))
        .route("/api/settings", get(get_settings).patch(patch_settings))
        .route("/api/pause-all", get(pause_all_status).put(set_pause_all))
        .route("/api/monitor", get(monitor))
        .route("/api/providers", get(providers))
        .route("/api/search", get(search))
        .route("/api/stats/orch", get(orch_stats))
        .route("/api/stats/counts", get(thread_run_counts))
        .route("/api/stats/db", get(db_stats))
        .route("/api/usage", get(crate::usage::get))
        .route("/api/usage/limits", get(crate::limits::get))
        .route(
            "/api/usage/limits/reset-credit",
            post(crate::limits::consume_reset_credit),
        )
        .route("/ws", get(ws::upgrade))
}

pub(super) async fn health() -> Json<Value> {
    Json(json!({"ok": true, "version": VERSION, "telemetry_enabled": TELEMETRY_ENABLED}))
}

async fn meta(
    State(state): State<ServerState>,
    Extension(identity): Extension<AuthIdentity>,
) -> Json<Value> {
    let settings = state.settings.get();
    let mut effective_cfg = (*state.config).clone();
    effective_cfg.apply_runtime_settings(&settings);
    Json(json!({
        "version": VERSION, "auth_identity": identity, "telemetry_enabled": TELEMETRY_ENABLED,
        "privacy": audit_privacy(&effective_cfg), "follow_up_behavior": settings.follow_up_behavior,
        "default_model": settings.default_model,
        "harness_policy": settings.harness_policy,
    }))
}

async fn get_settings(State(state): State<ServerState>) -> Json<Value> {
    Json(json!({
        "settings": state.settings.get(),
        "enabled_providers": &state.config.enabled_providers,
    }))
}

async fn patch_settings(
    State(state): State<ServerState>,
    Json(patch): Json<RuntimeSettingsPatch>,
) -> ApiResult<Json<Value>> {
    let settings = state
        .settings
        .patch(patch, &state.config.enabled_providers)?;
    Ok(Json(json!({
        "settings": settings,
        "enabled_providers": &state.config.enabled_providers,
    })))
}

#[derive(Deserialize)]
struct PauseAllRequest {
    paused: bool,
}

async fn pause_all_status(State(state): State<ServerState>) -> Json<Value> {
    Json(json!({"paused": state.coordinator.pause_all()}))
}

async fn set_pause_all(
    State(state): State<ServerState>,
    Json(input): Json<PauseAllRequest>,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!({
        "paused": state.coordinator.set_pause_all(input.paused).await?
    })))
}

async fn monitor(
    State(state): State<ServerState>,
) -> ApiResult<Json<crate::coordinator::MonitorSnapshot>> {
    Ok(Json(
        state
            .coordinator
            .monitor_snapshot(state.shells.active_count())
            .await?,
    ))
}

#[derive(Deserialize)]
struct ProvidersQuery {
    #[serde(default, deserialize_with = "super::error::deserialize_query_bool")]
    refresh: bool,
}

async fn providers(
    State(state): State<ServerState>,
    Query(query): Query<ProvidersQuery>,
) -> Json<Vec<ProviderHealth>> {
    let registry = state.coordinator.0.providers.clone();
    Json(
        state
            .provider_health
            .get(super::PROVIDER_HEALTH_TTL, query.refresh, move || {
                let registry = registry.clone();
                async move { registry.health_all().await }
            })
            .await,
    )
}

#[derive(Deserialize)]
struct Search {
    q: String,
    limit: Option<usize>,
}

async fn search(
    State(state): State<ServerState>,
    Query(query): Query<Search>,
) -> ApiResult<Json<Vec<SearchHit>>> {
    Ok(Json(
        state
            .store
            .search_fts(&query.q, clamp_page_limit(query.limit, 30))
            .await?,
    ))
}

async fn orch_stats(State(state): State<ServerState>) -> ApiResult<Json<Vec<OrchModelStat>>> {
    Ok(Json(state.coordinator.orch_stats().await?))
}

async fn db_stats(State(state): State<ServerState>) -> ApiResult<Json<DbStats>> {
    Ok(Json(state.store.db_stats().await?))
}

async fn thread_run_counts(State(state): State<ServerState>) -> ApiResult<Json<ThreadRunCounts>> {
    Ok(Json(state.store.thread_run_counts().await?))
}
