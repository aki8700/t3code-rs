use super::{
    BACKGROUND_GRACE, ControlRequest, ControlRequests, FOLLOWUP_LIMIT, Input, STDERR_LIMIT,
    STDOUT_LINE_LIMIT, StdinMsg, command::prepare, startup_timeout, warn_agent,
    warn_agent_of_tool_failure,
};
use crate::{
    parsers::Parser,
    watchdog::{
        BudgetAction, RepetitionWatchdog, ToolFailureAction, ToolFailureWatchdog, ToolLoopWatchdog,
        TurnBudgetWatchdog,
    },
};
use futures_util::FutureExt;
use serde_json::json;
use std::{
    borrow::Cow,
    io,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use t3_core::{
    protocol::StreamEvent,
    traits::CoreError,
    types::{HarnessKind, ProviderId, TurnItemKind},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::{Notify, mpsc, oneshot},
    time::Instant,
};

#[cfg(unix)]
pub(super) fn process_start_time(pid: u32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| normalize_process_start_time(&String::from_utf8_lossy(&output.stdout)))
        .filter(|start| !start.is_empty())
}

pub(super) fn normalize_process_start_time(start: &str) -> String {
    start.split_whitespace().collect::<Vec<_>>().join(" ")
}
pub(super) fn process_error(error: io::Error) -> CoreError {
    CoreError::Provider(format!("CLI process: {error}"))
}

pub(super) fn exit_message(
    status: std::process::ExitStatus,
    stderr: &str,
    detail: Option<&str>,
) -> String {
    let mut message = format!("provider exited with {status}");
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        message.push_str(": ");
        message.push_str(detail);
    }
    if !stderr.is_empty() && detail != Some(stderr) {
        message.push_str(if detail.is_some() { "\nstderr: " } else { ": " });
        message.push_str(stderr);
    }
    message
}

pub(super) fn redact_stderr(text: &str, secret: Option<&str>) -> String {
    let Some(secret) = secret.filter(|secret| !secret.is_empty()) else {
        return text.to_owned();
    };
    let encoded = json!(secret).to_string();
    text.replace(&encoded[1..encoded.len() - 1], "[redacted]")
        .replace(secret, "[redacted]")
}

fn redact_value(value: &mut serde_json::Value, secret: &str) {
    match value {
        serde_json::Value::String(text) if text.contains(secret) => {
            *text = text.replace(secret, "[redacted]");
        }
        serde_json::Value::Array(values) => {
            for value in values {
                redact_value(value, secret);
            }
        }
        serde_json::Value::Object(map) => {
            if map.keys().any(|key| key.contains(secret)) {
                *map = std::mem::take(map)
                    .into_iter()
                    .map(|(key, value)| (key.replace(secret, "[redacted]"), value))
                    .collect();
            }
            for value in map.values_mut() {
                redact_value(value, secret);
            }
        }
        _ => {}
    }
}

pub(super) enum ReadOutcome {
    Terminal(Option<StreamEvent>),
    /// t3d stopped a process that had already sent `Completed`.
    StoppedAfterCompleted(StreamEvent),
    Stopped(Cow<'static, str>),
}

pub(super) struct StreamReadContext<'a> {
    pub(super) provider: ProviderId,
    pub(super) secret: Option<&'a str>,
    pub(super) tx: &'a mpsc::UnboundedSender<StreamEvent>,
    pub(super) steer: Option<&'a mpsc::UnboundedSender<StdinMsg>>,
    pub(super) control_requests: &'a ControlRequests,
    pub(super) close_stdin: oneshot::Sender<()>,
    pub(super) stop_process: oneshot::Sender<()>,
    pub(super) idle_timeout: Duration,
    pub(super) tool_profile: t3_core::McpToolProfile,
    pub(super) harness_kind: HarnessKind,
    /// Set when follow-ups may arrive after an answer. Notified for each accepted one.
    pub(super) followups: Option<&'a Notify>,
}

fn apply_budget_action(
    action: BudgetAction,
    harness_kind: HarnessKind,
    steer: Option<&mpsc::UnboundedSender<StdinMsg>>,
    tx: &mpsc::UnboundedSender<StreamEvent>,
) -> Option<String> {
    match action {
        BudgetAction::Stop(msg) => return Some(msg),
        BudgetAction::Warn(msg) if harness_kind != HarnessKind::Freehand => {
            warn_agent(steer, tx, &msg);
        }
        BudgetAction::FinalWarn(msg) => {
            if let Some(steer) = steer {
                let _ = steer.send(StdinMsg::Steer(msg));
            }
        }
        _ => {}
    }
    None
}

pub(super) async fn read_events(
    stdout: impl AsyncRead + Unpin,
    ctx: StreamReadContext<'_>,
) -> io::Result<ReadOutcome> {
    let StreamReadContext {
        provider,
        secret,
        tx,
        steer,
        control_requests,
        close_stdin,
        mut stop_process,
        idle_timeout,
        tool_profile,
        harness_kind,
        followups,
    } = ctx;
    let mut lines = BufReader::new(stdout);
    let mut line = Vec::new();
    let mut parser = Parser::new(provider);
    let mut terminal = None;
    let mut close_stdin = Some(close_stdin);
    let new_watchdogs = || {
        (
            RepetitionWatchdog::default(),
            RepetitionWatchdog::default(),
            ToolLoopWatchdog::default(),
            ToolFailureWatchdog::default(),
            TurnBudgetWatchdog::for_profile(tool_profile),
        )
    };
    let (mut assistant, mut reasoning, mut tool_loop, mut failed_tools, mut budget) =
        new_watchdogs();
    let mut background_tasks = false;
    // Set between answers of a run that accepts follow-ups, `None` while one is in progress.
    let mut answered_at: Option<Instant> = None;
    let startup_limit = startup_timeout(idle_timeout);
    let mut saw_first_event = false;
    let mut idle_started = None;
    loop {
        let wait = if !saw_first_event {
            startup_limit.min(idle_timeout)
        } else {
            idle_timeout
        };
        // A CLI waiting for the user's approval is silent by design, so an unanswered
        // request (or one answered during this wait) re-arms the idle limit and pauses
        // the active wall-clock budget.
        let awaiting_approval = !control_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        budget.set_awaiting_approval(awaiting_approval);
        let watch_wall =
            !awaiting_approval && !matches!(terminal, Some(StreamEvent::Completed { .. }));
        if watch_wall
            && let Some(msg) =
                apply_budget_action(budget.check_wall_clock(), harness_kind, steer, tx)
        {
            let _ = stop_process.send(());
            return Ok(ReadOutcome::Stopped(msg.into()));
        }
        let quiet_since = *idle_started.get_or_insert_with(Instant::now);
        let elapsed = quiet_since.elapsed();
        let close_at = answered_at
            .filter(|_| close_stdin.is_some() && !awaiting_approval)
            .map(|answered| {
                let limit = answered + FOLLOWUP_LIMIT;
                if background_tasks {
                    limit
                } else {
                    limit.min(quiet_since + BACKGROUND_GRACE)
                }
            });
        let read = tokio::select! {
            biased;
            _ = async {
                match followups {
                    Some(steered) => steered.notified().await,
                    None => std::future::pending().await,
                }
            } => {
                // Until it is answered, the run must not count as completed.
                if answered_at.take().is_some() {
                    terminal = None;
                    idle_started = None;
                    (assistant, reasoning, tool_loop, failed_tools, budget) = new_watchdogs();
                }
                continue;
            }
            result = tokio::time::timeout(wait.saturating_sub(elapsed), lines.fill_buf()) => result,
            _ = tokio::time::sleep(budget.next_wall_check_in()), if watch_wall => continue,
            _ = tokio::time::sleep_until(close_at.unwrap_or(quiet_since)), if close_at.is_some() => {
                if let Some(close) = close_stdin.take() {
                    let _ = close.send(());
                }
                continue;
            }
        };
        idle_started = None;
        let chunk = match read {
            Ok(result) => {
                budget.set_awaiting_approval(
                    !control_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_empty(),
                );
                result?
            }
            Err(_)
                if awaiting_approval
                    || !control_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_empty() =>
            {
                budget.set_awaiting_approval(
                    !control_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_empty(),
                );
                continue;
            }
            Err(_) => {
                let stopped = stop_process.send(()).is_ok();
                if let Some(event) = terminal {
                    return Ok(after_stop(stopped, event));
                }
                if !saw_first_event {
                    return Ok(ReadOutcome::Stopped(
                        format!(
                            "provider produced no startup output within {}s",
                            wait.as_secs()
                        )
                        .into(),
                    ));
                }
                return Ok(ReadOutcome::Stopped(
                    "provider produced no stdout output before the idle timeout".into(),
                ));
            }
        };
        if chunk.is_empty() {
            if line.is_empty() {
                break;
            }
        } else {
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let len = newline.unwrap_or(chunk.len());
            if len > STDOUT_LINE_LIMIT - line.len() {
                let _ = stop_process.send(());
                return Ok(ReadOutcome::Stopped(
                    "provider stdout line exceeds the 4 MiB limit".into(),
                ));
            }
            line.extend_from_slice(&chunk[..len]);
            lines.consume(len + usize::from(newline.is_some()));
            if newline.is_none() {
                continue;
            }
        }
        if let Ok(mut value) = serde_json::from_slice(&line) {
            saw_first_event = true;
            if let Some(secret) = secret.filter(|secret| !secret.is_empty()) {
                redact_value(&mut value, secret);
            }
            if value["type"] == "control_cancel_request"
                && let Some(provider_request_id) = value["request_id"].as_str()
            {
                let mut requests = control_requests.lock().unwrap_or_else(|e| e.into_inner());
                requests.retain(|&request_id, request| {
                    let cancelled = request.provider_request_id == provider_request_id;
                    if cancelled {
                        let _ = tx.send(StreamEvent::PendingResolved { request_id });
                    }
                    !cancelled
                });
                budget.set_awaiting_approval(!requests.is_empty());
            }
            if followups.is_some() {
                if value["subtype"] == "background_tasks_changed" {
                    background_tasks = value["tasks"].as_array().is_some_and(|t| !t.is_empty());
                }
                // Background subagents also emit messages. Those name their parent tool call.
                if matches!(value["type"].as_str(), Some("assistant" | "stream_event"))
                    && value["parent_tool_use_id"].is_null()
                    && answered_at.take().is_some()
                {
                    terminal = None;
                    (assistant, reasoning, tool_loop, failed_tools, budget) = new_watchdogs();
                }
            }
            for event in parser.parse(&value) {
                saw_first_event = true;
                if let StreamEvent::PendingApproval { request } = &event
                    && let Some(provider_request_id) =
                        request.payload["_provider_request_id"].as_str()
                {
                    let mut requests = control_requests.lock().unwrap_or_else(|e| e.into_inner());
                    requests.insert(
                        request.id,
                        ControlRequest {
                            provider_request_id: provider_request_id.to_owned(),
                            input: request.payload["input"].clone(),
                        },
                    );
                    budget.set_awaiting_approval(!requests.is_empty());
                }
                if !matches!(terminal, Some(StreamEvent::Completed { .. })) {
                    let failure_action = match &event {
                        StreamEvent::Item {
                            kind,
                            summary,
                            payload,
                        } => failed_tools.push(*kind, summary.as_deref(), payload),
                        _ => ToolFailureAction::None,
                    };
                    match failure_action {
                        ToolFailureAction::Warn => {
                            if harness_kind != HarnessKind::Freehand {
                                warn_agent_of_tool_failure(steer, tx);
                            }
                        }
                        ToolFailureAction::Stop => {
                            let _ = stop_process.send(());
                            return Ok(ReadOutcome::Stopped(
                                "tool_failure_loop: same tool call failed four times; inspect the error and change the command, inputs, or approach before retrying".into(),
                            ));
                        }
                        ToolFailureAction::None => {}
                    }
                    let budget_action = match &event {
                        StreamEvent::Item {
                            kind: TurnItemKind::ToolCall | TurnItemKind::CommandExecution,
                            ..
                        } => budget.on_tool_call(),
                        StreamEvent::Usage {
                            input_tokens,
                            output_tokens,
                            cache_read_tokens,
                            ..
                        } => budget.on_usage(
                            input_tokens.unwrap_or(0),
                            output_tokens.unwrap_or(0),
                            cache_read_tokens.unwrap_or(0),
                        ),
                        _ => BudgetAction::None,
                    };
                    let budget_action = match budget_action {
                        BudgetAction::None => budget.check_wall_clock(),
                        other => other,
                    };
                    if let Some(msg) = apply_budget_action(budget_action, harness_kind, steer, tx) {
                        let _ = stop_process.send(());
                        return Ok(ReadOutcome::Stopped(msg.into()));
                    }
                    let stop_reason = match &event {
                        StreamEvent::AssistantDelta { text } if assistant.push(text) => Some(
                            "repetition loop detected — terminated runaway provider process to save tokens/battery",
                        ),
                        StreamEvent::ReasoningDelta { text } if reasoning.push(text) => Some(
                            "repetition loop detected — terminated runaway provider process to save tokens/battery",
                        ),
                        StreamEvent::Item {
                            kind,
                            summary,
                            payload,
                        } if tool_loop.push(*kind, summary.as_deref(), payload) => Some(
                            "tool call repetition loop detected — terminated runaway provider process to save tokens/battery",
                        ),
                        _ => None,
                    };
                    if let Some(reason) = stop_reason {
                        let _ = stop_process.send(());
                        return Ok(ReadOutcome::Stopped(reason.into()));
                    }
                }
                match event {
                    StreamEvent::Completed { final_text }
                        if followups.is_some()
                            && !matches!(terminal, Some(StreamEvent::RateLimited { .. })) =>
                    {
                        let _ = tx.send(StreamEvent::AnswerCompleted { final_text });
                        terminal = Some(StreamEvent::Completed { final_text: None });
                        answered_at = Some(Instant::now());
                        if !background_tasks && let Some(close) = close_stdin.take() {
                            let _ = close.send(());
                        }
                    }
                    StreamEvent::Completed { .. }
                    | StreamEvent::Failed { .. }
                    | StreamEvent::RateLimited { .. } => {
                        // Keep rate-limit metadata if the provider also emits a generic failure.
                        if !matches!(terminal, Some(StreamEvent::RateLimited { .. })) {
                            terminal = Some(event);
                            answered_at = None;
                        }
                        if let Some(close) = close_stdin.take() {
                            let _ = close.send(());
                        }
                    }
                    _ => {
                        let _ = tx.send(event);
                    }
                }
            }
        }
        line.clear();
    }
    // Some streaming CLIs wait for stdin EOF before exiting. The process waiter
    // drops the stop receiver on exit, even when stdout closes first.
    drop(close_stdin);
    if tokio::time::timeout(idle_timeout, stop_process.closed())
        .await
        .is_err()
        && stop_process.send(()).is_ok()
    {
        return Ok(match terminal {
            Some(event) => after_stop(true, event),
            None => ReadOutcome::Stopped(
                "provider stdout closed but the process did not exit before the idle timeout"
                    .into(),
            ),
        });
    }
    // A follow-up accepted while the process was exiting got no answer.
    if answered_at.is_some()
        && followups.is_some_and(|steered| steered.notified().now_or_never().is_some())
    {
        terminal = None;
    }
    Ok(ReadOutcome::Terminal(terminal.or_else(|| parser.finish())))
}

/// Outcome when the provider already emitted a terminal event and t3d may have
/// had to stop the process afterwards.
fn after_stop(stopped: bool, terminal: StreamEvent) -> ReadOutcome {
    match terminal {
        StreamEvent::Completed { .. } if stopped => ReadOutcome::StoppedAfterCompleted(terminal),
        terminal => ReadOutcome::Terminal(Some(terminal)),
    }
}

pub(super) async fn read_tail(mut input: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut tail = Vec::new();
    let mut buf = [0; 4096];
    loop {
        let size = input.read(&mut buf).await?;
        if size == 0 {
            return Ok(tail);
        }
        let excess = (tail.len() + size).saturating_sub(STDERR_LIMIT);
        tail.drain(..excess);
        tail.extend_from_slice(&buf[..size]);
    }
}

pub(crate) fn detect_fatal_stderr_limit(provider: ProviderId, line: &str) -> Option<&'static str> {
    if provider == ProviderId::OpenCode
        && line
            .to_ascii_lowercase()
            .contains("free usage limit reached")
    {
        Some("Free usage limit reached")
    } else {
        None
    }
}

pub(super) async fn read_tail_watching_limit(
    mut input: impl AsyncRead + Unpin,
    provider: ProviderId,
    fatal_limit: Arc<Mutex<Option<String>>>,
    stop_notify: Arc<tokio::sync::Notify>,
) -> io::Result<Vec<u8>> {
    let mut tail = Vec::new();
    let mut line_buf = Vec::new();
    let mut buf = [0; 4096];
    loop {
        let size = input.read(&mut buf).await?;
        if size == 0 {
            if !line_buf.is_empty() {
                check_stderr_limit_line(&line_buf, provider.clone(), &fatal_limit, &stop_notify);
            }
            return Ok(tail);
        }
        let chunk = &buf[..size];
        let excess = (tail.len() + size).saturating_sub(STDERR_LIMIT);
        tail.drain(..excess);
        tail.extend_from_slice(chunk);

        for &byte in chunk {
            if byte == b'\n' {
                check_stderr_limit_line(&line_buf, provider.clone(), &fatal_limit, &stop_notify);
                line_buf.clear();
            } else if line_buf.len() < 4096 {
                line_buf.push(byte);
            }
        }
    }
}

fn check_stderr_limit_line(
    raw: &[u8],
    provider: ProviderId,
    fatal_limit: &Mutex<Option<String>>,
    stop_notify: &tokio::sync::Notify,
) {
    let line = String::from_utf8_lossy(raw);
    if let Some(reason) = detect_fatal_stderr_limit(provider, &line) {
        let mut guard = fatal_limit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_none() {
            *guard = Some(format!("{reason}: {}", line.trim()));
        }
        stop_notify.notify_waiters();
    }
}

fn user_line(content: impl serde::Serialize) -> String {
    let mut line =
        json!({"type": "user", "message": {"role": "user", "content": content}}).to_string();
    line.push('\n');
    line
}

pub(super) async fn write_input(
    stdin: Option<ChildStdin>,
    input: Input,
    mut steer: mpsc::UnboundedReceiver<StdinMsg>,
    mut close: oneshot::Receiver<()>,
) -> io::Result<()> {
    let Some(mut stdin) = stdin else {
        return Ok(());
    };
    let result = match input {
        Input::StreamJson(content) => {
            async {
                stdin.write_all(user_line(content).as_bytes()).await?;
                let mut open = true;
                loop {
                    let msg = tokio::select! {
                        biased;
                        // Refuse new messages, then write the ones already accepted.
                        _ = &mut close, if open => {
                            open = false;
                            steer.close();
                            continue;
                        }
                        msg = steer.recv() => msg,
                    };
                    let line = match msg {
                        Some(StdinMsg::Steer(text)) => user_line(&text),
                        Some(StdinMsg::RawLine(mut line)) => {
                            line.push('\n');
                            line
                        }
                        None => break,
                    };
                    stdin.write_all(line.as_bytes()).await?;
                }
                stdin.shutdown().await
            }
            .await
        }
        Input::Text(prompt) => tokio::select! {
            result = async {
                stdin.write_all(prompt.as_bytes()).await?;
                stdin.shutdown().await
            } => result,
            _ = close => Ok(()),
        },
        Input::None => Ok(()),
    };
    match result {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

pub(crate) fn command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    prepare(&mut cmd);
    cmd
}
