use std::{process::Stdio, time::Duration};

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{process::Command, time::timeout};

use crate::ServerState;

#[derive(Deserialize, Serialize)]
struct Snapshot {
    url: String,
    cards: Vec<Card>,
}

#[derive(Deserialize, Serialize)]
struct Card {
    id: String,
    state: CardState,
    owner: String,
    title: String,
    url: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum CardState {
    Todo,
    Active,
    Review,
    Done,
}

pub(super) fn router() -> Router<ServerState> {
    Router::new().route("/api/task-board", get(snapshot))
}

async fn snapshot(State(state): State<ServerState>) -> Response {
    let Some(helper) = &state.config.task_board_helper else {
        return (StatusCode::OK, Json(json!({"configured": false}))).into_response();
    };
    if !helper.is_absolute() {
        return unavailable("タスクボードのヘルパーは絶対パスで指定してください。");
    }

    let mut command = Command::new(helper);
    command
        .args(["list", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    match timeout(Duration::from_secs(15), command.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            match serde_json::from_slice::<Snapshot>(&output.stdout) {
                Ok(data) => Json(data).into_response(),
                Err(_) => unavailable("タスクボードの応答形式を読み取れませんでした。"),
            }
        }
        _ => unavailable("タスクボードを取得できませんでした。時間をおいて更新してください。"),
    }
}

fn unavailable(message: &str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": message})),
    )
        .into_response()
}
