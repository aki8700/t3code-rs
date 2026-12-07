use super::ApiResult;
use crate::ServerState;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    routing::{delete, get},
};
use serde::{Deserialize, Serialize};
use t3_core::{CanvasFrame, CoreError, MemoryEntry, MemoryHit, MemoryKind, NotificationItem};
use t3_mcp::{CanvasPutInput, MemoryRecallInput, MemorySaveInput, OrchestratorBackend};
use uuid::Uuid;

pub(super) fn router() -> Router<ServerState> {
    Router::new()
        .route("/api/notifications", get(notifications))
        .route("/api/memory", get(recall_memory).post(save_memory))
        .route("/api/memory/{id}", delete(forget_memory))
        .route("/api/threads/{id}/canvas", get(list_canvas))
        .route(
            "/api/threads/{id}/canvas/{frame_id}",
            get(get_frame)
                .put(put_frame)
                .delete(delete_frame)
                .layer(DefaultBodyLimit::max(13 * 1024 * 1024)),
        )
}

#[derive(Deserialize)]
struct NotificationQuery {
    since_seq: Option<i64>,
    limit: Option<usize>,
}

async fn notifications(
    State(state): State<ServerState>,
    Query(query): Query<NotificationQuery>,
) -> ApiResult<Json<Vec<NotificationItem>>> {
    Ok(Json(
        state
            .store
            .list_notifications(
                query.since_seq.unwrap_or(0),
                query.limit.unwrap_or(100).min(200),
            )
            .await?,
    ))
}

async fn recall_memory(
    State(state): State<ServerState>,
    Query(query): Query<MemoryRecallInput>,
) -> ApiResult<Json<Vec<MemoryHit>>> {
    Ok(Json(
        state
            .coordinator
            .recall_memory_entries("global".into(), query)
            .await?,
    ))
}

#[derive(Deserialize)]
struct MemoryBody {
    scope: Option<String>,
    kind: Option<MemoryKind>,
    #[serde(default)]
    key: String,
    content: String,
    confidence: Option<f64>,
}

async fn save_memory(
    State(state): State<ServerState>,
    Json(input): Json<MemoryBody>,
) -> ApiResult<(StatusCode, Json<MemoryEntry>)> {
    let entry = state
        .coordinator
        .save_memory_entry(
            "global".into(),
            MemorySaveInput {
                scope: input.scope,
                kind: input.kind,
                key: input.key,
                content: input.content,
                confidence: input.confidence,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(entry)))
}

async fn forget_memory(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    if !state.store.forget_memory(id).await? {
        return Err(CoreError::NotFound("memory".into()).into());
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_canvas(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<CanvasFrame>>> {
    Ok(Json(state.coordinator.canvas_list(id).await?))
}

#[derive(Deserialize)]
struct CanvasBody {
    title: String,
    mime_type: Option<String>,
    content: String,
    x: Option<f64>,
    y: Option<f64>,
    w: Option<f64>,
    h: Option<f64>,
}

async fn put_frame(
    State(state): State<ServerState>,
    Path((id, frame_id)): Path<(Uuid, String)>,
    Json(input): Json<CanvasBody>,
) -> ApiResult<Json<CanvasFrame>> {
    Ok(Json(
        state
            .coordinator
            .save_canvas_frame(
                id,
                CanvasPutInput {
                    frame_id,
                    title: input.title,
                    mime_type: input.mime_type,
                    content: input.content,
                    x: input.x,
                    y: input.y,
                    w: input.w,
                    h: input.h,
                },
            )
            .await?,
    ))
}

#[derive(Serialize)]
struct FrameContent {
    frame: CanvasFrame,
    content: String,
}

async fn get_frame(
    State(state): State<ServerState>,
    Path((id, frame_id)): Path<(Uuid, String)>,
) -> ApiResult<Json<FrameContent>> {
    let _guard = state.coordinator.lock_thread(id).await;
    let missing = || CoreError::NotFound("canvas frame".into());
    let frame = state
        .store
        .list_canvas_frames(id)
        .await?
        .into_iter()
        .find(|frame| frame.frame_id == frame_id)
        .ok_or_else(missing)?;
    let bytes = state
        .store
        .get_canvas_frame_content(id, frame_id)
        .await?
        .ok_or_else(missing)?;
    let content =
        String::from_utf8(bytes).map_err(|error| CoreError::Storage(error.to_string()))?;
    Ok(Json(FrameContent { frame, content }))
}

async fn delete_frame(
    State(state): State<ServerState>,
    Path((id, frame_id)): Path<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    if !state.coordinator.remove_canvas_frame(id, frame_id).await? {
        return Err(CoreError::NotFound("canvas frame".into()).into());
    }
    Ok(StatusCode::NO_CONTENT)
}
