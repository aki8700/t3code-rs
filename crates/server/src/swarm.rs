use crate::{
    coordinator::{Message, RunCoordinator, ThreadGuard},
    threads::CreateThread,
};
use chrono::Utc;
use serde::Deserialize;
use std::{collections::HashMap, fmt::Write, path::Path};
use t3_core::*;
use t3_mcp::{SwarmPostResult, SwarmReadMessage};
use t3_providers::{ProviderRegistry, format_delegated_error};
use t3_store::SwarmWakeDeliveryRow;
use tokio::sync::watch;
use uuid::Uuid;

const MAX_WAKE_DEPTH: u8 = 8;
const MAX_MESSAGE_BYTES: usize = 4096;
const WAKE_BATCH: usize = 16;
const MAX_WAKE_REDELIVERIES: u8 = 1;
const ENDED_ERROR_CHARS: usize = 200;
const PARTIAL_SUMMARY_MAX_CHARS: usize = 400;
const READ_MESSAGE_MAX_CHARS: usize = 2_000;

/// Board posts `(from, to]` handed to a run that has not finished yet, per member thread.
/// The member's `last_read_seq` advances only when that run completes, so a failed or
/// cancelled run leaves its posts unread for the next wake (at-least-once delivery).
/// Mirrored to SQLite (`swarm_wake_deliveries`) so restarts recover pending deliveries.
pub(crate) type WakeDeliveries = std::sync::Mutex<HashMap<Uuid, Vec<WakeDelivery>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WakeDelivery {
    run_id: Uuid,
    from: i64,
    to: i64,
    redeliveries: u8,
    wake_depth: u8,
    mode_ceiling: Option<(RuntimeMode, InteractionMode)>,
}

impl WakeDelivery {
    fn to_row(self, thread_id: Uuid) -> SwarmWakeDeliveryRow {
        SwarmWakeDeliveryRow {
            thread_id,
            run_id: self.run_id,
            from_seq: self.from,
            to_seq: self.to,
            redeliveries: self.redeliveries,
            wake_depth: self.wake_depth,
            mode_ceiling: self.mode_ceiling,
        }
    }

    fn from_row(row: SwarmWakeDeliveryRow) -> Self {
        Self {
            run_id: row.run_id,
            from: row.from_seq,
            to: row.to_seq,
            redeliveries: row.redeliveries,
            wake_depth: row.wake_depth,
            mode_ceiling: row.mode_ceiling,
        }
    }
}

fn append_live_members(out: &mut String, board: &SwarmBoardSnapshot) {
    out.push_str("Members: ");
    let mut first = true;
    for member in board
        .members
        .iter()
        .filter(|member| member.state != "killed")
    {
        if !first {
            out.push_str(", ");
        }
        first = false;
        write!(out, "{} ({})", member.name, member.state).expect("write to String");
    }
    out.push('\n');
}

fn append_resumed_members(out: &mut String, board: &SwarmBoardSnapshot, thread_id: Uuid) {
    let workers = board
        .members
        .iter()
        .filter(|member| {
            member.role != "coordinator"
                && member.state != "killed"
                && member.thread_id != thread_id
        })
        .collect::<Vec<_>>();
    let active = workers
        .iter()
        .filter(|member| member.state != "waiting")
        .copied()
        .collect::<Vec<_>>();
    let waiting = workers.len() - active.len();
    if active.is_empty() {
        writeln!(
            out,
            "Members: {waiting} workers are waiting. Use swarm_status to see their names."
        )
        .expect("write to String");
    } else {
        out.push_str("Active member updates: ");
        for (index, member) in active.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            write!(out, "{} ({})", member.name, member.state).expect("write to String");
        }
        writeln!(
            out,
            "; {waiting} other workers are waiting. Use swarm_status to see the full roster."
        )
        .expect("write to String");
    }
}

pub(crate) fn is_swarm_command(prompt: &str) -> bool {
    prompt.split_whitespace().next() == Some("/swarm")
}

#[derive(Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub(crate) enum Action {
    #[serde(rename = "swarm_add_worker")]
    Add(SwarmWorkerSpec),
    #[serde(rename = "swarm_post_message")]
    Post { text: String },
    #[serde(rename = "swarm_kill_worker")]
    Kill { name: String },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SwarmPromptOptions {
    pub(crate) omit_mcp_fallback: bool,
    pub(crate) omit_resumed_roster: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SwarmPromptSections {
    pub(crate) static_prefix: Option<String>,
    pub(crate) identity_header: Option<String>,
    pub(crate) dynamic_suffix: Option<String>,
    pub(crate) sent_roster_hash: Option<String>,
}

/// Single rollback-friendly guard for omitting text `T3_SWARM_ACTION` fallback instructions.
/// Fallback instructions are omitted only when Swarm MCP is injected, auto-approved for the
/// provider/mode without prompting, and the preceding run did not fail with an MCP error.
pub(crate) fn can_omit_mcp_fallback(
    provider: &ProviderId,
    runtime_mode: RuntimeMode,
    interaction_mode: InteractionMode,
    mcp_injected: bool,
    previous_mcp_error: bool,
) -> bool {
    if !mcp_injected || previous_mcp_error || interaction_mode == InteractionMode::Plan {
        return false;
    }
    match provider {
        ProviderId::Claude => matches!(
            runtime_mode,
            RuntimeMode::FullAccess | RuntimeMode::AutoAcceptEdits
        ),
        ProviderId::Codex | ProviderId::OpenCode => runtime_mode == RuntimeMode::FullAccess,
        // agy loads t3rs from its own registry, so T3 cannot assume the tools exist.
        ProviderId::Antigravity
        | ProviderId::GeminiApp
        | ProviderId::Mock
        | ProviderId::Unknown(_) => false,
    }
}

pub(crate) fn previous_run_had_mcp_error(previous_run: Option<&Run>) -> bool {
    let Some(run) = previous_run else {
        return false;
    };
    if run.status != RunStatus::Failed {
        return false;
    }
    run.error_message.as_deref().is_some_and(|message| {
        let lower = message.to_ascii_lowercase();
        lower.contains("mcp") || lower.contains("t3rs") || lower.contains("connection")
    })
}

pub(crate) fn swarm_roster_hash(roster: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in roster.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

pub(crate) fn resumed_roster_text(board: &SwarmBoardSnapshot, thread_id: Uuid) -> String {
    let mut out = String::new();
    append_resumed_members(&mut out, board, thread_id);
    out
}

/// Assembles a turn prompt in cache-friendly prefix order:
/// `Project instructions` (static) -> `Swarm static role instructions` -> `Handoff` (semi-dynamic)
/// -> `member identity + Current request / brief` (dynamic) -> `Members` (dynamic tail).
pub(crate) fn assemble_turn_prompt(
    project_instructions: Option<&str>,
    swarm_sections: Option<&SwarmPromptSections>,
    handoff: Option<&str>,
    request_prompt: &str,
    claude_slash: bool,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(instructions) = project_instructions.filter(|s| !s.trim().is_empty()) {
        parts.push(format!("Project instructions:\n{instructions}"));
    }
    if let Some(prefix) = swarm_sections
        .and_then(|s| s.static_prefix.as_deref())
        .filter(|s| !s.is_empty())
    {
        parts.push(prefix.trim_end_matches('\n').to_owned());
    }
    if let Some(handoff) = handoff.filter(|s| !s.is_empty()) {
        parts.push(handoff.to_owned());
    }
    let identity = swarm_sections.and_then(|s| s.identity_header.as_deref());
    let dynamic_body = if claude_slash {
        identity.map(str::to_owned)
    } else if handoff.is_some() {
        Some(match identity {
            Some(id) => format!("{id}\nCurrent request:\n{request_prompt}"),
            None => format!("Current request:\n{request_prompt}"),
        })
    } else {
        Some(match identity {
            Some(id) => format!("{id}\n{request_prompt}"),
            None => request_prompt.to_owned(),
        })
    };
    if let Some(body) = dynamic_body.filter(|s| !s.is_empty()) {
        parts.push(body);
    }
    if let Some(suffix) = swarm_sections
        .and_then(|s| s.dynamic_suffix.as_deref())
        .filter(|s| !s.is_empty())
    {
        parts.push(suffix.trim_end_matches('\n').to_owned());
    }
    parts.join("\n\n")
}

pub(crate) struct SwarmTurn {
    pub(crate) board_id: Uuid,
    gemini_worker: bool,
    pub(crate) worker_name: Option<String>,
    marker: Option<String>,
}

impl SwarmTurn {
    #[cfg(test)]
    pub(crate) fn prepare(
        board: &SwarmBoardSnapshot,
        thread_id: Uuid,
        provider: ProviderId,
        resumed: bool,
        prompt: &mut String,
    ) -> CoreResult<Self> {
        Self::prepare_with_options(
            board,
            thread_id,
            provider,
            resumed,
            SwarmPromptOptions::default(),
            prompt,
        )
    }

    #[cfg(test)]
    pub(crate) fn prepare_with_options(
        board: &SwarmBoardSnapshot,
        thread_id: Uuid,
        provider: ProviderId,
        resumed: bool,
        options: SwarmPromptOptions,
        prompt: &mut String,
    ) -> CoreResult<Self> {
        let (turn, sections) =
            Self::prepare_sections(board, thread_id, provider, resumed, options)?;
        *prompt = assemble_turn_prompt(None, Some(&sections), None, prompt, false);
        Ok(turn)
    }

    pub(crate) fn prepare_sections(
        board: &SwarmBoardSnapshot,
        thread_id: Uuid,
        provider: ProviderId,
        resumed: bool,
        options: SwarmPromptOptions,
    ) -> CoreResult<(Self, SwarmPromptSections)> {
        let member = live_member(board, thread_id)?;
        let marker = (!matches!(provider, ProviderId::Mock | ProviderId::GeminiApp))
            .then(|| format!("T3_SWARM_ACTION {}", board.board_id));
        let turn = Self {
            board_id: board.board_id,
            gemini_worker: provider == ProviderId::GeminiApp && member.role == "worker",
            worker_name: (member.role != "coordinator").then(|| member.name.clone()),
            marker,
        };
        if provider == ProviderId::GeminiApp {
            return Ok((turn, SwarmPromptSections::default()));
        }
        if resumed {
            let mut suffix = format!("Swarm board {} ({}).\n", board.board_id, member.name);
            let sent_roster_hash = if turn.marker.is_some() {
                let roster = resumed_roster_text(board, thread_id);
                let hash = swarm_roster_hash(&roster);
                if !options.omit_resumed_roster {
                    suffix.push_str(&roster);
                }
                Some(hash)
            } else {
                None
            };
            return Ok((
                turn,
                SwarmPromptSections {
                    static_prefix: None,
                    identity_header: None,
                    dynamic_suffix: Some(suffix),
                    sent_roster_hash,
                },
            ));
        }
        let coordinator = member.role == "coordinator";
        let report = format!(
            "Work on the assigned brief. Prefer code_index, code_slice, and code_grep over reading whole large files. When finished or blocked, call swarm_post_message once with text starting with @coordinator [done] followed by result:, verified: (commands run and their outcome, or not verified), blockers: and files:. Send one post within the limit of {MAX_MESSAGE_BYTES} bytes (about 1300 Japanese characters); write longer details to a file and list its path. End your turn after posting. Reply to subsequent updates only when you have new information."
        );
        let lead = format!(
            "Coordinate work using swarm_status, swarm_add_worker, swarm_post_message, swarm_read_board and swarm_kill_worker. Run independent slices in parallel with separate worker contexts. Each brief states the objective, the output expected, boundaries (files or scope the worker owns), an effort budget and a stop condition. When a worker ends without reporting or repeats a result, change the brief or model, or stop it, instead of resending the same request. Keep passed work frozen, and escalate no-undo merges (migrations/secrets/deploy) to the human. Mentions wake the named member. After assigning work, end your turn and wait for results addressed to @coordinator. Each brief and post has a limit of {MAX_MESSAGE_BYTES} bytes (about 1300 Japanese characters); put a longer brief in a file and send its path."
        );
        let instructions = if coordinator { lead } else { report };
        let mut static_prefix = format!("Swarm board {}.\n{instructions}\n", board.board_id);
        let mut dynamic_suffix = None;
        if let Some(marker) = &turn.marker {
            if !options.omit_mcp_fallback {
                let examples = if coordinator {
                    r#"{"tool":"swarm_add_worker","name":"reviewer","brief":"Review the changes"}
{"tool":"swarm_post_message","text":"@reviewer Focus on error handling"}
{"tool":"swarm_kill_worker","name":"reviewer"}"#
                } else {
                    r#"{"tool":"swarm_post_message","text":"@coordinator [done] result: ... verified: ... blockers: none files: ..."}"#
                };
                static_prefix.push_str("When swarm MCP is unavailable or requires approval, return plain action lines at the end of your response. The daemon runs those actions after the turn. Use only the lines needed, with your own arguments, and only one method per action.\n");
                for example in examples.lines() {
                    writeln!(static_prefix, "{marker} {example}").expect("write to String");
                }
            }
            let mut roster = String::new();
            append_live_members(&mut roster, board);
            dynamic_suffix = Some(roster);
        }
        Ok((
            turn,
            SwarmPromptSections {
                static_prefix: Some(static_prefix),
                identity_header: Some(format!("You are {}.", member.name)),
                dynamic_suffix,
                sent_roster_hash: None,
            },
        ))
    }

    pub(crate) fn actions(&self, output: &str) -> Vec<Action> {
        if self.gemini_worker {
            // Only the coordinator is addressed. The verbatim answer is kept on the thread.
            let report = format!("@coordinator [done] {}", output.replace('@', "＠"));
            return vec![Action::Post {
                text: t3_maki::cap_section_utf8(&report, MAX_MESSAGE_BYTES).0,
            }];
        }
        let Some(marker) = &self.marker else {
            return Vec::new();
        };
        let mut actions = output
            .lines()
            .rev()
            .filter(|line| !line.trim().is_empty())
            .map_while(|line| line.strip_prefix(marker)?.strip_prefix(' '))
            .take(8)
            .filter_map(|action| serde_json::from_str(action).ok())
            .collect::<Vec<_>>();
        actions.reverse();
        actions
    }
}

impl RunCoordinator {
    pub(crate) async fn get_board(
        &self,
        thread_id: Uuid,
    ) -> CoreResult<Option<SwarmBoardSnapshot>> {
        self.0.store.get_swarm_board_by_thread(thread_id).await
    }

    async fn require_board(&self, thread_id: Uuid) -> CoreResult<SwarmBoardSnapshot> {
        self.get_board(thread_id)
            .await?
            .ok_or_else(|| CoreError::NotFound("swarm board".into()))
    }

    async fn lock_board(
        &self,
        thread_id: Uuid,
    ) -> CoreResult<tokio::sync::OwnedRwLockWriteGuard<()>> {
        let board = self.require_board(thread_id).await?;
        Ok(self.0.board_locks.get(board.board_id).write_owned().await)
    }

    fn wake_depth(&self, id: Uuid) -> u8 {
        let active_depth = self.active().get(&id).map_or(0, |run| run.wake_depth);
        let persisted_depth = self
            .deliveries()
            .get(&id)
            .into_iter()
            .flatten()
            .map(|delivery| delivery.wake_depth)
            .max()
            .unwrap_or(0);
        active_depth.max(persisted_depth)
    }

    pub(crate) async fn ensure_board(&self, thread: &Thread) -> CoreResult<()> {
        if self.get_board(thread.id).await?.is_none() {
            let board = self.0.store.ensure_swarm_board(thread.clone()).await?;
            self.emit_board(&board);
        }
        Ok(())
    }

    fn emit_board(&self, board: &SwarmBoardSnapshot) {
        self.emit(WsServerMessage::SwarmUpdated {
            thread_id: board.coordinator_thread_id,
            board: board.clone(),
        });
    }

    pub(crate) async fn swarm_state(&self, thread_id: Uuid, state: &str) -> CoreResult<()> {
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

    async fn effective_thread(&self, id: Uuid) -> CoreResult<Thread> {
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
    ) -> CoreResult<SwarmMember> {
        let _board = self.lock_board(caller).await?;
        let guard = self.lock_thread(caller).await;
        self.add_worker_locked(&guard, caller, spec).await
    }

    async fn add_worker_locked(
        &self,
        guard: &ThreadGuard,
        caller_id: Uuid,
        spec: SwarmWorkerSpec,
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

        let store = &self.0.store;
        let board = self.require_board(caller_id).await?;
        let actor = live_member(&board, caller_id)?;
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
        let worker_guard = self.lock_thread(Uuid::new_v4()).await;
        let worker = self
            .new_thread_locked(
                &worker_guard,
                CreateThread {
                    project_id: parent.project_id,
                    title: spec.name.clone(),
                    model_selection: Some(model_selection.clone()),
                    runtime_mode: parent.runtime_mode,
                    interaction_mode: parent.interaction_mode,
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
            state: "working".into(),
            role: "worker".into(),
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

    pub(crate) async fn post_message(
        &self,
        caller_id: Uuid,
        sender_override: Option<&str>,
        text: String,
    ) -> CoreResult<SwarmBoardSnapshot> {
        self.post_message_outcome(caller_id, sender_override, text)
            .await
            .map(|(board, _)| board)
    }

    pub(crate) async fn post_message_result(
        &self,
        caller_id: Uuid,
        text: String,
    ) -> CoreResult<SwarmPostResult> {
        self.post_message_outcome(caller_id, None, text)
            .await
            .map(|(_, result)| result)
    }

    async fn post_message_outcome(
        &self,
        caller_id: Uuid,
        sender_override: Option<&str>,
        text: String,
    ) -> CoreResult<(SwarmBoardSnapshot, SwarmPostResult)> {
        let _board = self.lock_board(caller_id).await?;
        let guard = self.lock_thread(caller_id).await;
        let _ = self.ensure_deliveries_loaded(caller_id).await;
        let depth = self.wake_depth(caller_id);
        self.post_locked(
            &guard,
            caller_id,
            sender_override.map(|sender| (sender, None)),
            text,
            depth,
        )
        .await
    }

    /// `depth` is the wake depth of the run that caused the post. System notices pass the
    /// depth of the run they report on, so notices cannot wake members forever.
    async fn post_locked(
        &self,
        guard: &ThreadGuard,
        caller_id: Uuid,
        sender_override: Option<(&str, Option<Uuid>)>,
        text: String,
        depth: u8,
    ) -> CoreResult<(SwarmBoardSnapshot, SwarmPostResult)> {
        validate_text(&text)?;
        let board = self.require_board(caller_id).await?;
        let (sender, caller, sender_run_id) = if let Some((sender, run_id)) = sender_override {
            (sender.to_owned(), None, run_id)
        } else {
            let member = live_member(&board, caller_id)?;
            (
                member.name.clone(),
                Some(self.effective_thread(caller_id).await?),
                self.active().get(&caller_id).map(|run| run.id),
            )
        };
        let mentions = mentions_in(&text);
        let post = self
            .0
            .store
            .append_swarm_message_with_run(
                board.board_id,
                sender.clone(),
                text,
                mentions,
                sender_run_id,
            )
            .await?;
        let board = self.require_board(caller_id).await?;
        self.emit_board(&board);
        let mut woken = Vec::new();
        let targets = mentioned_members(&board, &sender, &post.mentions);
        if depth >= MAX_WAKE_DEPTH {
            if !targets.is_empty() {
                // No mention in the notice: it must not wake anyone itself.
                self.0
                    .store
                    .append_swarm_message(
                        board.board_id,
                        "system".into(),
                        held_wake_text(post.seq, &targets),
                        Vec::new(),
                    )
                    .await?;
            }
        } else {
            for member in targets {
                match self
                    .wake_member(guard, member, caller.as_ref(), next_wake_depth(depth))
                    .await
                {
                    Ok(true) => woken.push(member.name.clone()),
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(%error, thread_id = %member.thread_id, "Could not deliver swarm mention");
                    }
                }
            }
        }
        let updated = self.require_board(caller_id).await?;
        self.emit_board(&updated);
        Ok((
            updated,
            SwarmPostResult {
                seq: post.seq,
                board_id: post.board_id,
                woken,
            },
        ))
    }

    async fn wake_member(
        &self,
        guard: &ThreadGuard,
        member: &SwarmMember,
        caller: Option<&Thread>,
        depth: u8,
    ) -> CoreResult<bool> {
        let target;
        let guard = if guard.id == member.thread_id {
            guard
        } else {
            target = self.lock_thread(member.thread_id).await;
            &target
        };
        // The target can finish a run and advance its read cursor before we
        // acquire its thread lock. Deliver only the posts still unread now.
        let board = self.require_board(guard.id).await?;
        let member = live_member(&board, guard.id)?;
        self.wake_member_with_retry(guard, member, caller, depth, None, 0)
            .await
    }

    async fn wake_member_with_retry(
        &self,
        guard: &ThreadGuard,
        member: &SwarmMember,
        caller: Option<&Thread>,
        depth: u8,
        mode_ceiling: Option<(RuntimeMode, InteractionMode)>,
        redeliveries: u8,
    ) -> CoreResult<bool> {
        let store = &self.0.store;
        debug_assert_eq!(guard.id, member.thread_id);
        let target = store.get_thread(member.thread_id).await?;
        if target.archived || caller.is_some_and(|caller| !can_dispatch(caller, &target)) {
            return Ok(false);
        }
        let effective_ceiling = stricter_mode_ceiling(
            mode_ceiling,
            Some((target.runtime_mode, target.interaction_mode)),
        );
        // At most one queued wake per member: a wake still waiting in the queue is replaced
        // by one that carries every unread post, so posts arriving while the member is busy
        // cost one turn instead of one turn each. Only the running run's posts are skipped.
        let (running_range, mut preserved) = self.supersede_queued_wakes(target.id).await?;
        let mut cursor = skip_contiguous_running_range(member.last_read_seq, running_range);
        let desktop = member.provider == ProviderId::GeminiApp;
        let batch = if desktop { 1 } else { WAKE_BATCH };
        let mut woken = false;
        loop {
            let messages = store
                .list_swarm_messages(member.board_id, cursor, batch)
                .await?;
            let Some(last) = messages.last() else {
                self.cancel_trailing_wakes(guard, preserved).await?;
                return Ok(woken);
            };
            let unread = messages
                .iter()
                .filter(|message| {
                    message.sender != member.name
                        && (!desktop
                            || message
                                .mentions
                                .iter()
                                .any(|m| m == &member.name || m == "all"))
                })
                .collect::<Vec<_>>();
            if !unread.is_empty() {
                let prompt = if desktop {
                    unread[0].text.clone()
                } else {
                    let mut prompt = format!("Unread swarm board posts for @{}:\n", member.name);
                    for message in unread {
                        writeln!(
                            prompt,
                            "#{} {}: {}",
                            message.seq, message.sender, message.text
                        )
                        .expect("write to String");
                    }
                    prompt
                };
                let queued = if preserved.is_empty() {
                    None
                } else {
                    Some(preserved.remove(0))
                };
                let run_id = if let Some(delivery) = queued {
                    let Some(mut run) = store.queued_run(target.id, delivery.run_id).await? else {
                        continue;
                    };
                    run.input.mode_ceiling =
                        stricter_mode_ceiling(run.input.mode_ceiling, effective_ceiling);
                    run.input.wake_depth = coalesced_wake_depth(run.input.wake_depth, depth);
                    if store
                        .update_queued_run(target.id, run.id, prompt.clone(), run.input.clone())
                        .await?
                    {
                        // The queued prompt changed in place with no run-status change, so
                        // open clients would otherwise keep showing the stale prompt.
                        self.emit(WsServerMessage::Resync {
                            thread_id: Some(target.id),
                        });
                        self.record_delivery(
                            target.id,
                            WakeDelivery {
                                run_id: run.id,
                                from: cursor,
                                to: last.seq,
                                redeliveries: delivery.redeliveries.max(redeliveries),
                                wake_depth: run.input.wake_depth,
                                mode_ceiling: run.input.mode_ceiling,
                            },
                        )
                        .await?;
                        run.id
                    } else {
                        let mut message = queued_message(prompt);
                        message.mode_ceiling =
                            stricter_mode_ceiling(delivery.mode_ceiling, effective_ceiling);
                        self.send_locked(
                            guard,
                            target.clone(),
                            message,
                            coalesced_wake_depth(delivery.wake_depth, depth),
                            false,
                        )
                        .await?
                    }
                } else {
                    let mut message = queued_message(prompt);
                    message.mode_ceiling = effective_ceiling;
                    self.send_locked(guard, target.clone(), message, depth, false)
                        .await?
                };
                if queued.is_none() {
                    self.record_delivery(
                        target.id,
                        WakeDelivery {
                            run_id,
                            from: cursor,
                            to: last.seq,
                            redeliveries,
                            wake_depth: depth,
                            mode_ceiling: effective_ceiling,
                        },
                    )
                    .await?;
                }
                woken = true;
            } else {
                // Only the member's own posts: nothing to deliver.
                store
                    .ack_swarm_member_read_seq(target.id, cursor, last.seq)
                    .await?;
            }
            cursor = last.seq;
            if messages.len() < batch {
                self.cancel_trailing_wakes(guard, preserved).await?;
                return Ok(woken);
            }
        }
    }

    fn deliveries(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Vec<WakeDelivery>>> {
        self.0
            .wake_deliveries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn clear_wake_delivery_cache(&self, thread_id: Uuid, run_id: Uuid) {
        let mut deliveries = self.deliveries();
        if let Some(list) = deliveries.get_mut(&thread_id) {
            list.retain(|delivery| delivery.run_id != run_id);
            if list.is_empty() {
                deliveries.remove(&thread_id);
            }
        }
    }

    pub(crate) async fn discard_wake_delivery(&self, thread_id: Uuid, run_id: Uuid) {
        let _ = self.ensure_deliveries_loaded(thread_id).await;
        let remaining_rows = {
            let mut deliveries = self.deliveries();
            let Some(list) = deliveries.get_mut(&thread_id) else {
                return;
            };
            let before = list.len();
            list.retain(|delivery| delivery.run_id != run_id);
            if list.len() == before {
                return;
            }
            let remaining_rows: Vec<SwarmWakeDeliveryRow> = list
                .iter()
                .map(|delivery| delivery.to_row(thread_id))
                .collect();
            if list.is_empty() {
                deliveries.remove(&thread_id);
            }
            remaining_rows
        };
        if let Err(error) = self
            .0
            .store
            .replace_swarm_wake_deliveries(thread_id, remaining_rows)
            .await
        {
            tracing::warn!(%error, %thread_id, %run_id, "Could not clear swarm wake delivery");
        }
    }

    async fn ensure_deliveries_loaded(&self, thread_id: Uuid) -> CoreResult<()> {
        let needs_load = {
            let deliveries = self.deliveries();
            deliveries.get(&thread_id).is_none_or(Vec::is_empty)
        };
        if !needs_load {
            return Ok(());
        }
        let rows = self.0.store.list_swarm_wake_deliveries(thread_id).await?;
        if rows.is_empty() {
            return Ok(());
        }
        let active_run_id = self.active().get(&thread_id).map(|run| run.id);
        let queued_run_ids: std::collections::HashSet<Uuid> = self
            .0
            .store
            .list_queued_runs(thread_id)
            .await?
            .into_iter()
            .map(|run| run.id)
            .collect();
        let live_rows: Vec<SwarmWakeDeliveryRow> = rows
            .iter()
            .filter(|row| Some(row.run_id) == active_run_id || queued_run_ids.contains(&row.run_id))
            .cloned()
            .collect();
        if live_rows.len() != rows.len() {
            self.0
                .store
                .replace_swarm_wake_deliveries(thread_id, live_rows.clone())
                .await?;
        }
        if live_rows.is_empty() {
            return Ok(());
        }
        let loaded: Vec<WakeDelivery> = live_rows.into_iter().map(WakeDelivery::from_row).collect();
        let mut deliveries = self.deliveries();
        let entry = deliveries.entry(thread_id).or_default();
        if entry.is_empty() {
            *entry = loaded;
        }
        Ok(())
    }

    async fn record_delivery(&self, thread_id: Uuid, delivery: WakeDelivery) -> CoreResult<()> {
        self.ensure_deliveries_loaded(thread_id).await?;
        {
            let mut deliveries = self.deliveries();
            let list = deliveries.entry(thread_id).or_default();
            if let Some(existing) = list.iter_mut().find(|d| {
                d.run_id == delivery.run_id && d.from == delivery.from && d.to == delivery.to
            }) {
                *existing = delivery;
            } else {
                list.push(delivery);
            }
        }
        self.0
            .store
            .upsert_swarm_wake_delivery(delivery.to_row(thread_id))
            .await?;
        Ok(())
    }

    /// Keeps the earliest queued wake so coalescing can update it without moving its queue
    /// position, and cancels later queued wakes. Returns the running run's delivered range
    /// and the preserved queued delivery.
    async fn supersede_queued_wakes(
        &self,
        thread_id: Uuid,
    ) -> CoreResult<((i64, i64), Vec<WakeDelivery>)> {
        self.ensure_deliveries_loaded(thread_id).await?;
        let running = self.active().get(&thread_id).map(|run| run.id);
        let (running_range, preserved, remaining_rows) = {
            let mut deliveries = self.deliveries();
            let Some(list) = deliveries.get_mut(&thread_id) else {
                return Ok(((0, 0), Vec::new()));
            };
            let (current, superseded): (Vec<_>, Vec<_>) = std::mem::take(list)
                .into_iter()
                .partition(|delivery| Some(delivery.run_id) == running);
            let running_from = current
                .iter()
                .map(|delivery| delivery.from)
                .min()
                .unwrap_or(0);
            let running_to = current
                .iter()
                .map(|delivery| delivery.to)
                .max()
                .unwrap_or(0);
            let remaining_rows: Vec<SwarmWakeDeliveryRow> = current
                .iter()
                .map(|delivery| delivery.to_row(thread_id))
                .collect();
            if current.is_empty() {
                deliveries.remove(&thread_id);
            } else {
                *list = current;
            }
            ((running_from, running_to), superseded, remaining_rows)
        };
        if !preserved.is_empty() {
            self.0
                .store
                .replace_swarm_wake_deliveries(thread_id, remaining_rows)
                .await?;
        }
        Ok((running_range, preserved))
    }

    async fn cancel_trailing_wakes(
        &self,
        guard: &ThreadGuard,
        trailing: Vec<WakeDelivery>,
    ) -> CoreResult<()> {
        let mut ids = trailing
            .into_iter()
            .map(|delivery| delivery.run_id)
            .collect::<Vec<_>>();
        ids.dedup();
        for id in ids {
            self.cancel_queued_locked(guard, id).await?;
        }
        Ok(())
    }

    /// Called when a run ends. A completed run acknowledges the posts it delivered. When the
    /// run did not complete, a wake queued behind it lacks the posts this run never finished,
    /// so that wake is rebuilt from the acknowledged cursor.
    pub(crate) async fn settle_wake(
        &self,
        guard: &ThreadGuard,
        thread_id: Uuid,
        run_id: Uuid,
        status: RunStatus,
    ) -> CoreResult<()> {
        self.ensure_deliveries_loaded(thread_id).await?;
        let (delivered, remaining, remaining_rows) = {
            let mut deliveries = self.deliveries();
            let Some(list) = deliveries.get_mut(&thread_id) else {
                return Ok(());
            };
            let (delivered, rest) = std::mem::take(list)
                .into_iter()
                .partition::<Vec<_>, _>(|delivery| delivery.run_id == run_id);
            let remaining = rest.clone();
            let remaining_rows: Vec<SwarmWakeDeliveryRow> = remaining
                .iter()
                .map(|delivery| delivery.to_row(thread_id))
                .collect();
            if rest.is_empty() {
                deliveries.remove(&thread_id);
            } else {
                *list = rest;
            }
            (delivered, remaining, remaining_rows)
        };
        if !delivered.is_empty() {
            self.0
                .store
                .replace_swarm_wake_deliveries(thread_id, remaining_rows)
                .await?;
        }
        if status == RunStatus::Completed {
            for delivery in delivered {
                self.0
                    .store
                    .ack_swarm_member_read_seq(thread_id, delivery.from, delivery.to)
                    .await?;
            }
            return Ok(());
        }
        if delivered.is_empty() || remaining.is_empty() {
            return Ok(());
        }
        let mut live_queued = Vec::new();
        for delivery in &remaining {
            if let Some(queued) = self.0.store.queued_run(thread_id, delivery.run_id).await? {
                live_queued.push((delivery, queued));
            }
        }
        if live_queued.is_empty() {
            return Ok(());
        }
        let depth = delivered
            .iter()
            .map(|delivery| delivery.wake_depth)
            .chain(
                live_queued
                    .iter()
                    .map(|(delivery, queued)| delivery.wake_depth.max(queued.input.wake_depth)),
            )
            .max()
            .unwrap_or(0);
        let mode_ceiling =
            delivered
                .iter()
                .map(|delivery| delivery.mode_ceiling)
                .chain(live_queued.iter().flat_map(|(delivery, queued)| {
                    [delivery.mode_ceiling, queued.input.mode_ceiling]
                }))
                .fold(None, stricter_mode_ceiling);
        let attempts = delivered
            .iter()
            .map(|delivery| delivery.redeliveries)
            .max()
            .unwrap_or(0);
        // A failed redelivery with no new posts is terminal. Otherwise a multi-batch
        // follow-up can restart the same unread range forever.
        if attempts >= MAX_WAKE_REDELIVERIES {
            return Ok(());
        }
        let Some(board) = self.get_board(thread_id).await? else {
            return Ok(());
        };
        if let Some(member) = board
            .members
            .iter()
            .find(|member| member.thread_id == thread_id && member.state != "killed")
        {
            self.wake_member_with_retry(guard, member, None, depth, mode_ceiling, attempts + 1)
                .await?;
        }
        Ok(())
    }

    /// Wakes the coordinator when a non-coordinator member's run ends without a board post
    /// for `run_id`, so a coordinator waiting on that worker cannot stall forever. The notice is
    /// a follow-up queued on the coordinator, so an in-progress
    /// coordinator turn finishes first and then picks it up.
    ///
    /// Callers must acquire `board_locks` for the board before locking `thread_id` (and must not
    /// re-enter `lock_board` here while holding `guard`).
    pub(crate) async fn notify_worker_ended_silently(
        &self,
        guard: &ThreadGuard,
        thread_id: Uuid,
        run_id: Uuid,
        status: RunStatus,
        error: Option<&str>,
    ) -> CoreResult<()> {
        let Some(board) = self.get_board(thread_id).await? else {
            return Ok(());
        };
        let Some(member) = board
            .members
            .iter()
            .find(|member| member.thread_id == thread_id)
        else {
            return Ok(());
        };
        if member.role == "coordinator"
            || member.state == "killed"
            || self
                .0
                .store
                .worker_posted_for_run(board.board_id, &member.name, run_id)
                .await?
        {
            return Ok(());
        }
        let partial = if matches!(
            status,
            RunStatus::Cancelled | RunStatus::RateLimited | RunStatus::Failed
        ) {
            self.recent_items(thread_id, 6)
                .await
                .ok()
                .and_then(|items| {
                    items.into_iter().rev().find_map(|item| {
                        item.summary.filter(|s| !s.trim().is_empty()).or_else(|| {
                            item.payload
                                .get("text")
                                .and_then(|v| v.as_str())
                                .map(str::to_owned)
                        })
                    })
                })
        } else {
            None
        };
        let text = silent_end_text_with_context(member, run_id, status, error, partial.as_deref());
        // The ended run is still registered, so a coordinator that keeps re-waking a
        // silent worker accumulates depth even though it is idle between its turns.
        let coordinator = board.coordinator_thread_id;
        let _ = self.ensure_deliveries_loaded(thread_id).await;
        let _ = self.ensure_deliveries_loaded(coordinator).await;
        let depth = self.wake_depth(thread_id).max(self.wake_depth(coordinator));
        self.post_locked(
            guard,
            coordinator,
            Some(("system", Some(run_id))),
            text,
            depth,
        )
        .await?;
        Ok(())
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
            let _board = self.lock_board(caller_id).await?;
            let guard = self.lock_thread(caller_id).await;
            self.kill_worker_locked(&guard, caller_id, name, from_agent)
                .await?
        };
        if let Some(mut done) = done {
            let _ = done.wait_for(|completed| *completed).await;
        }
        self.require_board(caller_id).await
    }

    async fn kill_worker_locked(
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
            .find(|member| member.name == name && member.role == "worker")
            .ok_or_else(|| CoreError::NotFound("swarm worker".into()))?;
        if from_agent {
            let caller = live_member(&board, caller_id)?;
            let actor = self.effective_thread(caller_id).await?;
            let target = self.0.store.get_thread(member.thread_id).await?;
            if caller.role != "coordinator" || !can_dispatch(&actor, &target) {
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
        self.swarm_state(thread_id, "killed").await?;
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
        let _board = self.0.board_locks.get(board_id).write_owned().await;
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

    pub(crate) async fn apply_swarm_actions(
        &self,
        guard: &ThreadGuard,
        thread_id: Uuid,
        run_id: Uuid,
        actions: Vec<Action>,
    ) -> CoreResult<()> {
        // These actions run after the coordinator's turn ended, so it cannot see
        // an error. Apply the rest and report failures on the board instead.
        let mut failures = String::new();
        for action in actions {
            let (label, result) = match action {
                Action::Add(spec) => (
                    format!("swarm_add_worker {}", spec.name),
                    self.add_worker_locked(guard, thread_id, spec)
                        .await
                        .map(drop),
                ),
                Action::Post { text } if text.len() > MAX_MESSAGE_BYTES => {
                    let sender = self
                        .get_board(thread_id)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|board| {
                            board
                                .members
                                .into_iter()
                                .find(|member| member.thread_id == thread_id)
                        })
                        .map(|member| member.name)
                        .unwrap_or_else(|| thread_id.to_string());
                    let resend = if sender == "coordinator" {
                        "Send one shortened resend from the original response."
                    } else {
                        "Ask the sender for one shortened resend through a regular mention."
                    };
                    let preview = sanitize_partial_summary(&text)
                        .map(|summary| format!(" preview: {summary}"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        failures,
                        "- swarm_post_message: sender {sender}, run {run_id}, {} UTF-8 bytes (limit {MAX_MESSAGE_BYTES}). The original response is in the sender's thread. {resend}{preview}",
                        text.len()
                    );
                    continue;
                }
                Action::Post { text } => {
                    let depth = self.wake_depth(thread_id);
                    (
                        "swarm_post_message".to_owned(),
                        self.post_locked(guard, thread_id, None, text, depth)
                            .await
                            .map(drop),
                    )
                }
                Action::Kill { name } => (
                    format!("swarm_kill_worker {name}"),
                    self.kill_worker_locked(guard, thread_id, &name, true)
                        .await
                        .map(drop),
                ),
            };
            if let Err(error) = result {
                let error: String = error.to_string().chars().take(ENDED_ERROR_CHARS).collect();
                let _ = writeln!(
                    failures,
                    "- {label}: {error}. Fix the action and emit it again."
                );
            }
        }
        if failures.is_empty() {
            return Ok(());
        }
        let text = format!("@coordinator Swarm action(s) failed:\n{failures}");
        let (text, _) = t3_maki::cap_section_utf8(&text, MAX_MESSAGE_BYTES);
        let depth = self.wake_depth(thread_id);
        self.post_locked(guard, thread_id, Some(("system", None)), text, depth)
            .await
            .map(drop)
    }
}

fn queued_message(prompt: String) -> Message {
    Message {
        prompt,
        behavior: Some(FollowUpBehavior::Queue),
        auto_wake: true,
        ..Default::default()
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

fn live_member(board: &SwarmBoardSnapshot, thread_id: Uuid) -> CoreResult<&SwarmMember> {
    let member = board
        .members
        .iter()
        .find(|member| member.thread_id == thread_id)
        .ok_or_else(|| CoreError::NotFound("swarm member".into()))?;
    if member.state == "killed" {
        return Err(CoreError::InvalidArgument("swarm worker is killed".into()));
    }
    Ok(member)
}

fn mentioned_members<'a>(
    board: &'a SwarmBoardSnapshot,
    sender: &str,
    mentions: &[String],
) -> Vec<&'a SwarmMember> {
    board
        .members
        .iter()
        .filter(|member| {
            member.state != "killed"
                && member.name != sender
                && mentions
                    .iter()
                    .any(|name| name == "all" || name == &member.name)
        })
        .collect()
}

fn held_wake_text(seq: i64, targets: &[&SwarmMember]) -> String {
    let names = targets
        .iter()
        .map(|member| member.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "[system] wake depth limit {MAX_WAKE_DEPTH} reached at post #{seq}; not woken: {names}. A user message resumes the swarm."
    )
}

fn stricter_mode_ceiling(
    left: Option<(RuntimeMode, InteractionMode)>,
    right: Option<(RuntimeMode, InteractionMode)>,
) -> Option<(RuntimeMode, InteractionMode)> {
    match (left, right) {
        (Some((left_runtime, left_interaction)), Some((right_runtime, right_interaction))) => {
            Some((
                left_runtime.min(right_runtime),
                if left_interaction == InteractionMode::Plan
                    || right_interaction == InteractionMode::Plan
                {
                    InteractionMode::Plan
                } else {
                    InteractionMode::Default
                },
            ))
        }
        (Some(ceiling), None) | (None, Some(ceiling)) => Some(ceiling),
        (None, None) => None,
    }
}

fn coalesced_wake_depth(existing: u8, incoming: u8) -> u8 {
    existing.max(incoming)
}

fn skip_contiguous_running_range(last_read_seq: i64, range: (i64, i64)) -> i64 {
    if range.0 == last_read_seq {
        range.1
    } else {
        last_read_seq
    }
}

/// Every automated handoff carries depth forward. Independent workers assigned in one
/// coordinator run share that run's depth; exchanges with one worker ratchet and terminate.
fn next_wake_depth(depth: u8) -> u8 {
    depth.saturating_add(1)
}

/// The notice names the worker without an `@` so that posting it does not wake the ended worker.
fn silent_end_text(member: &SwarmMember, status: RunStatus, error: Option<&str>) -> String {
    let name = &member.name;
    let error = error.map(str::trim).filter(|error| !error.is_empty());
    if status == RunStatus::Failed
        && let Some(error) = error.filter(|error| error.contains("turn budget exceeded"))
    {
        let reason: String = error
            .replace('@', "(at)")
            .chars()
            .take(ENDED_ERROR_CHARS)
            .collect();
        return format!(
            "{reason}\n@coordinator [system] worker {name} stopped on turn budget ({status:?}) without posting. Worktree changes are preserved; narrow the brief or raise T3_WORKER_HARD_*_BUDGET and mention {name} to resume."
        );
    }
    if matches!(status, RunStatus::Failed | RunStatus::RateLimited)
        && let Some(error) = error
    {
        let delegated = format_delegated_error(member.provider.clone(), &member.model, error);
        let delegated: String = delegated.chars().take(ENDED_ERROR_CHARS).collect();
        format!(
            "{}\n@coordinator [system] worker {name} ended ({status:?}) without posting",
            delegated.replace('@', "(at)")
        )
    } else {
        format!("@coordinator [system] worker {name} ended ({status:?}) without posting")
    }
}

fn sanitize_partial_summary(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let sanitized = trimmed
        .replace('@', "(at)")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if sanitized.is_empty() {
        return None;
    }
    if sanitized.chars().count() <= PARTIAL_SUMMARY_MAX_CHARS {
        return Some(sanitized);
    }
    let keep = PARTIAL_SUMMARY_MAX_CHARS.saturating_sub(3);
    let end_byte = sanitized
        .char_indices()
        .nth(keep)
        .map_or(sanitized.len(), |(idx, _)| idx);
    Some(format!("{}...", &sanitized[..end_byte]))
}

pub(crate) fn silent_end_text_with_context(
    member: &SwarmMember,
    run_id: Uuid,
    status: RunStatus,
    error: Option<&str>,
    partial_summary: Option<&str>,
) -> String {
    let base = format!(
        "{} [run_id: {run_id}]",
        silent_end_text(member, status, error)
    );
    let Some(partial) = partial_summary.and_then(sanitize_partial_summary) else {
        return t3_maki::cap_section_utf8(&base, MAX_MESSAGE_BYTES).0;
    };
    let combined = format!("{base} partial: {partial}");
    t3_maki::cap_section_utf8(&combined, MAX_MESSAGE_BYTES).0
}

fn can_dispatch(caller: &Thread, target: &Thread) -> bool {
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
        // agy model IDs already name the effort level.
        ProviderId::Antigravity | ProviderId::Mock | ProviderId::Unknown(_) => return None,
    };
    Some(level.to_owned())
}

fn worker_model(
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

fn validate_text(text: &str) -> CoreResult<()> {
    if text.trim().is_empty() || text.len() > MAX_MESSAGE_BYTES {
        return Err(CoreError::InvalidArgument(format!(
            "swarm message must contain 1 to {MAX_MESSAGE_BYTES} bytes; write the details to a file and post a summary with its path"
        )));
    }
    Ok(())
}

fn name_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 24
        && (name.as_bytes()[0].is_ascii_lowercase() || name.as_bytes()[0].is_ascii_digit())
        && name.bytes().all(name_byte)
}

fn mentions_in(text: &str) -> Vec<String> {
    let mut mentions = Vec::new();
    for (at, _) in text.match_indices('@') {
        if text[..at]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '@'))
        {
            continue;
        }
        let tail = &text[at + 1..];
        let end = tail.bytes().take_while(|&byte| name_byte(byte)).count();
        let name = &tail[..end];
        if valid_name(name)
            && !tail[end..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric)
            && !mentions.iter().any(|seen| seen == name)
        {
            mentions.push(name.to_owned());
        }
    }
    mentions
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;

    #[test]
    fn failed_wake_redelivery_intersects_both_mode_ceilings() {
        assert_eq!(
            stricter_mode_ceiling(
                Some((RuntimeMode::ApprovalRequired, InteractionMode::Plan)),
                Some((RuntimeMode::FullAccess, InteractionMode::Default)),
            ),
            Some((RuntimeMode::ApprovalRequired, InteractionMode::Plan)),
        );
    }

    #[test]
    fn coalesced_wake_keeps_deepest_post_depth() {
        assert_eq!(coalesced_wake_depth(2, 8), 8);
        assert_eq!(coalesced_wake_depth(8, 2), 8);
    }

    #[test]
    fn unknown_provider_without_model_returns_error_without_panicking() {
        let default = ModelSelection::default();
        let provider = ProviderId::Unknown("future-provider".into());
        let result = std::panic::catch_unwind(|| {
            worker_model(&default, Some(provider), None, None, "worker", "check")
        });
        assert!(result.is_ok());
        assert!(result.unwrap().is_err());
    }

    #[test]
    fn worker_effort_prioritizes_explicit_user_value_over_role_defaults() {
        let parent = ModelSelection {
            provider: ProviderId::Codex,
            model: "gpt-6-luna".into(),
            effort: Some("high".into()),
            agent: None,
        };
        let explicit = worker_model(
            &parent,
            None,
            None,
            Some("xhigh".into()),
            "reviewer",
            "Review the diff",
        )
        .unwrap();
        assert_eq!(explicit.effort.as_deref(), Some("xhigh"));

        let reviewer =
            worker_model(&parent, None, None, None, "reviewer", "Review the diff").unwrap();
        assert_eq!(reviewer.effort.as_deref(), Some("low"));

        let coder = worker_model(
            &parent,
            None,
            None,
            None,
            "coder",
            "Implement the parser fix",
        )
        .unwrap();
        assert_eq!(coder.effort.as_deref(), Some("medium"));

        let desktop_coder = worker_model(
            &parent,
            Some(ProviderId::GeminiApp),
            None,
            None,
            "coder",
            "Implement the parser fix",
        )
        .unwrap();
        assert_eq!(desktop_coder.effort.as_deref(), Some("standard"));

        let mock_worker = worker_model(
            &parent,
            Some(ProviderId::Mock),
            None,
            None,
            "coder",
            "Run test",
        )
        .unwrap();
        assert_eq!(mock_worker.effort, None);
    }

    #[test]
    fn budget_stop_notice_reports_reason_and_continuation_without_waking_worker() {
        let worker = member("coder", "worker", "working");
        let text = silent_end_text(
            &worker,
            RunStatus::Failed,
            Some(
                "turn budget exceeded: 30 tool calls reached hard limit of 30 (worktree changes preserved; resume with a narrower brief or raise T3_WORKER_HARD_TOOL_BUDGET)",
            ),
        );
        assert_eq!(mentions_in(&text), vec!["coordinator".to_owned()]);
        assert!(text.contains("turn budget exceeded"), "{text}");
        assert!(text.contains("Worktree changes are preserved"), "{text}");
        assert!(text.contains("T3_WORKER_HARD_*_BUDGET"), "{text}");
        assert!(!text.contains("@coder"), "{text}");
        validate_text(&text).unwrap();
    }

    #[test]
    fn a_later_running_batch_does_not_skip_an_earlier_unacked_batch() {
        assert_eq!(skip_contiguous_running_range(0, (8, 16)), 0);
        assert_eq!(skip_contiguous_running_range(8, (8, 16)), 16);
    }

    #[test]
    fn preserves_user_prompt_prefix_and_uses_stable_board_marker() {
        let board_id = Uuid::new_v4();
        let thread_id = Uuid::new_v4();
        let board = SwarmBoardSnapshot {
            board_id,
            coordinator_thread_id: thread_id,
            title: "test".into(),
            members: vec![SwarmMember {
                board_id,
                name: "coordinator".into(),
                thread_id,
                provider: ProviderId::Codex,
                model: "test".into(),
                effort: None,
                state: "working".into(),
                role: "coordinator".into(),
                last_read_seq: 0,
                created_at: Utc::now(),
            }],
            messages: Vec::new(),
            head_seq: 0,
        };
        let mut prompt = "cached user prompt".to_owned();
        let turn =
            SwarmTurn::prepare(&board, thread_id, ProviderId::Codex, false, &mut prompt).unwrap();
        let marker = format!("T3_SWARM_ACTION {board_id}");
        assert!(prompt.starts_with(&format!("Swarm board {board_id}.\n")));
        assert!(prompt.contains("You are coordinator.\ncached user prompt"));
        assert!(prompt.contains(&marker));
        assert_eq!(
            turn.actions(&format!(
                "{marker} {{\"tool\":\"swarm_post_message\",\"text\":\"done\"}}"
            ))
            .len(),
            1
        );
        let mut next_prompt = "another prompt".to_owned();
        let next_turn =
            SwarmTurn::prepare(&board, thread_id, ProviderId::Codex, true, &mut next_prompt)
                .unwrap();
        assert_eq!(turn.marker, next_turn.marker);
        assert!(
            next_prompt.len() < 250,
            "resumed prompt should stay compact: {next_prompt}"
        );
        assert!(next_prompt.contains(&format!("Swarm board {board_id} (coordinator).\n")));
        assert!(next_prompt.contains("Members: 0 workers are waiting."));
        assert!(!next_prompt.contains("When swarm MCP is unavailable"));
        assert_eq!(
            next_turn
                .actions(&format!(
                    "{marker} {{\"tool\":\"swarm_post_message\",\"text\":\"done\"}}"
                ))
                .len(),
            1
        );
    }

    #[test]
    fn resumed_roster_shrinks_repeated_waiting_members_and_keeps_changed_targets() {
        let mut coordinator = member("coordinator", "coordinator", "working");
        coordinator.thread_id = Uuid::from_u128(1);
        let workers = (0..18)
            .map(|i| {
                let mut worker = member(&format!("worker-{i:02}"), "worker", "waiting");
                worker.thread_id = Uuid::from_u128(i + 2);
                worker
            })
            .collect::<Vec<_>>();
        let mut board = SwarmBoardSnapshot {
            board_id: Uuid::from_u128(100),
            coordinator_thread_id: coordinator.thread_id,
            title: "fixed fixture".into(),
            members: std::iter::once(coordinator.clone())
                .chain(workers.clone())
                .collect(),
            messages: Vec::new(),
            head_seq: 0,
        };
        let fixture_bytes = |board: &SwarmBoardSnapshot| {
            let mut before = 0;
            let mut after = 0;
            for _ in 0..10 {
                let mut original = String::from("same resumed request");
                original.push('\n');
                append_live_members(&mut original, board);
                before += original.len();

                let mut resumed = String::from("same resumed request");
                SwarmTurn::prepare(
                    board,
                    board.coordinator_thread_id,
                    ProviderId::Codex,
                    true,
                    &mut resumed,
                )
                .unwrap();
                after += resumed.len();
            }
            (before, after)
        };

        let (unchanged_before, unchanged_after) = fixture_bytes(&board);
        eprintln!(
            "T3-73 unchanged fixture: 10 turns, before={unchanged_before} bytes, after={unchanged_after} bytes"
        );
        assert!(unchanged_after < unchanged_before);
        let mut compact = String::from("same resumed request");
        SwarmTurn::prepare(
            &board,
            board.coordinator_thread_id,
            ProviderId::Codex,
            true,
            &mut compact,
        )
        .unwrap();
        assert!(compact.contains("18 workers are waiting"), "{compact}");
        assert!(!compact.contains("worker-00"), "{compact}");

        board.members[8].state = "working".into();
        let (changed_before, changed_after) = fixture_bytes(&board);
        eprintln!(
            "T3-73 one changed member fixture: 10 turns, before={changed_before} bytes, after={changed_after} bytes"
        );
        assert!(changed_after < changed_before);
        let mut compact = String::from("same resumed request");
        SwarmTurn::prepare(
            &board,
            board.coordinator_thread_id,
            ProviderId::Codex,
            true,
            &mut compact,
        )
        .unwrap();
        assert!(compact.contains("worker-07 (working)"), "{compact}");
        assert!(
            compact.contains("17 other workers are waiting"),
            "{compact}"
        );
        let targets = mentioned_members(&board, "coordinator", &["worker-07".into()]);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].name, "worker-07");
        assert_eq!(
            board.members.len(),
            19,
            "the full status board remains intact"
        );
    }

    #[test]
    fn prompts_state_the_brief_and_report_contract() {
        let coordinator = member("coordinator", "coordinator", "working");
        let worker = member("coder", "worker", "working");
        let board = SwarmBoardSnapshot {
            board_id: Uuid::nil(),
            coordinator_thread_id: coordinator.thread_id,
            title: "test".into(),
            members: vec![coordinator.clone(), worker.clone()],
            messages: Vec::new(),
            head_seq: 0,
        };
        let prompt_for = |thread_id| {
            let mut prompt = String::new();
            SwarmTurn::prepare(&board, thread_id, ProviderId::Codex, false, &mut prompt).unwrap();
            prompt
        };
        let lead = prompt_for(coordinator.thread_id);
        for field in [
            "objective",
            "output",
            "boundaries",
            "effort budget",
            "stop condition",
        ] {
            assert!(lead.contains(field), "missing {field}: {lead}");
        }
        let report = prompt_for(worker.thread_id);
        for field in ["result:", "verified:", "blockers:", "files:"] {
            assert!(report.contains(field), "missing {field}: {report}");
        }
        assert!(report.contains("one post"), "{report}");
        assert!(report.contains(&MAX_MESSAGE_BYTES.to_string()), "{report}");
        // Briefs and posts share the limit, and Japanese text reaches it at a third of the count.
        for prompt in [&lead, &report] {
            assert!(prompt.contains("4096 bytes"), "{prompt}");
            assert!(prompt.contains("1300 Japanese characters"), "{prompt}");
        }
    }

    #[test]
    fn killed_history_does_not_change_live_only_prompt() {
        let board_id = Uuid::new_v4();
        let coordinator_id = Uuid::new_v4();
        let mut live = member("coordinator", "coordinator", "working");
        live.thread_id = coordinator_id;
        let reviewer = member("reviewer", "worker", "working");
        let old_history = (0..64)
            .map(|i| member(&format!("old{i}"), "worker", "killed"))
            .collect::<Vec<_>>();
        let short_board = SwarmBoardSnapshot {
            board_id,
            coordinator_thread_id: coordinator_id,
            title: "long lived board".into(),
            members: vec![live.clone(), reviewer.clone()],
            messages: vec![message(1, "old0", Utc::now())],
            head_seq: 1,
        };
        let mut long_board = short_board.clone();
        long_board.members.extend(old_history);
        long_board
            .messages
            .extend((2..102).map(|seq| message(seq, "old0", Utc::now())));
        long_board.head_seq = 101;

        let mut short_prompt = "same user request".to_owned();
        let mut long_prompt = short_prompt.clone();
        SwarmTurn::prepare(
            &short_board,
            coordinator_id,
            ProviderId::Codex,
            false,
            &mut short_prompt,
        )
        .unwrap();
        SwarmTurn::prepare(
            &long_board,
            coordinator_id,
            ProviderId::Codex,
            false,
            &mut long_prompt,
        )
        .unwrap();

        assert_eq!(short_prompt.as_bytes(), long_prompt.as_bytes());
        assert!(long_prompt.contains("coordinator (working), reviewer (working)"));
        assert!(!long_prompt.contains("old0 (killed)"));
        // The explicit status board remains complete even though prompt roster context is live-only.
        assert_eq!(long_board.members.len(), 66);
        assert_eq!(long_board.messages.len(), 101);
        assert_eq!(long_board.head_seq, 101);
    }

    fn member(name: &str, role: &str, state: &str) -> SwarmMember {
        SwarmMember {
            board_id: Uuid::nil(),
            name: name.into(),
            thread_id: Uuid::new_v4(),
            provider: ProviderId::Codex,
            model: "test".into(),
            effort: None,
            state: state.into(),
            role: role.into(),
            last_read_seq: 0,
            created_at: Utc::now(),
        }
    }

    fn message(seq: i64, sender: &str, created_at: DateTime<Utc>) -> SwarmMessage {
        SwarmMessage {
            seq,
            board_id: Uuid::nil(),
            sender: sender.into(),
            text: "post".into(),
            mentions: Vec::new(),
            created_at,
        }
    }

    #[test]
    fn automated_wakes_increment_depth() {
        assert_eq!(next_wake_depth(7), 8);
    }

    #[test]
    fn coordinator_worker_ping_pong_reaches_the_wake_depth_limit() {
        let mut depth = 0;
        for _ in 0..MAX_WAKE_DEPTH {
            depth = next_wake_depth(depth);
        }
        assert_eq!(depth, MAX_WAKE_DEPTH);
        assert!(depth >= MAX_WAKE_DEPTH);
    }

    #[test]
    fn independent_worker_reports_share_their_coordinator_turn_depth() {
        let reports = (0..12).map(|_| next_wake_depth(1)).collect::<Vec<_>>();
        assert_eq!(reports, vec![2; 12]);
    }

    #[test]
    fn silent_end_notice_does_not_mention_the_ended_worker() {
        let member = member("coder", "worker", "working");
        let text = silent_end_text(&member, RunStatus::Failed, Some("boom @coder"));
        assert_eq!(
            text,
            "provider_error: provider=codex model=test reset_at=unknown; re-run on another provider. boom (at)coder\n@coordinator [system] worker coder ended (Failed) without posting"
        );
        assert_eq!(mentions_in(&text), vec!["coordinator".to_owned()]);
        assert_eq!(
            silent_end_text(&member, RunStatus::Completed, None),
            "@coordinator [system] worker coder ended (Completed) without posting"
        );
        assert!(
            validate_text(&silent_end_text(
                &member,
                RunStatus::Failed,
                Some(&"x".repeat(10_000))
            ))
            .is_ok()
        );
    }

    #[test]
    fn prompt_prefix_remains_byte_identical_when_members_change() {
        let board_id = Uuid::new_v4();
        let coord = member("coordinator", "coordinator", "working");
        let worker_a = member("worker-a", "worker", "waiting");
        let worker_b = member("worker-b", "worker", "working");
        let board_v1 = SwarmBoardSnapshot {
            board_id,
            coordinator_thread_id: coord.thread_id,
            title: "cache".into(),
            members: vec![coord.clone(), worker_a.clone()],
            messages: Vec::new(),
            head_seq: 0,
        };
        let board_v2 = SwarmBoardSnapshot {
            board_id,
            coordinator_thread_id: coord.thread_id,
            title: "cache".into(),
            members: vec![coord.clone(), worker_a, worker_b],
            messages: Vec::new(),
            head_seq: 0,
        };
        let base_prompt = "PROJECT RULES: Keep diffs minimal.\n\nImplement feature X.";
        for resumed in [false, true] {
            let mut p1 = base_prompt.to_owned();
            SwarmTurn::prepare(
                &board_v1,
                coord.thread_id,
                ProviderId::Codex,
                resumed,
                &mut p1,
            )
            .unwrap();
            let mut p2 = base_prompt.to_owned();
            SwarmTurn::prepare(
                &board_v2,
                coord.thread_id,
                ProviderId::Codex,
                resumed,
                &mut p2,
            )
            .unwrap();
            let roster_start = |prompt: &str| {
                ["Members: ", "Active member updates: "]
                    .into_iter()
                    .filter_map(|needle| prompt.find(needle))
                    .min()
                    .expect("member summary")
            };
            let start1 = roster_start(&p1);
            let start2 = roster_start(&p2);
            assert_eq!(&p1.as_bytes()[..start1], &p2.as_bytes()[..start2]);
            assert_ne!(&p1[start1..], &p2[start2..]);
        }
    }

    #[test]
    fn worker_initial_prompt_recommends_code_index_and_partial_notice_sanitizes_mentions() {
        let coord = member("coordinator", "coordinator", "working");
        let worker = member("worker-1", "worker", "working");
        let board = SwarmBoardSnapshot {
            board_id: Uuid::new_v4(),
            coordinator_thread_id: coord.thread_id,
            title: "r2".into(),
            members: vec![coord, worker.clone()],
            messages: Vec::new(),
            head_seq: 0,
        };
        let mut prompt = "Inspect module".to_owned();
        SwarmTurn::prepare(
            &board,
            worker.thread_id,
            ProviderId::Codex,
            false,
            &mut prompt,
        )
        .unwrap();
        assert!(prompt.contains("code_index"));
        assert!(prompt.contains("code_slice"));

        let noisy_partial = format!("Edited @worker-2 and @reviewer; {}", "あ".repeat(600));
        let msg = silent_end_text_with_context(
            &worker,
            Uuid::from_u128(7),
            RunStatus::Cancelled,
            Some("turn budget exceeded"),
            Some(&noisy_partial),
        );
        assert!(msg.contains("partial: "));
        assert!(msg.contains("(at)worker-2"));
        assert!(msg.contains("[run_id: 00000000-0000-0000-0000-000000000007]"));
        assert!(!msg.contains("@worker-2"));
        assert!(msg.len() <= MAX_MESSAGE_BYTES);
        validate_text(&msg).unwrap();
    }

    struct SwarmTestDir(std::path::PathBuf);

    impl SwarmTestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("t3-swarm-test-{}", Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for SwarmTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_server_config(dir: &std::path::Path) -> ServerConfig {
        ServerConfig {
            data_dir: dir.join("server"),
            port: 0,
            enabled_providers: vec![ProviderId::Mock],
            ..ServerConfig::default()
        }
    }

    async fn setup_swarm_pair(
        state: &crate::ServerState,
        workspace: &std::path::Path,
    ) -> (Thread, Thread, Uuid) {
        let project = state
            .store
            .create_project("Swarm test".into(), workspace.to_path_buf())
            .await
            .unwrap();
        let selection = ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            ..ModelSelection::default()
        };
        let now = Utc::now();
        let coordinator = state
            .store
            .create_thread(Thread {
                id: Uuid::new_v4(),
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "coordinator".into(),
                model_selection: selection.clone(),
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                status: ThreadStatus::Idle,
                worktree_path: None,
                branch: None,
                provider_session_id: None,
                archived: false,
                pinned: false,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        state.coordinator.ensure_board(&coordinator).await.unwrap();
        let board = state
            .coordinator
            .get_board(coordinator.id)
            .await
            .unwrap()
            .unwrap();
        let worker = state
            .store
            .create_thread(Thread {
                id: Uuid::new_v4(),
                project_id: project.id,
                parent_thread_id: Some(coordinator.id),
                relationship: Some("swarm-worker".into()),
                title: "coder".into(),
                model_selection: selection.clone(),
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                status: ThreadStatus::Idle,
                worktree_path: None,
                branch: None,
                provider_session_id: None,
                archived: false,
                pinned: false,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        state
            .store
            .upsert_swarm_member(SwarmMember {
                board_id: board.board_id,
                name: "coder".into(),
                thread_id: worker.id,
                provider: selection.provider,
                model: selection.model,
                effort: selection.effort,
                state: "waiting".into(),
                role: "worker".into(),
                last_read_seq: board.head_seq,
                created_at: now,
            })
            .await
            .unwrap();
        (coordinator, worker, board.board_id)
    }

    #[tokio::test]
    async fn cancelled_max_depth_wake_does_not_suppress_wakes_after_restart() {
        let dir = SwarmTestDir::new();
        let config = test_server_config(&dir.0);
        let state = crate::ServerState::new(config.clone(), "http://127.0.0.1".into()).unwrap();
        let (coordinator, _worker, _board_id) = setup_swarm_pair(&state, &dir.0).await;

        let queued_run_id = Uuid::new_v4();
        let now = Utc::now();
        let selection = ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            ..ModelSelection::default()
        };
        state
            .store
            .enqueue_run(
                Run {
                    id: queued_run_id,
                    thread_id: coordinator.id,
                    ordinal: 1,
                    provider: ProviderId::Mock,
                    model: "mock".into(),
                    effort: None,
                    status: RunStatus::Queued,
                    prompt: "queued max-depth wake".into(),
                    provider_session_id: None,
                    input_tokens: None,
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                    reasoning_tokens: None,
                    duration_ms: None,
                    error_message: None,
                    started_at: now,
                    completed_at: None,
                },
                NewTurnItem {
                    thread_id: coordinator.id,
                    run_id: queued_run_id,
                    kind: TurnItemKind::UserMessage,
                    summary: None,
                    payload: serde_json::json!({"text": "queued max-depth wake"}),
                    searchable_text: None,
                },
                t3_store::QueuedRunInput {
                    model_selection: selection,
                    attachment_ids: Vec::new(),
                    notify_parent: false,
                    wake_depth: MAX_WAKE_DEPTH,
                    mode_ceiling: None,
                    verify_fix_depth: 0,
                    last_verify_signature: None,
                    verify_dead_ends: Vec::new(),
                    fallback_attempts: 0,
                },
            )
            .await
            .unwrap();
        state
            .coordinator
            .record_delivery(
                coordinator.id,
                WakeDelivery {
                    run_id: queued_run_id,
                    from: 0,
                    to: 1,
                    redeliveries: 0,
                    wake_depth: MAX_WAKE_DEPTH,
                    mode_ceiling: None,
                },
            )
            .await
            .unwrap();

        // Interrupt cancels the queued wake while keeping the member alive.
        state.coordinator.interrupt(coordinator.id).await.unwrap();
        assert!(
            state
                .store
                .list_swarm_wake_deliveries(coordinator.id)
                .await
                .unwrap()
                .is_empty()
        );
        drop(state);

        // Restart with a fresh coordinator and store instance.
        let restarted = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
        let (board, result) = restarted
            .coordinator
            .post_message_outcome(coordinator.id, None, "@coder please resume".into())
            .await
            .unwrap();
        restarted.coordinator.interrupt_all().await;

        assert_eq!(result.woken, vec!["coder".to_owned()]);
        assert!(
            !board
                .messages
                .iter()
                .any(|message| message.text.contains("wake depth limit")),
            "cancelled max-depth wake must not hold subsequent wakes: {:?}",
            board.messages
        );
    }

    #[tokio::test]
    async fn stale_persisted_max_depth_delivery_is_pruned_on_load_after_restart() {
        let dir = SwarmTestDir::new();
        let config = test_server_config(&dir.0);
        let state = crate::ServerState::new(config.clone(), "http://127.0.0.1".into()).unwrap();
        let (coordinator, _worker, _board_id) = setup_swarm_pair(&state, &dir.0).await;

        // Simulate a stale persisted row whose run is neither active nor queued.
        state
            .store
            .upsert_swarm_wake_delivery(SwarmWakeDeliveryRow {
                thread_id: coordinator.id,
                run_id: Uuid::new_v4(),
                from_seq: 0,
                to_seq: 1,
                redeliveries: 0,
                wake_depth: MAX_WAKE_DEPTH,
                mode_ceiling: None,
            })
            .await
            .unwrap();
        drop(state);

        let restarted = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
        let (board, result) = restarted
            .coordinator
            .post_message_outcome(coordinator.id, None, "@coder please resume".into())
            .await
            .unwrap();
        restarted.coordinator.interrupt_all().await;

        assert_eq!(result.woken, vec!["coder".to_owned()]);
        assert!(
            !board
                .messages
                .iter()
                .any(|message| message.text.contains("wake depth limit")),
            "stale persisted delivery must be pruned on load: {:?}",
            board.messages
        );
        assert!(
            restarted
                .store
                .list_swarm_wake_deliveries(coordinator.id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn two_workers_on_same_swarm_share_byte_identical_static_prefix_before_brief() {
        let board_id = Uuid::new_v4();
        let coord = member("coordinator", "coordinator", "working");
        let worker_a = member("worker-a", "worker", "working");
        let worker_b = member("worker-b", "worker", "working");
        let board = SwarmBoardSnapshot {
            board_id,
            coordinator_thread_id: coord.thread_id,
            title: "prefix-sharing".into(),
            members: vec![coord, worker_a.clone(), worker_b.clone()],
            messages: Vec::new(),
            head_seq: 0,
        };
        let project_instructions = Some("Keep diffs minimal and run unit tests.");
        let handoff = Some("Context from the previous thread:\nShared design summary.");
        let opts = SwarmPromptOptions {
            omit_mcp_fallback: true,
            omit_resumed_roster: false,
        };
        let (_, sections_a) =
            SwarmTurn::prepare_sections(&board, worker_a.thread_id, ProviderId::Codex, false, opts)
                .unwrap();
        let (_, sections_b) =
            SwarmTurn::prepare_sections(&board, worker_b.thread_id, ProviderId::Codex, false, opts)
                .unwrap();
        let prompt_a = assemble_turn_prompt(
            project_instructions,
            Some(&sections_a),
            handoff,
            "Brief A: inspect parser",
            false,
        );
        let prompt_b = assemble_turn_prompt(
            project_instructions,
            Some(&sections_b),
            handoff,
            "Brief B: inspect store",
            false,
        );

        let split_a = prompt_a.find("You are worker-a.").expect("worker-a header");
        let split_b = prompt_b.find("You are worker-b.").expect("worker-b header");
        assert_eq!(split_a, split_b);
        assert_eq!(
            &prompt_a.as_bytes()[..split_a],
            &prompt_b.as_bytes()[..split_b]
        );
        let proj_pos = prompt_a.find("Project instructions:").unwrap();
        let swarm_pos = prompt_a.find("Swarm board ").unwrap();
        let handoff_pos = prompt_a.find("Context from the previous thread:").unwrap();
        let brief_pos = prompt_a.find("Brief A: inspect parser").unwrap();
        let members_pos = prompt_a.find("Members: ").unwrap();
        assert!(proj_pos < swarm_pos);
        assert!(swarm_pos < handoff_pos);
        assert!(handoff_pos < brief_pos);
        assert!(brief_pos < members_pos);
    }

    #[test]
    fn mcp_fallback_omitted_only_when_injected_auto_approved_and_healthy() {
        assert!(can_omit_mcp_fallback(
            &ProviderId::Codex,
            RuntimeMode::FullAccess,
            InteractionMode::Default,
            true,
            false
        ));
        assert!(can_omit_mcp_fallback(
            &ProviderId::Claude,
            RuntimeMode::AutoAcceptEdits,
            InteractionMode::Default,
            true,
            false
        ));
        assert!(!can_omit_mcp_fallback(
            &ProviderId::Codex,
            RuntimeMode::ApprovalRequired,
            InteractionMode::Default,
            true,
            false
        ));
        assert!(!can_omit_mcp_fallback(
            &ProviderId::Claude,
            RuntimeMode::ApprovalRequired,
            InteractionMode::Default,
            true,
            false
        ));
        assert!(!can_omit_mcp_fallback(
            &ProviderId::Claude,
            RuntimeMode::FullAccess,
            InteractionMode::Plan,
            true,
            false
        ));
        assert!(!can_omit_mcp_fallback(
            &ProviderId::Codex,
            RuntimeMode::FullAccess,
            InteractionMode::Default,
            false,
            false
        ));
        assert!(!can_omit_mcp_fallback(
            &ProviderId::Codex,
            RuntimeMode::FullAccess,
            InteractionMode::Default,
            true,
            true
        ));

        let board_id = Uuid::new_v4();
        let worker = member("coder", "worker", "working");
        let board = SwarmBoardSnapshot {
            board_id,
            coordinator_thread_id: worker.thread_id,
            title: "fallback-check".into(),
            members: vec![worker.clone()],
            messages: Vec::new(),
            head_seq: 0,
        };
        let mut with_fallback = "brief".to_owned();
        let turn_with = SwarmTurn::prepare_with_options(
            &board,
            worker.thread_id,
            ProviderId::Codex,
            false,
            SwarmPromptOptions {
                omit_mcp_fallback: false,
                omit_resumed_roster: false,
            },
            &mut with_fallback,
        )
        .unwrap();
        assert!(with_fallback.contains("When swarm MCP is unavailable or requires approval"));
        assert!(with_fallback.contains(&format!("T3_SWARM_ACTION {board_id}")));

        let mut without_fallback = "brief".to_owned();
        let turn_without = SwarmTurn::prepare_with_options(
            &board,
            worker.thread_id,
            ProviderId::Codex,
            false,
            SwarmPromptOptions {
                omit_mcp_fallback: true,
                omit_resumed_roster: false,
            },
            &mut without_fallback,
        )
        .unwrap();
        assert!(!without_fallback.contains("When swarm MCP is unavailable or requires approval"));
        assert!(!without_fallback.contains(&format!("T3_SWARM_ACTION {board_id}")));
        assert!(without_fallback.len() < with_fallback.len());
        assert_eq!(turn_with.marker, turn_without.marker);
    }

    #[tokio::test]
    async fn resumed_roster_suppression_persists_session_and_hash_across_restart() {
        let dir = SwarmTestDir::new();
        let config = test_server_config(&dir.0);
        let state = crate::ServerState::new(config.clone(), "http://127.0.0.1".into()).unwrap();
        let (coordinator, _worker, _board_id) = setup_swarm_pair(&state, &dir.0).await;
        let board = state
            .coordinator
            .get_board(coordinator.id)
            .await
            .unwrap()
            .unwrap();
        let roster = resumed_roster_text(&board, coordinator.id);
        let hash = swarm_roster_hash(&roster);

        assert_eq!(
            state
                .store
                .get_swarm_member_roster_state(coordinator.id)
                .await
                .unwrap(),
            None
        );
        state
            .store
            .set_swarm_member_roster_state(coordinator.id, "sess-1", &hash)
            .await
            .unwrap();
        drop(state);

        let restarted = crate::ServerState::new(config, "http://127.0.0.1".into()).unwrap();
        let saved = restarted
            .store
            .get_swarm_member_roster_state(coordinator.id)
            .await
            .unwrap();
        assert_eq!(saved, Some(("sess-1".to_owned(), hash.clone())));

        let omit_same_session = saved
            .as_ref()
            .is_some_and(|(s, h)| s == "sess-1" && h == &hash);
        assert!(omit_same_session);
        let mut compact = "follow-up".to_owned();
        SwarmTurn::prepare_with_options(
            &board,
            coordinator.id,
            ProviderId::Codex,
            true,
            SwarmPromptOptions {
                omit_mcp_fallback: true,
                omit_resumed_roster: omit_same_session,
            },
            &mut compact,
        )
        .unwrap();
        assert!(compact.contains(&format!("Swarm board {} (coordinator).", board.board_id)));
        assert!(!compact.contains("workers are waiting"));

        let omit_new_session = saved
            .as_ref()
            .is_some_and(|(s, h)| s == "sess-2" && h == &hash);
        assert!(!omit_new_session);
        let mut with_roster = "follow-up".to_owned();
        SwarmTurn::prepare_with_options(
            &board,
            coordinator.id,
            ProviderId::Codex,
            true,
            SwarmPromptOptions {
                omit_mcp_fallback: true,
                omit_resumed_roster: omit_new_session,
            },
            &mut with_roster,
        )
        .unwrap();
        assert!(with_roster.contains("1 workers are waiting"));
    }
}
