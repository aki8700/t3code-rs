use super::*;

impl RunCoordinator {
    pub async fn cancel_queued_run(&self, thread_id: Uuid, run_id: Uuid) -> CoreResult<bool> {
        let guard = self.lock_thread(thread_id).await;
        self.cancel_queued_locked(&guard, run_id).await
    }

    /// Cancels a queued run. The caller holds the thread lock, so the run cannot start meanwhile.
    pub(crate) async fn cancel_queued_locked(
        &self,
        guard: &ThreadGuard,
        run_id: Uuid,
    ) -> CoreResult<bool> {
        let thread_id = guard.id;
        let cancelled = self.0.store.cancel_queued_run(thread_id, run_id).await?;
        if cancelled {
            self.finish_withdrawal(thread_id, run_id);
        }
        Ok(cancelled)
    }

    fn finish_withdrawal(&self, thread_id: Uuid, run_id: Uuid) {
        self.clear_wake_delivery_cache(thread_id, run_id);
        self.clear_user_run(run_id);
        self.complete_queued_ticket(run_id);
        self.emit(WsServerMessage::RunStatusChanged {
            thread_id,
            run_id,
            status: RunStatus::Cancelled,
            followup: false,
            error: Some("Cancelled".into()),
        });
    }

    pub(crate) async fn mutate_queue(
        &self,
        thread_id: Uuid,
        run_id: Uuid,
        action: t3_core::QueuedRunAction,
    ) -> CoreResult<Vec<t3_store::QueuedRunSummary>> {
        use t3_core::QueuedRunAction;
        let guard = self.lock_thread(thread_id).await;
        let thread = self.0.store.get_thread(thread_id).await?;
        self.0
            .store
            .mutate_queued_run(thread_id, run_id, action)
            .await?;
        if action == QueuedRunAction::Withdraw {
            self.finish_withdrawal(thread_id, run_id);
        }
        if matches!(action, QueuedRunAction::Promote | QueuedRunAction::Unhold)
            && !self.0.shutting_down.load(Ordering::SeqCst)
            && !self.active().contains_key(&thread_id)
            && let Some((_, turn)) = self.start_next(&guard, thread.project_id, None).await?
        {
            self.spawn(turn);
        }
        self.0.store.list_queued_runs(thread_id).await
    }

    pub async fn monitor_snapshot(&self, active_shells: usize) -> CoreResult<MonitorSnapshot> {
        let (entries, pending_requests) = {
            let active = self.active();
            let mut entries = Vec::with_capacity(active.len());
            let mut pending = Vec::new();
            for (&thread_id, run) in active.iter() {
                entries.push((
                    thread_id,
                    run.project_id,
                    run.id,
                    run.model.clone(),
                    run.pending.len(),
                ));
                pending.extend(run.pending.values().cloned());
            }
            (entries, pending)
        };
        let mut active_runs = Vec::with_capacity(entries.len());
        for (thread_id, project_id, run_id, model_selection, pending_count) in entries {
            if let Ok(thread) = self.0.store.get_thread(thread_id).await {
                active_runs.push(MonitorActiveRun {
                    thread_id,
                    project_id,
                    run_id,
                    title: thread.title,
                    model_selection,
                    status: thread.status,
                    pending_count,
                });
            }
        }
        let queued_thread_ids = self.0.store.queued_threads().await?;
        Ok(MonitorSnapshot {
            active_runs,
            pending_requests,
            queued_thread_ids,
            active_shells,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WsServerMessage> {
        self.0.events.subscribe()
    }

    pub(crate) fn emit(&self, event: WsServerMessage) {
        if let WsServerMessage::ThreadStatusChanged { thread_id, status } = &event
            && !self
                .0
                .thread_status_deduper
                .should_emit(*thread_id, *status)
        {
            return;
        }
        let _ = self.0.events.send(event);
    }

    pub(super) fn user_run_pending(&self, run_id: Uuid) -> bool {
        self.0
            .user_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&run_id)
    }

    pub(crate) fn clear_user_run(&self, run_id: Uuid) {
        self.0
            .user_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&run_id);
    }

    pub(crate) fn complete_queued_ticket(&self, run_id: Uuid) {
        if let Some(done) = self
            .0
            .queued_tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&run_id)
        {
            done.send_replace(true);
        }
        self.complete_deferred_dones(run_id);
    }

    pub(super) fn defer_dones_for_queued_run(&self, run_id: Uuid, dones: Vec<watch::Sender<bool>>) {
        self.0
            .queued_chained_dones
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(run_id)
            .or_default()
            .extend(dones);
    }

    pub(super) fn take_deferred_dones(&self, run_id: Uuid) -> Vec<watch::Sender<bool>> {
        self.0
            .queued_chained_dones
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&run_id)
            .unwrap_or_default()
    }

    pub(super) fn complete_deferred_dones(&self, run_id: Uuid) {
        for done in self.take_deferred_dones(run_id) {
            done.send_replace(true);
        }
    }

    pub(crate) async fn pending(&self, id: Uuid) -> Vec<PendingRequest> {
        self.active()
            .get(&id)
            .map(|run| run.pending.values().cloned().collect())
            .unwrap_or_default()
    }
}
