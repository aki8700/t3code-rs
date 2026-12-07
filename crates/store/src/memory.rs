use super::*;
use t3_core::{MemoryEntry, MemoryHit, MemoryKind};

impl SqliteStore {
    pub async fn save_memory(&self, mut entry: MemoryEntry) -> CoreResult<MemoryEntry> {
        if !entry.confidence.is_finite() {
            return Err(CoreError::InvalidArgument(
                "memory confidence must be finite".into(),
            ));
        }
        entry.superseded_by = None;
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                let id = entry.id.to_string();
                tx.execute(
                    "DELETE FROM fts_memory WHERE rowid IN (
                        SELECT rowid FROM memory_entries
                        WHERE scope = ?1 AND mem_key = ?2 AND superseded_by IS NULL
                    )",
                    params![entry.scope, entry.mem_key],
                ).map_err(storage_error)?;
                tx.execute(
                    "UPDATE memory_entries SET superseded_by = ?3
                     WHERE scope = ?1 AND mem_key = ?2 AND superseded_by IS NULL",
                    params![entry.scope, entry.mem_key, id],
                ).map_err(storage_error)?;
                tx.execute(
                    "INSERT INTO memory_entries
                     (id, scope, kind, mem_key, content, confidence, access_count, last_accessed_at, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![id, entry.scope, encode(&entry.kind)?, entry.mem_key, entry.content,
                        entry.confidence, entry.access_count, timestamp(entry.last_accessed_at),
                        timestamp(entry.created_at)],
                ).map_err(storage_error)?;
                tx.execute(
                    "INSERT INTO fts_memory(rowid, mem_key, content) VALUES (last_insert_rowid(), ?1, ?2)",
                    params![entry.mem_key, entry.content],
                ).map_err(storage_error)?;
                Ok(entry)
            })
        }).await
    }

    pub async fn recall_memories(
        &self,
        scope: String,
        query: String,
        limit: usize,
    ) -> CoreResult<Vec<MemoryHit>> {
        let scope = scope.trim().to_owned();
        let query = query.trim();
        if limit == 0 || query.contains('\0') {
            return Ok(Vec::new());
        }
        let (filter, pattern) = if query.chars().count() < 3 {
            (
                "(m.mem_key LIKE ?2 ESCAPE '!' OR m.content LIKE ?2 ESCAPE '!')",
                format!(
                    "%{}%",
                    query
                        .replace('!', "!!")
                        .replace('%', "!%")
                        .replace('_', "!_")
                ),
            )
        } else {
            (
                "m.rowid IN (SELECT rowid FROM fts_memory WHERE fts_memory MATCH ?2)",
                format!("\"{}\"", query.replace('"', "\"\"")),
            )
        };
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                let now = Utc::now();
                let mut hits = query_all(tx, &format!(
                    "SELECT id, scope, kind, mem_key, content, confidence, access_count,
                        last_accessed_at, created_at FROM memory_entries AS m
                     WHERE (?1 = '' OR m.scope = ?1) AND m.superseded_by IS NULL AND {filter}"
                ), params![scope, pattern], |row| {
                    let entry = MemoryEntry {
                        id: parse(row, 0)?,
                        scope: row.get(1)?,
                        kind: decode(row, 2)?,
                        mem_key: row.get(3)?,
                        content: row.get(4)?,
                        confidence: row.get(5)?,
                        access_count: row.get(6)?,
                        last_accessed_at: parse(row, 7)?,
                        created_at: parse(row, 8)?,
                        superseded_by: None,
                    };
                    Ok(MemoryHit { score: score(&entry, now), entry })
                })?;
                hits.sort_unstable_by(|a, b| {
                    b.score.total_cmp(&a.score)
                        .then_with(|| b.entry.created_at.cmp(&a.entry.created_at))
                        .then_with(|| a.entry.id.cmp(&b.entry.id))
                });
                hits.truncate(limit);
                for hit in &mut hits {
                    hit.entry.access_count = (hit.entry.access_count + 1).min(i64::MAX as u64);
                    hit.entry.last_accessed_at = now;
                    tx.execute(
                        "UPDATE memory_entries SET access_count = ?2, last_accessed_at = ?3 WHERE id = ?1",
                        params![hit.entry.id.to_string(), hit.entry.access_count, timestamp(now)],
                    ).map_err(storage_error)?;
                }
                Ok(hits)
            })
        }).await
    }

    pub async fn forget_memory(&self, id: Uuid) -> CoreResult<bool> {
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                let id = id.to_string();
                tx.execute(
                    "DELETE FROM fts_memory WHERE rowid = (SELECT rowid FROM memory_entries WHERE id = ?1)",
                    [&id],
                ).map_err(storage_error)?;
                tx.execute("DELETE FROM memory_entries WHERE id = ?1", [&id])
                    .map(|changed| changed != 0)
                    .map_err(storage_error)
            })
        }).await
    }
}

fn score(entry: &MemoryEntry, now: DateTime<Utc>) -> f64 {
    const HALF_LIFE_SECONDS: f64 = 7.0 * 86_400.0;
    let decay = match entry.kind {
        MemoryKind::Core => 1.0,
        MemoryKind::Daily | MemoryKind::Note => {
            let age = (now - entry.last_accessed_at).num_seconds().max(0) as f64;
            (-age / HALF_LIFE_SECONDS).exp2()
        }
    };
    entry.confidence * decay * (1.0 + (entry.access_count as f64).ln_1p())
}
