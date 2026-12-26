mod command;
mod lifecycle;
mod run;
mod stream;

#[cfg(test)]
mod tests;

#[cfg(unix)]
pub(crate) mod startup;

pub(crate) use command::version;
pub(crate) use lifecycle::{interrupt, send_control_response, send_steer};
pub(crate) use run::{TurnProcessConfig, run_turn_with_profile};
pub(crate) use stream::command;

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};
use t3_core::{protocol::StreamEvent, types::TurnItemKind};
#[cfg(not(unix))]
use tokio::sync::oneshot;
#[cfg(unix)]
use tokio::sync::watch;
use tokio::sync::{Notify, mpsc};
use uuid::Uuid;

const STDERR_LIMIT: usize = 16 * 1024;
const STDOUT_LINE_LIMIT: usize = 4 * 1024 * 1024;
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_IDLE_STDOUT_TIMEOUT: Duration = Duration::from_secs(900);
/// How long stdin stays open without output once the last background task has ended.
const BACKGROUND_GRACE: Duration = Duration::from_secs(10);
/// How long stdin stays open after the last answer. The CLI limits its own background
/// tasks only after EOF.
const FOLLOWUP_LIMIT: Duration = Duration::from_secs(600);
const MIN_IDLE_TIMEOUT_SECS: u64 = 60;
const MAX_IDLE_TIMEOUT_SECS: u64 = 3600;
const IDLE_TIMEOUT_ENV: &str = "T3_IDLE_TIMEOUT_SECS";
const DEFAULT_STARTUP_TIMEOUT_SECS: u64 = 60;
const MIN_STARTUP_TIMEOUT_SECS: u64 = 15;
const STARTUP_TIMEOUT_ENV: &str = "T3_STARTUP_TIMEOUT_SECS";
const TOOL_FAILURE_LOOP_NOTICE: &str = "[automatic notice] This tool call has failed with the same result twice. Stop retrying it and change the command, inputs, or approach. One more identical failure will stop the run.";

fn startup_timeout(idle_timeout: Duration) -> Duration {
    let secs = std::env::var(STARTUP_TIMEOUT_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_STARTUP_TIMEOUT_SECS)
        .max(MIN_STARTUP_TIMEOUT_SECS);
    Duration::from_secs(secs).min(idle_timeout)
}

fn warn_agent(
    steer: Option<&mpsc::UnboundedSender<StdinMsg>>,
    tx: &mpsc::UnboundedSender<StreamEvent>,
    notice: &str,
) {
    let steered = steer.is_some_and(|steer| steer.send(StdinMsg::Steer(notice.to_owned())).is_ok());
    if !steered {
        let _ = tx.send(StreamEvent::Item {
            kind: TurnItemKind::SystemNotice,
            summary: Some(notice.to_owned()),
            payload: json!({ "message": notice }),
        });
    }
}

fn warn_agent_of_tool_failure(
    steer: Option<&mpsc::UnboundedSender<StdinMsg>>,
    tx: &mpsc::UnboundedSender<StreamEvent>,
) {
    warn_agent(steer, tx, TOOL_FAILURE_LOOP_NOTICE);
}

/// Messages written to a streaming provider's stdin while the turn is open.
enum StdinMsg {
    /// A mid-turn user message, wrapped as a stream-json `user` event.
    Steer(String),
    /// A complete JSON object written as-is (one line, newline added on write).
    RawLine(String),
}

/// A provider permission request that is waiting for the user's answer.
pub(crate) struct ControlRequest {
    /// The CLI's own `request_id`, echoed back in `control_response`.
    provider_request_id: String,
    /// Original tool input, used as `updatedInput` when the user approves unchanged.
    input: Value,
}

pub(crate) struct ActiveProcess {
    #[cfg(unix)]
    pid: u32,
    #[cfg(unix)]
    released: watch::Receiver<bool>,
    stdin_tx: Option<mpsc::UnboundedSender<StdinMsg>>,
    /// Keyed by the `PendingRequest::id` shown to the user.
    control_requests: ControlRequests,
    interrupted: Arc<AtomicBool>,
    /// Tells the stdout reader that a follow-up was accepted.
    steered: Arc<Notify>,
    #[cfg(not(unix))]
    stop: oneshot::Sender<()>,
}

pub(crate) type ActiveRunMap = Arc<Mutex<HashMap<Uuid, ActiveProcess>>>;
type ControlRequests = Arc<Mutex<HashMap<Uuid, ControlRequest>>>;

pub enum Input {
    StreamJson(Value),
    Text(String),
    None,
}
