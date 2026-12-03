use crate::coordinator::{
    ItemBreakdown, LiveContextUsage, MAX_LIVE_CONTEXT_ENTRIES, RunCoordinator,
};
use chrono::Utc;
use t3_core::{CoreResult, ProviderId};
use uuid::Uuid;

impl RunCoordinator {
    pub async fn stored_context(&self, thread_id: Uuid) -> Option<LiveContextUsage> {
        let id = thread_id.to_string();
        self.sql(move |db| {
            use rusqlite::OptionalExtension;
            db.query_row(
                "SELECT run_id, provider, model, session_id, context_tokens,
                        input_tokens, output_tokens, cache_read_tokens, cache_write_tokens
                 FROM thread_context WHERE thread_id = ?1",
                [id],
                |row| {
                    let run_id_s: String = row.get(0)?;
                    let prov_s: String = row.get(1)?;
                    let run_id = Uuid::parse_str(&run_id_s).unwrap_or_default();
                    let provider =
                        serde_json::from_str::<ProviderId>(&prov_s).unwrap_or(ProviderId::Mock);
                    Ok(LiveContextUsage {
                        run_id,
                        provider,
                        model: row.get(2)?,
                        session_id: row.get(3)?,
                        context_tokens: row.get::<_, i64>(4)?.max(0) as u64,
                        input_tokens: row.get::<_, i64>(5)?.max(0) as u64,
                        output_tokens: row.get::<_, i64>(6)?.max(0) as u64,
                        cache_read_tokens: row.get::<_, i64>(7)?.max(0) as u64,
                        cache_write_tokens: row.get::<_, i64>(8)?.max(0) as u64,
                    })
                },
            )
            .optional()
        })
        .await
        .ok()
        .flatten()
    }

    pub async fn persist_context(&self, thread_id: Uuid, snap: &LiveContextUsage) {
        let Ok(provider) = serde_json::to_string(&snap.provider) else {
            return;
        };
        let id = thread_id.to_string();
        let run_id = snap.run_id.to_string();
        let model = snap.model.clone();
        let session_id = snap.session_id.clone();
        let (ctx, inp, out, cr, cw) = (
            snap.context_tokens.min(i64::MAX as u64) as i64,
            snap.input_tokens.min(i64::MAX as u64) as i64,
            snap.output_tokens.min(i64::MAX as u64) as i64,
            snap.cache_read_tokens.min(i64::MAX as u64) as i64,
            snap.cache_write_tokens.min(i64::MAX as u64) as i64,
        );
        let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        if let Err(error) = self
            .sql(move |db| {
                db.execute(
                    "INSERT INTO thread_context (
                        thread_id, run_id, provider, model, session_id,
                        context_tokens, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                     ON CONFLICT(thread_id) DO UPDATE SET
                        run_id = excluded.run_id,
                        provider = excluded.provider,
                        model = excluded.model,
                        session_id = excluded.session_id,
                        context_tokens = excluded.context_tokens,
                        input_tokens = excluded.input_tokens,
                        output_tokens = excluded.output_tokens,
                        cache_read_tokens = excluded.cache_read_tokens,
                        cache_write_tokens = excluded.cache_write_tokens,
                        updated_at = excluded.updated_at",
                    rusqlite::params![
                        id, run_id, provider, model, session_id, ctx, inp, out, cr, cw, now
                    ],
                )
            })
            .await
        {
            tracing::warn!(%error, %thread_id, "Could not persist thread context");
        }
    }

    pub async fn clear_live_context(&self, thread_id: Uuid) {
        self.0.latest_context.lock().await.remove(&thread_id);
        let id = thread_id.to_string();
        let _ = self
            .sql(move |db| db.execute("DELETE FROM thread_context WHERE thread_id = ?1", [id]))
            .await;
    }

    pub(crate) async fn record_live_context(&self, thread_id: Uuid, snap: LiveContextUsage) {
        let mut map = self.0.latest_context.lock().await;
        if map.len() >= MAX_LIVE_CONTEXT_ENTRIES
            && !map.contains_key(&thread_id)
            && let Some(evict) = map.keys().next().copied()
        {
            map.remove(&evict);
        }
        map.insert(thread_id, snap);
    }

    pub async fn items_breakdown(&self, thread_id: Uuid) -> CoreResult<Vec<ItemBreakdown>> {
        let id = thread_id.to_string();
        self.sql(move |db| {
            let mut stmt = db.prepare(
                "SELECT kind, count(*), coalesce(sum(raw_bytes), 0)
                 FROM turn_items WHERE thread_id = ?1 GROUP BY kind",
            )?;
            let rows = stmt
                .query_map([id], |row| {
                    let raw_kind: String = row.get(0)?;
                    let kind = serde_json::from_str::<String>(&raw_kind).unwrap_or(raw_kind);
                    Ok(ItemBreakdown {
                        kind,
                        count: row.get::<_, i64>(1)?.max(0) as u64,
                        raw_bytes: row.get::<_, i64>(2)?.max(0) as u64,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
    }
}
