use crate::coordinator::{
    ItemBreakdown, LiveContextUsage, MAX_LIVE_CONTEXT_ENTRIES, RunCoordinator,
};
use t3_core::CoreResult;
use t3_store::StoredThreadContext;
use uuid::Uuid;

impl RunCoordinator {
    pub async fn stored_context(&self, thread_id: Uuid) -> Option<LiveContextUsage> {
        match self.0.store.stored_thread_context(thread_id).await {
            Ok(Some(ctx)) => Some(LiveContextUsage {
                run_id: ctx.run_id,
                provider: ctx.provider,
                model: ctx.model,
                session_id: ctx.session_id,
                context_tokens: ctx.context_tokens,
                input_tokens: ctx.input_tokens,
                output_tokens: ctx.output_tokens,
                cache_read_tokens: ctx.cache_read_tokens,
                cache_write_tokens: ctx.cache_write_tokens,
            }),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(%error, %thread_id, "Could not load stored thread context");
                None
            }
        }
    }

    pub async fn persist_context(&self, thread_id: Uuid, snap: &LiveContextUsage) {
        let ctx = StoredThreadContext {
            run_id: snap.run_id,
            provider: snap.provider.clone(),
            model: snap.model.clone(),
            session_id: snap.session_id.clone(),
            context_tokens: snap.context_tokens,
            input_tokens: snap.input_tokens,
            output_tokens: snap.output_tokens,
            cache_read_tokens: snap.cache_read_tokens,
            cache_write_tokens: snap.cache_write_tokens,
        };
        if let Err(error) = self.0.store.persist_thread_context(thread_id, &ctx).await {
            tracing::warn!(%error, %thread_id, "Could not persist thread context");
        }
    }

    pub async fn clear_live_context(&self, thread_id: Uuid) {
        self.0.latest_context.lock().await.remove(&thread_id);
        let _ = self.0.store.clear_thread_context(thread_id).await;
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
        let rows = self.0.store.turn_items_breakdown(thread_id).await?;
        Ok(rows
            .into_iter()
            .map(|row| ItemBreakdown {
                kind: row.kind,
                count: row.count,
                raw_bytes: row.raw_bytes,
            })
            .collect())
    }
}
