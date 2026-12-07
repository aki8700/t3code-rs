use super::*;
use t3_mcp::{CanvasPutInput, MemoryRecallInput, MemorySaveInput};

impl RunCoordinator {
    pub(crate) async fn save_memory_entry(
        &self,
        default_scope: String,
        input: MemorySaveInput,
    ) -> CoreResult<MemoryEntry> {
        let id = Uuid::new_v4();
        let now = Utc::now();
        self.0
            .store
            .save_memory(MemoryEntry {
                id,
                scope: input.scope.unwrap_or(default_scope),
                kind: input.kind.unwrap_or(MemoryKind::Note),
                mem_key: if input.key.trim().is_empty() {
                    id.to_string()
                } else {
                    input.key
                },
                content: self.0.secrets.mask(&input.content),
                confidence: input.confidence.unwrap_or(1.0),
                access_count: 0,
                last_accessed_at: now,
                created_at: now,
                superseded_by: None,
            })
            .await
    }

    pub(crate) async fn recall_memory_entries(
        &self,
        default_scope: String,
        input: MemoryRecallInput,
    ) -> CoreResult<Vec<MemoryHit>> {
        let limit = input.limit.unwrap_or(50).min(200);
        let mut hits = self
            .0
            .store
            .recall_memories(
                input.scope.unwrap_or(default_scope),
                input.query.unwrap_or_default(),
                if input.kind.is_some() && limit > 0 {
                    usize::MAX
                } else {
                    limit
                },
            )
            .await?;
        if let Some(kind) = input.kind {
            hits.retain(|hit| hit.entry.kind == kind);
            hits.truncate(limit);
        }
        Ok(hits)
    }

    pub(super) async fn memory_pack(&self, project_id: Uuid) -> String {
        let mut hits = Vec::new();
        for scope in [project_id.to_string(), "global".into()] {
            match self.0.store.recall_memories(scope, String::new(), 5).await {
                Ok(found) => hits.extend(found),
                Err(error) => tracing::warn!(%error, "Could not recall turn memories"),
            }
        }
        hits.sort_by(|left, right| right.score.total_cmp(&left.score));
        let text = hits
            .into_iter()
            .take(5)
            .map(|hit| format!("- {}", self.0.secrets.mask(&hit.entry.content)))
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            return text;
        }
        let prefix = "\n\n<recalled-memory>\n";
        let suffix = "\n</recalled-memory>";
        let content: String = text
            .chars()
            .take(2000 - prefix.len() - suffix.len())
            .collect();
        format!("{prefix}{content}{suffix}")
    }

    pub(crate) async fn save_canvas_frame(
        &self,
        thread_id: Uuid,
        input: CanvasPutInput,
    ) -> CoreResult<CanvasFrame> {
        let _guard = self.lock_thread(thread_id).await;
        self.0.store.get_thread(thread_id).await?;
        self.0
            .store
            .put_canvas_frame(
                CanvasFrame {
                    thread_id,
                    frame_id: input.frame_id,
                    revision: 0,
                    title: self.0.secrets.mask(&input.title),
                    mime_type: input.mime_type.unwrap_or_else(|| "text/plain".into()),
                    blob_hash: String::new(),
                    x: input.x.unwrap_or(0.0),
                    y: input.y.unwrap_or(0.0),
                    w: input.w.unwrap_or(320.0),
                    h: input.h.unwrap_or(240.0),
                    updated_at: Utc::now(),
                },
                self.0.secrets.mask(&input.content).into_bytes(),
            )
            .await
    }

    pub(crate) async fn remove_canvas_frame(
        &self,
        thread_id: Uuid,
        frame_id: String,
    ) -> CoreResult<bool> {
        let _guard = self.lock_thread(thread_id).await;
        self.0.store.delete_canvas_frame(thread_id, frame_id).await
    }

    pub(crate) async fn notify(
        &self,
        dedupe_key: String,
        kind: &str,
        thread_id: Uuid,
        title: &str,
        body: &str,
    ) {
        if let Err(error) = self
            .0
            .store
            .record_notification(NotificationItem {
                seq: 0,
                dedupe_key,
                kind: kind.into(),
                thread_id: Some(thread_id),
                title: self.0.secrets.mask(title),
                body: self.0.secrets.mask(body),
                created_at: Utc::now(),
            })
            .await
        {
            tracing::warn!(%error, %thread_id, "Could not record notification");
        }
    }
}
