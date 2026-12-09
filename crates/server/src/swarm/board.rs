use super::{
    MAX_MESSAGE_BYTES, MAX_WAKE_DEPTH, live_member, valid_name, validate_text,
    wake::{WakeDelivery, queued_message},
};
use crate::{
    coordinator::{BoardGuard, RunCoordinator, ThreadGuard},
    threads::CreateThread,
};
use chrono::Utc;
use std::path::Path;
use t3_core::*;
use t3_mcp::SwarmReadMessage;
use t3_providers::ProviderRegistry;
use tokio::sync::watch;
use uuid::Uuid;

const READ_MESSAGE_MAX_CHARS: usize = 2_000;

impl RunCoordinator {
    pub(crate) async fn get_board(
        &self,
        thread_id: Uuid,
    ) -> CoreResult<Option<SwarmBoardSnapshot>> {
        self.0.store.get_swarm_board_by_thread(thread_id).await
    }

    pub(super) async fn require_board(&self, thread_id: Uuid) -> CoreResult<SwarmBoardSnapshot> {
        self.get_board(thread_id)
            .await?
            .ok_or_else(|| CoreError::NotFound("swarm board".into()))
    }

    pub(super) async fn lock_board(&self, thread_id: Uuid) -> CoreResult<BoardGuard> {
        let board = self.require_board(thread_id).await?;
        Ok(self.lock_board_by_id(board.board_id).await)
    }

    pub(crate) async fn ensure_board(&self, thread: &Thread) -> CoreResult<()> {
        if self.get_board(thread.id).await?.is_none() {
            let board = self.0.store.ensure_swarm_board(thread.clone()).await?;
            self.emit_board(&board);
        }
        Ok(())
    }

    pub(super) fn emit_board(&self, board: &SwarmBoardSnapshot) {
        self.emit(WsServerMessage::SwarmUpdated {
            thread_id: board.coordinator_thread_id,
            board: board.clone(),
        });
    }

    pub(crate) async fn swarm_state(
        &self,
        thread_id: Uuid,
        state: SwarmMemberState,
    ) -> CoreResult<()> {
        if self
            .0
            .store
            .update_swarm_member_state(thread_id, state)
            .await?
        {
            self.emit_board(&self.require_board(thread_id).await?);
        }
        Ok(())
    }

    pub(super) async fn effective_thread(&self, id: Uuid) -> CoreResult<Thread> {
        let mut thread = self.0.store.get_thread(id).await?;
        if let Some(run) = self.active().get(&id) {
            thread.runtime_mode = thread.runtime_mode.min(run.runtime_mode);
            if run.interaction_mode == InteractionMode::Plan {
                thread.interaction_mode = InteractionMode::Plan;
            }
        }
        Ok(thread)
    }

    pub(crate) async fn add_worker(
        &self,
        caller: Uuid,
        spec: SwarmWorkerSpec,
        from_agent: bool,
    ) -> CoreResult<SwarmMember> {
        let board_guard = self.lock_board(caller).await?;
        let guard = board_guard.lock_thread(caller).await;
        self.add_worker_locked(&guard, caller, spec, from_agent)
            .await
    }

    pub(super) async fn add_worker_locked(
        &self,
        guard: &ThreadGuard,
        caller_id: Uuid,
        spec: SwarmWorkerSpec,
        from_agent: bool,
    ) -> CoreResult<SwarmMember> {
        debug_assert_eq!(guard.id, caller_id);
        self.ensure_accepting_runs()?;
        if !valid_name(&spec.name) || matches!(spec.name.as_str(), "all" | "coordinator" | "user") {
            return Err(CoreError::InvalidArgument(
                "invalid swarm worker name".into(),
            ));
        }
        if spec.brief.trim().is_empty() {
            return Err(CoreError::InvalidArgument("swarm brief is required".into()));
        }
        if spec.role == SwarmWorkerRole::Reviewer && spec.isolation == IsolationMode::Worktree {
            return Err(CoreError::InvalidArgument(
                "a reviewer cannot run in a worktree".into(),
            ));
        }

        let store = &self.0.store;
        let board = self.require_board(caller_id).await?;
        let actor = live_member(&board, caller_id)?;
        if from_agent && actor.role != SwarmRole::Coordinator {
            return Err(CoreError::InvalidArgument(
                "only the swarm coordinator can add workers".into(),
            ));
        }
        if board.members.iter().any(|member| member.name == spec.name) {
            return Err(CoreError::InvalidArgument(
                "swarm name is already in use".into(),
            ));
        }
        let _ = self.ensure_deliveries_loaded(caller_id).await;
        let depth = self.wake_depth(caller_id);
        if depth >= MAX_WAKE_DEPTH {
            return Err(CoreError::InvalidArgument(
                "maximum swarm wake depth reached".into(),
            ));
        }
        let caller = self.effective_thread(caller_id).await?;
        let parent = store.get_thread(board.coordinator_thread_id).await?;
        if !can_dispatch(&caller, &parent) {
            return Err(CoreError::InvalidArgument(
                "swarm coordinator exceeds caller permissions or is archived".into(),
            ));
        }
        let model_selection = worker_model(
            &parent.model_selection,
            spec.provider.clone().map(Into::into),
            spec.model.clone(),
            spec.effort.clone(),
            &spec.name,
            &spec.brief,
        )?;
        let desktop = model_selection.provider == ProviderId::GeminiApp;
        let isolation = if desktop {
            IsolationMode::Shared
        } else {
            spec.isolation
        };
        let text = format!("@{} {}", spec.name, spec.brief);
        let text = if desktop {
            crate::gemini_app::validate_prompt(&spec.brief)?;
            t3_maki::cap_section_utf8(&text, MAX_MESSAGE_BYTES).0
        } else {
            validate_text(&text)?;
            text
        };
        if parent.interaction_mode == InteractionMode::Plan && isolation == IsolationMode::Worktree
        {
            return Err(CoreError::InvalidArgument(
                "a plan thread cannot delegate to a worktree".into(),
            ));
        }
        if let Some((hold, _)) = self.0.holds.blocking(&model_selection, None) {
            return Err(CoreError::Provider(t3_providers::format_worker_error(
                t3_providers::FailureClass::UsageLimit,
                hold.provider,
                hold.model.as_deref().unwrap_or(&model_selection.model),
                Some(&hold.until.to_rfc3339()),
                &hold.reason,
            )));
        }
        let interaction_mode = if spec.role == SwarmWorkerRole::Reviewer {
            InteractionMode::Plan
        } else {
            parent.interaction_mode
        };
        let worker_guard = self.lock_thread(Uuid::new_v4()).await;
        let worker = self
            .new_thread_locked(
                &worker_guard,
                CreateThread {
                    project_id: parent.project_id,
                    title: spec.name.clone(),
                    model_selection: Some(model_selection.clone()),
                    runtime_mode: parent.runtime_mode,
                    interaction_mode,
                    isolation,
                    base_ref: None,
                },
                Some((&parent, "swarm-worker")),
            )
            .await?;
        let member = SwarmMember {
            board_id: board.board_id,
            name: spec.name,
            thread_id: worker.id,
            provider: model_selection.provider,
            model: model_selection.model,
            effort: model_selection.effort,
            state: SwarmMemberState::Working,
            role: spec.role.into(),
            last_read_seq: board.head_seq,
            created_at: Utc::now(),
        };
        let caller_run_id = self.active().get(&caller_id).map(|run| run.id);
        let result = async {
            store.upsert_swarm_member(member.clone()).await?;
            let post = store
                .append_swarm_message_with_run(
                    board.board_id,
                    actor.name.clone(),
                    text,
                    vec![member.name.clone()],
                    caller_run_id,
                )
                .await?;
            let prompt = if desktop {
                spec.brief
            } else {
                format!("Your swarm brief from {}:\n{}", actor.name, spec.brief)
            };
            let run_id = self
                .send_locked(
                    &worker_guard,
                    worker.clone(),
                    queued_message(prompt),
                    depth + 1,
                    false,
                )
                .await?;
            self.record_delivery(
                worker.id,
                WakeDelivery {
                    run_id,
                    from: board.head_seq,
                    to: post.seq,
                    redeliveries: 0,
                    wake_depth: depth + 1,
                    mode_ceiling: None,
                },
            )
            .await?;
            CoreResult::Ok(())
        }
        .await;
        if let Err(error) = result {
            if !self.active().contains_key(&worker.id) {
                self.discard_thread(&worker).await;
                if isolation == IsolationMode::Worktree
                    && let Some(path) = &worker.worktree_path
                    && let Ok(workspace) = self.workspace(&parent).await
                {
                    let _ = self.0.git.remove_worktree(&workspace, path).await;
                }
            }
            return Err(error);
        }
        self.emit_board(&self.require_board(worker.id).await?);
        Ok(member)
    }

    pub(crate) async fn read_board(
        &self,
        thread_id: Uuid,
        since_seq: Option<i64>,
        limit: usize,
        seq: Option<i64>,
    ) -> CoreResult<Vec<SwarmReadMessage>> {
        let board = self.require_board(thread_id).await?;
        let messages = if let Some(seq) = seq {
            if seq <= 0 {
                Vec::new()
            } else {
                self.0
                    .store
                    .list_swarm_messages(board.board_id, seq - 1, 1)
                    .await?
                    .into_iter()
                    .filter(|message| message.seq == seq)
                    .collect()
            }
        } else {
            let since_seq = since_seq.unwrap_or_else(|| {
                board
                    .members
                    .iter()
                    .find(|member| member.thread_id == thread_id)
                    .map_or(0, |member| member.last_read_seq)
            });
            self.0
                .store
                .list_swarm_messages(board.board_id, since_seq.max(0), limit.min(200))
                .await?
        };
        Ok(messages
            .into_iter()
            .map(|message| read_message(message, seq.is_none()))
            .collect())
    }

    pub(crate) async fn kill_worker(
        &self,
        caller_id: Uuid,
        name: &str,
        from_agent: bool,
    ) -> CoreResult<SwarmBoardSnapshot> {
        let done = {
            let board_guard = self.lock_board(caller_id).await?;
            let guard = board_guard.lock_thread(caller_id).await;
            self.kill_worker_locked(&guard, caller_id, name, from_agent)
                .await?
        };
        if let Some(mut done) = done {
            let _ = done.wait_for(|completed| *completed).await;
        }
        self.require_board(caller_id).await
    }

    pub(super) async fn kill_worker_locked(
        &self,
        guard: &ThreadGuard,
        caller_id: Uuid,
        name: &str,
        from_agent: bool,
    ) -> CoreResult<Option<tokio::sync::watch::Receiver<bool>>> {
        let board = self.require_board(caller_id).await?;
        let member = board
            .members
            .iter()
            .find(|member| member.name == name && member.role != SwarmRole::Coordinator)
            .ok_or_else(|| CoreError::NotFound("swarm worker".into()))?;
        if from_agent {
            let caller = live_member(&board, caller_id)?;
            let actor = self.effective_thread(caller_id).await?;
            let target = self.0.store.get_thread(member.thread_id).await?;
            if caller.role != SwarmRole::Coordinator || !can_dispatch(&actor, &target) {
                return Err(CoreError::InvalidArgument(
                    "caller lacks permission to kill this worker".into(),
                ));
            }
        }
        let thread_id = member.thread_id;
        let target;
        let guard = if guard.id == thread_id {
            guard
        } else {
            target = self.lock_thread(thread_id).await;
            &target
        };
        self.swarm_state(thread_id, SwarmMemberState::Killed)
            .await?;
        let done = self.interrupt_locked(guard).await?;
        self.0
            .store
            .update_thread_status(thread_id, ThreadStatus::Interrupted)
            .await?;
        self.emit(WsServerMessage::ThreadStatusChanged {
            thread_id,
            status: ThreadStatus::Interrupted,
        });
        self.cleanup_killed_worktree(&board, thread_id, done.clone())
            .await;
        Ok(done)
    }

    /// Best-effort removal of a killed worker's own worktree, deferred until its run settles.
    /// Shared-isolation workers reuse the coordinator's worktree path, so they are skipped.
    async fn cleanup_killed_worktree(
        &self,
        board: &SwarmBoardSnapshot,
        thread_id: Uuid,
        done: Option<watch::Receiver<bool>>,
    ) {
        let worker = match self.0.store.get_thread(thread_id).await {
            Ok(thread) => thread,
            Err(error) => {
                tracing::warn!(%error, %thread_id, "Could not load killed worker for worktree cleanup");
                return;
            }
        };
        let coordinator = match self.0.store.get_thread(board.coordinator_thread_id).await {
            Ok(thread) => thread,
            Err(error) => {
                tracing::warn!(%error, "Could not load coordinator for worktree cleanup");
                return;
            }
        };
        let Some(path) = worker
            .worktree_path
            .filter(|path| coordinator.worktree_path.as_ref() != Some(path))
        else {
            return;
        };
        let coordinator = self.clone();
        let project_id = worker.project_id;
        let board_id = board.board_id;
        tokio::spawn(async move {
            if let Some(mut done) = done {
                let _ = done.wait_for(|completed| *completed).await;
            }
            let note = {
                let _thread = coordinator.lock_thread(thread_id).await;
                if coordinator.active().contains_key(&thread_id) {
                    Some("Kept worker worktree: worker is running again".into())
                } else {
                    coordinator.remove_worker_worktree(project_id, &path).await
                }
            };
            if let Some(text) = note {
                coordinator
                    .post_cleanup_note(board_id, thread_id, text)
                    .await;
            }
        });
    }

    async fn post_cleanup_note(&self, board_id: Uuid, thread_id: Uuid, text: String) {
        let _board = self.lock_board_by_id(board_id).await;
        let posted = self
            .0
            .store
            .append_swarm_message(board_id, "system".into(), text, Vec::new())
            .await;
        if posted.is_ok()
            && let Ok(board) = self.require_board(thread_id).await
        {
            self.emit_board(&board);
        }
    }

    /// Returns a board note when the worktree was snapshotted or had to be kept.
    /// `remove_worktree` saves uncommitted work under `refs/t3/snapshots/` first.
    async fn remove_worker_worktree(&self, project_id: Uuid, path: &Path) -> Option<String> {
        let workspace = match self.0.store.get_project(project_id).await {
            Ok(project) => project.workspace_root,
            Err(error) => {
                tracing::warn!(%error, %project_id, "Could not load project for worktree cleanup");
                return None;
            }
        };
        match self.0.git.remove_worktree(&workspace, path).await {
            Ok(snapshot) => snapshot.map(|snapshot| {
                format!("Killed worker's uncommitted changes were saved as {snapshot}")
            }),
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "Kept killed worker worktree");
                Some(format!(
                    "Kept killed worker worktree {}: {error}",
                    path.display()
                ))
            }
        }
    }
}

fn read_message(message: SwarmMessage, truncate: bool) -> SwarmReadMessage {
    let truncated = truncate && message.text.chars().count() > READ_MESSAGE_MAX_CHARS;
    let text = if truncated {
        message.text.chars().take(READ_MESSAGE_MAX_CHARS).collect()
    } else {
        message.text
    };
    SwarmReadMessage {
        seq: message.seq,
        board_id: message.board_id,
        sender: message.sender,
        text,
        mentions: message.mentions,
        created_at: message.created_at,
        truncated,
    }
}

pub(super) fn can_dispatch(caller: &Thread, target: &Thread) -> bool {
    !caller.archived
        && !target.archived
        && target.runtime_mode <= caller.runtime_mode
        && (caller.interaction_mode != InteractionMode::Plan
            || target.interaction_mode == InteractionMode::Plan)
}

fn default_worker_effort(provider: &ProviderId, worker_name: &str, brief: &str) -> Option<String> {
    let combined = format!("{worker_name} {brief}").to_ascii_lowercase();
    let light_role = [
        "review",
        "inspect",
        "audit",
        "investigat",
        "research",
        "explor",
        "search",
        "read",
        "doc",
        "summar",
        "調査",
        "レビュー",
        "確認",
        "要約",
    ]
    .iter()
    .any(|keyword| combined.contains(keyword));
    let level = match provider {
        ProviderId::Claude | ProviderId::Codex | ProviderId::OpenCode => {
            if light_role {
                "low"
            } else {
                "medium"
            }
        }
        ProviderId::GeminiApp => {
            if light_role {
                "low"
            } else {
                "standard"
            }
        }
        // Antigravity model IDs can already encode the effort.
        ProviderId::Antigravity | ProviderId::Mock | ProviderId::Unknown(_) => return None,
    };
    Some(level.to_owned())
}

pub(super) fn worker_model(
    default: &ModelSelection,
    provider: Option<ProviderId>,
    model: Option<String>,
    effort: Option<String>,
    worker_name: &str,
    brief: &str,
) -> CoreResult<ModelSelection> {
    let provider = provider.unwrap_or(default.provider.clone());
    let model = match model {
        Some(model) => model,
        None if provider == default.provider => default.model.clone(),
        None => ProviderRegistry::default_models(provider.clone())
            .into_iter()
            .next()
            .map(|model| model.id)
            .ok_or_else(|| {
                CoreError::InvalidArgument(format!(
                    "provider '{}' has no default model; specify a model",
                    provider.as_str()
                ))
            })?,
    };
    let inherit = provider == default.provider && model == default.model;
    let explicit_effort = effort
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let effort = explicit_effort.or_else(|| default_worker_effort(&provider, worker_name, brief));
    Ok(ModelSelection {
        provider,
        model,
        effort,
        agent: inherit.then(|| default.agent.clone()).flatten(),
    })
}
