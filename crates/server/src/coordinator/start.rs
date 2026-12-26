use super::*;

impl RunCoordinator {
    pub(super) async fn start(
        &self,
        guard: &ThreadGuard,
        mut thread: Thread,
        queued: QueuedRun,
    ) -> CoreResult<Option<(RunTicket, RunningTurn)>> {
        debug_assert_eq!(guard.id, thread.id);
        if thread.archived {
            return Err(CoreError::InvalidArgument("thread is archived".into()));
        }
        let thread_modes = (thread.runtime_mode, thread.interaction_mode);
        if let Some((runtime, interaction)) = queued.input.mode_ceiling {
            thread.runtime_mode = thread.runtime_mode.min(runtime);
            if interaction == InteractionMode::Plan {
                thread.interaction_mode = InteractionMode::Plan;
            }
        }
        let store = &self.0.store;
        let run_id = queued.id;
        let selection = queued.input.model_selection;
        let driver = self.driver(&selection)?;
        let workspace_dir = self.workspace(&thread).await?;
        let restarted = queued.restart_session.is_some();
        let previous_run = store.previous_run(thread.id, run_id).await?;
        let resume_session_id = if let Some(session) = queued.restart_session {
            if !self
                .session_resumable(selection.provider.clone(), &workspace_dir, &session)
                .await
            {
                tracing::warn!(%run_id, %session, "Cancelling a run interrupted by restart: its provider session cannot be resumed");
                self.cancel_unresumable(thread.id, run_id).await?;
                return Ok(None);
            }
            Some(session)
        } else {
            match previous_run
                .as_ref()
                .filter(|run| run.provider == selection.provider && run.model == selection.model)
                .and_then(|run| run.provider_session_id.clone())
            {
                Some(session)
                    if !self
                        .session_resumable(selection.provider.clone(), &workspace_dir, &session)
                        .await =>
                {
                    tracing::warn!(%run_id, %session, "Provider session cannot be resumed; starting a new session");
                    None
                }
                session => session,
            }
        };
        let project = store.get_project(thread.project_id).await?;
        let original_prompt = self.0.secrets.mask(&queued.prompt);
        let request_prompt = if restarted {
            crate::resume::RESTART_PROMPT.to_owned()
        } else {
            original_prompt.clone()
        };
        let claude_slash = selection.provider == ProviderId::Claude
            && request_prompt
                .split_whitespace()
                .next()
                .is_some_and(|command| {
                    command == "/verify-t3code"
                        || command.strip_prefix("/pstack:").is_some_and(|skill| {
                            !skill.is_empty()
                                && skill
                                    .bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                        })
                });
        let desktop = matches!(
            selection.provider,
            ProviderId::GeminiApp | ProviderId::GeminiWeb
        );
        let handoff = if restarted || desktop {
            None
        } else if previous_run.is_some() && resume_session_id.is_none() {
            let handoff = self.handoff_summary(&thread).await?;
            Some(format!("Context from the previous run:\n{handoff}"))
        } else if previous_run.is_none()
            && let Some(handoff) = store
                .list_handoffs(thread.id)
                .await?
                .into_iter()
                .find(|handoff| handoff.target_thread_id == thread.id)
        {
            Some(format!(
                "Context from the previous thread:\n{}",
                handoff.summary
            ))
        } else {
            None
        };
        let project_instructions = (!desktop && resume_session_id.is_none())
            .then(|| {
                project
                    .instructions
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
            })
            .flatten();
        let attachment_ids = queued.input.attachment_ids.clone();
        // The interrupted turn already delivered its attachments to the session.
        let attachments = if restarted {
            Vec::new()
        } else {
            self.attachments(thread.id, &attachment_ids).await?
        };
        let settings = self.0.settings.get();
        let harness_kind = t3_providers::resolve_harness(
            settings.harness_policy,
            &selection.provider,
            &selection.model,
        );
        let board = self.get_board(thread.id).await?;
        let is_swarm = board.is_some() || thread.relationship.as_deref() == Some("swarm-worker");
        let supports_mcp = driver.supports_mcp()
            || (selection.provider == ProviderId::Antigravity && settings.antigravity_mcp_enabled);
        let enable_mcp = should_inject_mcp(supports_mcp, harness_kind, is_swarm);
        let (mcp_token, mcp_injection) = if enable_mcp {
            let token = self.0.tokens.register(ActiveMcpToken {
                thread_id: thread.id,
                run_id,
                runtime_mode: thread.runtime_mode,
                interaction_mode: thread.interaction_mode,
            })?;
            let mut injection = self.0.injection.clone();
            injection.thread_id = thread.id;
            injection.internal_token = token.token.clone();
            let (_, thread_computer_use) = self.thread_mcp_settings(thread.id).await;
            injection.tool_profile =
                t3_mcp::OrchestratorBackend::tool_profile(self, thread.id).await;
            injection.computer_use_enabled = self.0.cfg.computer_use_enabled && thread_computer_use;
            (Some(token), Some(injection))
        } else {
            (None, None)
        };
        let previous_mcp_error = crate::swarm::previous_run_had_mcp_error(previous_run.as_ref());
        let omit_mcp_fallback = crate::swarm::can_omit_mcp_fallback(
            &selection.provider,
            thread.runtime_mode,
            thread.interaction_mode,
            mcp_injection.is_some(),
            previous_mcp_error,
        );
        let (swarm, swarm_sections) = if let Some(board) = board {
            let omit_resumed_roster = if let Some(session_id) = resume_session_id.as_deref() {
                let current_hash = crate::swarm::swarm_roster_hash(
                    &crate::swarm::resumed_roster_text(&board, thread.id),
                );
                store
                    .get_swarm_member_roster_state(thread.id)
                    .await?
                    .is_some_and(|(saved_session, saved_hash)| {
                        saved_session == session_id && saved_hash == current_hash
                    })
            } else {
                false
            };
            let (turn, sections) = SwarmTurn::prepare_sections(
                &board,
                thread.id,
                selection.provider.clone(),
                resume_session_id.is_some(),
                crate::swarm::SwarmPromptOptions {
                    omit_mcp_fallback,
                    omit_resumed_roster,
                },
            )?;
            (Some(turn), Some(sections))
        } else {
            (None, None)
        };
        let mut assembled_prompt = crate::swarm::assemble_turn_prompt(
            project_instructions,
            swarm_sections.as_ref(),
            handoff.as_deref(),
            &request_prompt,
            claude_slash,
        );
        assembled_prompt.push_str(&self.memory_pack(thread.project_id).await);
        let assembled_prompt = self.0.secrets.mask(&assembled_prompt);
        let prompt = if claude_slash {
            PromptPayload::claude_slash(request_prompt, Some(assembled_prompt.trim().to_owned()))
        } else {
            PromptPayload::text(assembled_prompt)
        };
        let pre_turn_compact = if !restarted
            && !claude_slash
            && let Some(session_id) = resume_session_id.as_deref()
        {
            self.pre_turn_auto_compact_plan(&thread, &selection, session_id)
                .await
        } else {
            None
        };
        let compacting = Arc::new(AtomicBool::new(pre_turn_compact.is_some()));
        let sent_roster_hash = swarm_sections
            .as_ref()
            .and_then(|sections| sections.sent_roster_hash.clone());
        let request = TurnRequest {
            thread_id: thread.id,
            run_id,
            workspace_dir: workspace_dir.clone(),
            prompt,
            model_selection: selection.clone(),
            runtime_mode: thread.runtime_mode,
            interaction_mode: thread.interaction_mode,
            resume_session_id: resume_session_id.clone(),
            attachments,
            mcp_injection,
            harness_kind,
            is_swarm,
            // Whoever delegated a child waits for its run to end, so it closes at the answer.
            // A capped run also closes, so the next message gets the thread's own permissions.
            keep_open_for_followups: !queued.input.notify_parent
                && queued.input.mode_ceiling.is_none()
                && thread.relationship.as_deref() != Some("swarm-worker"),
        };
        let run = store
            .start_queued_run(run_id, selection.clone(), resume_session_id.clone())
            .await?;
        if let (Some(session_id), Some(roster_hash)) =
            (resume_session_id.as_deref(), sent_roster_hash.as_deref())
            && let Err(error) = store
                .set_swarm_member_roster_state(thread.id, session_id, roster_hash)
                .await
        {
            tracing::warn!(%error, %run_id, "Could not persist swarm roster state");
        }
        let (cancel, cancellation) = watch::channel(false);
        let (done, completion) = self
            .0
            .queued_tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&run_id)
            .map(|done| {
                let completion = done.subscribe();
                (done, completion)
            })
            .unwrap_or_else(|| watch::channel(false));
        let chained_dones = self.take_deferred_dones(run_id);
        self.active().insert(
            thread.id,
            ActiveRun {
                project_id: thread.project_id,
                id: run.id,
                model: selection.clone(),
                driver: driver.clone(),
                cancel,
                stop_requested: false,
                done: completion.clone(),
                wake_depth: queued.input.wake_depth,
                runtime_mode: thread.runtime_mode,
                interaction_mode: thread.interaction_mode,
                thread_modes,
                compacting: compacting.clone(),
                pending: HashMap::new(),
            },
        );
        self.emit(WsServerMessage::RunStarted {
            thread_id: thread.id,
            run,
        });
        self.emit(WsServerMessage::ThreadStatusChanged {
            thread_id: thread.id,
            status: ThreadStatus::Running,
        });
        if swarm.is_some()
            && let Err(error) = self.swarm_state(thread.id, SwarmMemberState::Working).await
        {
            tracing::error!(%error, %run_id, "Could not persist swarm member state");
        }
        if restarted {
            let notice = "ハーネスの再起動で中断されたため、同じセッションで再開します";
            if let Err(error) = self
                .append(NewTurnItem {
                    thread_id: thread.id,
                    run_id,
                    kind: TurnItemKind::SystemNotice,
                    summary: Some(notice.into()),
                    payload: json!({
                        "message": notice,
                        "prompt": crate::resume::RESTART_PROMPT,
                    }),
                    searchable_text: None,
                })
                .await
            {
                tracing::error!(%error, %run_id, "Could not record the restart resume notice");
            }
        }
        let ticket = RunTicket {
            id: run_id,
            done: completion,
        };
        let turn = RunningTurn {
            thread,
            request,
            original_prompt,
            attachment_ids,
            cancellation,
            done,
            chained_dones,
            driver,
            notify_parent: queued.input.notify_parent,
            wake_depth: queued.input.wake_depth,
            mode_ceiling: queued.input.mode_ceiling,
            verify_fix_depth: queued.input.verify_fix_depth,
            last_verify_signature: queued.input.last_verify_signature,
            verify_dead_ends: queued.input.verify_dead_ends,
            fallback_attempts: queued.input.fallback_attempts,
            mcp_token,
            harness_kind,
            swarm,
            workspace_dir,
            verify_command: project.verify_command,
            compacting,
            pre_turn_compact,
        };
        Ok(Some((ticket, turn)))
    }

    async fn pre_turn_auto_compact_plan(
        &self,
        thread: &Thread,
        selection: &ModelSelection,
        session_id: &str,
    ) -> Option<AutoCompactPlan> {
        if !self.0.settings.get().auto_compact_enabled {
            return None;
        }
        if crate::compact::compaction_route(&selection.provider)
            == crate::compact::CompactionRoute::Unsupported
        {
            return None;
        }
        let mut context_window =
            t3_providers::context_window_for(selection.provider.clone(), &selection.model);
        let is_codex = selection.provider == ProviderId::Codex;
        let matches_selection = |snap: &LiveContextUsage| {
            snap.provider == selection.provider
                && snap.model == selection.model
                && snap
                    .session_id
                    .as_deref()
                    .is_none_or(|saved| saved == session_id)
        };
        let live = if is_codex {
            None
        } else {
            self.live_context(thread.id).await.filter(matches_selection)
        };
        let stored = if live.is_none() && !is_codex {
            self.stored_context(thread.id)
                .await
                .filter(matches_selection)
        } else {
            None
        };
        let (usage_source, used_tokens) = if let Some(snap) = live {
            (crate::compact::UsageSource::Live, snap.context_tokens)
        } else if let Some(snap) = stored {
            (crate::compact::UsageSource::Stored, snap.context_tokens)
        } else if matches!(
            selection.provider,
            ProviderId::Claude | ProviderId::Codex | ProviderId::Antigravity
        ) {
            let home = self
                .0
                .session_home
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let provider = selection.provider.clone();
            let sid = session_id.to_owned();
            let sess = tokio::task::spawn_blocking(move || {
                let mut cache = crate::usage::UsageScanCache::default();
                cache.session_context_usage(home.as_deref(), provider, &sid)
            })
            .await
            .ok()
            .flatten()?;
            if let Some(window) = sess.context_window {
                context_window = window;
            }
            (crate::compact::UsageSource::Session, sess.context_tokens)
        } else {
            return None;
        };
        let eval =
            crate::compact::evaluate_compaction(&crate::compact::CompactionEvalInput::for_model(
                selection.provider.clone(),
                &selection.model,
                context_window,
                used_tokens,
                usage_source,
            ));
        eval.should_auto_compact.then(|| AutoCompactPlan {
            route: eval.route,
            session_id: session_id.to_owned(),
            utilization_pct: eval.utilization_pct,
            used_tokens,
            context_window,
        })
    }

    /// Cancels a run that a restart queued again when its provider session turns out unusable.
    pub(super) async fn cancel_unresumable(&self, thread_id: Uuid, run_id: Uuid) -> CoreResult<()> {
        let error = format!("{INTERRUPTED_BY_RESTART} (the provider session could not be resumed)");
        self.0
            .store
            .finish_run(
                run_id,
                FinishRunOutcome {
                    status: RunStatus::Cancelled,
                    provider_session_id: None,
                    input_tokens: None,
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                    reasoning_tokens: None,
                    duration_ms: 0,
                    error_message: Some(error.clone()),
                },
            )
            .await?;
        self.discard_wake_delivery(thread_id, run_id).await;
        self.emit(WsServerMessage::RunStatusChanged {
            thread_id,
            run_id,
            status: RunStatus::Cancelled,
            followup: false,
            error: Some(error),
        });
        Ok(())
    }

    pub(super) fn spawn(&self, turn: RunningTurn) {
        let coordinator = self.clone();
        tokio::spawn(async move {
            let mut next = Some(turn);
            while let Some(turn) = next {
                next = coordinator.execute(turn).await;
            }
        });
    }

    pub async fn interrupt(&self, id: Uuid) -> CoreResult<()> {
        let done = {
            let guard = self.lock_thread(id).await;
            self.0.store.get_thread(id).await?;
            self.interrupt_locked(&guard).await?
        };
        if let Some(mut done) = done {
            let _ = done.wait_for(|completed| *completed).await;
        }
        Ok(())
    }

    pub(crate) async fn interrupt_locked(
        &self,
        guard: &ThreadGuard,
    ) -> CoreResult<Option<watch::Receiver<bool>>> {
        let id = guard.id;
        let done = self.active().get_mut(&id).map(|run| {
            run.stop_requested = true;
            self.cancel(run)
        });
        for run_id in self.0.store.cancel_queued_runs(id).await? {
            self.clear_wake_delivery_cache(id, run_id);
            self.clear_user_run(run_id);
            self.complete_queued_ticket(run_id);
            self.emit(WsServerMessage::RunStatusChanged {
                thread_id: id,
                run_id,
                status: RunStatus::Cancelled,
                followup: false,
                error: Some("Interrupted".into()),
            });
        }
        Ok(done)
    }

    pub(super) fn cancel(&self, run: &mut ActiveRun) -> watch::Receiver<bool> {
        self.0.tokens.revoke_run(run.id);
        run.cancel.send_replace(true);
        run.done.clone()
    }

    pub(crate) fn ensure_accepting_runs(&self) -> CoreResult<()> {
        if self.0.shutting_down.load(Ordering::SeqCst) {
            return Err(CoreError::ProviderUnavailable(
                "server is shutting down".into(),
            ));
        }
        Ok(())
    }

    pub async fn interrupt_all(&self) {
        self.0.shutting_down.store(true, Ordering::SeqCst);
        // In-flight starts already own a thread guard, even before they enter
        // the active map. Later starts observe the shutdown flag under that guard.
        let mut ids: HashSet<_> = self.0.thread_locks.live_keys().into_iter().collect();
        ids.extend(self.active().keys().copied());
        futures_util::future::join_all(ids.into_iter().map(|id| async move {
            let done = {
                let _thread = self.lock_thread(id).await;
                self.active().get_mut(&id).map(|run| self.cancel(run))
            };
            if let Some(mut done) = done {
                let _ = done.wait_for(|completed| *completed).await;
            }
        }))
        .await;
    }

    pub async fn respond_request(&self, id: Uuid, response: PendingResponse) -> CoreResult<()> {
        let _thread = self.lock_thread(id).await;
        let (run_id, driver) = self
            .active()
            .get(&id)
            .filter(|run| run.pending.contains_key(&response.request_id))
            .map(|run| (run.id, run.driver.clone()))
            .ok_or_else(|| CoreError::NotFound("pending request".into()))?;
        let request_id = response.request_id;
        if !driver.respond_request(run_id, response).await? {
            return Err(CoreError::Provider(
                "provider did not accept the response".into(),
            ));
        }
        if let Some(run) = self.active().get_mut(&id) {
            run.pending.remove(&request_id);
        }
        Ok(())
    }
}
