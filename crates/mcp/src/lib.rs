//! Transport-independent MCP orchestration tools.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod code_tools;
mod idempotency;
mod tool_catalog;

use async_trait::async_trait;
use idempotency::{IdempotencyCache, IdempotencyKey, canonical_fingerprint};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::path::PathBuf;
use t3_core::*;
use tool_catalog::ToolId;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingHint {
    pub task_type: String,
    pub recommended_provider: String,
    pub recommended_model: String,
    pub notes: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Capabilities {
    pub providers: Vec<ProviderHealth>,
    pub model_tiers: Vec<ModelSpec>,
    #[serde(default)]
    pub routing_hints: Vec<RoutingHint>,
}

pub fn default_routing_hints() -> Vec<RoutingHint> {
    vec![
        RoutingHint {
            task_type: "explore/read".to_owned(),
            recommended_provider: "Tier1Fast".to_owned(),
            recommended_model: "Tier1Fast".to_owned(),
            notes: "Fast codebase exploration, file reads, and targeted search".to_owned(),
        },
        RoutingHint {
            task_type: "design/review".to_owned(),
            recommended_provider: "t3d gemini".to_owned(),
            recommended_model: "Gemini macOS app CLI (0 GUI tokens)".to_owned(),
            notes: "Design, review, and standalone code generation via code-based `t3d gemini` CLI (no SwiftCUA MCP needed)".to_owned(),
        },
        RoutingHint {
            task_type: "impl".to_owned(),
            recommended_provider: "codex/haiku".to_owned(),
            recommended_model: "gpt-6-luna / claude-haiku-5-5".to_owned(),
            notes: "Scoped implementation and unit-tested edits".to_owned(),
        },
        RoutingHint {
            task_type: "ui".to_owned(),
            recommended_provider: "muse-handoff".to_owned(),
            recommended_model: "Muse app".to_owned(),
            notes: "Web UI layout, modularization, and node --test suites".to_owned(),
        },
    ]
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DelegateMode {
    #[default]
    Async,
    Wait,
}

#[derive(Debug, Serialize)]
pub struct DelegatedTask {
    pub task_id: Uuid,
    pub child_thread_id: Uuid,
    pub run_id: Uuid,
    pub status: ThreadStatus,
    pub worktree_path: Option<std::path::PathBuf>,
    pub summary: Option<String>,
    pub worktree: Option<WorktreeChange>,
    pub overlaps: Vec<WorktreeOverlap>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeChange {
    pub thread_id: Uuid,
    pub worker: String,
    pub changed_file_count: usize,
    /// The first changed files only; see `changed_file_count` for the total.
    pub changed_files: Vec<String>,
    pub behind: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeOverlap {
    pub file: String,
    pub worker_ids: Vec<Uuid>,
    pub workers: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ThreadReadOptions {
    pub limit: usize,
    pub before_ordinal: Option<i64>,
    pub around_ordinal: Option<i64>,
    pub expected_hash: Option<String>,
    pub expected_commit: Option<String>,
    pub max_bytes: Option<usize>,
    pub item_id: Option<Uuid>,
}

#[derive(Debug, Serialize)]
pub struct ThreadRead {
    pub thread: Thread,
    pub items: Vec<TurnItem>,
    pub total_items: usize,
    pub truncated: bool,
    pub original_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before_ordinal: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ForkOptions {
    pub title: Option<String>,
    #[serde(
        default,
        deserialize_with = "t3_core::deserialize_model_selection_input"
    )]
    pub target_model: Option<ModelSelection>,
    pub handoff_summary: Option<String>,
    #[serde(default)]
    pub handoff: Option<StructuredHandoff>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskMergeResult {
    pub merged: bool,
    pub child_thread_id: Uuid,
    pub branch: String,
    pub summary: String,
    pub conflict_files: Vec<String>,
    pub cleaned_up: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SwarmMemberResult {
    pub board_id: Uuid,
    pub name: String,
    pub thread_id: Uuid,
    pub provider: ProviderId,
    pub model: String,
    pub effort: Option<String>,
    pub state: SwarmMemberState,
    pub role: SwarmRole,
    pub last_read_seq: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl From<SwarmMember> for SwarmMemberResult {
    fn from(member: SwarmMember) -> Self {
        Self {
            board_id: member.board_id,
            name: member.name,
            thread_id: member.thread_id,
            provider: member.provider,
            model: member.model,
            effort: member.effort,
            state: member.state,
            role: member.role,
            last_read_seq: member.last_read_seq,
            created_at: member.created_at,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SwarmWorkerResult {
    #[serde(flatten)]
    pub member: SwarmMemberResult,
    pub brief_chars: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SwarmMemberSummary {
    pub name: String,
    pub state: SwarmMemberState,
    pub provider: ProviderId,
    pub model: String,
    pub last_read_seq: i64,
}

impl From<SwarmMember> for SwarmMemberSummary {
    fn from(member: SwarmMember) -> Self {
        Self {
            name: member.name,
            state: member.state,
            provider: member.provider,
            model: member.model,
            last_read_seq: member.last_read_seq,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SwarmStatusResult {
    pub board_id: Uuid,
    /// Members that are not killed. Killed members appear only in `killed_count`.
    pub members: Vec<SwarmMemberSummary>,
    pub killed_count: usize,
    pub head_seq: i64,
    pub message_count: usize,
    pub worktrees: Vec<WorktreeChange>,
    pub overlaps: Vec<WorktreeOverlap>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SwarmPostResult {
    pub seq: i64,
    pub board_id: Uuid,
    pub woken: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SwarmReadMessage {
    pub seq: i64,
    pub board_id: Uuid,
    pub sender: String,
    pub text: String,
    pub mentions: Vec<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
struct PauseAllInput {
    paused: bool,
}

#[derive(Debug, Deserialize)]
pub struct MemorySaveInput {
    pub scope: Option<String>,
    pub kind: Option<MemoryKind>,
    pub key: String,
    pub content: String,
    pub confidence: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub struct MemoryRecallInput {
    pub scope: Option<String>,
    pub query: Option<String>,
    pub kind: Option<MemoryKind>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct CanvasPutInput {
    pub frame_id: String,
    pub title: String,
    pub mime_type: Option<String>,
    pub content: String,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub w: Option<f64>,
    pub h: Option<f64>,
}

#[derive(Deserialize)]
struct MemoryForgetArgs {
    id: Uuid,
}

#[derive(Deserialize)]
struct CanvasArgs<T> {
    thread_id: Option<Uuid>,
    #[serde(flatten)]
    input: T,
}

#[derive(Deserialize)]
struct CanvasListArgs {
    thread_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct CanvasDeleteInput {
    frame_id: String,
}

#[async_trait]
pub trait OrchestratorBackend: Send + Sync {
    async fn tool_profile(&self, _thread_id: Uuid) -> McpToolProfile {
        McpToolProfile::Orchestrator
    }
    async fn get_thread(&self, id: Uuid) -> CoreResult<Thread>;
    /// Resolve the workspace for a scoped code tool. Backends with shared threads
    /// should also resolve the caller's project root when there is no worktree.
    async fn workspace_root(&self, thread: &Thread) -> CoreResult<PathBuf> {
        thread
            .worktree_path
            .clone()
            .ok_or_else(|| CoreError::NotFound("caller workspace".into()))
    }
    /// Backends with swarm role lookup can authorize a shared worker by role.
    /// Reviewers use shared workspaces and must remain read-only.
    async fn can_edit_workspace(&self, caller: &Thread) -> CoreResult<bool> {
        Ok(
            caller.relationship.as_deref() != Some("swarm-worker")
                || caller.worktree_path.is_some(),
        )
    }
    async fn memory_save(
        &self,
        _caller_id: Uuid,
        _input: MemorySaveInput,
    ) -> CoreResult<MemoryEntry> {
        Err(CoreError::Internal("memory_save not configured".into()))
    }
    async fn memory_recall(
        &self,
        _caller_id: Uuid,
        _input: MemoryRecallInput,
    ) -> CoreResult<Vec<MemoryHit>> {
        Err(CoreError::Internal("memory_recall not configured".into()))
    }
    async fn memory_forget(&self, _caller_id: Uuid, _id: Uuid) -> CoreResult<bool> {
        Err(CoreError::Internal("memory_forget not configured".into()))
    }
    async fn canvas_put(
        &self,
        _thread_id: Uuid,
        _input: CanvasPutInput,
    ) -> CoreResult<CanvasFrame> {
        Err(CoreError::Internal("canvas_put not configured".into()))
    }
    async fn canvas_list(&self, _thread_id: Uuid) -> CoreResult<Vec<CanvasFrame>> {
        Err(CoreError::Internal("canvas_list not configured".into()))
    }
    async fn canvas_delete(&self, _thread_id: Uuid, _frame_id: String) -> CoreResult<bool> {
        Err(CoreError::Internal("canvas_delete not configured".into()))
    }
    async fn capabilities(&self) -> CoreResult<Capabilities>;
    async fn delegate(&self, spec: DelegationSpec, mode: DelegateMode)
    -> CoreResult<DelegatedTask>;
    async fn task_status(&self, task_id: Uuid) -> CoreResult<DelegatedTask>;
    async fn task_cancel(&self, task_id: Uuid) -> CoreResult<DelegatedTask>;
    async fn task_diff(&self, _caller_id: Uuid, _child_thread_id: Uuid) -> CoreResult<DiffSummary> {
        Err(CoreError::InvalidArgument(
            "task_diff is unsupported by this backend".into(),
        ))
    }
    async fn task_merge(
        &self,
        _caller_id: Uuid,
        _child_thread_id: Uuid,
        _commit_message: Option<String>,
        _cleanup: bool,
    ) -> CoreResult<TaskMergeResult> {
        Err(CoreError::InvalidArgument(
            "task_merge is unsupported by this backend".into(),
        ))
    }
    async fn thread_list(
        &self,
        project_id: Option<Uuid>,
        include_archived: bool,
        limit: usize,
    ) -> CoreResult<Vec<Thread>>;
    async fn thread_read(
        &self,
        thread_id: Uuid,
        options: ThreadReadOptions,
    ) -> CoreResult<ThreadRead>;
    async fn thread_send(
        &self,
        thread_id: Uuid,
        prompt: String,
        behavior: Option<FollowUpBehavior>,
    ) -> CoreResult<Uuid>;
    async fn thread_fork(&self, thread_id: Uuid, options: ForkOptions) -> CoreResult<Thread>;
    async fn orch_stats(&self) -> CoreResult<Vec<OrchModelStat>>;
    async fn pause_all(&self, _paused: bool) -> CoreResult<bool> {
        Err(CoreError::InvalidArgument(
            "pause-all is unsupported by this backend".into(),
        ))
    }
    async fn swarm_status(&self, _thread_id: Uuid) -> CoreResult<Option<SwarmStatusResult>> {
        swarm_unsupported()
    }
    async fn swarm_add_worker(
        &self,
        _thread_id: Uuid,
        _spec: SwarmWorkerSpec,
    ) -> CoreResult<SwarmWorkerResult> {
        swarm_unsupported()
    }
    async fn swarm_post_message(
        &self,
        _thread_id: Uuid,
        _text: String,
    ) -> CoreResult<SwarmPostResult> {
        swarm_unsupported()
    }
    async fn swarm_read_board(
        &self,
        _thread_id: Uuid,
        _since_seq: Option<i64>,
        _limit: usize,
        _seq: Option<i64>,
    ) -> CoreResult<Vec<SwarmReadMessage>> {
        swarm_unsupported()
    }
    async fn swarm_kill_worker(
        &self,
        _thread_id: Uuid,
        _name: &str,
    ) -> CoreResult<SwarmMemberResult> {
        swarm_unsupported()
    }
}

fn swarm_unsupported<T>() -> CoreResult<T> {
    Err(CoreError::InvalidArgument(
        "swarm tools are unsupported by this backend".into(),
    ))
}

pub struct McpServer<B> {
    backend: B,
    idempotency: IdempotencyCache,
}

#[derive(Clone, Copy)]
struct CallContext<'a> {
    thread_id: Option<Uuid>,
    caller: Option<&'a Thread>,
}

fn supports_idempotency(id: ToolId) -> bool {
    matches!(
        id,
        ToolId::SwarmAddWorker
            | ToolId::SwarmPostMessage
            | ToolId::DelegateTask
            | ToolId::TaskMerge
            | ToolId::ThreadSend
            | ToolId::ThreadFork
    )
}

fn extract_idempotency_key(args: &mut Value) -> CoreResult<Option<String>> {
    let Some(obj) = args.as_object_mut() else {
        return Ok(None);
    };
    let Some(raw) = obj.remove("idempotency_key") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let Some(key) = raw.as_str() else {
        return Err(CoreError::InvalidArgument(
            "idempotency_key must be a string".into(),
        ));
    };
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidArgument(
            "idempotency_key must not be empty".into(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

impl<B: OrchestratorBackend> McpServer<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            idempotency: IdempotencyCache::default(),
        }
    }

    pub async fn handle_bytes(&self, request: &[u8], thread_id: Option<Uuid>) -> Option<Value> {
        self.parse(
            request,
            CallContext {
                thread_id,
                caller: None,
            },
        )
        .await
    }

    pub async fn handle_scoped_bytes(&self, request: &[u8], caller: &Thread) -> Option<Value> {
        self.parse(
            request,
            CallContext {
                thread_id: Some(caller.id),
                caller: Some(caller),
            },
        )
        .await
    }

    async fn parse(&self, request: &[u8], context: CallContext<'_>) -> Option<Value> {
        match serde_json::from_slice(request) {
            Ok(value) => self.dispatch(value, context).await,
            Err(_) => Some(rpc_error(Value::Null, -32700, "Parse error")),
        }
    }

    pub async fn handle(&self, request: Value, thread_id: Option<Uuid>) -> Option<Value> {
        self.dispatch(
            request,
            CallContext {
                thread_id,
                caller: None,
            },
        )
        .await
    }

    async fn dispatch(&self, request: Value, context: CallContext<'_>) -> Option<Value> {
        if let Value::Array(requests) = request {
            if requests.is_empty() {
                return Some(rpc_error(Value::Null, -32600, "Invalid request"));
            }
            let mut responses = Vec::new();
            for request in requests {
                responses.extend(self.handle_one(request, context).await);
            }
            return (!responses.is_empty()).then_some(Value::Array(responses));
        }
        self.handle_one(request, context).await
    }

    async fn handle_one(&self, request: Value, context: CallContext<'_>) -> Option<Value> {
        let id = request.get("id");
        if request["jsonrpc"] != "2.0"
            || id.is_some_and(|id| !(id.is_null() || id.is_string() || id.is_number()))
        {
            return Some(rpc_error(Value::Null, -32600, "Invalid request"));
        }
        let Some(method) = request["method"].as_str() else {
            return Some(rpc_error(Value::Null, -32600, "Invalid request"));
        };
        let id = id?.clone();
        let result = match method {
            "initialize" => json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "t3code-rs", "version": env!("CARGO_PKG_VERSION")}
            }),
            "ping" => json!({}),
            "tools/list" => {
                let profile = self.caller_profile(context).await;
                json!({"tools": tool_catalog::list(profile)})
            }
            "tools/call" => {
                let Ok(call) = serde_json::from_value::<ToolCall>(request["params"].clone()) else {
                    return Some(rpc_error(id, -32602, "Invalid tool call parameters"));
                };
                match self.call(&call.name, call.arguments, context).await {
                    Ok(data) => json!({"content": [{"type": "text", "text": data.to_string()}]}),
                    Err(error) => json!({
                        "isError": true, "content": [{"type": "text", "text": error.to_string()}]
                    }),
                }
            }
            _ => return Some(rpc_error(id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    async fn caller_profile(&self, context: CallContext<'_>) -> McpToolProfile {
        match context.thread_id {
            Some(id) => self.backend.tool_profile(id).await,
            None => McpToolProfile::Orchestrator,
        }
    }

    async fn call(
        &self,
        name: &str,
        mut args: Value,
        context: CallContext<'_>,
    ) -> CoreResult<Value> {
        let registration = tool_catalog::lookup(name)
            .ok_or_else(|| CoreError::InvalidArgument(format!("unknown tool: {name}")))?;
        let profile = self.caller_profile(context).await;
        if !registration.allows(profile) {
            if registration.id == ToolId::CodeEdit {
                return Err(CoreError::InvalidArgument(
                    "code_edit requires a writable tool profile".into(),
                ));
            }
            return Err(CoreError::Auth(format!(
                "tool `{name}` is not available in {} profile",
                profile.as_str()
            )));
        }
        registration.validate_arguments(&args)?;

        let idempotency = if supports_idempotency(registration.id) {
            extract_idempotency_key(&mut args)?.map(|key| {
                let cache_key = IdempotencyKey::new(name, context.thread_id, key);
                let fingerprint = canonical_fingerprint(&args);
                (cache_key, fingerprint)
            })
        } else {
            None
        };

        if let Some((ref cache_key, ref fingerprint)) = idempotency
            && let Some(cached) = self.idempotency.check(cache_key, fingerprint)?
        {
            return Ok(cached);
        }

        let result = self.execute_tool(registration.id, args, context).await;
        if let (Ok(response), Some((cache_key, fingerprint))) = (&result, idempotency) {
            self.idempotency
                .insert(cache_key, fingerprint, response.clone());
        }
        result
    }

    async fn execute_tool(
        &self,
        tool_id: ToolId,
        args: Value,
        context: CallContext<'_>,
    ) -> CoreResult<Value> {
        let backend = &self.backend;
        let CallContext { thread_id, caller } = context;
        match tool_id {
            ToolId::OrchestratorCapabilities => encode(backend.capabilities().await?),
            ToolId::PauseAll => {
                let args: PauseAllInput = decode(args)?;
                encode(backend.pause_all(args.paused).await?)
            }
            ToolId::SwarmStatus => {
                let args: SwarmStatus = decode(args)?;
                encode(
                    backend
                        .swarm_status(swarm_thread(args.thread_id, context)?)
                        .await?,
                )
            }
            ToolId::SwarmAddWorker => {
                let args: SwarmArgs<SwarmWorkerSpec> = decode(args)?;
                encode(
                    backend
                        .swarm_add_worker(swarm_thread(args.thread_id, context)?, args.input)
                        .await?,
                )
            }
            ToolId::SwarmPostMessage => {
                let args: SwarmArgs<SwarmPost> = decode(args)?;
                let text = compose_swarm_post_text(args.input)?;
                encode(
                    backend
                        .swarm_post_message(swarm_thread(args.thread_id, context)?, text)
                        .await?,
                )
            }
            ToolId::SwarmReadBoard => {
                let args: SwarmArgs<SwarmRead> = decode(args)?;
                encode(
                    backend
                        .swarm_read_board(
                            swarm_thread(args.thread_id, context)?,
                            args.input.since_seq,
                            args.input.limit,
                            args.input.seq,
                        )
                        .await?,
                )
            }
            ToolId::SwarmKillWorker => {
                let args: SwarmArgs<SwarmKill> = decode(args)?;
                encode(
                    backend
                        .swarm_kill_worker(swarm_thread(args.thread_id, context)?, &args.input.name)
                        .await?,
                )
            }
            ToolId::DelegateTask => {
                let args: DelegateArgs = decode(args)?;
                let parent_thread_id = resolve_thread(args.parent_thread_id, thread_id)?;
                let parent = self.scoped_thread(parent_thread_id, caller).await?;
                if args.isolation == IsolationMode::Worktree {
                    let parent = match parent {
                        Some(parent) => parent,
                        None => backend.get_thread(parent_thread_id).await?,
                    };
                    if parent.interaction_mode == InteractionMode::Plan
                        || caller
                            .is_some_and(|caller| caller.interaction_mode == InteractionMode::Plan)
                    {
                        return Err(CoreError::InvalidArgument(
                            "a plan thread cannot delegate to a worktree".into(),
                        ));
                    }
                }
                let spec = DelegationSpec {
                    parent_thread_id,
                    title: args.title,
                    task: args.task,
                    model_selection: ModelSelection {
                        provider: args.provider,
                        model: args.model,
                        effort: args.effort,
                        agent: None,
                    },
                    isolation: args.isolation,
                    base_ref: args.base_ref,
                    runtime_mode: args.runtime_mode,
                    interaction_mode: args.interaction_mode,
                };
                if let Some(caller) = caller {
                    spec.validate_permissions(caller)?;
                }
                encode(backend.delegate(spec, args.mode).await?)
            }
            ToolId::TaskStatus | ToolId::TaskCancel => {
                let id = decode::<TaskArgs>(args)?.task_id;
                self.scoped_thread(id, caller).await?;
                if matches!(tool_id, ToolId::TaskStatus) {
                    encode(backend.task_status(id).await?)
                } else {
                    encode(backend.task_cancel(id).await?)
                }
            }
            ToolId::TaskDiff => {
                let args: TaskDiffArgs = decode(args)?;
                let caller_id = resolve_caller_thread(args.parent_thread_id, context)?;
                self.scoped_thread(args.child_thread_id, caller).await?;
                encode(backend.task_diff(caller_id, args.child_thread_id).await?)
            }
            ToolId::TaskMerge => {
                let args: TaskMergeArgs = decode(args)?;
                let caller_id = resolve_caller_thread(args.parent_thread_id, context)?;
                let is_plan = if let Some(caller) = caller {
                    caller.interaction_mode == InteractionMode::Plan
                } else {
                    backend.get_thread(caller_id).await?.interaction_mode == InteractionMode::Plan
                };
                if is_plan {
                    return Err(CoreError::InvalidArgument(
                        "a plan thread cannot merge a task worktree".into(),
                    ));
                }
                self.check_target_permissions(args.child_thread_id, caller)
                    .await?;
                encode(
                    backend
                        .task_merge(
                            caller_id,
                            args.child_thread_id,
                            args.commit_message,
                            args.cleanup,
                        )
                        .await?,
                )
            }
            ToolId::ThreadList => {
                let args: ListArgs = decode(args)?;
                let project_id = if let Some(caller) = caller {
                    if args.project_id.is_some_and(|id| id != caller.project_id) {
                        return Err(CoreError::NotFound("project".into()));
                    }
                    Some(caller.project_id)
                } else {
                    args.project_id
                };
                encode(
                    backend
                        .thread_list(project_id, args.include_archived, args.limit)
                        .await?,
                )
            }
            ToolId::ThreadRead => {
                let args: ReadArgs = decode(args)?;
                let id = resolve_thread(args.thread_id, thread_id)?;
                self.scoped_thread(id, caller).await?;
                encode(
                    backend
                        .thread_read(
                            id,
                            ThreadReadOptions {
                                limit: args.limit,
                                before_ordinal: args.before_ordinal,
                                around_ordinal: args.around_ordinal,
                                expected_hash: args.expected_hash,
                                expected_commit: args.expected_commit,
                                max_bytes: args.max_bytes,
                                item_id: args.item_id,
                            },
                        )
                        .await?,
                )
            }
            ToolId::ThreadSend => {
                let args: SendArgs = decode(args)?;
                let id = resolve_thread(args.thread_id, thread_id)?;
                self.check_target_permissions(id, caller).await?;
                let run_id = backend.thread_send(id, args.prompt, args.behavior).await?;
                Ok(json!({"thread_id": id, "run_id": run_id}))
            }
            ToolId::ThreadFork => {
                let args: ForkArgs = decode(args)?;
                let id = resolve_thread(args.thread_id, thread_id)?;
                self.check_target_permissions(id, caller).await?;
                let mut options = args.options;
                if let Some(handoff) = options.handoff.as_ref() {
                    handoff.validate()?;
                    let compact = handoff.format_compact();
                    options.handoff_summary = match options.handoff_summary.take() {
                        Some(existing) if !existing.trim().is_empty() => {
                            Some(format!("{}\n\n{compact}", existing.trim_end()))
                        }
                        _ => Some(compact),
                    };
                }
                if let Some(provider) = args.provider {
                    let model = args.model.ok_or_else(|| {
                        CoreError::InvalidArgument("model is required with provider".into())
                    })?;
                    options.target_model = Some(ModelSelection {
                        provider,
                        model,
                        effort: args.effort,
                        agent: None,
                    });
                } else if args.model.is_some() || args.effort.is_some() {
                    return Err(CoreError::InvalidArgument(
                        "provider is required with model or effort".into(),
                    ));
                }
                encode(backend.thread_fork(id, options).await?)
            }
            ToolId::OrchStats => encode(backend.orch_stats().await?),
            ToolId::CompactionEcon => encode(t3_maki::compaction_econ(decode(args)?)),
            ToolId::CodeEdit => {
                let caller_id = resolve_thread(None, thread_id)?;
                let loaded;
                let caller = if let Some(caller) = caller {
                    caller
                } else {
                    loaded = backend.get_thread(caller_id).await?;
                    &loaded
                };
                if caller.interaction_mode == InteractionMode::Plan {
                    return Err(CoreError::InvalidArgument(
                        "code_edit is not available in plan mode".into(),
                    ));
                }
                if !backend.can_edit_workspace(caller).await? {
                    return Err(CoreError::InvalidArgument(
                        "code_edit requires a writable workspace role".into(),
                    ));
                }
                code_tools::edit(args, backend.workspace_root(caller).await?).await
            }
            ToolId::MemorySave => {
                let id = resolve_thread(None, thread_id)?;
                encode(backend.memory_save(id, decode(args)?).await?)
            }
            ToolId::MemoryRecall => {
                let id = resolve_thread(None, thread_id)?;
                encode(backend.memory_recall(id, decode(args)?).await?)
            }
            ToolId::MemoryForget => {
                let id = resolve_thread(None, thread_id)?;
                let args: MemoryForgetArgs = decode(args)?;
                encode(backend.memory_forget(id, args.id).await?)
            }
            ToolId::CanvasPut => {
                let args: CanvasArgs<CanvasPutInput> = decode(args)?;
                let id = canvas_thread(args.thread_id, context)?;
                encode(backend.canvas_put(id, args.input).await?)
            }
            ToolId::CanvasList => {
                let args: CanvasListArgs = decode(args)?;
                let id = canvas_thread(args.thread_id, context)?;
                encode(backend.canvas_list(id).await?)
            }
            ToolId::CanvasDelete => {
                let args: CanvasArgs<CanvasDeleteInput> = decode(args)?;
                let id = canvas_thread(args.thread_id, context)?;
                encode(backend.canvas_delete(id, args.input.frame_id).await?)
            }
            ToolId::CodeIndex | ToolId::CodeSlice | ToolId::CodeGrep | ToolId::CodeDiff => {
                let thread = match (caller, thread_id) {
                    (Some(caller), _) => Some(caller.clone()),
                    (None, Some(id)) => Some(backend.get_thread(id).await?),
                    (None, None) => None,
                };
                let mut project = None;
                let workspace = if let Some(mut thread) = thread {
                    let workspace = backend.workspace_root(&thread).await?;
                    if matches!(tool_id, ToolId::CodeDiff) && thread.worktree_path.take().is_some()
                    {
                        // A linked checkout can use the registered project's Git metadata.
                        match backend.workspace_root(&thread).await {
                            Ok(root) => project = Some(root),
                            Err(CoreError::NotFound(_)) => {}
                            Err(error) => return Err(error),
                        }
                    }
                    Some(workspace)
                } else {
                    None
                };
                code_tools::call(tool_id, args, workspace, project).await
            }
        }
    }

    async fn scoped_thread(&self, id: Uuid, caller: Option<&Thread>) -> CoreResult<Option<Thread>> {
        let Some(caller) = caller else {
            return Ok(None);
        };
        let thread = self.backend.get_thread(id).await?;
        if thread.project_id != caller.project_id {
            return Err(CoreError::NotFound("thread".into()));
        }
        Ok(Some(thread))
    }

    async fn check_target_permissions(&self, id: Uuid, caller: Option<&Thread>) -> CoreResult<()> {
        if let (Some(caller), Some(target)) = (caller, self.scoped_thread(id, caller).await?)
            && (target.runtime_mode > caller.runtime_mode
                || (caller.interaction_mode == InteractionMode::Plan
                    && target.interaction_mode == InteractionMode::Default))
        {
            return Err(CoreError::InvalidArgument(
                "target thread exceeds the caller thread's permissions".into(),
            ));
        }
        Ok(())
    }
}

fn compose_swarm_post_text(post: SwarmPost) -> CoreResult<String> {
    let text = post
        .text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let compact = match post.handoff {
        Some(handoff) => {
            handoff.validate()?;
            Some(handoff.format_compact())
        }
        None => None,
    };
    match (text, compact) {
        (Some(text), Some(compact)) => Ok(format!("{text}\n{compact}")),
        (Some(text), None) => Ok(text.to_owned()),
        (None, Some(compact)) => Ok(compact),
        (None, None) => Err(CoreError::InvalidArgument(
            "text or handoff is required".into(),
        )),
    }
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn resolve_thread(arg: Option<Uuid>, context: Option<Uuid>) -> CoreResult<Uuid> {
    arg.or(context)
        .ok_or_else(|| CoreError::InvalidArgument("thread ID is required".into()))
}

fn swarm_thread(arg: Option<Uuid>, context: CallContext<'_>) -> CoreResult<Uuid> {
    let id = resolve_thread(arg, context.thread_id)?;
    if context.caller.is_some_and(|caller| caller.id != id) {
        return Err(CoreError::InvalidArgument(
            "swarm tools must use the caller's thread".into(),
        ));
    }
    Ok(id)
}

fn canvas_thread(arg: Option<Uuid>, context: CallContext<'_>) -> CoreResult<Uuid> {
    let id = resolve_thread(arg, context.thread_id)?;
    if context.thread_id.is_some_and(|caller| caller != id) {
        return Err(CoreError::InvalidArgument(
            "canvas tools must use the caller's thread".into(),
        ));
    }
    Ok(id)
}

fn resolve_caller_thread(arg: Option<Uuid>, context: CallContext<'_>) -> CoreResult<Uuid> {
    let id = resolve_thread(arg, context.thread_id)?;
    if context.caller.is_some_and(|caller| caller.id != id) {
        return Err(CoreError::InvalidArgument("caller thread mismatch".into()));
    }
    Ok(id)
}

fn decode<T: DeserializeOwned>(args: Value) -> CoreResult<T> {
    serde_json::from_value(args).map_err(|error| CoreError::InvalidArgument(error.to_string()))
}

fn encode<T: Serialize>(data: T) -> CoreResult<Value> {
    serde_json::to_value(data).map_err(|error| CoreError::Internal(error.to_string()))
}

#[derive(Deserialize)]
struct ToolCall {
    name: String,
    #[serde(default = "empty_object")]
    arguments: Value,
}

fn empty_object() -> Value {
    json!({})
}

fn default_limit() -> usize {
    50
}
fn default_thread_read_limit() -> usize {
    20
}
fn default_swarm_limit() -> usize {
    20
}

#[derive(Deserialize)]
struct SwarmStatus {
    thread_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct SwarmArgs<T> {
    thread_id: Option<Uuid>,
    #[serde(flatten)]
    input: T,
}

#[derive(Deserialize)]
struct SwarmPost {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    handoff: Option<StructuredHandoff>,
}

#[derive(Deserialize)]
struct SwarmRead {
    #[serde(default)]
    since_seq: Option<i64>,
    #[serde(default = "default_swarm_limit")]
    limit: usize,
    #[serde(default)]
    seq: Option<i64>,
}

#[derive(Deserialize)]
struct SwarmKill {
    name: String,
}

#[derive(Deserialize)]
struct DelegateArgs {
    parent_thread_id: Option<Uuid>,
    title: String,
    task: String,
    #[serde(deserialize_with = "provider_id")]
    provider: ProviderId,
    model: String,
    effort: Option<String>,
    #[serde(default)]
    isolation: IsolationMode,
    base_ref: Option<String>,
    #[serde(default)]
    mode: DelegateMode,
    #[serde(default)]
    runtime_mode: RuntimeMode,
    #[serde(default)]
    interaction_mode: InteractionMode,
}

#[derive(Deserialize)]
struct TaskArgs {
    task_id: Uuid,
}

#[derive(Deserialize)]
struct TaskDiffArgs {
    #[serde(alias = "task_id")]
    child_thread_id: Uuid,
    parent_thread_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct TaskMergeArgs {
    #[serde(alias = "task_id")]
    child_thread_id: Uuid,
    parent_thread_id: Option<Uuid>,
    commit_message: Option<String>,
    #[serde(default)]
    cleanup: bool,
}

#[derive(Deserialize)]
struct ListArgs {
    project_id: Option<Uuid>,
    #[serde(default)]
    include_archived: bool,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Deserialize)]
struct ReadArgs {
    thread_id: Option<Uuid>,
    #[serde(default = "default_thread_read_limit")]
    limit: usize,
    #[serde(default)]
    before_ordinal: Option<i64>,
    #[serde(default)]
    around_ordinal: Option<i64>,
    #[serde(default)]
    expected_hash: Option<String>,
    #[serde(default)]
    expected_commit: Option<String>,
    #[serde(default)]
    max_bytes: Option<usize>,
    #[serde(default)]
    item_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct SendArgs {
    thread_id: Option<Uuid>,
    prompt: String,
    behavior: Option<FollowUpBehavior>,
}

#[derive(Deserialize)]
struct ForkArgs {
    thread_id: Option<Uuid>,
    #[serde(flatten)]
    options: ForkOptions,
    #[serde(default, deserialize_with = "optional_provider_id")]
    provider: Option<ProviderId>,
    model: Option<String>,
    effort: Option<String>,
}

fn optional_provider_id<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<ProviderId>, D::Error> {
    Option::<String>::deserialize(d)?
        .map(|id| parse_provider(&id))
        .transpose()
}

fn provider_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<ProviderId, D::Error> {
    parse_provider(&String::deserialize(d)?)
}

fn parse_provider<E: serde::de::Error>(id: &str) -> Result<ProviderId, E> {
    serde_json::from_value::<t3_core::ProviderInput>(json!(id))
        .map(Into::into)
        .map_err(E::custom)
}

#[cfg(test)]
pub(crate) mod tests;
