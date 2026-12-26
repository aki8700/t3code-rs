use super::*;

impl RunCoordinator {
    pub(super) async fn execute(&self, turn: RunningTurn) -> Option<RunningTurn> {
        let RunningTurn {
            thread,
            mut request,
            original_prompt,
            attachment_ids,
            mut cancellation,
            done,
            chained_dones,
            driver,
            notify_parent,
            wake_depth,
            mode_ceiling,
            verify_fix_depth,
            last_verify_signature,
            verify_dead_ends,
            fallback_attempts,
            mcp_token,
            harness_kind,
            swarm,
            workspace_dir,
            verify_command,
            compacting,
            pre_turn_compact,
        } = turn;
        let started = Instant::now();
        let thread_id = thread.id;
        let run_id = request.run_id;
        let current_selection = request.model_selection.clone();
        if let Some(plan) = pre_turn_compact {
            self.run_pre_turn_auto_compact(
                &thread,
                &mut request,
                plan,
                &driver,
                &workspace_dir,
                &mut cancellation,
            )
            .await;
            compacting.store(false, Ordering::SeqCst);
        }
        let codex_usage_before = if request.model_selection.provider == ProviderId::Codex {
            if let Some(session_id) = request.resume_session_id.clone() {
                let home = self
                    .0
                    .session_home
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                tokio::task::spawn_blocking(move || {
                    crate::usage::codex_session_usage_snapshot(home.as_deref(), &session_id)
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            }
        } else {
            None
        };

        // Capture pre-run Git tree snapshot outside the global `active` lock (Astra B1)
        // so slow git subprocesses never block unrelated threads.
        let writes_workspace = thread.interaction_mode != InteractionMode::Plan
            && !matches!(
                current_selection.provider,
                ProviderId::GeminiApp | ProviderId::GeminiWeb
            );
        let pre_tree = if writes_workspace {
            match GitManager::snapshot_tree(&workspace_dir).await {
                Ok(Some(tree)) => match self
                    .0
                    .store
                    .save_run_checkpoint(run_id, thread_id, tree.clone())
                    .await
                {
                    Ok(baseline) => Some(baseline),
                    Err(error) => {
                        tracing::debug!(%error, %run_id, "Could not save pre-run git checkpoint");
                        Some(tree)
                    }
                },
                Ok(None) => None,
                Err(error) => {
                    tracing::debug!(%error, %run_id, "Could not snapshot workspace before run");
                    None
                }
            }
        } else {
            None
        };

        let mut outcome = Outcome {
            first_token_since: Some(Instant::now()),
            provider: request.model_selection.provider.clone(),
            model: request.model_selection.model.clone(),
            session: request.resume_session_id.clone(),
            input: None,
            output: None,
            cache_read: None,
            cache_creation: None,
            reasoning_tokens: None,
            has_context_usage: false,
            had_file_changes: false,
            had_side_effects: false,
            hard_rate_limited: false,
            reset_at: None,
            limited_until: None,
            failure_class: None,
            assistant: String::new(),
            reasoning: String::new(),
            answers: Vec::new(),
            terminal: None,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let result = {
            let live = self.0.settings.get();
            let worker = run_turn_with_retry(
                driver.clone(),
                request,
                tx,
                live.auto_resume_limited_threads,
                live.rate_limit_max_retries,
            );
            #[cfg(unix)]
            let worker = {
                let store = self.0.store.clone();
                t3_providers::with_spawn_hook(worker, move |pid, start| {
                    let store = store.clone();
                    async move { store.record_orphan_process(run_id, pid, start).await }
                })
            };
            tokio::pin!(worker);
            let mut result = loop {
                tokio::select! {
                    biased;
                    _ = async { let _ = cancellation.wait_for(|cancelled| *cancelled).await; } => {
                        let interrupt = driver.interrupt(run_id);
                        tokio::pin!(interrupt);
                        let result = tokio::select! {
                            result = &mut interrupt => result,
                            _ = &mut worker => interrupt.await,
                        };
                        if let Err(error) = result {
                            tracing::warn!(%error, %run_id, "Provider interrupt failed");
                        }
                        break Ok(());
                    }
                    Some(event) = rx.recv() => {
                        if let Err(error) = self.event(thread_id, run_id, event, &mut outcome).await {
                            let _ = driver.interrupt(run_id).await;
                            break Err(error);
                        }
                    }
                    result = &mut worker => break result,
                }
            };
            // A terminal event may already be queued when the shutdown signal wins.
            while let Ok(event) = rx.try_recv() {
                if let Err(error) = self.event(thread_id, run_id, event, &mut outcome).await {
                    result = Err(error);
                    break;
                }
            }
            result
        };
        drop(mcp_token);
        // The provider worker has returned, so its attempt groups have gone through the
        // driver's process cleanup. Rows from retries and terminal failures are no longer
        // restart cleanup targets either.
        if let Err(error) = self.0.store.clear_run_orphan_processes(run_id).await {
            tracing::warn!(%error, %run_id, "Could not clear finished provider process tracking");
        }

        let mut verify_failure: Option<settle::VerifyFailure> = None;
        let mut verify_cancelled = false;
        let mut verify_failed_error: Option<String> = None;
        let mut gate_audit_findings = Vec::new();
        if !*cancellation.borrow()
            && result.is_ok()
            && matches!(outcome.terminal, Some((RunStatus::Completed, _)))
            && writes_workspace
            && should_run_verify_loop(harness_kind)
            && let Some(cmd) = verify_command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let post_tree = GitManager::snapshot_tree(&workspace_dir)
                .await
                .ok()
                .flatten();
            let tree_changed = pre_tree.is_some() && post_tree != pre_tree;
            if outcome.had_file_changes || verify_fix_depth > 0 || tree_changed {
                let diff = match (pre_tree.as_deref(), post_tree.as_deref()) {
                    (Some(pre), Some(post)) => {
                        GitManager::diff_trees(&workspace_dir, pre, post, false).await
                    }
                    _ => GitManager::diff_summary(&workspace_dir, false).await,
                };
                if let Ok(diff) = diff {
                    gate_audit_findings = crate::verify::audit_gate_integrity(&diff.files);
                }
                match crate::shell::run_shell_cancellable(
                    &workspace_dir,
                    crate::shell::ShellExecRequest {
                        command: cmd.to_owned(),
                        timeout_secs: Some(60),
                    },
                    cancellation.clone(),
                )
                .await
                {
                    Ok(out) => {
                        let mut combined = String::new();
                        if !out.stdout.is_empty() {
                            combined.push_str(&out.stdout);
                        }
                        if !out.stderr.is_empty() {
                            if !combined.is_empty() && !combined.ends_with('\n') {
                                combined.push('\n');
                            }
                            combined.push_str(&out.stderr);
                        }
                        if out.cancelled {
                            if !combined.is_empty() && !combined.ends_with('\n') {
                                combined.push('\n');
                            }
                            combined.push_str("[キャンセルされました]");
                        } else if out.timed_out {
                            if !combined.is_empty() && !combined.ends_with('\n') {
                                combined.push('\n');
                            }
                            combined.push_str("[タイムアウトにより強制終了しました]");
                        }
                        let summary = out.command.chars().take(240).collect::<String>();
                        let _ = self
                            .append(NewTurnItem {
                                thread_id,
                                run_id,
                                kind: TurnItemKind::CommandExecution,
                                summary: Some(summary),
                                payload: json!({
                                    "command": out.command,
                                    "cwd": out.cwd,
                                    "exit_code": out.exit_code,
                                    "stdout": out.stdout,
                                    "stderr": out.stderr,
                                    "output": combined,
                                    "duration_ms": out.duration_ms,
                                    "timed_out": out.timed_out,
                                    "cancelled": out.cancelled,
                                    "truncated": out.truncated,
                                    "source": "verify_hook",
                                }),
                                searchable_text: Some(format!("{}\n{}", out.command, combined)),
                            })
                            .await;
                        if out.cancelled {
                            verify_cancelled = true;
                        } else if out.timed_out || out.exit_code != Some(0) {
                            let redacted = redact_secrets(&combined);
                            let tail = crate::verify::extract_diagnostic_excerpt(
                                &redacted,
                                crate::verify::VERIFY_LOG_MAX_CHARS,
                            );
                            let signature = crate::verify::outcome_signature(
                                out.exit_code,
                                out.timed_out,
                                &tail,
                            );
                            let summary = crate::verify::summarize_failure(
                                &out.command,
                                out.exit_code,
                                out.timed_out,
                                &tail,
                            );
                            verify_failure = Some(settle::VerifyFailure {
                                command: out.command.clone(),
                                exit_code: out.exit_code,
                                timed_out: out.timed_out,
                                tail,
                                summary,
                                signature,
                            });
                            verify_failed_error = Some(if out.timed_out {
                                format!("verify_command timed out: {}", out.command)
                            } else {
                                format!(
                                    "verify_command failed (exit {:?}): {}",
                                    out.exit_code, out.command
                                )
                            });
                        }
                    }
                    Err(err) => {
                        tracing::warn!(%err, %run_id, "Post-turn verify_command failed to launch");
                    }
                }
            }
        }

        let actions: Vec<_> = swarm
            .as_ref()
            .map(|turn| {
                let answers = outcome.answers.iter().chain([&outcome.assistant]);
                answers.flat_map(|answer| turn.actions(answer)).collect()
            })
            .unwrap_or_default();
        // Only multi-member actions and silent-worker notifications need board
        // serialization. Take the board before a member so reciprocal wakes
        // cannot deadlock. An existing post for this run cannot disappear.
        let mut may_notify = false;
        let board_id = if let Some(turn) = &swarm {
            if let Some(name) = &turn.worker_name {
                may_notify = !self
                    .0
                    .store
                    .worker_posted_for_run(turn.board_id, name, run_id)
                    .await
                    .unwrap_or(false);
            }
            (may_notify || !actions.is_empty()).then_some(turn.board_id)
        } else if thread.relationship.as_deref() == Some("swarm-worker") {
            // Membership can become visible after this turn was prepared.
            match self.get_board(thread_id).await {
                Ok(board) => {
                    may_notify = board.is_some();
                    board.map(|board| board.board_id)
                }
                Err(error) => {
                    tracing::error!(%error, %run_id, "Could not load worker board for silent-exit notification");
                    None
                }
            }
        } else {
            None
        };
        let mut board_guard = match board_id {
            Some(id) => Some(self.lock_board_by_id(id).await),
            None => None,
        };
        let guard = match &board_guard {
            Some(board) => board.lock_thread(thread_id).await,
            None => self.lock_thread(thread_id).await,
        };
        let cancelled = *cancellation.borrow() || verify_cancelled;
        let shutting_down_run = cancelled
            && self
                .active()
                .get(&thread_id)
                .is_some_and(|r| !r.stop_requested);
        // Persist a provider-reported terminal limit even if shutdown races finalization.
        // Other in-flight turns keep their session and inputs for crash recovery.
        let terminal_limit =
            settle::is_terminal_limit(outcome.terminal.as_ref(), outcome.failure_class);
        if shutting_down_run && !terminal_limit {
            if let Err(error) = self.flush_output(thread_id, run_id, &mut outcome).await {
                tracing::error!(%error, %run_id, "Could not keep the interrupted output");
            }
            self.settle_live_state(thread_id, run_id, outcome.session)
                .await;
            self.active().remove(&thread_id);
            done.send_replace(true);
            for waiter in chained_dones {
                waiter.send_replace(true);
            }
            return None;
        }
        let fallback_candidate = if outcome.hard_rate_limited && !outcome.had_side_effects {
            self.pick_fallback_model(&current_selection, fallback_attempts)
        } else {
            None
        };
        let decision = settle::decide_terminal(settle::SettleInput {
            cancelled,
            shutting_down_run,
            result_error: result.err().map(|error| error.to_string()),
            outcome_terminal: outcome.terminal.take(),
            outcome_failure_class: outcome.failure_class,
            outcome_hard_rate_limited: outcome.hard_rate_limited,
            outcome_had_side_effects: outcome.had_side_effects,
            current_selection: &current_selection,
            thread_modes: (thread.runtime_mode, thread.interaction_mode),
            mode_ceiling,
            original_prompt,
            attachment_ids: &attachment_ids,
            notify_parent,
            wake_depth,
            verify_fix_depth,
            last_verify_signature,
            verify_dead_ends,
            verify_max_auto_fixes: self.0.settings.get().verify_max_auto_fixes.min(10) as u8,
            verify_failure,
            verify_failed_error,
            gate_audit_findings,
            fallback_attempts,
            fallback_candidate,
        });
        let mut status = decision.status;
        let mut error = decision.error;
        let mut error_class = decision.error_class;
        let verify_passed = decision.verify_passed;
        let scheduled_auto_followup = decision.scheduled_auto_followup;
        for notice in decision.notices {
            let _ = self
                .append(NewTurnItem {
                    thread_id,
                    run_id,
                    kind: TurnItemKind::SystemNotice,
                    summary: Some(notice.summary),
                    payload: notice.payload,
                    searchable_text: None,
                })
                .await;
        }

        if let Err(failure) = self.flush_output(thread_id, run_id, &mut outcome).await {
            status = RunStatus::Failed;
            error = Some(failure.to_string());
            error_class = Some(FailureClass::HarnessError);
        }
        if status == RunStatus::Completed
            && verify_passed
            && !actions.is_empty()
            && let Err(failure) = self
                .apply_swarm_actions(&guard, thread_id, run_id, actions)
                .await
        {
            status = RunStatus::Failed;
            error = Some(failure.to_string());
            error_class = Some(FailureClass::HarnessError);
        }
        if !may_notify {
            drop(board_guard.take());
        }
        let explicit_reset = outcome
            .reset_at
            .as_deref()
            .and_then(crate::provider_hold::parse_reset_at);
        let mut swarm_reset = None;
        if matches!(status, RunStatus::Failed | RunStatus::RateLimited)
            && let Some(message) = error.as_deref()
        {
            let class = error_class.unwrap_or_else(|| {
                if status == RunStatus::RateLimited {
                    classify_rate_limit(outcome.provider.clone(), message, None)
                } else {
                    classify_provider_failure(outcome.provider.clone(), message, None)
                }
            });
            error_class = Some(class);
            if (status == RunStatus::RateLimited || class == FailureClass::UsageLimit)
                && (swarm.is_some() || thread.relationship.as_deref() == Some("swarm-worker"))
            {
                let now = Utc::now();
                let until = self.quota_reset_time(&current_selection, message, &outcome, now);
                if outcome
                    .reset_at
                    .as_deref()
                    .and_then(crate::provider_hold::parse_reset_at)
                    != Some(until)
                {
                    outcome.reset_at = Some(until.to_rfc3339());
                }
                // Preserve the effective modes and delivery depth even when coalescing
                // rewrote the original queued prompt or the daemon restarts before reset.
                if let Err(failure) = self
                    .append(NewTurnItem {
                        thread_id,
                        run_id,
                        kind: TurnItemKind::SystemNotice,
                        summary: Some(quota_resume::CONTEXT_NOTICE.into()),
                        payload: json!({
                            "message": quota_resume::CONTEXT_NOTICE,
                            "reset_at": until,
                            "attachment_ids": attachment_ids,
                            "wake_depth": wake_depth,
                            "mode_ceiling": (thread.runtime_mode, thread.interaction_mode),
                            "model_selection": current_selection,
                        }),
                        searchable_text: None,
                    })
                    .await
                {
                    tracing::error!(%failure,%run_id,"Could not persist quota resume context");
                }
                swarm_reset = Some((now, until));
            }
            error = Some(format_run_error(
                class,
                message,
                outcome.reset_at.as_deref(),
            ));
        }
        error = error.map(|message| self.0.secrets.mask(&message));
        let reported = crate::coordinator::RunTokens {
            input: outcome.input,
            output: outcome.output,
            cache_read: outcome.cache_read,
            cache_creation: outcome.cache_creation,
            reasoning: outcome.reasoning_tokens,
        };
        let tokens = match (outcome.provider.clone(), outcome.session.clone()) {
            (ProviderId::Codex, Some(session_id)) => {
                let home = self
                    .0
                    .session_home
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let before = codex_usage_before;
                tokio::task::spawn_blocking(move || {
                    let after =
                        crate::usage::codex_session_usage_snapshot(home.as_deref(), &session_id);
                    crate::usage::codex_run_usage_since(before, after)
                })
                .await
                .ok()
                .flatten()
                .map_or(reported, |usage| crate::coordinator::RunTokens {
                    input: Some(usage.input_tokens),
                    output: Some(usage.output_tokens),
                    cache_read: Some(usage.cache_read_tokens),
                    cache_creation: Some(usage.cache_creation_tokens),
                    reasoning: Some(usage.reasoning_tokens),
                })
            }
            _ => reported,
        };
        outcome.input = tokens.input;
        outcome.output = tokens.output;
        outcome.cache_read = tokens.cache_read;
        outcome.cache_creation = tokens.cache_creation;
        outcome.reasoning_tokens = tokens.reasoning;
        let thread_status = settle::thread_status_for_run(status);
        let store = &self.0.store;
        let finish_params = t3_store::FinishRunParams {
            run_id,
            thread_id,
            status,
            thread_status,
            provider_session_id: outcome.session.clone(),
            input_tokens: outcome.input,
            output_tokens: outcome.output,
            cache_read_tokens: outcome.cache_read,
            cache_creation_tokens: outcome.cache_creation,
            reasoning_tokens: outcome.reasoning_tokens,
            duration_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
            error_message: error.clone(),
        };
        let followup_params = scheduled_auto_followup.map(|(followup_msg, followup_meta)| {
            queue::build_queued_run_params(&self.0.secrets, &thread, followup_msg, followup_meta)
        });
        const FINISH_PERSIST_ATTEMPTS: usize = 2;
        const FINISH_PERSIST_RETRY_DELAY: std::time::Duration =
            std::time::Duration::from_millis(50);
        let mut persisted = None;
        let mut persist_error = None;
        for attempt in 1..=FINISH_PERSIST_ATTEMPTS {
            match store
                .finish_run_and_thread(finish_params.clone(), followup_params.clone())
                .await
            {
                Ok(outcome) => {
                    persisted = Some(outcome);
                    break;
                }
                Err(err) => {
                    tracing::warn!(
                        %err,
                        %thread_id,
                        %run_id,
                        attempt,
                        max_attempts = FINISH_PERSIST_ATTEMPTS,
                        "Could not persist run completion"
                    );
                    persist_error = Some(err);
                    if attempt < FINISH_PERSIST_ATTEMPTS {
                        tokio::time::sleep(FINISH_PERSIST_RETRY_DELAY).await;
                    }
                }
            }
        }
        let Some(persisted) = persisted else {
            let err = persist_error
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown storage error".into());
            tracing::error!(
                error = %err,
                %thread_id,
                %run_id,
                attempts = FINISH_PERSIST_ATTEMPTS,
                "Exhausted retries persisting run completion; keeping run active to match database state"
            );
            drop(board_guard);
            self.emit(WsServerMessage::Error {
                message: format!(
                    "Could not persist completion for run {run_id} after {FINISH_PERSIST_ATTEMPTS} attempts: {err}"
                ),
            });
            drop(done);
            drop(chained_dones);
            return None;
        };
        self.settle_live_state(thread_id, run_id, outcome.session)
            .await;
        // Before any wake below (parent, coordinator) so a woken run on this provider is held.
        if status == RunStatus::Completed {
            self.0.holds.record_success(&current_selection);
        } else if matches!(status, RunStatus::Failed | RunStatus::RateLimited) {
            let now = Utc::now();
            let reason = error.as_deref().unwrap_or("run failed");
            let class = error_class
                .or(outcome.failure_class)
                .unwrap_or(FailureClass::Unknown);
            let hold = if let Some(until) = explicit_reset.filter(|until| *until > now) {
                Some(ProviderHold {
                    provider: outcome.provider.clone(),
                    model: limit_model(&outcome.provider, &outcome.model, reason),
                    until,
                    reason: reason.into(),
                })
            } else {
                self.0
                    .holds
                    .record_failure(&current_selection, class, reason, now)
            };
            if let Some(hold) = hold {
                self.persist_provider_hold(hold, class).await;
            }
        }
        let notification_kind = match status {
            RunStatus::Completed => Some("run_completed"),
            RunStatus::Failed => Some("run_failed"),
            RunStatus::RateLimited => Some("run_rate_limited"),
            _ => None,
        };
        if let Some(kind) = notification_kind {
            self.notify(
                format!("run:{run_id}:{kind}"),
                kind,
                thread_id,
                &kind.replace('_', " "),
                error.as_deref().unwrap_or("Run completed"),
            )
            .await;
        }
        let mut enqueued_followup = false;
        let mut followup_run_id = None;
        if let Some((followup_run, followup_item)) = persisted.followup {
            self.cancel_quota_timer(thread_id);
            self.emit(WsServerMessage::RunStatusChanged {
                thread_id,
                run_id: followup_run.id,
                status: RunStatus::Queued,
                followup: false,
                error: None,
            });
            self.emit(WsServerMessage::TurnItemAdded {
                thread_id,
                item: followup_item,
            });
            enqueued_followup = true;
            followup_run_id = Some(followup_run.id);
        }
        let accepting_runs = !self.0.shutting_down.load(Ordering::SeqCst);
        let defer_completion = enqueued_followup && accepting_runs;
        if defer_completion && let Some(followup_id) = followup_run_id {
            let mut dones = Vec::with_capacity(chained_dones.len() + 1);
            dones.push(done.clone());
            dones.extend(chained_dones.iter().cloned());
            self.defer_dones_for_queued_run(followup_id, dones);
        }
        let followup = defer_completion || persisted.has_queued_runs;
        if notify_parent && !defer_completion {
            let child_error = error.as_deref().map(|error| {
                format_delegated_error(outcome.provider.clone(), &outcome.model, error)
            });
            if let Err(error) = self
                .record_child_completion(&thread, thread_status, child_error.as_deref())
                .await
            {
                tracing::error!(%error, %run_id, "Could not record delegated task completion");
            }
        }
        if let Err(error) = self.settle_wake(&guard, thread_id, run_id, status).await {
            tracing::error!(%error, %run_id, "Could not acknowledge swarm wake posts");
        }
        if !defer_completion
            && (swarm.is_some() || thread.relationship.as_deref() == Some("swarm-worker"))
            && let Err(error) = self.swarm_state(thread_id, SwarmMemberState::Waiting).await
        {
            tracing::error!(%error, %run_id, "Could not persist swarm member state");
        }
        if !defer_completion
            && may_notify
            && !(thread.model_selection.provider == ProviderId::Mock
                && status == RunStatus::Completed)
            && let Err(error) = self
                .notify_worker_ended_silently(&guard, thread_id, run_id, status, error.as_deref())
                .await
        {
            tracing::error!(%error, %run_id, "Could not notify coordinator of silent worker exit");
        }
        if let Some((ended, until)) = swarm_reset {
            match self.get_board(thread_id).await {
                Ok(Some(board)) => {
                    if let Some(member) = board
                        .members
                        .iter()
                        .find(|m| m.thread_id == thread_id && m.state != SwarmMemberState::Killed)
                    {
                        if let Err(error) = self
                            .ensure_quota_notice(
                                member.board_id,
                                &member.name,
                                run_id,
                                status,
                                ended,
                                until,
                            )
                            .await
                        {
                            tracing::warn!(%error, %run_id, "Could not record swarm quota notice");
                        }
                        self.emit(WsServerMessage::Resync {
                            thread_id: Some(board.coordinator_thread_id),
                        });
                        if !followup {
                            self.schedule_quota_resume(thread_id, run_id, until);
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, %run_id, "Could not check quota-limited swarm membership")
                }
            }
        }
        drop(board_guard);
        self.emit(WsServerMessage::RunStatusChanged {
            thread_id,
            run_id,
            status,
            followup,
            error,
        });
        self.emit(WsServerMessage::ThreadStatusChanged {
            thread_id,
            status: thread_status,
        });
        if notify_parent
            && !defer_completion
            && let Some(parent_thread_id) = thread.parent_thread_id
        {
            self.emit(WsServerMessage::SubagentUpdated {
                parent_thread_id,
                child_thread_id: thread_id,
                status: thread_status,
            });
        }
        // Keep the old entry until the successor is installed, so a project
        // deletion cannot slip between the two runs.
        let next = if accepting_runs {
            self.start_next(&guard, thread.project_id, None).await
        } else {
            Ok(None)
        };
        if !matches!(&next, Ok(Some(_))) {
            self.active().remove(&thread_id);
        }
        match next {
            Ok(Some((_, next_turn))) => {
                if !defer_completion {
                    done.send_replace(true);
                    for waiter in chained_dones {
                        waiter.send_replace(true);
                    }
                }
                Some(next_turn)
            }
            Ok(None) => {
                if !defer_completion {
                    done.send_replace(true);
                    for waiter in chained_dones {
                        waiter.send_replace(true);
                    }
                }
                None
            }
            Err(error) => {
                if !defer_completion {
                    done.send_replace(true);
                    for waiter in chained_dones {
                        waiter.send_replace(true);
                    }
                }
                tracing::error!(%error, %thread_id, "Could not start next queued run");
                self.emit(WsServerMessage::Error {
                    message: error.to_string(),
                });
                None
            }
        }
    }

    async fn run_pre_turn_auto_compact(
        &self,
        thread: &Thread,
        request: &mut TurnRequest,
        plan: AutoCompactPlan,
        driver: &Arc<dyn ProviderDriver>,
        workspace_dir: &std::path::Path,
        cancellation: &mut watch::Receiver<bool>,
    ) {
        let thread_id = thread.id;
        let run_id = request.run_id;
        let start_notice = format!(
            "コンテキスト使用率が {:.0}% ({}/{}) に達したため自動圧縮を開始します",
            plan.utilization_pct, plan.used_tokens, plan.context_window
        );
        let _ = self
            .append(NewTurnItem {
                thread_id,
                run_id,
                kind: TurnItemKind::SystemNotice,
                summary: Some(start_notice.clone()),
                payload: json!({
                    "type": "auto_compact",
                    "phase": "started",
                    "provider": request.model_selection.provider,
                    "utilization_pct": plan.utilization_pct,
                    "used_tokens": plan.used_tokens,
                    "context_window": plan.context_window,
                    "message": start_notice,
                }),
                searchable_text: None,
            })
            .await;

        let outcome = if *cancellation.borrow() {
            Err(CoreError::Provider("自動圧縮がキャンセルされました".into()))
        } else {
            match plan.route {
                crate::compact::CompactionRoute::CodexInPlace => {
                    let work = crate::compact::compact_codex_session(
                        &self.0.cfg.providers.codex_bin,
                        &plan.session_id,
                        workspace_dir,
                    );
                    tokio::select! {
                        biased;
                        _ = async { let _ = cancellation.wait_for(|c| *c).await; } => {
                            Err(CoreError::Provider("自動圧縮がキャンセルされました".into()))
                        }
                        res = work => res,
                    }
                }
                crate::compact::CompactionRoute::ClaudeSlashCompact
                | crate::compact::CompactionRoute::AntigravitySlashCompact => {
                    let compact_run_id = Uuid::new_v4();
                    let compact_req = TurnRequest {
                        thread_id,
                        run_id: compact_run_id,
                        workspace_dir: workspace_dir.to_path_buf(),
                        prompt: PromptPayload::text("/compact"),
                        model_selection: request.model_selection.clone(),
                        runtime_mode: request.runtime_mode,
                        interaction_mode: request.interaction_mode,
                        resume_session_id: Some(plan.session_id.clone()),
                        attachments: Vec::new(),
                        mcp_injection: None,
                        harness_kind: request.harness_kind,
                        is_swarm: request.is_swarm,
                        keep_open_for_followups: false,
                    };
                    let (tx, mut rx) = mpsc::unbounded_channel();
                    let worker = driver.run_turn(compact_req, tx);
                    tokio::pin!(worker);
                    let mut new_session_id: Option<String> = None;
                    let mut completed = false;
                    let mut failed_msg: Option<String> = None;
                    let run_res = loop {
                        tokio::select! {
                            biased;
                            _ = async { let _ = cancellation.wait_for(|c| *c).await; } => {
                                let _ = driver.interrupt(compact_run_id).await;
                                break Err(CoreError::Provider("自動圧縮がキャンセルされました".into()));
                            }
                            Some(ev) = rx.recv() => {
                                match ev {
                                    StreamEvent::SessionStarted { provider_session_id } => {
                                        new_session_id = Some(provider_session_id);
                                    }
                                    StreamEvent::Completed { .. } => {
                                        completed = true;
                                    }
                                    StreamEvent::Failed { message, .. } => {
                                        failed_msg = Some(message);
                                    }
                                    _ => {}
                                }
                            }
                            res = &mut worker => break res,
                        }
                    };
                    while let Ok(ev) = rx.try_recv() {
                        match ev {
                            StreamEvent::SessionStarted {
                                provider_session_id,
                            } => {
                                new_session_id = Some(provider_session_id);
                            }
                            StreamEvent::Completed { .. } => {
                                completed = true;
                            }
                            StreamEvent::Failed { message, .. } => {
                                failed_msg = Some(message);
                            }
                            _ => {}
                        }
                    }
                    match run_res {
                        Ok(()) if completed && failed_msg.is_none() => {
                            if let Some(updated_sid) = new_session_id {
                                let _ = self
                                    .0
                                    .store
                                    .update_thread_session_id(thread_id, updated_sid.clone())
                                    .await;
                                request.resume_session_id = Some(updated_sid);
                            }
                            Ok(())
                        }
                        Ok(()) => {
                            let label = if plan.route
                                == crate::compact::CompactionRoute::AntigravitySlashCompact
                            {
                                "Antigravity /compact が完了しませんでした"
                            } else {
                                "Claude /compact が完了しませんでした"
                            };
                            Err(CoreError::Provider(
                                failed_msg.unwrap_or_else(|| label.into()),
                            ))
                        }
                        Err(error) => Err(error),
                    }
                }
                crate::compact::CompactionRoute::OpenCodeFork => {
                    match self.handoff_summary(thread).await {
                        Ok(summary) => {
                            let handoff = ContextHandoff {
                                id: Uuid::new_v4(),
                                source_thread_id: thread_id,
                                target_thread_id: thread_id,
                                from_model: request.model_selection.clone(),
                                to_model: request.model_selection.clone(),
                                summary: summary.clone(),
                                created_at: Utc::now(),
                            };
                            let _ = self.0.store.record_handoff(handoff.clone()).await;
                            let _ = self
                                .append(NewTurnItem {
                                    thread_id,
                                    run_id,
                                    kind: TurnItemKind::Handoff,
                                    summary: Some(compact(&summary, 240)),
                                    payload: json!(handoff),
                                    searchable_text: Some(summary.clone()),
                                })
                                .await;
                            request.resume_session_id = None;
                            request.prompt = PromptPayload::text(format!(
                                "Context from the previous run:\n{summary}\n\nCurrent request:\n{}",
                                request.prompt.as_str()
                            ));
                            Ok(())
                        }
                        Err(error) => Err(error),
                    }
                }
                crate::compact::CompactionRoute::Unsupported => Ok(()),
            }
        };

        match outcome {
            Ok(()) => {
                self.clear_live_context(thread_id).await;
                let done_notice = "自動圧縮が完了しました".to_owned();
                let _ = self
                    .append(NewTurnItem {
                        thread_id,
                        run_id,
                        kind: TurnItemKind::SystemNotice,
                        summary: Some(done_notice.clone()),
                        payload: json!({
                            "type": "auto_compact",
                            "phase": "completed",
                            "provider": request.model_selection.provider,
                            "message": done_notice,
                        }),
                        searchable_text: None,
                    })
                    .await;
            }
            Err(error) => {
                tracing::warn!(%error, %thread_id, %run_id, "Pre-turn auto-compaction failed; falling back to original session");
                let fail_notice =
                    format!("自動圧縮に失敗したため元のセッションで続行します: {error}");
                let _ = self
                    .append(NewTurnItem {
                        thread_id,
                        run_id,
                        kind: TurnItemKind::SystemNotice,
                        summary: Some(fail_notice.clone()),
                        payload: json!({
                            "type": "auto_compact",
                            "phase": "failed",
                            "level": "warning",
                            "provider": request.model_selection.provider,
                            "error": error.to_string(),
                            "message": fail_notice,
                        }),
                        searchable_text: None,
                    })
                    .await;
            }
        }
    }
}
