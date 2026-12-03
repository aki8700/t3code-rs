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
struct CacheEntry {
    fingerprint: String,
    response: Value,
    inserted_at: Instant,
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

    pub(crate) fn check(
        &self,
        key: &IdempotencyKey,
        fingerprint: &str,
    ) -> CoreResult<Option<Value>> {
        self.check_at(key, fingerprint, Instant::now())
    }

    pub(crate) fn check_at(
        &self,
        key: &IdempotencyKey,
        fingerprint: &str,
        now: Instant,
    ) -> CoreResult<Option<Value>> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_expired_locked(&mut entries, now);
        if let Some(entry) = entries.get(key) {
            if entry.fingerprint == fingerprint {
                return Ok(Some(entry.response.clone()));
            }
            return Err(CoreError::InvalidArgument(format!(
                "idempotency_key '{}' was already used with different arguments for {}",
                key.key, key.tool
            )));
        }
        Ok(None)
    }

    pub(crate) fn insert(&self, key: IdempotencyKey, fingerprint: String, response: Value) {
        self.insert_at(key, fingerprint, response, Instant::now());
    }

    pub(crate) fn insert_at(
        &self,
        key: IdempotencyKey,
        fingerprint: String,
        response: Value,
        now: Instant,
    ) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_expired_locked(&mut entries, now);
        while entries.len() >= self.max_entries && !entries.contains_key(&key) {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.inserted_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            entries.remove(&oldest);
        }
        entries.insert(
            key,
            CacheEntry {
                fingerprint,
                response,
                inserted_at: now,
            },
        );
    }

    fn prune_expired_locked(
        &self,
        entries: &mut HashMap<IdempotencyKey, CacheEntry>,
        now: Instant,
    ) {
        entries.retain(|_, entry| now.saturating_duration_since(entry.inserted_at) < self.ttl);
    }
}

/// Computes a deterministic canonical fingerprint for a tool invocation's arguments.
pub(crate) fn canonical_fingerprint(args: &Value) -> String {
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
    serde_json::to_string(&canonicalize(args)).unwrap_or_default()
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

        assert_eq!(cache.check_at(&key, &fp_a, start).unwrap(), None);
        cache.insert_at(key.clone(), fp_a.clone(), json!({"run_id": "r1"}), start);
        assert_eq!(
            cache
                .check_at(&key, &fp_a_reordered, start + Duration::from_secs(10))
                .unwrap(),
            Some(json!({"run_id": "r1"}))
        );
        assert!(
            cache
                .check_at(&key, &fp_b, start + Duration::from_secs(10))
                .is_err()
        );
        // Expired after TTL.
        assert_eq!(
            cache
                .check_at(&key, &fp_b, start + Duration::from_secs(61))
                .unwrap(),
            None
        );
    }

    #[test]
    fn evicts_oldest_entry_when_capacity_is_reached() {
        let cache = IdempotencyCache::new(IDEMPOTENCY_TTL, 2);
        let start = Instant::now();
        let k1 = IdempotencyKey::new("thread_send", None, "k1".into());
        let k2 = IdempotencyKey::new("thread_send", None, "k2".into());
        let k3 = IdempotencyKey::new("thread_send", None, "k3".into());
        cache.insert_at(k1.clone(), "fp1".into(), json!(1), start);
        cache.insert_at(
            k2.clone(),
            "fp2".into(),
            json!(2),
            start + Duration::from_secs(1),
        );
        cache.insert_at(
            k3.clone(),
            "fp3".into(),
            json!(3),
            start + Duration::from_secs(2),
        );
        assert_eq!(
            cache
                .check_at(&k1, "fp1", start + Duration::from_secs(3))
                .unwrap(),
            None
        );
        assert_eq!(
            cache
                .check_at(&k2, "fp2", start + Duration::from_secs(3))
                .unwrap(),
            Some(json!(2))
        );
        assert_eq!(
            cache
                .check_at(&k3, "fp3", start + Duration::from_secs(3))
                .unwrap(),
            Some(json!(3))
        );
    }
}
