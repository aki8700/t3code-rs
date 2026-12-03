//! Unified single-loop wake scheduler backed by `runs.not_before` and `provider_holds.until`.
//!
//! Coalesces wakeups via `tokio::sync::Notify` and sleeps until the earliest due timestamp.

use chrono::Utc;
use std::{sync::Arc, time::Duration};
use t3_core::CoreResult;
use t3_store::SqliteStore;
use tokio::sync::Notify;
use uuid::Uuid;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct WakeTick {
    pub(crate) expired_holds: usize,
    pub(crate) due_threads: Vec<Uuid>,
}

/// Single `tokio::sync::Notify` scheduler that watches `runs.not_before` and `provider_holds.until`.
#[derive(Clone)]
pub(crate) struct WakeScheduler {
    store: SqliteStore,
    wake: Arc<Notify>,
}

impl WakeScheduler {
    pub(crate) fn new(store: SqliteStore) -> Self {
        Self {
            store,
            wake: Arc::new(Notify::new()),
        }
    }

    /// Wakes the scheduler loop immediately so newly enqueued runs or updated holds are re-evaluated.
    pub(crate) fn notify(&self) {
        self.wake.notify_one();
    }

    /// Prunes expired provider holds and returns thread IDs that have at least one due queued run.
    pub(crate) async fn tick_once(&self) -> CoreResult<WakeTick> {
        let expired_holds = self.store.prune_expired_provider_holds(Utc::now()).await?;
        let due_threads = self.store.queued_threads().await?;
        Ok(WakeTick {
            expired_holds,
            due_threads,
        })
    }

    /// Computes how long to wait until the next scheduled `runs.not_before` or `provider_holds.until`.
    pub(crate) async fn next_wait(&self) -> CoreResult<Option<Duration>> {
        let Some(due_at) = self.store.next_scheduled_wakeup().await? else {
            return Ok(None);
        };
        let delta = due_at.signed_duration_since(Utc::now());
        let wait = delta.to_std().unwrap_or(Duration::ZERO);
        Ok(Some(if wait.is_zero() {
            Duration::ZERO
        } else {
            wait + Duration::from_millis(25)
        }))
    }

    /// Runs the single wake loop, invoking `on_tick` whenever any hold expires or due threads are ready.
    pub(crate) fn spawn<F, Fut>(self, mut on_tick: F) -> tokio::task::JoinHandle<()>
    where
        F: FnMut(WakeTick) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        tokio::spawn(async move {
            loop {
                match self.tick_once().await {
                    Ok(tick) if tick.expired_holds > 0 || !tick.due_threads.is_empty() => {
                        on_tick(tick).await;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(%error, "wake scheduler tick failed");
                    }
                }
                match self.next_wait().await {
                    Ok(Some(delay)) if !delay.is_zero() => {
                        tokio::select! {
                            () = self.wake.notified() => {}
                            () = tokio::time::sleep(delay) => {}
                        }
                    }
                    Ok(Some(_)) => {
                        tokio::task::yield_now().await;
                    }
                    Ok(None) => {
                        self.wake.notified().await;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "wake scheduler next_wait failed");
                        tokio::select! {
                            () = self.wake.notified() => {}
                            () = tokio::time::sleep(Duration::from_secs(5)) => {}
                        }
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_core::{
        InteractionMode, ModelSelection, NewTurnItem, ProviderHold, ProviderId, Run, RunStatus,
        RunTrigger, RuntimeMode, StorageConfig, Store, Thread, ThreadStatus, TurnItemKind,
    };
    use t3_store::QueuedRunInput;

    async fn fixture() -> (SqliteStore, Uuid) {
        let store = SqliteStore::open_in_memory(StorageConfig::default()).unwrap();
        let project = store
            .create_project("Scheduler".into(), "/tmp/scheduler".into())
            .await
            .unwrap();
        let now = Utc::now();
        let thread = store
            .create_thread(Thread {
                id: Uuid::new_v4(),
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "Wake".into(),
                model_selection: ModelSelection::default(),
                runtime_mode: RuntimeMode::AutoAcceptEdits,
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
        (store, thread.id)
    }

    fn queued_input() -> QueuedRunInput {
        QueuedRunInput {
            model_selection: ModelSelection {
                provider: ProviderId::Mock,
                model: "mock".into(),
                effort: None,
                agent: None,
            },
            attachment_ids: Vec::new(),
            notify_parent: false,
            wake_depth: 0,
            mode_ceiling: None,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
        }
    }

    fn make_run(thread_id: Uuid, prompt: &str) -> (Run, NewTurnItem) {
        let id = Uuid::new_v4();
        let run = Run {
            id,
            thread_id,
            ordinal: 1,
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            status: RunStatus::Queued,
            prompt: prompt.into(),
            provider_session_id: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: None,
            error_message: None,
            started_at: Utc::now(),
            completed_at: None,
        };
        let item = NewTurnItem {
            thread_id,
            run_id: id,
            kind: TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": prompt}),
            searchable_text: None,
        };
        (run, item)
    }

    #[tokio::test]
    async fn wake_scheduler_delays_until_not_before_then_dispatches() {
        let (store, thread_id) = fixture().await;
        let scheduler = WakeScheduler::new(store.clone());

        let (run, item) = make_run(thread_id, "delayed wake");
        let not_before = Utc::now() + chrono::Duration::milliseconds(80);
        store
            .enqueue_scheduled_run(
                run,
                item,
                queued_input(),
                RunTrigger::SwarmWake,
                Some(not_before),
                Some("wake-delay".into()),
            )
            .await
            .unwrap();

        // Not due immediately.
        let initial = scheduler.tick_once().await.unwrap();
        assert!(initial.due_threads.is_empty());
        assert!(scheduler.next_wait().await.unwrap().is_some());

        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = Arc::new(tokio::sync::Mutex::new(Some(tx)));
        let tx_clone = Arc::clone(&tx);
        let handle = scheduler.clone().spawn(move |tick| {
            let tx = Arc::clone(&tx_clone);
            async move {
                if tick.due_threads.contains(&thread_id)
                    && let Some(sender) = tx.lock().await.take()
                {
                    let _ = sender.send(());
                }
            }
        });
        tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .expect("scheduler did not wake when not_before elapsed")
            .unwrap();
        handle.abort();
    }

    #[tokio::test]
    async fn wake_scheduler_coalesces_duplicate_wakes_and_expires_provider_holds() {
        let (store, thread_id) = fixture().await;
        let scheduler = WakeScheduler::new(store.clone());

        // Enqueue two wakes with the same dedupe_key: they coalesce into 1 queued run.
        let (r1, i1) = make_run(thread_id, "wake 1");
        let (r2, i2) = make_run(thread_id, "wake 2");
        store
            .enqueue_scheduled_run(
                r1,
                i1,
                queued_input(),
                RunTrigger::SwarmWake,
                None,
                Some("swarm-wake".into()),
            )
            .await
            .unwrap();
        store
            .enqueue_scheduled_run(
                r2,
                i2,
                queued_input(),
                RunTrigger::SwarmWake,
                None,
                Some("swarm-wake".into()),
            )
            .await
            .unwrap();
        assert_eq!(store.list_queued_runs(thread_id).await.unwrap().len(), 1);
        assert_eq!(
            store
                .next_queued_run(thread_id)
                .await
                .unwrap()
                .unwrap()
                .prompt,
            "wake 2"
        );

        // Add a short provider hold and confirm scheduler wakes and prunes it on expiry.
        let hold_until = Utc::now() + chrono::Duration::milliseconds(60);
        store
            .upsert_provider_hold(ProviderHold {
                scope_key: "claude:default".into(),
                provider: ProviderId::Claude,
                model: None,
                until: hold_until,
                reason: "quota".into(),
            })
            .await
            .unwrap();
        // Cancel the queued run so only the provider hold remains.
        store.cancel_queued_runs(thread_id).await.unwrap();

        let pruned = Arc::new(AtomicUsize::new(0));
        let pruned_clone = Arc::clone(&pruned);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = Arc::new(tokio::sync::Mutex::new(Some(tx)));
        let tx_clone = Arc::clone(&tx);
        let handle = scheduler.clone().spawn(move |tick| {
            let pruned = Arc::clone(&pruned_clone);
            let tx = Arc::clone(&tx_clone);
            async move {
                if tick.expired_holds > 0 {
                    pruned.fetch_add(tick.expired_holds, Ordering::SeqCst);
                    if let Some(sender) = tx.lock().await.take() {
                        let _ = sender.send(());
                    }
                }
            }
        });
        // Rapid notifications coalesce without error.
        scheduler.notify();
        scheduler.notify();

        tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .expect("scheduler did not wake on provider hold expiry")
            .unwrap();
        assert_eq!(pruned.load(Ordering::SeqCst), 1);
        assert!(
            store
                .list_active_provider_holds(Utc::now())
                .await
                .unwrap()
                .is_empty()
        );
        handle.abort();
    }
}
