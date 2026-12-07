use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use t3_core::normalize_failure_output;
use t3_core::types::{McpToolProfile, TurnItemKind};
use tokio::time::Instant;

const WINDOW_BYTES: usize = 8 * 1024;
const MIN_PERIOD: usize = 48;
const MIN_LINE_CHARS: usize = 32;
const LINE_REPEATS: usize = 8;
const MAX_PERIOD: usize = 512;
const BLOCK_REPEATS: usize = 6;
const TOOL_LOOP_REPEATS: usize = 8;
// Four complete alternating A->B pairs (8 calls total) without any FileChange.
const TOOL_ALTERNATING_LOOP_REPEATS: usize = 8;
// Allow one identical retry for recovery, then warn and stop before repeated failures
// consume several minutes. The full call and normalized error must still match.
const FAILED_TOOL_WARN_REPEATS: usize = 2;
const FAILED_TOOL_STOP_REPEATS: usize = 4;
const DEFAULT_SOFT_TOOL_BUDGET: usize = 200;
const DEFAULT_HARD_TOOL_BUDGET: usize = 400;
const DEFAULT_SOFT_TOKEN_BUDGET: u64 = 20_000_000;
const DEFAULT_HARD_TOKEN_BUDGET: u64 = 40_000_000;
const DEFAULT_SOFT_WALL_SECS: u64 = 1_800;
const DEFAULT_HARD_WALL_SECS: u64 = 3_600;
const WORKER_SOFT_TOOL_BUDGET: usize = 15;
const WORKER_HARD_TOOL_BUDGET: usize = 30;
const WORKER_SOFT_TOKEN_BUDGET: u64 = 500_000;
const WORKER_HARD_TOKEN_BUDGET: u64 = 1_000_000;
const WORKER_SOFT_WALL_SECS: u64 = 600;
const WORKER_HARD_WALL_SECS: u64 = 1_200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BudgetAction {
    None,
    Warn(String),
    FinalWarn(String),
    Stop(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WarningStage {
    Pending,
    Early,
    Final,
}

/// Returns the effective tool-call and active wall-clock hard limits for a Worker turn.
pub fn worker_turn_limits(lookup: impl Fn(&str) -> Option<String>) -> (usize, Duration) {
    let watchdog = TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Worker, lookup);
    (watchdog.hard_tool_calls, watchdog.hard_wall)
}

/// Per-turn tool, uncached-token, and active wall-clock budget guard.
///
/// Token limits are evaluated post-hoc after provider `usage` events arrive; they are not
/// a spend cap. A single large response can overshoot before stopping, and providers that
/// do not emit `usage` events rely on the tool-call and wall-clock limits plus loop/failure
/// watchdogs. Wall-clock tracking excludes time spent waiting on user approvals.
/// Soft limits warn once per resource. Tool and wall budgets can warn again near their
/// hard limits. A hard stop preserves worktree changes for a later turn.
#[derive(Debug, Clone)]
pub(crate) struct TurnBudgetWatchdog {
    tool_calls: usize,
    total_tokens: u64,
    tool_warning: WarningStage,
    wall_warning: WarningStage,
    warned_tokens: bool,
    soft_tool_calls: usize,
    hard_tool_calls: usize,
    soft_tokens: u64,
    hard_tokens: u64,
    soft_wall: Duration,
    hard_wall: Duration,
    started_at: Instant,
    paused_total: Duration,
    approval_wait_started: Option<Instant>,
}

impl Default for TurnBudgetWatchdog {
    fn default() -> Self {
        Self::from_env()
    }
}

impl TurnBudgetWatchdog {
    pub(crate) fn from_env() -> Self {
        Self::for_profile(McpToolProfile::Orchestrator)
    }

    pub(crate) fn for_profile(profile: McpToolProfile) -> Self {
        Self::for_profile_with_lookup(profile, |key| std::env::var(key).ok())
    }

    fn for_profile_with_lookup(
        profile: McpToolProfile,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let (soft_tool_calls, hard_tool_calls, soft_tokens, hard_tokens, soft_wall, hard_wall) =
            match profile {
                McpToolProfile::Base | McpToolProfile::Orchestrator => {
                    let soft_tools =
                        parse_usize(lookup("T3_SOFT_TOOL_BUDGET"), DEFAULT_SOFT_TOOL_BUDGET);
                    let hard_tools =
                        parse_usize(lookup("T3_HARD_TOOL_BUDGET"), DEFAULT_HARD_TOOL_BUDGET)
                            .max(soft_tools);
                    let soft_tok =
                        parse_u64(lookup("T3_SOFT_TOKEN_BUDGET"), DEFAULT_SOFT_TOKEN_BUDGET);
                    let hard_tok =
                        parse_u64(lookup("T3_HARD_TOKEN_BUDGET"), DEFAULT_HARD_TOKEN_BUDGET)
                            .max(soft_tok);
                    let soft_secs = parse_u64(lookup("T3_SOFT_WALL_SECS"), DEFAULT_SOFT_WALL_SECS);
                    let hard_secs = parse_u64(lookup("T3_HARD_WALL_SECS"), DEFAULT_HARD_WALL_SECS)
                        .max(soft_secs);
                    (
                        soft_tools,
                        hard_tools,
                        soft_tok,
                        hard_tok,
                        Duration::from_secs(soft_secs),
                        Duration::from_secs(hard_secs),
                    )
                }
                McpToolProfile::Worker => {
                    let soft_tools = parse_usize(
                        lookup("T3_WORKER_SOFT_TOOL_BUDGET"),
                        WORKER_SOFT_TOOL_BUDGET,
                    );
                    let hard_tools = parse_usize(
                        lookup("T3_WORKER_HARD_TOOL_BUDGET"),
                        WORKER_HARD_TOOL_BUDGET,
                    )
                    .max(soft_tools);
                    let soft_tok = parse_u64(
                        lookup("T3_WORKER_SOFT_TOKEN_BUDGET"),
                        WORKER_SOFT_TOKEN_BUDGET,
                    );
                    let hard_tok = parse_u64(
                        lookup("T3_WORKER_HARD_TOKEN_BUDGET"),
                        WORKER_HARD_TOKEN_BUDGET,
                    )
                    .max(soft_tok);
                    let soft_secs =
                        parse_u64(lookup("T3_WORKER_SOFT_WALL_SECS"), WORKER_SOFT_WALL_SECS);
                    let hard_secs =
                        parse_u64(lookup("T3_WORKER_HARD_WALL_SECS"), WORKER_HARD_WALL_SECS)
                            .max(soft_secs);
                    (
                        soft_tools,
                        hard_tools,
                        soft_tok,
                        hard_tok,
                        Duration::from_secs(soft_secs),
                        Duration::from_secs(hard_secs),
                    )
                }
            };
        Self {
            tool_calls: 0,
            total_tokens: 0,
            tool_warning: WarningStage::Pending,
            wall_warning: WarningStage::Pending,
            warned_tokens: false,
            soft_tool_calls,
            hard_tool_calls,
            soft_tokens,
            hard_tokens,
            soft_wall,
            hard_wall,
            started_at: Instant::now(),
            paused_total: Duration::ZERO,
            approval_wait_started: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_limits(
        soft_tool_calls: usize,
        hard_tool_calls: usize,
        soft_tokens: u64,
        hard_tokens: u64,
    ) -> Self {
        Self {
            tool_calls: 0,
            total_tokens: 0,
            tool_warning: WarningStage::Pending,
            wall_warning: WarningStage::Pending,
            warned_tokens: false,
            soft_tool_calls,
            hard_tool_calls,
            soft_tokens,
            hard_tokens,
            soft_wall: Duration::from_secs(DEFAULT_SOFT_WALL_SECS),
            hard_wall: Duration::from_secs(DEFAULT_HARD_WALL_SECS),
            started_at: Instant::now(),
            paused_total: Duration::ZERO,
            approval_wait_started: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_wall_limits(
        soft_wall: Duration,
        hard_wall: Duration,
        started_at: Instant,
    ) -> Self {
        Self {
            tool_calls: 0,
            total_tokens: 0,
            tool_warning: WarningStage::Pending,
            wall_warning: WarningStage::Pending,
            warned_tokens: false,
            soft_tool_calls: DEFAULT_SOFT_TOOL_BUDGET,
            hard_tool_calls: DEFAULT_HARD_TOOL_BUDGET,
            soft_tokens: DEFAULT_SOFT_TOKEN_BUDGET,
            hard_tokens: DEFAULT_HARD_TOKEN_BUDGET,
            soft_wall,
            hard_wall: hard_wall.max(soft_wall),
            started_at,
            paused_total: Duration::ZERO,
            approval_wait_started: None,
        }
    }

    /// Marks whether the provider is currently paused awaiting a user approval response.
    /// Time spent waiting for user approvals is excluded from the active wall-clock budget.
    pub(crate) fn set_awaiting_approval(&mut self, awaiting: bool) {
        self.set_awaiting_approval_at(awaiting, Instant::now());
    }

    pub(crate) fn set_awaiting_approval_at(&mut self, awaiting: bool, now: Instant) {
        if awaiting {
            if self.approval_wait_started.is_none() {
                self.approval_wait_started = Some(now);
            }
        } else if let Some(start) = self.approval_wait_started.take() {
            self.paused_total = self
                .paused_total
                .saturating_add(now.saturating_duration_since(start));
        }
    }

    pub(crate) fn active_elapsed_at(&self, now: Instant) -> Duration {
        let total = now.saturating_duration_since(self.started_at);
        let in_flight_pause = self
            .approval_wait_started
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        total.saturating_sub(self.paused_total.saturating_add(in_flight_pause))
    }

    pub(crate) fn check_wall_clock(&mut self) -> BudgetAction {
        self.check_wall_clock_at(Instant::now())
    }

    pub(crate) fn check_wall_clock_at(&mut self, now: Instant) -> BudgetAction {
        let elapsed = self.active_elapsed_at(now);
        if elapsed >= self.hard_wall {
            return BudgetAction::Stop(format!(
                "turn budget exceeded: active wall-clock {}s reached hard limit of {}s (approval wait excluded; worktree changes preserved; resume with a narrower brief or raise T3_WORKER_HARD_WALL_SECS)",
                elapsed.as_secs(),
                self.hard_wall.as_secs()
            ));
        }
        if self.wall_warning != WarningStage::Final && elapsed >= self.final_wall_threshold() {
            self.wall_warning = WarningStage::Final;
            return BudgetAction::FinalWarn(format!(
                "[automatic notice] Turn budget final warning: {}s of {}s active wall-clock budget used. Report your current progress and end this turn now.",
                elapsed.as_secs(),
                self.hard_wall.as_secs()
            ));
        }
        if self.wall_warning == WarningStage::Pending && elapsed >= self.soft_wall {
            self.wall_warning = WarningStage::Early;
            return BudgetAction::Warn(format!(
                "[automatic notice] Turn budget warning: {}s of {}s soft wall-clock budget used (hard stop at {}s; approval wait excluded). Report intermediate progress and wrap up or switch strategy before the hard stop.",
                elapsed.as_secs(),
                self.soft_wall.as_secs(),
                self.hard_wall.as_secs()
            ));
        }
        BudgetAction::None
    }

    fn final_wall_threshold(&self) -> Duration {
        let lead = (self.hard_wall / 10).min(Duration::from_secs(60));
        (self.hard_wall - lead).max(self.soft_wall.saturating_add(Duration::from_secs(1)))
    }

    pub(crate) fn next_wall_check_in(&self) -> Duration {
        let threshold = match self.wall_warning {
            WarningStage::Pending => self.soft_wall,
            WarningStage::Early => self.final_wall_threshold().min(self.hard_wall),
            WarningStage::Final => self.hard_wall,
        };
        threshold.saturating_sub(self.active_elapsed_at(Instant::now()))
    }

    pub(crate) fn on_tool_call(&mut self) -> BudgetAction {
        self.tool_calls = self.tool_calls.saturating_add(1);
        if self.tool_calls >= self.hard_tool_calls {
            return BudgetAction::Stop(format!(
                "turn budget exceeded: {} tool calls reached hard limit of {} (worktree changes preserved; resume with a narrower brief or raise T3_WORKER_HARD_TOOL_BUDGET)",
                self.tool_calls, self.hard_tool_calls
            ));
        }
        // Leave one call for the report before the next call can hit the hard limit.
        let final_threshold = self.hard_tool_calls.saturating_sub(2);
        if self.tool_warning == WarningStage::Early && self.tool_calls == final_threshold {
            self.tool_warning = WarningStage::Final;
            return BudgetAction::FinalWarn(format!(
                "[automatic notice] Turn budget final warning: {} tool calls used (hard stop at {}). Use your next call to report current progress, then end this turn.",
                self.tool_calls, self.hard_tool_calls
            ));
        }
        if self.tool_warning == WarningStage::Pending && self.tool_calls >= self.soft_tool_calls {
            self.tool_warning = WarningStage::Early;
            return BudgetAction::Warn(format!(
                "[automatic notice] Turn budget warning: {} of {} soft tool calls used (hard stop at {}). Post an intermediate status update, narrow scope, or change strategy instead of repeating tool calls.",
                self.tool_calls, self.soft_tool_calls, self.hard_tool_calls
            ));
        }
        BudgetAction::None
    }

    /// Evaluates uncached work tokens post-hoc after a provider `usage` event arrives.
    /// This is not a billing/spend cap: a single response can overshoot before stopping,
    /// and providers that omit `usage` events never trip this check.
    pub(crate) fn on_usage(
        &mut self,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
    ) -> BudgetAction {
        // Budget uncached work only. Codex reports `input_tokens` including the cached
        // part, Claude reports them separately; cached reads are cheap and a long
        // agentic turn re-reads its whole context on every call.
        let uncached_input = if input_tokens >= cache_read_tokens {
            input_tokens - cache_read_tokens
        } else {
            input_tokens
        };
        let snapshot_total = uncached_input.saturating_add(output_tokens);
        self.total_tokens = self.total_tokens.max(snapshot_total);
        if self.total_tokens >= self.hard_tokens {
            return BudgetAction::Stop(format!(
                "turn budget exceeded: {} uncached tokens reached hard limit of {} (post-hoc limit, not a spend cap; worktree changes preserved; resume with a narrower brief or raise T3_WORKER_HARD_TOKEN_BUDGET)",
                self.total_tokens, self.hard_tokens
            ));
        }
        if self.total_tokens >= self.soft_tokens && !self.warned_tokens {
            self.warned_tokens = true;
            return BudgetAction::Warn(format!(
                "[automatic notice] Turn budget warning: {} of {} soft token budget used (hard stop at {}; post-hoc limit, not a spend cap). Report intermediate progress and wrap up or switch strategy before the hard stop.",
                self.total_tokens, self.soft_tokens, self.hard_tokens
            ));
        }
        BudgetAction::None
    }
}

fn parse_usize(raw: Option<String>, default: usize) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&value| value > 0)
        .unwrap_or(default)
}

fn parse_u64(raw: Option<String>, default: u64) -> u64 {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|&value| value > 0)
        .unwrap_or(default)
}

#[derive(Default)]
pub(crate) struct ToolLoopWatchdog {
    last: Option<(TurnItemKind, String)>,
    repeats: usize,
    recent: VecDeque<(TurnItemKind, String)>,
}

impl ToolLoopWatchdog {
    pub(crate) fn push(
        &mut self,
        kind: TurnItemKind,
        summary: Option<&str>,
        payload: &Value,
    ) -> bool {
        match kind {
            TurnItemKind::ToolCall | TurnItemKind::CommandExecution => {}
            TurnItemKind::FileChange => {
                self.reset();
                return false;
            }
            _ => return false,
        }

        let Some(signature) = normalized_tool_signature(summary, payload) else {
            self.reset();
            return false;
        };

        let entry = (kind, signature);
        self.recent.push_back(entry.clone());
        if self.recent.len() > TOOL_ALTERNATING_LOOP_REPEATS {
            self.recent.pop_front();
        }

        if self.last.as_ref() == Some(&entry) {
            self.repeats += 1;
            if self.repeats >= TOOL_LOOP_REPEATS {
                return true;
            }
        } else {
            self.last = Some(entry);
            self.repeats = 1;
        }

        self.is_alternating_loop()
    }

    fn is_alternating_loop(&self) -> bool {
        if self.recent.len() < TOOL_ALTERNATING_LOOP_REPEATS {
            return false;
        }
        let first = &self.recent[0];
        let second = &self.recent[1];
        first != second
            && self
                .recent
                .iter()
                .enumerate()
                .all(|(idx, item)| item == if idx.is_multiple_of(2) { first } else { second })
    }

    fn reset(&mut self) {
        self.last = None;
        self.repeats = 0;
        self.recent.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolFailureAction {
    None,
    Warn,
    Stop,
}

#[derive(Default)]
pub(crate) struct ToolFailureWatchdog {
    calls: HashMap<String, (String, String)>,
    failures: HashMap<String, usize>,
}

impl ToolFailureWatchdog {
    pub(crate) fn push(
        &mut self,
        kind: TurnItemKind,
        summary: Option<&str>,
        payload: &Value,
    ) -> ToolFailureAction {
        if kind == TurnItemKind::ToolCall {
            if let (Some(id), Some(tool)) = (item_id(payload), tool_name(summary, payload)) {
                let call_signature =
                    normalized_tool_signature(Some(&tool), payload).unwrap_or_else(|| tool.clone());
                self.calls.insert(id.to_owned(), (tool, call_signature));
            }
            return ToolFailureAction::None;
        }
        if kind != TurnItemKind::ToolResult {
            return ToolFailureAction::None;
        }

        let invocation = item_id(payload).and_then(|id| self.calls.remove(id));
        let Some(tool) = tool_name(None, payload)
            .or_else(|| invocation.as_ref().map(|(tool, _)| tool.clone()))
            .or_else(|| {
                summary
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            })
        else {
            return ToolFailureAction::None;
        };
        if is_read_only_tool(&tool) {
            return ToolFailureAction::None;
        }

        let tool_key = tool.trim().to_ascii_lowercase();
        let prefix = format!("{tool_key}\0");
        let Some(failure) = failure_output(payload) else {
            self.failures
                .retain(|signature, _| !signature.starts_with(&prefix));
            return ToolFailureAction::None;
        };

        let call_signature = invocation
            .map(|(_, signature)| signature)
            .or_else(|| normalized_tool_signature(Some(&tool), payload))
            .unwrap_or_else(|| tool.clone());
        let error = normalize_failure_output(&failure);
        let signature = format!("{prefix}{call_signature}\0{error}");
        let count = self.failures.entry(signature.clone()).or_default();
        *count += 1;
        if *count >= FAILED_TOOL_STOP_REPEATS {
            ToolFailureAction::Stop
        } else if *count == FAILED_TOOL_WARN_REPEATS {
            ToolFailureAction::Warn
        } else {
            ToolFailureAction::None
        }
    }
}

fn item_id(payload: &Value) -> Option<&str> {
    ["tool_use_id", "call_id", "toolCallId", "id"]
        .into_iter()
        .find_map(|field| payload.get(field).and_then(Value::as_str))
}

fn tool_name(summary: Option<&str>, payload: &Value) -> Option<String> {
    summary
        .or_else(|| {
            ["name", "tool", "tool_name", "toolName"]
                .into_iter()
                .find_map(|field| payload.get(field).and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

fn is_read_only_tool(tool: &str) -> bool {
    let tool = tool.trim().to_ascii_lowercase();
    [
        "read",
        "read_file",
        "view",
        "grep",
        "glob",
        "ls",
        "list_files",
        "list_directory",
        "search",
        "web_search",
    ]
    .into_iter()
    .any(|name| tool == name || tool.ends_with(&format!("__{name}")))
}

fn failure_output(payload: &Value) -> Option<String> {
    for result in [payload, &payload["state"]] {
        let error = &result["error"];
        let failed = result["is_error"].as_bool() == Some(true)
            || result["isError"].as_bool() == Some(true)
            || result["status"].as_str().is_some_and(|status| {
                matches!(
                    status.to_ascii_lowercase().as_str(),
                    "error" | "failed" | "failure"
                )
            })
            || error.as_str().is_some_and(|error| !error.trim().is_empty())
            || error.as_object().is_some_and(|error| !error.is_empty())
            || error.as_array().is_some_and(|error| !error.is_empty());
        if failed {
            return Some(
                ["error", "message", "content", "output", "result", "stderr"]
                    .into_iter()
                    .find_map(|field| {
                        let value = result.get(field)?;
                        (!value.is_null() && !value.is_boolean()).then(|| {
                            value
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| value.to_string())
                        })
                    })
                    .unwrap_or_else(|| "tool reported failure without details".to_owned()),
            );
        }
    }
    None
}

fn normalized_tool_signature(summary: Option<&str>, payload: &Value) -> Option<String> {
    let summary_norm = summary
        .map(normalize_whitespace)
        .filter(|text| !text.is_empty())
        .or_else(|| {
            ["name", "tool", "command", "title", "path"]
                .into_iter()
                .find_map(|field| payload.get(field).and_then(Value::as_str))
                .map(normalize_whitespace)
                .filter(|text| !text.is_empty())
        });

    let args = payload
        .get("input")
        .or_else(|| payload.get("arguments"))
        .or_else(|| payload.get("args"))
        .or_else(|| payload.pointer("/state/input"))
        .or_else(|| payload.get("command"))
        .or_else(|| payload.get("cmd"))
        .filter(|value| !value.is_null());

    if summary_norm.is_none() && args.is_none() {
        return None;
    }

    let mut out = summary_norm.unwrap_or_default();
    if let Some(args) = args {
        out.push('\0');
        canonicalize_value(args, &mut out);
    }
    Some(out)
}

fn normalize_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn canonicalize_value(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
            let normalized = normalize_whitespace(s);
            if let Ok(encoded) = serde_json::to_string(&normalized) {
                out.push_str(&encoded);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                canonicalize_value(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            for (idx, (key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Ok(encoded) = serde_json::to_string(key) {
                    out.push_str(&encoded);
                }
                out.push(':');
                canonicalize_value(val, out);
            }
            out.push('}');
        }
    }
}

#[derive(Default)]
pub(crate) struct RepetitionWatchdog {
    window: String,
    pending: String,
    pending_overflow: bool,
    last_line: String,
    equal_lines: usize,
    fence: Option<(char, usize)>,
}

impl RepetitionWatchdog {
    pub(crate) fn push(&mut self, text: &str) -> bool {
        for fragment in text.split_inclusive('\n') {
            let body = fragment.strip_suffix('\n').unwrap_or(fragment);
            let take = body.floor_char_boundary(WINDOW_BYTES - self.pending.len());
            self.pending.push_str(&body[..take]);
            self.pending_overflow |= take < body.len();

            let trimmed = self.pending.trim();
            let marker = fence_marker(trimmed)
                .map(|(character, count, suffix)| (character, count, suffix.is_empty()));
            let exempt = self.fence.is_some()
                || marker.is_some()
                || markdown_row(trimmed)
                || self.pending.starts_with("    ")
                || self.pending.starts_with('\t')
                || (!self.pending_overflow
                    && !trimmed.is_empty()
                    && !trimmed.chars().any(char::is_alphanumeric));
            if exempt {
                self.window.clear();
            } else if self.push_blocks(fragment) {
                return true;
            }

            let trimmed = self.pending.trim();
            let eligible = !exempt
                && !self.pending_overflow
                && trimmed.chars().nth(MIN_LINE_CHARS - 1).is_some();
            if eligible && trimmed == self.last_line && self.equal_lines + 1 == LINE_REPEATS {
                return true;
            }
            if fragment.ends_with('\n') {
                if let Some((character, count, closed)) = marker {
                    match self.fence {
                        None => self.fence = Some((character, count)),
                        Some((open, width)) if character == open && count >= width && closed => {
                            self.fence = None;
                        }
                        _ => {}
                    }
                }
                if eligible {
                    if trimmed == self.last_line {
                        self.equal_lines += 1;
                    } else {
                        self.last_line.clear();
                        self.last_line.push_str(trimmed);
                        self.equal_lines = 1;
                    }
                } else {
                    self.equal_lines = 0;
                }
                self.pending.clear();
                self.pending_overflow = false;
            }
        }
        false
    }

    fn push_blocks(&mut self, mut text: &str) -> bool {
        while !text.is_empty() {
            let end = text.floor_char_boundary(WINDOW_BYTES);
            let (chunk, rest) = text.split_at(end);
            let previous = self.window.len();
            self.window.push_str(chunk);
            for (offset, ch) in chunk.char_indices() {
                let end = previous + offset + ch.len_utf8();
                let start = self
                    .window
                    .ceil_char_boundary(end.saturating_sub(WINDOW_BYTES));
                let tail = &self.window[start..end];
                if repeated_block(tail, ch) {
                    return true;
                }
            }
            let keep = self.window.len().saturating_sub(WINDOW_BYTES);
            self.window.drain(..self.window.ceil_char_boundary(keep));
            text = rest;
        }
        false
    }
}

fn fence_marker(line: &str) -> Option<(char, usize, &str)> {
    let character = line.chars().next().filter(|ch| matches!(ch, '`' | '~'))?;
    let width = line.chars().take_while(|&ch| ch == character).count();
    (width >= 3).then(|| (character, width, line[width..].trim()))
}

fn markdown_row(line: &str) -> bool {
    line.starts_with('|') || line.ends_with('|') || line.contains(" | ")
}

fn repeated_block(tail: &str, last: char) -> bool {
    let end = tail.len();
    let max_period = MAX_PERIOD.min(end / BLOCK_REPEATS);
    if max_period < MIN_PERIOD
        || !tail[tail.ceil_char_boundary(end - max_period)..]
            .chars()
            .rev()
            .any(char::is_alphanumeric)
    {
        return false;
    }
    // Candidate periods must end at a previous occurrence of the last character.
    let start = tail.ceil_char_boundary(end - max_period - last.len_utf8());
    let stop = tail.floor_char_boundary(end - MIN_PERIOD);
    for (offset, _) in tail
        .get(start..stop)
        .unwrap_or_default()
        .rmatch_indices(last)
    {
        let period = end - (start + offset + last.len_utf8());
        let repeated = &tail.as_bytes()[end - period * BLOCK_REPEATS..];
        if repeated[..period * (BLOCK_REPEATS - 1)] != repeated[period..] {
            continue;
        }
        let block = &tail[end - period..];
        // A repeated single line belongs to the line detector. Longer multiples
        // of an exempt short period are also exempt at this position.
        return block.chars().any(char::is_alphanumeric)
            && block.bytes().filter(|&b| b == b'\n').count() != 1
            && !short_pattern(block.as_bytes());
    }
    false
}

fn short_pattern(block: &[u8]) -> bool {
    // A longer multiple of a repeated short token is still a short pattern.
    (1..MIN_PERIOD).any(|period| {
        block.len().is_multiple_of(period) && block[..block.len() - period] == block[period..]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_call(id: &str, tool: &str, input: Value) -> Value {
        serde_json::json!({"id": id, "name": tool, "input": input})
    }

    fn tool_result(id: &str, failed: bool, output: &str) -> Value {
        serde_json::json!({
            "tool_use_id": id,
            "is_error": failed,
            "content": output
        })
    }

    fn expected(attempt: usize) -> ToolFailureAction {
        if attempt >= FAILED_TOOL_STOP_REPEATS {
            ToolFailureAction::Stop
        } else if attempt == FAILED_TOOL_WARN_REPEATS {
            ToolFailureAction::Warn
        } else {
            ToolFailureAction::None
        }
    }

    fn fail_bash(watchdog: &mut ToolFailureWatchdog, id: &str, output: &str) -> ToolFailureAction {
        let input = serde_json::json!({"command": "make build"});
        assert_eq!(
            watchdog.push(
                TurnItemKind::ToolCall,
                Some("Bash"),
                &tool_call(id, "Bash", input)
            ),
            ToolFailureAction::None
        );
        watchdog.push(
            TurnItemKind::ToolResult,
            None,
            &tool_result(id, true, output),
        )
    }

    #[test]
    fn repeated_failure_signature_warns_then_stops_across_read_only_results() {
        let mut watchdog = ToolFailureWatchdog::default();
        for attempt in 1..=FAILED_TOOL_STOP_REPEATS {
            // A failing read in between is neutral.
            watchdog.push(
                TurnItemKind::ToolCall,
                Some("Read"),
                &tool_call(
                    &format!("r{attempt}"),
                    "Read",
                    serde_json::json!({"file_path": "x"}),
                ),
            );
            watchdog.push(
                TurnItemKind::ToolResult,
                None,
                &tool_result(&format!("r{attempt}"), true, "missing file"),
            );
            // Elapsed times differ but normalize to the same signature.
            let output = format!("failed in {}ms", attempt * 20);
            assert_eq!(
                fail_bash(&mut watchdog, &format!("b{attempt}"), &output),
                expected(attempt)
            );
        }
    }

    #[test]
    fn warns_on_second_identical_failure_and_stops_on_fourth() {
        assert_eq!(FAILED_TOOL_WARN_REPEATS, 2);
        assert_eq!(FAILED_TOOL_STOP_REPEATS, 4);
        let mut watchdog = ToolFailureWatchdog::default();
        assert_eq!(
            fail_bash(&mut watchdog, "first", "failed"),
            ToolFailureAction::None
        );
        assert_eq!(
            fail_bash(&mut watchdog, "second", "failed"),
            ToolFailureAction::Warn
        );
        assert_eq!(
            fail_bash(&mut watchdog, "third", "failed"),
            ToolFailureAction::None
        );
        assert_eq!(
            fail_bash(&mut watchdog, "fourth", "failed"),
            ToolFailureAction::Stop
        );
    }

    #[test]
    fn success_of_a_tool_clears_its_failure_count_and_read_failures_are_neutral() {
        let mut watchdog = ToolFailureWatchdog::default();
        for attempt in 1..FAILED_TOOL_STOP_REPEATS {
            assert_eq!(
                fail_bash(&mut watchdog, &format!("a{attempt}"), "failed"),
                expected(attempt)
            );
        }
        watchdog.push(
            TurnItemKind::ToolCall,
            Some("Bash"),
            &tool_call("ok", "Bash", serde_json::json!({"command": "make build"})),
        );
        assert_eq!(
            watchdog.push(
                TurnItemKind::ToolResult,
                None,
                &tool_result("ok", false, "success")
            ),
            ToolFailureAction::None
        );
        // The count starts over after the success.
        for attempt in 1..FAILED_TOOL_STOP_REPEATS {
            assert_eq!(
                fail_bash(&mut watchdog, &format!("c{attempt}"), "failed"),
                expected(attempt)
            );
        }
        for id in ["r2", "r3", "r4", "r5", "r6"] {
            watchdog.push(
                TurnItemKind::ToolCall,
                Some("Read"),
                &tool_call(id, "Read", serde_json::json!({"file_path": "x"})),
            );
            assert_eq!(
                watchdog.push(
                    TurnItemKind::ToolResult,
                    None,
                    &tool_result(id, true, "failed")
                ),
                ToolFailureAction::None
            );
        }
    }

    #[test]
    fn detects_the_eighth_trimmed_line_without_a_final_newline() {
        let mut watchdog = RepetitionWatchdog::default();
        let line = "Repeating this exact line until stopped!";
        for _ in 0..7 {
            assert!(!watchdog.push(&format!("  {line} \r\n")));
        }
        assert!(!watchdog.push("Repeating this exact "));
        assert!(watchdog.push("line until stopped!"));
    }

    #[test]
    fn detects_a_block_split_across_chunks_and_the_end_of_a_large_chunk() {
        let block = "もう一度同じファイルを確認します。";
        let mut watchdog = RepetitionWatchdog::default();
        assert!(!watchdog.push(&"🎨".repeat(WINDOW_BYTES / 4 + 1)));
        for _ in 0..5 {
            assert!(!watchdog.push(block));
        }
        assert!(watchdog.push(&format!("{block}{}", "🎨".repeat(WINDOW_BYTES))));

        let mut watchdog = RepetitionWatchdog::default();
        let final_chunk = format!("{}{}", "🎨".repeat(WINDOW_BYTES), block.repeat(6));
        assert!(watchdog.push(&final_chunk));
    }

    #[test]
    fn normal_code_tables_dividers_and_short_tokens_do_not_trigger() {
        for text in [
            (0..150)
                .map(|i| format!("    let value_{i} = {i};\n"))
                .collect(),
            format!(
                "| Name | Value |\n| :--- | ---: |\n{}",
                "| ok | 1 |\n".repeat(80)
            ),
            "| A long markdown table label that appears more than once | value |\n".repeat(16),
            format!(
                "```rust\n{}```\n",
                "    println!(\"a repeated source statement\");\n".repeat(16)
            ),
            "---".repeat(100),
            "===\n".repeat(100),
            "|:------------------------|------------------------:|\n".repeat(16),
            "ok ".repeat(100),
            format!("{}a", "🎨".repeat(40)),
        ] {
            let mut watchdog = RepetitionWatchdog::default();
            assert!(!watchdog.push(&text));
        }
    }

    #[test]
    fn tool_loop_detects_eight_consecutive_identical_tool_calls_across_tool_results() {
        let mut watchdog = ToolLoopWatchdog::default();
        for idx in 0..7 {
            let payload = serde_json::json!({
                "type": "tool_use",
                "id": format!("call-{idx}"),
                "name": "Bash",
                "input": { "command": "  cargo   test " }
            });
            assert!(!watchdog.push(TurnItemKind::ToolCall, Some("Bash"), &payload));
            // Interleaved tool_result events must not reset the consecutive counter.
            assert!(!watchdog.push(
                TurnItemKind::ToolResult,
                None,
                &serde_json::json!({"tool_use_id": format!("call-{idx}")})
            ));
        }
        let eighth = serde_json::json!({
            "type": "tool_use",
            "id": "call-7",
            "name": "Bash",
            "input": { "command": "cargo test" }
        });
        assert!(watchdog.push(TurnItemKind::ToolCall, Some("  Bash "), &eighth));
    }

    #[test]
    fn tool_loop_distinguishes_kinds_arguments_and_resets_on_change() {
        let mut watchdog = ToolLoopWatchdog::default();
        // Same tool name with different inputs must not trigger.
        for idx in 0..10 {
            let payload = serde_json::json!({
                "name": "Read",
                "input": { "file_path": format!("file_{idx}.rs") }
            });
            assert!(!watchdog.push(TurnItemKind::ToolCall, Some("Read"), &payload));
        }

        // Seven identical command executions followed by a different kind does not trigger.
        for _ in 0..7 {
            assert!(!watchdog.push(
                TurnItemKind::CommandExecution,
                Some("ls -la"),
                &serde_json::json!({"command": "ls -la"})
            ));
        }
        assert!(!watchdog.push(
            TurnItemKind::ToolCall,
            Some("ls -la"),
            &serde_json::json!({"command": "ls -la"})
        ));

        // FileChange resets the consecutive streak.
        for _ in 0..7 {
            assert!(!watchdog.push(
                TurnItemKind::CommandExecution,
                Some("cargo check"),
                &Value::Null
            ));
        }
        assert!(!watchdog.push(TurnItemKind::FileChange, Some("src/lib.rs"), &Value::Null));
        assert!(!watchdog.push(
            TurnItemKind::CommandExecution,
            Some("cargo check"),
            &Value::Null
        ));

        // Empty/unidentifiable items do not trigger.
        for _ in 0..10 {
            assert!(!watchdog.push(TurnItemKind::ToolCall, None, &Value::Null));
        }
    }

    #[test]
    fn tool_budget_warns_early_and_finally_then_stops_at_hard_limit() {
        let mut watchdog = TurnBudgetWatchdog::with_limits(3, 6, 10_000, 20_000);
        assert_eq!(watchdog.on_tool_call(), BudgetAction::None);
        assert_eq!(watchdog.on_tool_call(), BudgetAction::None);
        assert!(matches!(watchdog.on_tool_call(), BudgetAction::Warn(_)));
        assert!(matches!(
            watchdog.on_tool_call(),
            BudgetAction::FinalWarn(_)
        ));
        assert_eq!(watchdog.on_tool_call(), BudgetAction::None);
        assert!(matches!(watchdog.on_tool_call(), BudgetAction::Stop(_)));
    }

    #[test]
    fn token_budget_tracks_max_and_enforces_soft_and_hard_limits() {
        let mut watchdog = TurnBudgetWatchdog::with_limits(100, 200, 1_000, 2_500);
        assert_eq!(watchdog.on_usage(500, 200, 0), BudgetAction::None);
        assert!(matches!(
            watchdog.on_usage(800, 300, 0),
            BudgetAction::Warn(_)
        ));
        assert_eq!(watchdog.on_usage(400, 100, 0), BudgetAction::None);
        assert_eq!(watchdog.total_tokens, 1_100);
        assert!(matches!(
            watchdog.on_usage(2_000, 600, 0),
            BudgetAction::Stop(_)
        ));
    }

    #[test]
    fn cached_reads_do_not_count_toward_the_token_budget() {
        // Codex: input includes the cached part.
        let mut codex = TurnBudgetWatchdog::with_limits(100, 200, 1_000, 2_500);
        assert_eq!(
            codex.on_usage(30_000_000, 100, 29_999_500),
            BudgetAction::None
        );
        assert_eq!(codex.total_tokens, 600);
        // Claude: cache reads are reported separately from input.
        let mut claude = TurnBudgetWatchdog::with_limits(100, 200, 1_000, 2_500);
        assert_eq!(claude.on_usage(300, 200, 9_000_000), BudgetAction::None);
        assert_eq!(claude.total_tokens, 500);
    }

    #[test]
    fn worker_budget_warnings_are_independent_and_final_tool_warning_fires_once() {
        let mut watchdog =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Worker, |_| None);
        let wall = watchdog.started_at + Duration::from_secs(600);
        assert!(matches!(
            watchdog.check_wall_clock_at(wall),
            BudgetAction::Warn(_)
        ));
        assert_eq!(watchdog.check_wall_clock_at(wall), BudgetAction::None);
        assert!(matches!(
            watchdog.on_usage(500_000, 0, 0),
            BudgetAction::Warn(_)
        ));
        assert_eq!(watchdog.on_usage(500_000, 0, 0), BudgetAction::None);
        for call in 1..30 {
            let action = watchdog.on_tool_call();
            match call {
                15 => assert!(
                    matches!(action, BudgetAction::Warn(ref msg) if msg.contains("soft tool calls"))
                ),
                28 => assert!(
                    matches!(action, BudgetAction::FinalWarn(ref msg) if msg.contains("final warning"))
                ),
                _ => assert_eq!(action, BudgetAction::None, "tool call {call}"),
            }
        }
        assert!(matches!(watchdog.on_tool_call(), BudgetAction::Stop(_)));
    }

    #[test]
    fn worker_profile_enforces_tighter_tool_and_token_budgets_than_full() {
        assert_eq!(WORKER_SOFT_TOOL_BUDGET, 15);
        assert_eq!(WORKER_HARD_TOOL_BUDGET, 30);
        assert_eq!(WORKER_SOFT_TOKEN_BUDGET, 500_000);
        assert_eq!(WORKER_HARD_TOKEN_BUDGET, 1_000_000);

        let mut worker =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Worker, |_| None);
        let mut full =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Orchestrator, |_| None);
        assert_eq!(worker.soft_tool_calls, WORKER_SOFT_TOOL_BUDGET);
        assert_eq!(worker.hard_tool_calls, WORKER_HARD_TOOL_BUDGET);
        assert_eq!(worker.soft_tokens, WORKER_SOFT_TOKEN_BUDGET);
        assert_eq!(worker.hard_tokens, WORKER_HARD_TOKEN_BUDGET);
        assert_eq!(full.soft_tool_calls, DEFAULT_SOFT_TOOL_BUDGET);
        assert_eq!(full.hard_tool_calls, DEFAULT_HARD_TOOL_BUDGET);

        for _ in 1..WORKER_SOFT_TOOL_BUDGET {
            assert_eq!(worker.on_tool_call(), BudgetAction::None);
            assert_eq!(full.on_tool_call(), BudgetAction::None);
        }
        assert!(matches!(worker.on_tool_call(), BudgetAction::Warn(_)));
        assert_eq!(full.on_tool_call(), BudgetAction::None);

        let mut worker_tok =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Worker, |_| None);
        let mut full_tok =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Orchestrator, |_| None);
        assert!(matches!(
            worker_tok.on_usage(WORKER_SOFT_TOKEN_BUDGET, 0, 0),
            BudgetAction::Warn(_)
        ));
        assert_eq!(
            full_tok.on_usage(WORKER_SOFT_TOKEN_BUDGET, 0, 0),
            BudgetAction::None
        );
        assert!(matches!(
            worker_tok.on_usage(WORKER_HARD_TOKEN_BUDGET, 0, 0),
            BudgetAction::Stop(_)
        ));
    }

    #[test]
    fn worker_budget_env_overrides_can_restore_limits_and_resume_after_stop() {
        let mut default_worker =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Worker, |_| None);
        for _ in 1..15 {
            assert_eq!(default_worker.on_tool_call(), BudgetAction::None);
        }
        assert!(matches!(
            default_worker.on_tool_call(),
            BudgetAction::Warn(_)
        ));
        for _ in 16..28 {
            assert_eq!(default_worker.on_tool_call(), BudgetAction::None);
        }
        assert!(matches!(
            default_worker.on_tool_call(),
            BudgetAction::FinalWarn(_)
        ));
        assert_eq!(default_worker.on_tool_call(), BudgetAction::None);
        let stop = default_worker.on_tool_call();
        assert!(matches!(
            stop,
            BudgetAction::Stop(ref msg) if msg.contains("worktree changes preserved")
        ));

        // Raising limits via env overrides allows a resumed turn to run with restored budgets.
        let mut resumed =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Worker, |key| match key {
                "T3_WORKER_SOFT_TOOL_BUDGET" => Some("125".into()),
                "T3_WORKER_HARD_TOOL_BUDGET" => Some("250".into()),
                "T3_WORKER_SOFT_TOKEN_BUDGET" => Some("12500000".into()),
                "T3_WORKER_HARD_TOKEN_BUDGET" => Some("25000000".into()),
                _ => None,
            });
        assert_eq!(resumed.soft_tool_calls, 125);
        assert_eq!(resumed.hard_tool_calls, 250);
        assert_eq!(resumed.soft_tokens, 12_500_000);
        assert_eq!(resumed.hard_tokens, 25_000_000);
        for _ in 0..30 {
            assert_eq!(resumed.on_tool_call(), BudgetAction::None);
        }
        assert_eq!(resumed.on_usage(1_500_000, 0, 0), BudgetAction::None);
    }

    #[test]
    fn missing_usage_events_fall_back_to_worker_tool_limits() {
        let mut worker =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Worker, |_| None);
        // No on_usage() calls at all: tool budget still warns at 15 and stops at 30.
        for _ in 1..WORKER_SOFT_TOOL_BUDGET {
            assert_eq!(worker.on_tool_call(), BudgetAction::None);
        }
        assert!(matches!(worker.on_tool_call(), BudgetAction::Warn(_)));
        for _ in (WORKER_SOFT_TOOL_BUDGET + 1)..(WORKER_HARD_TOOL_BUDGET - 2) {
            assert_eq!(worker.on_tool_call(), BudgetAction::None);
        }
        assert!(matches!(worker.on_tool_call(), BudgetAction::FinalWarn(_)));
        assert_eq!(worker.on_tool_call(), BudgetAction::None);
        assert!(matches!(worker.on_tool_call(), BudgetAction::Stop(_)));
        assert_eq!(worker.total_tokens, 0);
    }

    #[test]
    fn single_usage_overshoot_triggers_post_hoc_stop_immediately() {
        let mut worker =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Worker, |_| None);
        let action = worker.on_usage(1_500_000, 50_000, 0);
        match action {
            BudgetAction::Stop(msg) => {
                assert!(msg.contains("1550000"), "{msg}");
                assert!(msg.contains("not a spend cap"), "{msg}");
                assert!(msg.contains("worktree changes preserved"), "{msg}");
            }
            other => panic!("expected post-hoc hard stop, got {other:?}"),
        }
    }

    #[test]
    fn wall_clock_budget_warns_at_soft_stops_at_hard_and_excludes_approval_wait() {
        let start = Instant::now();
        let mut watchdog = TurnBudgetWatchdog::with_wall_limits(
            Duration::from_secs(60),
            Duration::from_secs(120),
            start,
        );

        // 30s of active time: below soft budget.
        assert_eq!(
            watchdog.check_wall_clock_at(start + Duration::from_secs(30)),
            BudgetAction::None
        );

        // Enter approval wait at t=30s and wait 500s: active time stays 30s.
        watchdog.set_awaiting_approval_at(true, start + Duration::from_secs(30));
        assert_eq!(
            watchdog.active_elapsed_at(start + Duration::from_secs(530)),
            Duration::from_secs(30)
        );
        assert_eq!(
            watchdog.check_wall_clock_at(start + Duration::from_secs(530)),
            BudgetAction::None
        );

        // Approval resolves at t=530s; 30s more active time reaches 60s soft warning.
        watchdog.set_awaiting_approval_at(false, start + Duration::from_secs(530));
        assert!(matches!(
            watchdog.check_wall_clock_at(start + Duration::from_secs(560)),
            BudgetAction::Warn(ref msg) if msg.contains("soft wall-clock")
        ));
        // Soft warning fires only once.
        assert_eq!(
            watchdog.check_wall_clock_at(start + Duration::from_secs(590)),
            BudgetAction::None
        );

        assert!(matches!(
            watchdog.check_wall_clock_at(start + Duration::from_secs(608)),
            BudgetAction::FinalWarn(_)
        ));
        assert_eq!(
            watchdog.check_wall_clock_at(start + Duration::from_secs(609)),
            BudgetAction::None
        );
        // 60s more active time (120s active total) hits hard stop.
        assert!(matches!(
            watchdog.check_wall_clock_at(start + Duration::from_secs(620)),
            BudgetAction::Stop(ref msg)
                if msg.contains("active wall-clock") && msg.contains("approval wait excluded")
        ));
    }

    #[test]
    fn wall_clock_env_overrides_apply_per_profile() {
        let worker =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Worker, |key| match key {
                "T3_WORKER_SOFT_WALL_SECS" => Some("180".into()),
                "T3_WORKER_HARD_WALL_SECS" => Some("100".into()),
                _ => None,
            });
        assert_eq!(worker.soft_wall, Duration::from_secs(180));
        assert_eq!(worker.hard_wall, Duration::from_secs(180));

        let orchestrator =
            TurnBudgetWatchdog::for_profile_with_lookup(McpToolProfile::Orchestrator, |key| {
                match key {
                    "T3_SOFT_WALL_SECS" => Some("900".into()),
                    "T3_HARD_WALL_SECS" => Some("1800".into()),
                    _ => None,
                }
            });
        assert_eq!(orchestrator.soft_wall, Duration::from_secs(900));
        assert_eq!(orchestrator.hard_wall, Duration::from_secs(1800));
    }

    #[test]
    fn tool_loop_detects_alternating_ab_pattern_and_resets_on_file_change() {
        let mut watchdog = ToolLoopWatchdog::default();
        let call_a = serde_json::json!({
            "name": "Read",
            "input": { "file_path": "src/lib.rs" }
        });
        let call_b = serde_json::json!({
            "name": "Bash",
            "input": { "command": "cargo test" }
        });

        // 3.5 cycles (7 calls) with interleaved ToolResults must not trigger yet.
        for cycle in 0..3 {
            assert!(!watchdog.push(TurnItemKind::ToolCall, Some("Read"), &call_a));
            assert!(!watchdog.push(
                TurnItemKind::ToolResult,
                None,
                &serde_json::json!({"tool_use_id": format!("a-{cycle}")})
            ));
            assert!(!watchdog.push(TurnItemKind::ToolCall, Some("Bash"), &call_b));
            assert!(!watchdog.push(
                TurnItemKind::ToolResult,
                None,
                &serde_json::json!({"tool_use_id": format!("b-{cycle}")})
            ));
        }
        assert!(!watchdog.push(TurnItemKind::ToolCall, Some("Read"), &call_a));
        // Eighth call completes the 4th A->B pair and triggers.
        assert!(watchdog.push(TurnItemKind::ToolCall, Some("Bash"), &call_b));

        // FileChange resets the alternating streak.
        let mut with_edit = ToolLoopWatchdog::default();
        for _ in 0..3 {
            assert!(!with_edit.push(TurnItemKind::ToolCall, Some("Read"), &call_a));
            assert!(!with_edit.push(TurnItemKind::ToolCall, Some("Bash"), &call_b));
        }
        assert!(!with_edit.push(TurnItemKind::ToolCall, Some("Read"), &call_a));
        assert!(!with_edit.push(TurnItemKind::FileChange, Some("src/lib.rs"), &Value::Null));
        assert!(!with_edit.push(TurnItemKind::ToolCall, Some("Bash"), &call_b));
        assert!(!with_edit.push(TurnItemKind::ToolCall, Some("Read"), &call_a));
    }
}
