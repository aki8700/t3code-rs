//! Stale-while-revalidate caches for endpoints that spawn CLIs or scan the filesystem.
//!
//! A cold or forced call computes inline (concurrent callers share one computation).
//! A stale call returns the previous value at once and refreshes in the background.

use std::{
    collections::HashMap,
    future::Future,
    hash::Hash,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::sync::Mutex as AsyncMutex;

/// A stale value older than this is recomputed inline instead of being served.
const MAX_STALE: Duration = Duration::from_secs(600);

pub(crate) struct SwrCell<T> {
    slot: StdMutex<Option<(Instant, T)>>,
    refreshing: AtomicBool,
    gate: AsyncMutex<()>,
}

impl<T> Default for SwrCell<T> {
    fn default() -> Self {
        Self {
            slot: StdMutex::new(None),
            refreshing: AtomicBool::new(false),
            gate: AsyncMutex::new(()),
        }
    }
}

impl<T: Clone + Send + 'static> SwrCell<T> {
    fn peek(&self) -> Option<(Duration, T)> {
        self.slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|(at, value)| (at.elapsed(), value.clone()))
    }

    fn store(&self, value: T) {
        *self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((Instant::now(), value));
    }

    /// Drops the cached value so the next call recomputes inline.
    pub(crate) fn invalidate(&self) {
        *self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    pub(crate) async fn get<F, Fut>(self: &Arc<Self>, ttl: Duration, force: bool, make: F) -> T
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        if !force && let Some((age, value)) = self.peek() {
            if age < ttl {
                return value;
            }
            if age < MAX_STALE {
                if !self.refreshing.swap(true, Ordering::AcqRel) {
                    let this = Arc::clone(self);
                    tokio::spawn(async move {
                        // Reset the flag even if `make` panics, or the cell would never refresh again.
                        let _reset = ResetRefreshing(Arc::clone(&this));
                        let value = make().await;
                        this.store(value);
                    });
                }
                return value;
            }
        }
        let _flight = self.gate.lock().await;
        if !force
            && let Some((age, value)) = self.peek()
            && age < ttl
        {
            return value;
        }
        let value = make().await;
        self.store(value.clone());
        value
    }
}

struct ResetRefreshing<T>(Arc<SwrCell<T>>);

impl<T> Drop for ResetRefreshing<T> {
    fn drop(&mut self) {
        self.0.refreshing.store(false, Ordering::Release);
    }
}

/// Bounded map of independent cells (for example one per project root).
pub(crate) struct KeyedSwr<K, T> {
    cells: StdMutex<HashMap<K, Arc<SwrCell<T>>>>,
    max: usize,
}

impl<K, T> KeyedSwr<K, T> {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            cells: StdMutex::new(HashMap::new()),
            max,
        }
    }
}

impl<K: Hash + Eq, T: Clone + Send + 'static> KeyedSwr<K, T> {
    pub(crate) async fn get<F, Fut>(&self, key: K, ttl: Duration, force: bool, make: F) -> T
    where
        F: Fn() -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        let cell = {
            let mut cells = self
                .cells
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if cells.len() >= self.max && !cells.contains_key(&key) {
                cells.clear();
            }
            Arc::clone(cells.entry(key).or_default())
        };
        cell.get(ttl, force, make).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn cell_serves_fresh_value_without_recomputing() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cell: Arc<SwrCell<usize>> = Arc::default();
        let make = {
            let calls = Arc::clone(&calls);
            move || {
                let calls = Arc::clone(&calls);
                async move { calls.fetch_add(1, Ordering::SeqCst) + 1 }
            }
        };
        assert_eq!(
            cell.get(Duration::from_secs(60), false, make.clone()).await,
            1
        );
        assert_eq!(
            cell.get(Duration::from_secs(60), false, make.clone()).await,
            1
        );
        assert_eq!(
            cell.get(Duration::from_secs(60), true, make.clone()).await,
            2
        );
        cell.invalidate();
        assert_eq!(cell.get(Duration::from_secs(60), false, make).await, 3);
    }

    #[tokio::test]
    async fn stale_value_is_returned_while_refreshing_in_background() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cell: Arc<SwrCell<usize>> = Arc::default();
        let make = {
            let calls = Arc::clone(&calls);
            move || {
                let calls = Arc::clone(&calls);
                async move { calls.fetch_add(1, Ordering::SeqCst) + 1 }
            }
        };
        assert_eq!(cell.get(Duration::ZERO, false, make.clone()).await, 1);
        // ttl zero: stale at once; the old value comes back and a refresh runs behind it.
        assert_eq!(cell.get(Duration::ZERO, false, make.clone()).await, 1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(cell.peek().map(|(_, value)| value), Some(2));
    }

    #[tokio::test]
    async fn keyed_cells_are_independent() {
        let keyed: KeyedSwr<&'static str, usize> = KeyedSwr::new(2);
        let ttl = Duration::from_secs(60);
        assert_eq!(keyed.get("a", ttl, false, || async { 1 }).await, 1);
        assert_eq!(keyed.get("b", ttl, false, || async { 2 }).await, 2);
        assert_eq!(keyed.get("a", ttl, false, || async { 9 }).await, 1);
    }
}
