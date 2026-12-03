use crate::coordinator::{Message, RunCoordinator};
use async_trait::async_trait;
use t3_core::{
    CoreError, CoreResult, DelegationSpec, DiffSummary, FollowUpBehavior, McpToolProfile,
    OrchModelStat, RunStatus, Store, SwarmWorkerSpec, Thread, ThreadStatus, UndoTier,
    classify_diff_risk,
};
use t3_mcp::{
    Capabilities, DelegateMode, DelegatedTask, ForkOptions, OrchestratorBackend, SwarmMemberResult,
    SwarmMemberSummary, SwarmPostResult, SwarmReadMessage, SwarmStatusResult, SwarmWorkerResult,
    TaskMergeResult, ThreadRead,
};
use t3_providers::{ProviderRegistry, format_delegated_error};
use uuid::Uuid;

impl RunCoordinator {
    async fn delegated_thread(&self, id: Uuid) -> CoreResult<Thread> {
        let thread = self.0.store.get_thread(id).await?;
        if thread.relationship.as_deref() != Some("delegated") {
            return Err(CoreError::NotFound("delegated task".into()));
        }
        Ok(thread)
    }
}

#[async_trait]
impl OrchestratorBackend for RunCoordinator {
    async fn tool_profile(&self, thread_id: Uuid) -> McpToolProfile {
        if let Ok(Some(board)) = self.get_board(thread_id).await {
            if board.members.iter().any(|member| {
                member.thread_id == thread_id
                    && matches!(member.role.as_str(), "worker" | "reviewer")
            }) {
                return McpToolProfile::Worker;
            }
            if board.coordinator_thread_id == thread_id
                || board
                    .members
                    .iter()
                    .any(|member| member.thread_id == thread_id && member.role == "coordinator")
            {
                return McpToolProfile::Orchestrator;
            }
        }
        let Ok(thread) = self.0.store.get_thread(thread_id).await else {
            return McpToolProfile::Base;
        };
        if thread.relationship.as_deref() == Some("swarm-worker") {
            return McpToolProfile::Worker;
        }
        let (stored_profile, _) = self.thread_mcp_settings(thread_id).await;
        if stored_profile == McpToolProfile::Orchestrator {
            return McpToolProfile::Orchestrator;
        }
        if self
            .0
            .store
            .list_child_threads(thread_id)
            .await
            .is_ok_and(|children| {
                children
                    .iter()
                    .any(|child| child.relationship.as_deref() == Some("delegated"))
            })
        {
            return McpToolProfile::Orchestrator;
        }
        stored_profile
    }

    async fn pause_all(&self, paused: bool) -> CoreResult<bool> {
        self.set_pause_all(paused).await
    }

    async fn swarm_status(&self, thread_id: Uuid) -> CoreResult<Option<SwarmStatusResult>> {
        let Some(board) = self.get_board(thread_id).await? else {
            return Ok(None);
        };
        let message_count = self.0.store.count_swarm_messages(board.board_id).await?;
        let (worktrees, overlaps) = self
            .worktree_changes(board.coordinator_thread_id, "swarm-worker")
            .await?;
        let (killed, live): (Vec<_>, Vec<_>) = board
            .members
            .into_iter()
            .partition(|member| member.state == "killed");
        Ok(Some(SwarmStatusResult {
            board_id: board.board_id,
            members: live.into_iter().map(SwarmMemberSummary::from).collect(),
            killed_count: killed.len(),
            head_seq: board.head_seq,
            message_count,
            worktrees,
            overlaps,
        }))
    }

    async fn swarm_add_worker(
        &self,
        thread_id: Uuid,
        spec: SwarmWorkerSpec,
    ) -> CoreResult<SwarmWorkerResult> {
        let brief_chars = spec.brief.chars().count();
        let member = self.add_worker(thread_id, spec).await?;
        Ok(SwarmWorkerResult {
            member: member.into(),
            brief_chars,
        })
    }

    async fn swarm_post_message(
        &self,
        thread_id: Uuid,
        text: String,
    ) -> CoreResult<SwarmPostResult> {
        self.post_message_result(thread_id, text).await
    }

    async fn swarm_read_board(
        &self,
        thread_id: Uuid,
        since_seq: Option<i64>,
        limit: usize,
        seq: Option<i64>,
    ) -> CoreResult<Vec<SwarmReadMessage>> {
        self.read_board(thread_id, since_seq, limit, seq).await
    }

    async fn swarm_kill_worker(
        &self,
        thread_id: Uuid,
        name: &str,
    ) -> CoreResult<SwarmMemberResult> {
        let board = self.kill_worker(thread_id, name, true).await?;
        let member = board
            .members
            .into_iter()
            .find(|member| member.name == name)
            .ok_or_else(|| CoreError::NotFound("swarm worker".into()))?;
        Ok(member.into())
    }

    async fn get_thread(&self, id: Uuid) -> CoreResult<Thread> {
        self.0.store.get_thread(id).await
    }

    async fn workspace_root(&self, thread: &Thread) -> CoreResult<std::path::PathBuf> {
        self.workspace(thread).await
    }

    async fn capabilities(&self) -> CoreResult<Capabilities> {
        let providers = self.0.providers.health_all().await;
        let model_tiers = self
            .0
            .cfg
            .enabled_providers
            .iter()
            .cloned()
            .flat_map(ProviderRegistry::default_models)
            .collect();
        Ok(Capabilities {
            providers,
            model_tiers,
            routing_hints: t3_mcp::default_routing_hints(),
        })
    }

    async fn delegate(
        &self,
        spec: DelegationSpec,
        mode: DelegateMode,
    ) -> CoreResult<DelegatedTask> {
        let (thread, mut ticket) = self.launch_child(spec).await?;
        if matches!(mode, DelegateMode::Wait) {
            let _ = ticket.done.wait_for(|done| *done).await;
            return self.task_status(thread.id).await;
        }
        Ok(DelegatedTask {
            task_id: thread.id,
            child_thread_id: thread.id,
            run_id: ticket.id,
            status: thread.status,
            worktree_path: thread.worktree_path,
            summary: None,
            worktree: None,
            overlaps: Vec::new(),
        })
    }

    async fn task_status(&self, task_id: Uuid) -> CoreResult<DelegatedTask> {
        let thread = self.delegated_thread(task_id).await?;
        let run = self
            .0
            .store
            .list_runs(thread.id)
            .await?
            .into_iter()
            .rev()
            .find(|run| run.ordinal > 0)
            .ok_or_else(|| CoreError::NotFound("delegated run".into()))?;
        let status = match run.status {
            RunStatus::Queued | RunStatus::Running => ThreadStatus::Running,
            _ => thread.status,
        };
        let summary = match run.status {
            RunStatus::Failed | RunStatus::RateLimited => run
                .error_message
                .as_deref()
                .map(|error| {
                    format_delegated_error(
                        thread.model_selection.provider,
                        &thread.model_selection.model,
                        error,
                    )
                })
                .or(self.latest_assistant(thread.id).await?),
            _ => self
                .latest_assistant(thread.id)
                .await?
                .or(run.error_message),
        };
        let (worktree, overlaps) = if let Some(parent_id) = thread.parent_thread_id {
            let (worktrees, overlaps) = self.worktree_changes(parent_id, "delegated").await?;
            (
                worktrees
                    .iter()
                    .find(|change| change.thread_id == thread.id)
                    .cloned(),
                overlaps,
            )
        } else {
            (None, Vec::new())
        };
        Ok(DelegatedTask {
            task_id,
            child_thread_id: thread.id,
            run_id: run.id,
            status,
            worktree_path: thread.worktree_path,
            summary,
            worktree,
            overlaps,
        })
    }

    async fn task_cancel(&self, task_id: Uuid) -> CoreResult<DelegatedTask> {
        self.delegated_thread(task_id).await?;
        self.interrupt(task_id).await?;
        self.task_status(task_id).await
    }

    async fn task_diff(&self, caller_id: Uuid, child_thread_id: Uuid) -> CoreResult<DiffSummary> {
        self.child_worktree_diff(caller_id, child_thread_id, false)
            .await
    }

    async fn task_merge(
        &self,
        caller_id: Uuid,
        child_thread_id: Uuid,
        commit_message: Option<String>,
        cleanup: bool,
    ) -> CoreResult<TaskMergeResult> {
        // Undo-price gate for autonomous agent merges: `no-undo` changes (migrations, secrets,
        // deploy/infra, destructive SQL) require explicit human sign-off via the UI or `t3d merge`.
        let diff = self
            .child_worktree_diff(caller_id, child_thread_id, false)
            .await?;
        let risk = diff.risk.unwrap_or_else(|| classify_diff_risk(&diff.files));
        if risk.tier == UndoTier::NoUndo {
            let paths = if risk.flagged_paths.is_empty() {
                "sensitive changes".to_owned()
            } else {
                risk.flagged_paths.join(", ")
            };
            let reasons = risk.reasons.join("; ");
            return Err(CoreError::Auth(format!(
                "undo-gate (no-undo): autonomous agent merge is blocked for [{paths}] ({reasons}). Escalate to the human to review and merge via the UI or `t3d merge`."
            )));
        }
        let mut merged = self
            .merge_child_worktree(caller_id, child_thread_id, commit_message, cleanup)
            .await?;
        if merged.merged && risk.tier == UndoTier::Cleanup && !risk.flagged_paths.is_empty() {
            merged.summary.push_str(&format!(
                " [undo-gate: cleanup — second-opinion review recommended for: {}]",
                risk.flagged_paths.join(", ")
            ));
        }
        Ok(merged)
    }

    async fn thread_list(
        &self,
        project_id: Option<Uuid>,
        include_archived: bool,
        limit: usize,
    ) -> CoreResult<Vec<Thread>> {
        self.0
            .store
            .list_threads(project_id, include_archived, limit.min(1000))
            .await
    }

    async fn thread_read(
        &self,
        thread_id: Uuid,
        options: t3_mcp::ThreadReadOptions,
    ) -> CoreResult<ThreadRead> {
        let thread = self.0.store.get_thread(thread_id).await?;
        let max_bytes = options
            .max_bytes
            .map(|limit| limit.clamp(256, THREAD_READ_MAX_BYTES))
            .unwrap_or(THREAD_READ_MAX_BYTES);
        let mut warnings = Vec::new();
        if let Some(expected_commit) = options
            .expected_commit
            .as_deref()
            .map(str::trim)
            .filter(|sha| !sha.is_empty())
        {
            let current_head = match self.workspace(&thread).await {
                Ok(workspace) => super::handoff::workspace_head_sha(&workspace).await,
                Err(_) => None,
            };
            if current_head.as_deref().is_some_and(|head| {
                !head.starts_with(expected_commit) && !expected_commit.starts_with(head)
            }) {
                warnings.push("[stale-commit]".to_owned());
            }
        }

        if let Some(item_id) = options.item_id {
            let (offset, total_items) = self
                .sql(move |db| {
                    let total: usize = db.query_row(
                        "SELECT count(*) FROM turn_items WHERE thread_id = ?1",
                        [thread_id.to_string()],
                        |row| row.get(0),
                    )?;
                    let ordinal: Option<i64> =
                        rusqlite::OptionalExtension::optional(db.query_row(
                            "SELECT ordinal FROM turn_items WHERE id = ?1 AND thread_id = ?2",
                            rusqlite::params![item_id.to_string(), thread_id.to_string()],
                            |row| row.get(0),
                        ))?;
                    let Some(ordinal) = ordinal else {
                        return Ok((None, total));
                    };
                    let offset: usize = db.query_row(
                        "SELECT count(*) FROM turn_items WHERE thread_id = ?1 AND ordinal < ?2",
                        rusqlite::params![thread_id.to_string(), ordinal],
                        |row| row.get(0),
                    )?;
                    Ok((Some(offset), total))
                })
                .await?;
            let Some(offset) = offset else {
                if options.expected_hash.is_some() {
                    warnings.push("[missing-item]".to_owned());
                    return pack_thread_read(
                        thread,
                        Vec::new(),
                        false,
                        total_items,
                        max_bytes,
                        warnings,
                    );
                }
                return Err(CoreError::NotFound("turn item".into()));
            };
            let items = self.0.store.list_turn_items(thread_id, 1, offset).await?;
            if let (Some(expected_hash), Some(item)) =
                (options.expected_hash.as_deref(), items.first())
            {
                let actual = super::handoff::item_payload_hash(&item.payload);
                if !actual.starts_with(expected_hash) && !expected_hash.starts_with(&actual) {
                    warnings.push("[mutated-item]".to_owned());
                }
            }
            let mut result = ThreadRead {
                thread,
                items,
                total_items,
                truncated: false,
                original_bytes: 0,
                next_before_ordinal: None,
                warnings,
            };
            result.original_bytes = serialized_json_len(&result)?;
            return Ok(result);
        }

        if let Some(target_ordinal) = options.around_ordinal {
            let (offset, total_items) = self
                .sql(move |db| {
                    let total: usize = db.query_row(
                        "SELECT count(*) FROM turn_items WHERE thread_id = ?1",
                        [thread_id.to_string()],
                        |row| row.get(0),
                    )?;
                    let exists: Option<i64> = rusqlite::OptionalExtension::optional(db.query_row(
                        "SELECT ordinal FROM turn_items WHERE thread_id = ?1 AND ordinal = ?2",
                        rusqlite::params![thread_id.to_string(), target_ordinal],
                        |row| row.get(0),
                    ))?;
                    if exists.is_none() {
                        return Ok((None, total));
                    }
                    let offset: usize = db.query_row(
                        "SELECT count(*) FROM turn_items WHERE thread_id = ?1 AND ordinal < ?2",
                        rusqlite::params![thread_id.to_string(), target_ordinal],
                        |row| row.get(0),
                    )?;
                    Ok((Some(offset), total))
                })
                .await?;
            let Some(offset) = offset else {
                warnings.push("[missing-item]".to_owned());
                return pack_thread_read(
                    thread,
                    Vec::new(),
                    false,
                    total_items,
                    max_bytes,
                    warnings,
                );
            };
            let window = if options.limit == 0 {
                1
            } else {
                options.limit.min(THREAD_READ_MAX_LIMIT)
            };
            let start = offset.saturating_sub(window / 2);
            let items = self
                .0
                .store
                .list_turn_items(thread_id, window, start)
                .await?;
            if let Some(expected_hash) = options.expected_hash.as_deref() {
                match items.iter().find(|item| item.ordinal == target_ordinal) {
                    Some(item) => {
                        let actual = super::handoff::item_payload_hash(&item.payload);
                        if !actual.starts_with(expected_hash) && !expected_hash.starts_with(&actual)
                        {
                            warnings.push("[mutated-item]".to_owned());
                        }
                    }
                    None => warnings.push("[missing-item]".to_owned()),
                }
            }
            let has_more = start > 0;
            return pack_thread_read(thread, items, has_more, total_items, max_bytes, warnings);
        }

        let limit = if options.limit == 0 {
            THREAD_READ_DEFAULT_LIMIT
        } else {
            options.limit.min(THREAD_READ_MAX_LIMIT)
        };
        let (items, has_more, total_items) = self
            .0
            .store
            .list_turn_items_page(thread_id, limit, options.before_ordinal)
            .await?;
        pack_thread_read(thread, items, has_more, total_items, max_bytes, warnings)
    }

    async fn thread_send(
        &self,
        thread_id: Uuid,
        prompt: String,
        behavior: Option<FollowUpBehavior>,
    ) -> CoreResult<Uuid> {
        self.send(
            thread_id,
            Message {
                prompt,
                behavior,
                ..Default::default()
            },
            false,
        )
        .await
    }

    async fn thread_fork(&self, thread_id: Uuid, options: ForkOptions) -> CoreResult<Thread> {
        self.fork_thread(thread_id, options).await
    }

    async fn orch_stats(&self) -> CoreResult<Vec<OrchModelStat>> {
        crate::orchestration_stats(&self.0.cfg).await
    }
}

pub(crate) const THREAD_READ_MAX_BYTES: usize = 8_192;
const THREAD_READ_DEFAULT_LIMIT: usize = 20;
const THREAD_READ_MAX_LIMIT: usize = 100;
const THREAD_READ_FIELD_MAX_CHARS: usize = 400;

fn serialized_json_len(value: &ThreadRead) -> CoreResult<usize> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|error| CoreError::Internal(error.to_string()))
}

fn pack_thread_read(
    thread: Thread,
    items: Vec<t3_core::TurnItem>,
    has_more: bool,
    total_items: usize,
    max_bytes: usize,
    warnings: Vec<String>,
) -> CoreResult<ThreadRead> {
    let next_before = if has_more {
        items.first().map(|item| item.ordinal)
    } else {
        None
    };
    let mut response = ThreadRead {
        thread,
        items,
        total_items,
        truncated: false,
        original_bytes: 0,
        next_before_ordinal: next_before,
        warnings,
    };
    let original_bytes = serialized_json_len(&response)?;
    response.original_bytes = original_bytes;
    if serialized_json_len(&response)? <= max_bytes {
        return Ok(response);
    }

    response.truncated = true;
    for item in &mut response.items {
        compress_turn_item(item, THREAD_READ_FIELD_MAX_CHARS);
    }
    if serialized_json_len(&response)? <= max_bytes {
        return Ok(response);
    }

    while response.items.len() > 1 && serialized_json_len(&response)? > max_bytes {
        response.items.remove(0);
        response.next_before_ordinal = response.items.first().map(|item| item.ordinal);
    }
    if serialized_json_len(&response)? <= max_bytes {
        return Ok(response);
    }

    if let Some(last) = response.items.first_mut() {
        last.summary = last.summary.as_deref().map(|s| truncate_head_tail(s, 80));
        last.payload = serde_json::json!({
            "truncated": true,
            "item_id": last.id,
            "hint": "refetch full payload with thread_read(item_id=...)"
        });
    }
    if serialized_json_len(&response)? > max_bytes {
        response.items.clear();
    }
    Ok(response)
}

fn compress_turn_item(item: &mut t3_core::TurnItem, max_field_chars: usize) {
    if let Some(summary) = item.summary.as_deref()
        && summary.chars().count() > 160
    {
        item.summary = Some(truncate_head_tail(summary, 160));
    }
    let item_id = item.id;
    let payload = &mut item.payload;
    match item.kind {
        t3_core::TurnItemKind::CommandExecution => {
            if let Some(obj) = payload.as_object_mut() {
                let mut changed = false;
                for key in ["output", "stdout", "stderr"] {
                    if let Some(text) = obj.get(key).and_then(|v| v.as_str())
                        && text.chars().count() > max_field_chars
                    {
                        let excerpt =
                            crate::verify::extract_diagnostic_excerpt(text, max_field_chars);
                        obj.insert(key.to_owned(), serde_json::Value::String(excerpt));
                        changed = true;
                    }
                }
                if changed {
                    obj.insert("truncated".to_owned(), serde_json::Value::Bool(true));
                    obj.insert(
                        "refetch_item_id".to_owned(),
                        serde_json::Value::String(item_id.to_string()),
                    );
                }
            }
        }
        t3_core::TurnItemKind::ToolResult => {
            if let Some(obj) = payload.as_object_mut() {
                let mut changed = false;
                for key in ["output", "content", "text", "result", "error"] {
                    if let Some(text) = obj.get(key).and_then(|v| v.as_str())
                        && text.chars().count() > max_field_chars
                    {
                        let compact = truncate_head_tail(text, max_field_chars);
                        obj.insert(key.to_owned(), serde_json::Value::String(compact));
                        changed = true;
                    }
                }
                if changed {
                    obj.insert("truncated".to_owned(), serde_json::Value::Bool(true));
                    obj.insert(
                        "refetch_item_id".to_owned(),
                        serde_json::Value::String(item_id.to_string()),
                    );
                }
            }
        }
        _ => {
            if let Some(obj) = payload.as_object_mut() {
                let mut changed = false;
                let keys: Vec<String> = obj.keys().cloned().collect();
                for key in keys {
                    if let Some(text) = obj.get(&key).and_then(|v| v.as_str())
                        && text.chars().count() > max_field_chars
                    {
                        let compact = truncate_head_tail(text, max_field_chars);
                        obj.insert(key, serde_json::Value::String(compact));
                        changed = true;
                    }
                }
                if changed {
                    obj.insert("truncated".to_owned(), serde_json::Value::Bool(true));
                    obj.insert(
                        "refetch_item_id".to_owned(),
                        serde_json::Value::String(item_id.to_string()),
                    );
                }
            } else if let Some(text) = payload.as_str()
                && text.chars().count() > max_field_chars
            {
                *payload = serde_json::json!({
                    "text": truncate_head_tail(text, max_field_chars),
                    "truncated": true,
                    "refetch_item_id": item_id
                });
            }
        }
    }
}

fn truncate_head_tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    const SEP: &str = "…[truncated]…";
    let sep_chars = SEP.chars().count();
    if max_chars <= sep_chars + 2 {
        return text.chars().take(max_chars).collect();
    }
    let budget = max_chars - sep_chars;
    let head_len = budget / 2;
    let tail_len = budget - head_len;
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text.chars().skip(count - tail_len).collect();
    format!("{head}{SEP}{tail}")
}
