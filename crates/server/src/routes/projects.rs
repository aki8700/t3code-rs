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
    Option::<ModelSelectionInput>::deserialize(deserializer)
        .map(|value| Some(value.map(Into::into)))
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
    Ok(Json(
        crate::workspace_meta::scan_workspace_with_home(
            &project.workspace_root,
            state.usage_home.as_deref(),
        )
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use http::{Method, Request};
    use t3_core::{ProviderId, ServerConfig};
    use tower::ServiceExt;

    #[test]
    fn patch_project_distinguishes_omitted_null_and_some_default_model() {
        let omitted: PatchProject = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.default_model, None);

        let cleared: PatchProject = serde_json::from_str(r#"{"default_model":null}"#).unwrap();
        assert_eq!(cleared.default_model, Some(None));

        let updated: PatchProject =
            serde_json::from_str(r#"{"default_model":{"provider":"mock","model":"mock"}}"#)
                .unwrap();
        assert_eq!(
            updated.default_model,
            Some(Some(ModelSelection {
                provider: ProviderId::Mock,
                model: "mock".into(),
                effort: None,
                agent: None,
            }))
        );
    }

    #[tokio::test]
    async fn patch_project_null_default_model_clears_stored_selection() {
        let dir = std::env::temp_dir().join(format!("t3-project-patch-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = ServerConfig {
            data_dir: dir.clone(),
            ..Default::default()
        };
        let state = ServerState::new(cfg, "http://127.0.0.1:0".into()).unwrap();
        let project = state
            .store
            .create_project("demo".into(), dir.clone())
            .await
            .unwrap();
        let app = crate::router(state);

        let set_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri(format!("/api/projects/{}", project.id))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"default_model":{"provider":"mock","model":"mock"}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(set_res.status(), StatusCode::OK);
        let set_body = to_bytes(set_res.into_body(), usize::MAX).await.unwrap();
        let set_proj: Project = serde_json::from_slice(&set_body).unwrap();
        assert!(set_proj.default_model.is_some());

        let clear_res = app
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri(format!("/api/projects/{}", project.id))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"default_model":null}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(clear_res.status(), StatusCode::OK);
        let clear_body = to_bytes(clear_res.into_body(), usize::MAX).await.unwrap();
        let clear_proj: Project = serde_json::from_slice(&clear_body).unwrap();
        assert_eq!(clear_proj.default_model, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
