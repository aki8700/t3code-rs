use super::ApiResult;
use crate::{ServerState, storage_io, threads::validate_title};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch},
};
use serde::Deserialize;
use std::path::PathBuf;
use t3_core::{CoreError, ModelSelection, ModelSelectionInput, Project, Store};
use uuid::Uuid;

pub(super) fn router() -> Router<ServerState> {
    Router::new()
        .route("/api/projects", get(projects).post(create_project))
        .route(
            "/api/projects/{id}",
            patch(patch_project).delete(delete_project),
        )
        .route(
            "/api/projects/{id}/workspace-meta",
            get(project_workspace_meta),
        )
}

async fn projects(State(state): State<ServerState>) -> ApiResult<Json<Vec<Project>>> {
    Ok(Json(state.store.list_projects().await?))
}

#[derive(Deserialize)]
struct CreateProject {
    title: String,
    workspace_root: PathBuf,
}

async fn create_project(
    State(state): State<ServerState>,
    Json(input): Json<CreateProject>,
) -> ApiResult<(StatusCode, Json<Project>)> {
    validate_title(&input.title)?;
    let workspace = tokio::fs::canonicalize(&input.workspace_root)
        .await
        .map_err(|_| {
            CoreError::InvalidArgument("workspace_root must be an existing directory".into())
        })?;
    if !tokio::fs::metadata(&workspace)
        .await
        .map_err(storage_io)?
        .is_dir()
    {
        return Err(CoreError::InvalidArgument("workspace_root must be a directory".into()).into());
    }
    Ok((
        StatusCode::CREATED,
        Json(state.store.create_project(input.title, workspace).await?),
    ))
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

fn deserialize_double_model_selection_input<'de, D>(
    deserializer: D,
) -> Result<Option<Option<ModelSelection>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<Option<ModelSelectionInput>>::deserialize(deserializer)
        .map(|value| value.map(|selection| selection.map(Into::into)))
}

#[derive(Deserialize)]
struct PatchProject {
    title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_model_selection_input")]
    default_model: Option<Option<ModelSelection>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    instructions: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    verify_command: Option<Option<String>>,
}

async fn patch_project(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
    Json(input): Json<PatchProject>,
) -> ApiResult<Json<Project>> {
    if let Some(title) = &input.title {
        validate_title(title)?;
    }
    Ok(Json(
        state
            .store
            .update_project(
                id,
                input.title,
                input.default_model,
                input.instructions,
                input.verify_command,
            )
            .await?,
    ))
}

async fn project_workspace_meta(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<crate::workspace_meta::WorkspaceMeta>> {
    let project = state.store.get_project(id).await?;
    let root = project.workspace_root;
    let home = state.usage_home.clone();
    let key = root.clone();
    Ok(Json(
        state
            .workspace_meta_cache
            .get(key, super::WORKSPACE_META_TTL, false, move || {
                let root = root.clone();
                let home = home.clone();
                async move {
                    crate::workspace_meta::scan_workspace_with_home(&root, home.as_deref()).await
                }
            })
            .await,
    ))
}

async fn delete_project(
    State(state): State<ServerState>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    state.coordinator.delete_project(id).await?;
    Ok(StatusCode::NO_CONTENT)
}
