mod context;

use super::ApiResult;
use crate::{
    ServerState,
    coordinator::Message,
    threads::{CreateThread, PatchThread},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use context::build_thread_context;
use serde::Deserialize;
use serde_json::{Value, json};
use t3_core::{CoreError, DelegationSpec, PendingResponse, Run, Store, Thread, TurnItemKind};
use t3_mcp::{ForkOptions, OrchestratorBackend};
use uuid::Uuid;

pub(super) fn router() -> Router<ServerState> {
    Router::new()
        .route("/api/threads", get(threads).post(create_thread))
        .route("/api/threads/{id}", get(thread_detail).patch(patch_thread))
        .route("/api/threads/{id}/export", get(export_thread))
        .route("/api/threads/{id}/messages", post(send_message))
        .route("/api/threads/{id}/gemini-app", post(gemini_app))
        .route("/api/threads/{id}/interrupt", post(interrupt))
        .route("/api/threads/{id}/queue", get(thread_queue))
        .route(
            "/api/threads/{id}/queue/{run_id}",
            delete(cancel_queued_run),
        )
        .route(
            "/api/threads/{id}/runs/{run_id}/rollback",
            post(rollback_run),
        )
        .route("/api/threads/{id}/fork", post(fork_thread))
        .route("/api/threads/{id}/compact", post(compact_thread))
        .route("/api/threads/{id}/respond", post(respond))
        .route("/api/threads/{id}/delegate", post(delegate))
}

#[derive(Deserialize)]
struct ThreadList {
    project_id: Option<Uuid>,
    #[serde(default)]
    include_archived: bool,
    limit: Option<usize>,
}

async fn threads(
    State(state): State<ServerState>,
    Query(query): Query<ThreadList>,
) -> ApiResult<Json<Vec<Thread>>> {
    Ok(Json(
        state
            .coordinator
            .thread_list(
                query.project_id,
                query.include_archived,
                query.limit.unwrap_or(500),
            )
            .await?,
    ))
}

async fn create_thread(
    State(state): State<ServerState>,
    Json(input): Json<CreateThread>,
) -> ApiResult<(StatusCode, Json<Thread>)> {
    Ok((
        StatusCode::CREATED,
        Json(state.coordinator.create_thread(input).await?),
    ))
}

#[derive(Deserialize)]
struct ThreadPage {
    limit: Option<usize>,
    before_ordinal: Option<i64>,
}

async fn thread_detail(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Query(page): Query<ThreadPage>,
) -> ApiResult<Json<Value>> {
    let store = &state.store;
    let thread = store.get_thread(id).await?;
    let (
        runs,
        (items, has_more, total_items),
        children,
        handoffs,
        mut attachments,
        breakdown,
        checkpoints,
        queue,
    ) = tokio::try_join!(
        store.list_runs(id),
        store.list_turn_items_page(
            id,
            page.limit.unwrap_or(200).clamp(1, 1000),
            page.before_ordinal
        ),
        store.list_child_threads(id),
        store.list_handoffs(id),
        store.list_attachments(id),
        state.coordinator.items_breakdown(id),
        store.list_run_checkpoints(id),
        store.list_queued_runs(id),
    )?;
    let mut known: std::collections::HashSet<_> =
        attachments.iter().map(|attachment| attachment.id).collect();
    // Uploads made before a thread exists are referenced by its message items.
    for item in items
        .iter()
        .filter(|item| item.kind == TurnItemKind::UserMessage)
    {
        if let Some(ids) = item.payload["attachment_ids"].as_array() {
            for id in ids
                .iter()
                .filter_map(|id| id.as_str()?.parse::<Uuid>().ok())
            {
                if known.insert(id)
                    && let Ok(attachment) = store.get_attachment(id).await
                {
                    attachments.push(attachment);
                }
            }
        }
    }
    let context = build_thread_context(&state, &thread, &runs, &breakdown).await;
    let live = state.coordinator.live_stream(id).await;
    let effective_profile = state.coordinator.tool_profile(id).await;
    let (_, computer_use_enabled) = state.coordinator.thread_mcp_settings(id).await;
    let queue_items: Vec<Value> = queue
        .into_iter()
        .map(|run| {
            json!({
                "id": run.id,
                "prompt": run.prompt,
                "started_at": run.started_at,
            })
        })
        .collect();
    Ok(Json(json!({
        "thread": thread, "runs": runs, "items": items, "children": children,
        "has_more": has_more, "total_items": total_items,
        "handoffs": handoffs, "attachments": attachments,
        "context": context,
        "checkpoints": checkpoints,
        "queue": queue_items,
        "live": live,
        "mcp_tool_profile": effective_profile,
        "computer_use_enabled": computer_use_enabled,
    })))
}

async fn export_thread(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Response> {
    let store = &state.store;
    let thread = store.get_thread(id).await?;
    let (runs, items) = tokio::try_join!(store.list_runs(id), store.list_turn_items(id, 5000, 0))?;
    let markdown = crate::export::render_thread_markdown(&thread, &runs, &items);
    let disposition = format!("attachment; filename=\"thread-{id}.md\"");
    Ok((
        [
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
            (header::CONTENT_DISPOSITION, disposition.as_str()),
        ],
        markdown,
    )
        .into_response())
}

async fn patch_thread(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(patch): Json<PatchThread>,
) -> ApiResult<Json<Thread>> {
    Ok(Json(state.coordinator.patch_thread(id, patch).await?))
}

async fn send_message(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(message): Json<Message>,
) -> ApiResult<Json<Value>> {
    let run_id = state.coordinator.send(id, message, true).await?;
    Ok(Json(json!({"run_id": run_id})))
}

async fn gemini_app(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(req): Json<crate::gemini_app::Request>,
) -> ApiResult<Json<crate::shell::ShellExecOutput>> {
    Ok(Json(crate::gemini_app::ask(&state, id, req).await?))
}

async fn interrupt(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    state.coordinator.interrupt(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn thread_queue(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<Run>>> {
    let _ = state.store.get_thread(id).await?;
    Ok(Json(state.store.list_queued_runs(id).await?))
}

async fn cancel_queued_run(
    State(state): State<ServerState>,
    Path((id, run_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    if !state.coordinator.cancel_queued_run(id, run_id).await? {
        return Err(CoreError::NotFound("queued run".into()).into());
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn rollback_run(
    State(state): State<ServerState>,
    Path((id, run_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    state.coordinator.rollback_run(id, run_id).await?;
    Ok(Json(json!({"ok": true})))
}

async fn fork_thread(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(options): Json<ForkOptions>,
) -> ApiResult<(StatusCode, Json<Thread>)> {
    Ok((
        StatusCode::CREATED,
        Json(state.coordinator.fork_thread(id, options).await?),
    ))
}

async fn compact_thread(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    state.coordinator.compact_thread(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn respond(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(response): Json<PendingResponse>,
) -> ApiResult<StatusCode> {
    state.coordinator.respond_request(id, response).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delegate(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(spec): Json<DelegationSpec>,
) -> ApiResult<Json<Value>> {
    if spec.parent_thread_id != id {
        return Err(
            CoreError::InvalidArgument("parent_thread_id must match the route".into()).into(),
        );
    }
    let (thread, ticket) = state.coordinator.launch_child(spec).await?;
    state
        .coordinator
        .set_thread_mcp_settings(id, Some(t3_core::McpToolProfile::Orchestrator), None)
        .await?;
    Ok(Json(json!({"thread": thread, "run_id": ticket.id})))
}
