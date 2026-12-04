mod attachments;
mod error;
mod exec;
mod mcp;
mod projects;
mod routines;
mod swarm;
mod system;
mod task_board;
mod threads;
mod typst;
mod worktrees;

pub(crate) use error::{ApiError, ApiResult, PageQuery, clamp_page_limit};
pub(crate) use task_board::TaskBoardSnapshotCache;

use crate::{ServerState, assets, auth::authenticate};
use axum::{
    Router,
    http::{HeaderValue, header},
    middleware,
    routing::get,
};
use tower_http::set_header::SetResponseHeaderLayer;

pub fn router(state: ServerState) -> Router {
    let api = Router::new()
        .merge(system::router())
        .merge(task_board::router())
        .merge(projects::router())
        .merge(routines::router())
        .merge(threads::router())
        .merge(swarm::router())
        .merge(typst::router())
        .merge(worktrees::router())
        .merge(exec::router())
        .merge(attachments::router());
    Router::new()
        .merge(authenticated(api, state.clone()))
        .merge(mcp_router(state))
        .route("/healthz", get(system::health))
        .route("/", get(assets::index))
        .route("/board", get(assets::task_board))
        .route("/js/{name}", get(assets::js_module))
        .route("/css/{name}", get(assets::stylesheet))
        .route("/{asset}", get(assets::named))
        .layer(middleware::from_fn(assets::security_headers))
}

pub(crate) fn mcp_router(state: ServerState) -> Router {
    authenticated(mcp::router(), state)
}

fn authenticated(router: Router<ServerState>, state: ServerState) -> Router {
    router
        .route_layer(middleware::from_fn_with_state(
            state.auth.clone(),
            authenticate,
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .with_state(state)
}
