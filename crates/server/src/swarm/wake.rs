use super::{
    ENDED_ERROR_CHARS, MAX_MESSAGE_BYTES, MAX_WAKE_DEPTH, board::can_dispatch, live_member,
    mentions_in, validate_text,
};
use crate::coordinator::{Message, RunCoordinator, ThreadGuard, text_value};
use std::{collections::HashMap, fmt::Write};
use t3_core::*;
use t3_mcp::SwarmPostResult;
use t3_providers::format_delegated_error;
use t3_store::SwarmWakeDeliveryRow;
use uuid::Uuid;

const WAKE_BATCH: usize = 16;
const MAX_WAKE_REDELIVERIES: u8 = 1;
const PARTIAL_SUMMARY_MAX_CHARS: usize = 400;

/// Board posts `(from, to]` handed to a run that has not finished yet, per member thread.
/// The member's `last_read_seq` advances only when that run completes, so a failed or
/// cancelled run leaves its posts unread for the next wake (at-least-once delivery).
/// Mirrored to SQLite (`swarm_wake_deliveries`) so restarts recover pending deliveries.
pub(crate) type WakeDeliveries = std::sync::Mutex<HashMap<Uuid, Vec<WakeDelivery>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WakeDelivery {
    pub(super) run_id: Uuid,
    pub(super) from: i64,
    pub(super) to: i64,
    pub(super) redeliveries: u8,
    pub(super) wake_depth: u8,
    pub(super) mode_ceiling: Option<(RuntimeMode, InteractionMode)>,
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

impl RunCoordinator {
    pub(super) fn wake_depth(&self, id: Uuid) -> u8 {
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

    pub(super) async fn post_message_outcome(
        &self,
        caller_id: Uuid,
        sender_override: Option<&str>,
        text: String,
    ) -> CoreResult<(SwarmBoardSnapshot, SwarmPostResult)> {
        let board_guard = self.lock_board(caller_id).await?;
        let guard = board_guard.lock_thread(caller_id).await;
        let depth = if sender_override == Some("user") {
            0
        } else {
            let _ = self.ensure_deliveries_loaded(caller_id).await;
            self.wake_depth(caller_id)
        };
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
    pub(super) async fn post_locked(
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
                        let _ = writeln!(
                            prompt,
                            "#{} {}: {}",
                            message.seq, message.sender, message.text
                        );
                    }
                    prompt
                };
                let queued = if preserved.is_empty() {
                    None
                } else {
                    Some(preserved.remove(0))
                };
                if let Some(delivery) = queued {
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
                    } else {
                        let mut message = queued_message(prompt);
                        let wake_depth = coalesced_wake_depth(delivery.wake_depth, depth);
                        let mode_ceiling =
                            stricter_mode_ceiling(delivery.mode_ceiling, effective_ceiling);
                        message.mode_ceiling = mode_ceiling;
                        let run_id = self
                            .send_locked(guard, target.clone(), message, wake_depth, false)
                            .await?;
                        self.record_delivery(
                            target.id,
                            WakeDelivery {
                                run_id,
                                from: cursor,
                                to: last.seq,
                                redeliveries: delivery.redeliveries.max(redeliveries),
                                wake_depth,
                                mode_ceiling,
                            },
                        )
                        .await?;
                    }
                } else {
                    let mut message = queued_message(prompt);
                    message.mode_ceiling = effective_ceiling;
                    let run_id = self
                        .send_locked(guard, target.clone(), message, depth, false)
                        .await?;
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

    pub(super) async fn ensure_deliveries_loaded(&self, thread_id: Uuid) -> CoreResult<()> {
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

    pub(super) async fn record_delivery(
        &self,
        thread_id: Uuid,
        delivery: WakeDelivery,
    ) -> CoreResult<()> {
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
        if let Some(member) = board.members.iter().find(|member| {
            member.thread_id == thread_id && member.state != SwarmMemberState::Killed
        }) {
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
        if member.role == SwarmRole::Coordinator
            || member.state == SwarmMemberState::Killed
            || self
                .0
                .store
                .worker_posted_for_run(board.board_id, &member.name, run_id)
                .await?
        {
            return Ok(());
        }
        let budget_stopped = budget_stop_reason(status, error).is_some();
        let (partial, file_changes_recorded) = if matches!(
            status,
            RunStatus::Cancelled | RunStatus::RateLimited | RunStatus::Failed
        ) {
            self.silent_run_progress(thread_id, run_id, budget_stopped)
                .await
        } else {
            (None, false)
        };
        let text = silent_end_text_with_context(
            member,
            run_id,
            status,
            error,
            partial.as_deref(),
            file_changes_recorded,
        );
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

    async fn silent_run_progress(
        &self,
        thread_id: Uuid,
        run_id: Uuid,
        check_file_changes: bool,
    ) -> (Option<String>, bool) {
        let mut partial = None;
        let mut file_changes_recorded = false;
        let mut before = None;
        while let Ok((items, has_more, _)) = self
            .0
            .store
            .list_turn_items_page(thread_id, 32, before)
            .await
        {
            // Queued turns can already have items. Only the ended run provides resume context.
            for item in items.iter().rev().filter(|item| item.run_id == run_id) {
                match item.kind {
                    TurnItemKind::UserMessage => return (partial, file_changes_recorded),
                    TurnItemKind::FileChange if check_file_changes => file_changes_recorded = true,
                    TurnItemKind::AssistantMessage if partial.is_none() => {
                        partial = text_value(&item.payload)
                            .filter(|text| !text.trim().is_empty())
                            .or_else(|| {
                                item.summary
                                    .as_deref()
                                    .filter(|text| !text.trim().is_empty())
                            })
                            .map(str::to_owned);
                    }
                    _ => {}
                }
                if partial.is_some() && (!check_file_changes || file_changes_recorded) {
                    return (partial, file_changes_recorded);
                }
            }
            before = items.first().map(|item| item.ordinal);
            if !has_more || before.is_none() {
                break;
            }
        }
        (partial, file_changes_recorded)
    }
}

pub(super) fn queued_message(prompt: String) -> Message {
    Message {
        prompt,
        behavior: Some(FollowUpBehavior::Queue),
        auto_wake: true,
        ..Default::default()
    }
}

pub(super) fn mentioned_members<'a>(
    board: &'a SwarmBoardSnapshot,
    sender: &str,
    mentions: &[String],
) -> Vec<&'a SwarmMember> {
    board
        .members
        .iter()
        .filter(|member| {
            member.state != SwarmMemberState::Killed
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

pub(super) fn stricter_mode_ceiling(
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

pub(super) fn coalesced_wake_depth(existing: u8, incoming: u8) -> u8 {
    existing.max(incoming)
}

pub(super) fn skip_contiguous_running_range(last_read_seq: i64, range: (i64, i64)) -> i64 {
    if range.0 == last_read_seq {
        range.1
    } else {
        last_read_seq
    }
}

/// Every automated handoff carries depth forward. Independent workers assigned in one
/// coordinator run share that run's depth; exchanges with one worker ratchet and terminate.
pub(super) fn next_wake_depth(depth: u8) -> u8 {
    depth.saturating_add(1)
}

fn budget_stop_reason(status: RunStatus, error: Option<&str>) -> Option<&str> {
    error.filter(|error| status == RunStatus::Failed && error.contains("turn budget exceeded"))
}

/// The notice names the worker without an `@` so that posting it does not wake the ended worker.
pub(super) fn silent_end_text(
    member: &SwarmMember,
    status: RunStatus,
    error: Option<&str>,
) -> String {
    let name = &member.name;
    let error = error.map(str::trim).filter(|error| !error.is_empty());
    if let Some(error) = budget_stop_reason(status, error) {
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

pub(super) fn sanitize_partial_summary(raw: &str) -> Option<String> {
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

pub(super) fn silent_end_text_with_context(
    member: &SwarmMember,
    run_id: Uuid,
    status: RunStatus,
    error: Option<&str>,
    partial_summary: Option<&str>,
    file_changes_recorded: bool,
) -> String {
    let mut text = format!(
        "{} [run_id: {run_id}]",
        silent_end_text(member, status, error)
    );
    if file_changes_recorded {
        text.push_str("\nFile changes recorded: yes.");
    }
    if let Some(partial) = partial_summary.and_then(sanitize_partial_summary) {
        let _ = write!(text, "\npartial: {partial}");
    }
    t3_maki::cap_section_utf8(&text, MAX_MESSAGE_BYTES).0
}
