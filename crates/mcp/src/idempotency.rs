use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
    time::{Duration, Instant},
};
use t3_core::{CoreError, CoreResult};
use uuid::Uuid;

pub(crate) const IDEMPOTENCY_TTL: Duration = Duration::from_secs(15 * 60);
pub(crate) const IDEMPOTENCY_MAX_ENTRIES: usize = 512;

pub(crate) type Fingerprint = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct IdempotencyKey {
    tool: String,
    thread_id: Option<Uuid>,
    key: String,
}

impl IdempotencyKey {
    pub(crate) fn new(tool: &str, thread_id: Option<Uuid>, key: String) -> Self {
        Self {
            tool: tool.to_owned(),
            thread_id,
            key,
        }
    }
}

#[derive(Debug, Clone)]
enum EntryState {
    Pending,
    Completed(Value),
}

#[derive(Debug, Clone)]
struct CacheEntry {
    fingerprint: Fingerprint,
    state: EntryState,
    inserted_at: Instant,
}

pub(crate) enum ReserveOutcome<'a> {
    Reserved(IdempotencyReservation<'a>),
    Replayed(Value),
}

/// RAII reservation guard that clears a `Pending` entry on drop unless completed.
pub(crate) struct IdempotencyReservation<'a> {
    cache: &'a IdempotencyCache,
    key: Option<IdempotencyKey>,
    fingerprint: Fingerprint,
}

impl IdempotencyReservation<'_> {
    pub(crate) fn complete(mut self, response: Value) {
        if let Some(key) = self.key.take() {
            self.cache
                .complete_at(&key, &self.fingerprint, response, Instant::now());
        }
    }

    #[cfg(test)]
    fn complete_at(mut self, response: Value, now: Instant) {
        if let Some(key) = self.key.take() {
            self.cache
                .complete_at(&key, &self.fingerprint, response, now);
        }
    }
}

impl Drop for IdempotencyReservation<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.cache.abort(&key, &self.fingerprint);
        }
    }
}

/// Bounded in-memory idempotency cache for mutating MCP tool calls (15-minute TTL, 512-entry cap).
pub(crate) struct IdempotencyCache {
    ttl: Duration,
    max_entries: usize,
    entries: Mutex<HashMap<IdempotencyKey, CacheEntry>>,
}

impl Default for IdempotencyCache {
    fn default() -> Self {
        Self::new(IDEMPOTENCY_TTL, IDEMPOTENCY_MAX_ENTRIES)
    }
}

impl IdempotencyCache {
    pub(crate) fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries: max_entries.max(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn reserve(
        &self,
        key: IdempotencyKey,
        fingerprint: Fingerprint,
    ) -> CoreResult<ReserveOutcome<'_>> {
        self.reserve_at(key, fingerprint, Instant::now())
    }

    pub(crate) fn reserve_at(
        &self,
        key: IdempotencyKey,
        fingerprint: Fingerprint,
        now: Instant,
    ) -> CoreResult<ReserveOutcome<'_>> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_expired_locked(&mut entries, now);
        if let Some(entry) = entries.get(&key) {
            if entry.fingerprint != fingerprint {
                return Err(CoreError::InvalidArgument(format!(
                    "idempotency_key '{}' was already used with different arguments for {}",
                    key.key, key.tool
                )));
            }
            return match &entry.state {
                EntryState::Completed(response) => Ok(ReserveOutcome::Replayed(response.clone())),
                EntryState::Pending => Err(CoreError::InvalidArgument(format!(
                    "idempotency_key '{}' is already in progress for {}",
                    key.key, key.tool
                ))),
            };
        }
        self.evict_if_full_locked(&mut entries, &key);
        entries.insert(
            key.clone(),
            CacheEntry {
                fingerprint,
                state: EntryState::Pending,
                inserted_at: now,
            },
        );
        Ok(ReserveOutcome::Reserved(IdempotencyReservation {
            cache: self,
            key: Some(key),
            fingerprint,
        }))
    }

    fn complete_at(
        &self,
        key: &IdempotencyKey,
        fingerprint: &Fingerprint,
        response: Value,
        now: Instant,
    ) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_expired_locked(&mut entries, now);
        if let Some(entry) = entries.get_mut(key) {
            if entry.fingerprint == *fingerprint && matches!(entry.state, EntryState::Pending) {
                entry.state = EntryState::Completed(response);
                entry.inserted_at = now;
            }
            return;
        }
        self.evict_if_full_locked(&mut entries, key);
        entries.insert(
            key.clone(),
            CacheEntry {
                fingerprint: *fingerprint,
                state: EntryState::Completed(response),
                inserted_at: now,
            },
        );
    }

    fn abort(&self, key: &IdempotencyKey, fingerprint: &Fingerprint) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.get(key).is_some_and(|entry| {
            entry.fingerprint == *fingerprint && matches!(entry.state, EntryState::Pending)
        }) {
            entries.remove(key);
        }
    }

    fn evict_if_full_locked(
        &self,
        entries: &mut HashMap<IdempotencyKey, CacheEntry>,
        incoming: &IdempotencyKey,
    ) {
        while entries.len() >= self.max_entries && !entries.contains_key(incoming) {
            let victim = entries
                .iter()
                .filter(|(_, entry)| matches!(entry.state, EntryState::Completed(_)))
                .min_by_key(|(_, entry)| entry.inserted_at)
                .or_else(|| entries.iter().min_by_key(|(_, entry)| entry.inserted_at))
                .map(|(k, _)| k.clone());
            let Some(oldest) = victim else {
                break;
            };
            entries.remove(&oldest);
        }
    }

    fn prune_expired_locked(
        &self,
        entries: &mut HashMap<IdempotencyKey, CacheEntry>,
        now: Instant,
    ) {
        entries.retain(|_, entry| now.saturating_duration_since(entry.inserted_at) < self.ttl);
    }
}

/// Computes a deterministic 32-byte BLAKE3 canonical fingerprint for a tool invocation's arguments.
pub(crate) fn canonical_fingerprint(args: &Value) -> Fingerprint {
    fn canonicalize(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let ordered: BTreeMap<&str, Value> = map
                    .iter()
                    .map(|(k, v)| (k.as_str(), canonicalize(v)))
                    .collect();
                let mut out = serde_json::Map::with_capacity(ordered.len());
                for (k, v) in ordered {
                    out.insert(k.to_owned(), v);
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(canonicalize).collect()),
            other => other.clone(),
        }
    }
    let bytes = serde_json::to_vec(&canonicalize(args)).unwrap_or_default();
    *blake3::hash(&bytes).as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn replays_identical_args_rejects_mismatch_and_expires_after_ttl() {
        let cache = IdempotencyCache::new(Duration::from_secs(60), 2);
        let start = Instant::now();
        let key = IdempotencyKey::new("thread_send", None, "req-1".into());
        let fp_a = canonical_fingerprint(&json!({"prompt": "hi", "behavior": "queue"}));
        let fp_a_reordered = canonical_fingerprint(&json!({"behavior": "queue", "prompt": "hi"}));
        let fp_b = canonical_fingerprint(&json!({"prompt": "different"}));
        assert_eq!(fp_a, fp_a_reordered);
        assert_ne!(fp_a, fp_b);
        assert_eq!(fp_a.len(), 32);

        let guard = match cache.reserve_at(key.clone(), fp_a, start).unwrap() {
            ReserveOutcome::Reserved(guard) => guard,
            ReserveOutcome::Replayed(_) => panic!("expected fresh reservation"),
        };
        guard.complete_at(json!({"run_id": "r1"}), start);

        match cache
            .reserve_at(key.clone(), fp_a_reordered, start + Duration::from_secs(10))
            .unwrap()
        {
            ReserveOutcome::Replayed(value) => assert_eq!(value, json!({"run_id": "r1"})),
            ReserveOutcome::Reserved(_) => panic!("expected replay"),
        }
        assert!(
            cache
                .reserve_at(key.clone(), fp_b, start + Duration::from_secs(10))
                .is_err()
        );
        // Expired after TTL.
        assert!(matches!(
            cache
                .reserve_at(key, fp_b, start + Duration::from_secs(61))
                .unwrap(),
            ReserveOutcome::Reserved(_)
        ));
    }

    #[test]
    fn rejects_concurrent_in_flight_requests_and_clears_on_drop() {
        let cache = IdempotencyCache::new(IDEMPOTENCY_TTL, 4);
        let start = Instant::now();
        let key = IdempotencyKey::new("thread_send", None, "inflight".into());
        let fp_a = canonical_fingerprint(&json!({"prompt": "first"}));
        let fp_b = canonical_fingerprint(&json!({"prompt": "second"}));

        let guard = match cache.reserve_at(key.clone(), fp_a, start).unwrap() {
            ReserveOutcome::Reserved(guard) => guard,
            ReserveOutcome::Replayed(_) => panic!("expected fresh reservation"),
        };

        let dup = cache.reserve_at(key.clone(), fp_a, start);
        assert!(
            matches!(dup, Err(CoreError::InvalidArgument(ref msg)) if msg.contains("in progress")),
            "expected in-progress conflict"
        );
        let mismatch = cache.reserve_at(key.clone(), fp_b, start);
        assert!(
            matches!(mismatch, Err(CoreError::InvalidArgument(ref msg)) if msg.contains("different arguments")),
            "expected argument mismatch conflict"
        );

        drop(guard);
        assert!(matches!(
            cache.reserve_at(key, fp_b, start).unwrap(),
            ReserveOutcome::Reserved(_)
        ));
    }

    #[test]
    fn evicts_oldest_entry_when_capacity_is_reached() {
        let cache = IdempotencyCache::new(IDEMPOTENCY_TTL, 2);
        let start = Instant::now();
        let k1 = IdempotencyKey::new("thread_send", None, "k1".into());
        let k2 = IdempotencyKey::new("thread_send", None, "k2".into());
        let k3 = IdempotencyKey::new("thread_send", None, "k3".into());
        let fp1 = canonical_fingerprint(&json!(1));
        let fp2 = canonical_fingerprint(&json!(2));
        let fp3 = canonical_fingerprint(&json!(3));
        if let ReserveOutcome::Reserved(g) = cache.reserve_at(k1.clone(), fp1, start).unwrap() {
            g.complete_at(json!(1), start);
        }
        if let ReserveOutcome::Reserved(g) = cache
            .reserve_at(k2.clone(), fp2, start + Duration::from_secs(1))
            .unwrap()
        {
            g.complete_at(json!(2), start + Duration::from_secs(1));
        }
        if let ReserveOutcome::Reserved(g) = cache
            .reserve_at(k3.clone(), fp3, start + Duration::from_secs(2))
            .unwrap()
        {
            g.complete_at(json!(3), start + Duration::from_secs(2));
        }
        match cache
            .reserve_at(k2, fp2, start + Duration::from_secs(3))
            .unwrap()
        {
            ReserveOutcome::Replayed(value) => assert_eq!(value, json!(2)),
            ReserveOutcome::Reserved(_) => panic!("expected k2 replay"),
        }
        match cache
            .reserve_at(k3, fp3, start + Duration::from_secs(3))
            .unwrap()
        {
            ReserveOutcome::Replayed(value) => assert_eq!(value, json!(3)),
            ReserveOutcome::Reserved(_) => panic!("expected k3 replay"),
        }
        assert!(matches!(
            cache
                .reserve_at(k1, fp1, start + Duration::from_secs(3))
                .unwrap(),
            ReserveOutcome::Reserved(_)
        ));
    }
}
