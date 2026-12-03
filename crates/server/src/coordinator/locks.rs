use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{OwnedRwLockWriteGuard, RwLock};
use uuid::Uuid;

/// The registry is locked only to find a key. Holders and waiters keep the
/// individual lock alive even when an operation is cancelled.
#[derive(Default)]
pub(crate) struct KeyedLocks(Mutex<HashMap<Uuid, Weak<RwLock<()>>>>);

impl KeyedLocks {
    pub(crate) fn get(&self, id: Uuid) -> Arc<RwLock<()>> {
        let mut locks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lock) = locks.get(&id).and_then(Weak::upgrade) {
            return lock;
        }
        if locks.len() == locks.capacity() {
            locks.retain(|_, lock| lock.strong_count() > 0);
        }
        let lock = Arc::new(RwLock::new(()));
        locks.insert(id, Arc::downgrade(&lock));
        lock
    }

    pub(super) fn live_keys(&self) -> Vec<Uuid> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|(&id, lock)| (lock.strong_count() > 0).then_some(id))
            .collect()
    }
}

pub(crate) struct ThreadGuard {
    pub(crate) id: Uuid,
    _guard: OwnedRwLockWriteGuard<()>,
}

/// Exclusive lock on a swarm board. Thread locks acquired under a board lock must
/// go through `BoardGuard::lock_thread` so the `board_locks -> thread_locks`
/// acquisition order is enforced at the type level.
pub(crate) struct BoardGuard {
    coordinator: super::RunCoordinator,
    _guard: OwnedRwLockWriteGuard<()>,
}

impl BoardGuard {
    pub(crate) async fn lock_thread(&self, id: Uuid) -> ThreadGuard {
        self.coordinator.lock_thread(id).await
    }
}

impl super::RunCoordinator {
    pub(crate) async fn lock_thread(&self, id: Uuid) -> ThreadGuard {
        ThreadGuard {
            id,
            _guard: self.0.thread_locks.get(id).write_owned().await,
        }
    }

    pub(crate) async fn lock_board_by_id(&self, board_id: Uuid) -> BoardGuard {
        BoardGuard {
            coordinator: self.clone(),
            _guard: self.0.board_locks.get(board_id).write_owned().await,
        }
    }
}
