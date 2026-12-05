//! Slim run reads for the thread detail view: the prompt column is the bulk of a long thread's
//! `runs` payload and the timeline never shows it.

use super::*;

const RUN_COLUMNS_NO_PROMPT: &str =
    "id, thread_id, ordinal, provider, model, effort, status, '' AS prompt,
    provider_session_id, input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
    reasoning_tokens, duration_ms, error_message, started_at, completed_at";

impl SqliteStore {
    /// Every run of a thread without prompt or error text, for token and cost totals.
    pub async fn list_runs_light(&self, thread_id: Uuid) -> CoreResult<Vec<Run>> {
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT id, thread_id, ordinal, provider, model, effort, status, '' AS prompt,
                    provider_session_id, input_tokens, output_tokens, cache_read_tokens,
                    cache_creation_tokens, reasoning_tokens, duration_ms, NULL AS error_message,
                    started_at, completed_at
                 FROM runs WHERE thread_id = ?1 ORDER BY ordinal, started_at, id",
                [thread_id.to_string()],
                run_row,
            )
        })
        .await
    }

    /// The listed runs of a thread (plus its latest run when asked), prompt omitted.
    pub async fn list_runs_for_page(
        &self,
        thread_id: Uuid,
        run_ids: &[Uuid],
        include_latest: bool,
    ) -> CoreResult<Vec<Run>> {
        let ids: Vec<String> = run_ids.iter().map(Uuid::to_string).collect();
        self.with_reader(move |connection| {
            let placeholders = (0..ids.len())
                .map(|index| format!("?{}", index + 2))
                .collect::<Vec<_>>()
                .join(", ");
            let mut conditions = Vec::new();
            if !ids.is_empty() {
                conditions.push(format!("id IN ({placeholders})"));
            }
            if include_latest {
                conditions.push(
                    "id = (SELECT id FROM runs WHERE thread_id = ?1
                           ORDER BY ordinal DESC, started_at DESC, id DESC LIMIT 1)"
                        .to_owned(),
                );
            }
            if conditions.is_empty() {
                return Ok(Vec::new());
            }
            let mut params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 1);
            let thread = thread_id.to_string();
            params.push(&thread);
            params.extend(ids.iter().map(|id| id as &dyn rusqlite::ToSql));
            query_all(
                connection,
                &format!(
                    "SELECT {RUN_COLUMNS_NO_PROMPT} FROM runs
                     WHERE thread_id = ?1 AND ({})
                     ORDER BY ordinal, started_at, id",
                    conditions.join(" OR ")
                ),
                params.as_slice(),
                run_row,
            )
        })
        .await
    }
}
