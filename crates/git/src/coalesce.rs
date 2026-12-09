use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use t3_core::{CoreError, CoreResult};
use tokio::sync::{Mutex, Notify};

struct SlotState<T> {
    in_flight: bool,
    due_after_in_flight: bool,
    completed_cycle: u64,
    last_result: Option<Result<T, String>>,
}

impl<T> Default for SlotState<T> {
    fn default() -> Self {
        Self {
            in_flight: false,
            due_after_in_flight: false,
            completed_cycle: 0,
            last_result: None,
        }
    }
}

struct Slot<T> {
    state: std::sync::Mutex<SlotState<T>>,
    notify: Notify,
}

impl<T> Slot<T> {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, SlotState<T>> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            state: std::sync::Mutex::new(SlotState::default()),
            notify: Notify::new(),
        }
    }
}

struct InFlightGuard<T> {
    slot: Arc<Slot<T>>,
    armed: bool,
}

impl<T> Drop for InFlightGuard<T> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.slot.lock_state();
            state.in_flight = false;
            state.due_after_in_flight = false;
            self.slot.notify.notify_waiters();
        }
    }
}

/// Coalesces concurrent repository operations by repo path into at most one in-flight run
/// plus one follow-up rerun (`in_flight` + `due_after_in_flight`).
pub struct RepoCoalescer<T> {
    slots: Mutex<HashMap<PathBuf, Arc<Slot<T>>>>,
}

impl<T> Default for RepoCoalescer<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> RepoCoalescer<T> {
    pub fn new() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
        }
    }
}

impl<T: Clone + Send + 'static> RepoCoalescer<T> {
    pub async fn run<F, Fut>(&self, repo: &Path, work: F) -> CoreResult<T>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = CoreResult<T>>,
    {
        let repo_key = repo.to_path_buf();
        let slot = {
            let mut slots = self.slots.lock().await;
            Arc::clone(slots.entry(repo_key.clone()).or_default())
        };

        let target_cycle = {
            let mut state = slot.lock_state();
            if state.in_flight {
                state.due_after_in_flight = true;
                Some(state.completed_cycle + 2)
            } else {
                state.in_flight = true;
                state.due_after_in_flight = false;
                None
            }
        };

        if let Some(target_cycle) = target_cycle {
            loop {
                let notified = slot.notify.notified();
                tokio::pin!(notified);
                {
                    let state = slot.lock_state();
                    if state.completed_cycle >= target_cycle || !state.in_flight {
                        return match state.last_result.clone() {
                            Some(Ok(value)) => Ok(value),
                            Some(Err(err)) => Err(CoreError::Git(err)),
                            None => Err(CoreError::Git(
                                "coalesced git operation finished without a result".into(),
                            )),
                        };
                    }
                    notified.as_mut().enable();
                }
                notified.await;
            }
        }

        let mut guard = InFlightGuard {
            slot: Arc::clone(&slot),
            armed: true,
        };

        loop {
            let res = work().await;
            let cached = match &res {
                Ok(value) => Ok(value.clone()),
                Err(err) => Err(err.to_string()),
            };

            let rerun = {
                let mut state = slot.lock_state();
                state.completed_cycle += 1;
                state.last_result = Some(cached);
                if state.due_after_in_flight {
                    state.due_after_in_flight = false;
                    slot.notify.notify_waiters();
                    true
                } else {
                    state.in_flight = false;
                    guard.armed = false;
                    slot.notify.notify_waiters();
                    false
                }
            };
            if rerun {
                continue;
            }

            let mut slots = self.slots.lock().await;
            if let Some(current) = slots.get(&repo_key)
                && Arc::ptr_eq(current, &slot)
            {
                let st = slot.lock_state();
                if !st.in_flight {
                    slots.remove(&repo_key);
                }
            }
            return res;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Barrier;

    #[tokio::test]
    async fn coalesces_five_concurrent_calls_for_same_repo_into_at_most_two_runs() {
        let coalescer = Arc::new(RepoCoalescer::<usize>::new());
        let repo = PathBuf::from("/tmp/repo-coalesce-same");
        let calls = Arc::new(AtomicUsize::new(0));
        let first_started = Arc::new(Barrier::new(2));

        let c0 = Arc::clone(&coalescer);
        let r0 = repo.clone();
        let calls0 = Arc::clone(&calls);
        let started0 = Arc::clone(&first_started);
        let leader = tokio::spawn(async move {
            c0.run(&r0, || {
                let calls = Arc::clone(&calls0);
                let started = Arc::clone(&started0);
                async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        started.wait().await;
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                    Ok(n)
                }
            })
            .await
        });

        first_started.wait().await;

        let mut followers = Vec::new();
        for _ in 0..4 {
            let c = Arc::clone(&coalescer);
            let r = repo.clone();
            let calls_clone = Arc::clone(&calls);
            followers.push(tokio::spawn(async move {
                c.run(&r, || {
                    let calls = Arc::clone(&calls_clone);
                    async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(n)
                    }
                })
                .await
            }));
        }

        let leader_val = leader.await.unwrap().unwrap();
        assert_eq!(leader_val, 2);
        for handle in followers {
            let val = handle.await.unwrap().unwrap();
            assert_eq!(val, 2);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn distinct_repo_paths_execute_in_parallel_without_blocking() {
        let coalescer = Arc::new(RepoCoalescer::<&'static str>::new());
        let barrier = Arc::new(Barrier::new(2));

        let c_a = Arc::clone(&coalescer);
        let b_a = Arc::clone(&barrier);
        let task_a = tokio::spawn(async move {
            c_a.run(Path::new("/tmp/repo-a"), || {
                let b = Arc::clone(&b_a);
                async move {
                    b.wait().await;
                    Ok("a")
                }
            })
            .await
        });

        let c_b = Arc::clone(&coalescer);
        let b_b = Arc::clone(&barrier);
        let task_b = tokio::spawn(async move {
            c_b.run(Path::new("/tmp/repo-b"), || {
                let b = Arc::clone(&b_b);
                async move {
                    b.wait().await;
                    Ok("b")
                }
            })
            .await
        });

        let (res_a, res_b) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(task_a, task_b)
        })
        .await
        .expect("distinct repositories must not block each other");

        assert_eq!(res_a.unwrap().unwrap(), "a");
        assert_eq!(res_b.unwrap().unwrap(), "b");
    }

    #[tokio::test]
    async fn cancelled_leader_releases_slot_and_unblocks_followers_and_future_calls() {
        let coalescer = Arc::new(RepoCoalescer::<usize>::new());
        let repo = PathBuf::from("/tmp/repo-coalesce-cancel");
        let started = Arc::new(Barrier::new(2));

        let c_leader = Arc::clone(&coalescer);
        let r_leader = repo.clone();
        let started_leader = Arc::clone(&started);
        let leader = tokio::spawn(async move {
            c_leader
                .run(&r_leader, || {
                    let started = Arc::clone(&started_leader);
                    async move {
                        started.wait().await;
                        std::future::pending::<CoreResult<usize>>().await
                    }
                })
                .await
        });

        started.wait().await;

        let c_f = Arc::clone(&coalescer);
        let r_f = repo.clone();
        let follower = tokio::spawn(async move { c_f.run(&r_f, || async { Ok(99) }).await });

        tokio::time::sleep(Duration::from_millis(20)).await;
        leader.abort();
        let _ = leader.await;

        let follower_res = tokio::time::timeout(Duration::from_secs(2), follower)
            .await
            .expect("follower must not hang after leader cancellation")
            .unwrap();
        assert!(follower_res.is_err());

        let next_res = tokio::time::timeout(
            Duration::from_secs(2),
            coalescer.run(&repo, || async { Ok(42) }),
        )
        .await
        .expect("subsequent call must not hang after leader cancellation")
        .unwrap();
        assert_eq!(next_res, 42);
    }

    #[tokio::test]
    async fn follower_does_not_miss_wakeup_when_leader_finishes_concurrently() {
        let coalescer = Arc::new(RepoCoalescer::<usize>::new());
        let repo = PathBuf::from("/tmp/repo-coalesce-wakeup");

        for round in 0..50 {
            let c1 = Arc::clone(&coalescer);
            let r1 = repo.clone();
            let t1 = tokio::spawn(async move { c1.run(&r1, || async move { Ok(round) }).await });

            let c2 = Arc::clone(&coalescer);
            let r2 = repo.clone();
            let t2 = tokio::spawn(async move { c2.run(&r2, || async move { Ok(round) }).await });

            let joined = async { tokio::join!(t1, t2) };
            let (a, b) = tokio::time::timeout(Duration::from_secs(2), joined)
                .await
                .expect("concurrent leader and follower must not miss wakeup");

            assert_eq!(a.unwrap().unwrap(), round);
            assert_eq!(b.unwrap().unwrap(), round);
        }
    }
}
