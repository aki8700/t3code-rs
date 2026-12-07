mod context;

use super::{ApiResult, PageQuery, clamp_page_limit};
use crate::{
    ServerState,
    coordinator::Message,
    threads::{CreateThread, PatchThread},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use context::{build_thread_context, run_costs_map};
use serde::Deserialize;
use serde_json::{Value, json};
use t3_core::{CoreError, DelegationSpec, PendingResponse, Store, Thread, TurnItemKind};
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
            "/api/threads/{id}/queue/{run_id}/action",
            post(queue_action),
        )
        .route(
            "/api/threads/{id}/runs/{run_id}/rollback/preview",
            get(rollback_preview),
        )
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

/// Distinguishes this process from earlier ones: the write counter restarts at 1 on every boot.
fn process_nonce() -> u128 {
    static NONCE: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    *NONCE.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
    })
}

async fn threads(
    State(state): State<ServerState>,
    Query(query): Query<ThreadList>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let limit = clamp_page_limit(query.limit, 500);
    // The list is a pure function of the store, so the write counter is a sound validator.
    let etag = format!(
        "W/\"t-{:x}-{}-{}-{}-{}\"",
        process_nonce(),
        state.store.write_generation(),
        query
            .project_id
            .map_or_else(String::new, |id| id.to_string()),
        query.include_archived,
        limit
    );
    let not_modified = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|candidate| candidate.trim() == etag);
    let mut response = if not_modified {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(
            state
                .coordinator
                .thread_list(query.project_id, query.include_archived, limit)
                .await?,
        )
        .into_response()
    };
    if let Ok(value) = HeaderValue::from_str(&etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    Ok(response)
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

async fn thread_detail(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Query(page): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    let store = &state.store;
    let thread = store.get_thread(id).await?;
    if page.compact && page.before_ordinal.is_some() {
        return older_page(&state, id, &page).await;
    }
    let (
        all_runs,
        (items, has_more, total_items),
        children,
        handoffs,
        mut attachments,
        breakdown,
        checkpoints,
        queue,
    ) = tokio::try_join!(
        async {
            if page.compact {
                store.list_runs_light(id).await
            } else {
                store.list_runs(id).await
            }
        },
        store.list_turn_items_page(id, page.clamped_limit(200), page.before_ordinal),
        store.list_child_threads(id),
        store.list_handoffs(id),
        store.list_attachments(id),
        state.coordinator.items_breakdown(id),
        store.list_run_checkpoints(id),
        store.list_queued_runs(id),
    )?;
    let runs = if page.compact {
        store
            .list_runs_for_page(id, &item_run_ids(&items), true)
            .await?
    } else {
        all_runs.clone()
    };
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
    let page_run_ids: std::collections::HashSet<Uuid> = runs.iter().map(|run| run.id).collect();
    let context = build_thread_context(
        &state,
        &thread,
        &all_runs,
        &breakdown,
        page.compact.then_some(&page_run_ids),
    )
    .await;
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
                "held": run.held,
                "priority": run.priority,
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

fn item_run_ids(items: &[t3_core::TurnItem]) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = items.iter().map(|item| item.run_id).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// `compact` pagination: the older items plus only the runs and attachments they refer to.
async fn older_page(state: &ServerState, id: Uuid, page: &PageQuery) -> ApiResult<Json<Value>> {
    let store = &state.store;
    let (items, has_more, total_items) = store
        .list_turn_items_page(id, page.clamped_limit(200), page.before_ordinal)
        .await?;
    let runs = store
        .list_runs_for_page(id, &item_run_ids(&items), false)
        .await?;
    let mut attachments = Vec::new();
    let mut known = std::collections::HashSet::new();
    for item in items
        .iter()
        .filter(|item| item.kind == TurnItemKind::UserMessage)
    {
        if let Some(ids) = item.payload["attachment_ids"].as_array() {
            for attachment_id in ids
                .iter()
                .filter_map(|value| value.as_str()?.parse::<Uuid>().ok())
            {
                if known.insert(attachment_id)
                    && let Ok(attachment) = store.get_attachment(attachment_id).await
                {
                    attachments.push(attachment);
                }
            }
        }
    }
    let run_costs = run_costs_map(runs.iter());
    Ok(Json(json!({
        "items": items, "runs": runs, "run_costs": run_costs, "has_more": has_more,
        "total_items": total_items, "attachments": attachments,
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
) -> ApiResult<Json<Vec<t3_store::QueuedRunSummary>>> {
    let _ = state.store.get_thread(id).await?;
    Ok(Json(state.store.list_queued_runs(id).await?))
}

async fn queue_action(
    State(state): State<ServerState>,
    Path((id, run_id)): Path<(Uuid, Uuid)>,
    Json(input): Json<QueueAction>,
) -> ApiResult<Json<Vec<t3_store::QueuedRunSummary>>> {
    Ok(Json(
        state
            .coordinator
            .mutate_queue(id, run_id, input.action)
            .await?,
    ))
}

#[derive(Deserialize)]
struct QueueAction {
    action: t3_core::QueuedRunAction,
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

async fn rollback_preview(
    State(state): State<ServerState>,
    Path((id, run_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Vec<t3_git::RestorePreviewEntry>>> {
    Ok(Json(state.coordinator.rollback_preview(id, run_id).await?))
}

#[derive(Default, Deserialize)]
struct RollbackInput {
    #[serde(default)]
    paths: Vec<String>,
}

async fn rollback_run(
    State(state): State<ServerState>,
    Path((id, run_id)): Path<(Uuid, Uuid)>,
    input: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let input: Option<RollbackInput> = if input.is_empty() {
        None
    } else {
        Some(
            serde_json::from_slice(&input)
                .map_err(|error| CoreError::InvalidArgument(error.to_string()))?,
        )
    };
    state
        .coordinator
        .rollback_run_paths(id, run_id, &input.unwrap_or_default().paths)
        .await?;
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
