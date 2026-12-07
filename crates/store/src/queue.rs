use super::*;
use serde::Deserialize;
use t3_core::QueuedRunAction;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyDeadEnd {
    pub attempt: u8,
    pub signature: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub timed_out: bool,
    pub summary: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct QueuedRunInput {
    pub model_selection: ModelSelection,
    pub attachment_ids: Vec<Uuid>,
    pub notify_parent: bool,
    pub wake_depth: u8,
    #[serde(default)]
    pub mode_ceiling: Option<(RuntimeMode, InteractionMode)>,
    #[serde(default)]
    pub verify_fix_depth: u8,
    #[serde(default)]
    pub last_verify_signature: Option<String>,
    #[serde(default)]
    pub verify_dead_ends: Vec<VerifyDeadEnd>,
    #[serde(default)]
    pub fallback_attempts: u8,
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub priority: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedRunSummary {
    #[serde(flatten)]
    pub run: Run,
    pub held: bool,
    pub priority: i64,
}

impl std::ops::Deref for QueuedRunSummary {
    type Target = Run;

    fn deref(&self) -> &Run {
        &self.run
    }
}

pub struct QueuedRun {
    pub id: Uuid,
    pub prompt: String,
    pub input: QueuedRunInput,
    /// Session to resume when a server restart interrupted this run and put it back in the queue.
    pub restart_session: Option<String>,
}

#[derive(Clone)]
pub struct FinishRunParams {
    pub run_id: Uuid,
    pub thread_id: Uuid,
    pub status: RunStatus,
    pub thread_status: ThreadStatus,
    pub provider_session_id: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub duration_ms: u64,
    pub error_message: Option<String>,
}

#[derive(Clone)]
pub struct FollowupRunParams {
    pub run: Run,
    pub item: NewTurnItem,
    pub input: QueuedRunInput,
}

pub struct FinishedRunOutcome {
    pub followup: Option<(Run, TurnItem)>,
    pub has_queued_runs: bool,
}

impl SqliteStore {
    pub async fn enqueue_run(
        &self,
        mut run: Run,
        item: NewTurnItem,
        input: QueuedRunInput,
    ) -> CoreResult<(Run, TurnItem)> {
        let cfg = self.storage_cfg.clone();
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                run.ordinal = tx
                    .query_row(
                        "SELECT coalesce(max(ordinal), 0) + 1 FROM runs WHERE thread_id = ?1",
                        [run.thread_id.to_string()],
                        |row| row.get(0),
                    )
                    .map_err(storage_error)?;
                insert_run(tx, &run)?;
                tx.execute(
                    "INSERT INTO queued_run_inputs (run_id, input_json) VALUES (?1, ?2)",
                    params![run.id.to_string(), encode(&input)?],
                )
                .map_err(storage_error)?;
                let item = insert_item(
                    tx,
                    item,
                    &cfg,
                    ItemPosition {
                        id: Uuid::new_v4(),
                        ordinal: None,
                        created_at: Utc::now(),
                    },
                    true,
                )?;
                Ok((run, item))
            })
        })
        .await
    }

    pub async fn queued_threads(&self) -> CoreResult<Vec<Uuid>> {
        self.with_reader(|connection| {
            query_all(
                connection,
                "SELECT DISTINCT thread_id FROM runs WHERE status = ?1",
                [encode(&RunStatus::Queued)?],
                |row| parse(row, 0),
            )
        })
        .await
    }

    pub async fn next_queued_run(&self, thread_id: Uuid) -> CoreResult<Option<QueuedRun>> {
        self.with_reader(move |connection| {
            connection
                .query_row(
                    "SELECT runs.id, runs.prompt, inputs.input_json,
                CASE WHEN runs.restart_resumes > 0 THEN runs.provider_session_id END
             FROM runs JOIN queued_run_inputs AS inputs ON inputs.run_id = runs.id
             WHERE runs.thread_id = ?1 AND runs.status = ?2
               AND coalesce(json_extract(inputs.input_json, '$.held'), 0) = 0
             ORDER BY coalesce(json_extract(inputs.input_json, '$.priority'), 0) DESC, runs.ordinal
             LIMIT 1",
                    params![thread_id.to_string(), encode(&RunStatus::Queued)?],
                    |row| {
                        Ok(QueuedRun {
                            id: parse(row, 0)?,
                            prompt: row.get(1)?,
                            input: decode(row, 2)?,
                            restart_session: row.get(3)?,
                        })
                    },
                )
                .optional()
                .map_err(storage_error)
        })
        .await
    }

    pub async fn queued_run(&self, thread_id: Uuid, run_id: Uuid) -> CoreResult<Option<QueuedRun>> {
        self.with_reader(move |connection| {
            connection
                .query_row(
                    "SELECT runs.id, runs.prompt, inputs.input_json,
                CASE WHEN runs.restart_resumes > 0 THEN runs.provider_session_id END
             FROM runs JOIN queued_run_inputs AS inputs ON inputs.run_id = runs.id
             WHERE runs.thread_id = ?1 AND runs.id = ?2 AND runs.status = ?3",
                    params![
                        thread_id.to_string(),
                        run_id.to_string(),
                        encode(&RunStatus::Queued)?
                    ],
                    |row| {
                        Ok(QueuedRun {
                            id: parse(row, 0)?,
                            prompt: row.get(1)?,
                            input: decode(row, 2)?,
                            restart_session: row.get(3)?,
                        })
                    },
                )
                .optional()
                .map_err(storage_error)
        })
        .await
    }

    /// Replaces the prompt and persisted input for a queued run without changing its ordinal.
    pub async fn update_queued_run(
        &self,
        thread_id: Uuid,
        run_id: Uuid,
        prompt: String,
        input: QueuedRunInput,
    ) -> CoreResult<bool> {
        let cfg = self.storage_cfg.clone();
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
            let changed = tx
                .execute(
                    "UPDATE runs SET prompt = ?3 WHERE id = ?1 AND thread_id = ?2 AND status = ?4",
                    params![
                        run_id.to_string(),
                        thread_id.to_string(),
                        prompt,
                        encode(&RunStatus::Queued)?
                    ],
                )
                .map_err(storage_error)?;
            if changed != 0 {
                tx.execute(
                    "UPDATE queued_run_inputs SET input_json = json_set(?2,
                         '$.held', json(coalesce(input_json -> '$.held', 'false')),
                         '$.priority', coalesce(json_extract(input_json, '$.priority'), 0))
                     WHERE run_id = ?1",
                    params![run_id.to_string(), encode(&input)?],
                )
                .map_err(storage_error)?;
                let payload = serde_json::json!({"text": prompt});
                let mut text = encode(&payload)?;
                let raw_bytes = text.len();
                if raw_bytes > cfg.max_payload_bytes {
                    (_, text) = prune::prune_payload(payload, text, cfg.max_payload_bytes)?;
                }
                let (blob_hash, compressed_bytes) =
                    store_item_blob(tx, &text, raw_bytes, &cfg)?;
                let item_id: Option<String> = tx
                    .query_row(
                        "SELECT id FROM turn_items WHERE run_id = ?1 AND thread_id = ?2 AND kind = ?3
                         ORDER BY ordinal LIMIT 1",
                        params![run_id.to_string(), thread_id.to_string(), encode(&t3_core::TurnItemKind::UserMessage)?],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(storage_error)?;
                if let Some(item_id) = item_id {
                    let old_blob_hash: Option<String> = tx
                        .query_row(
                            "SELECT blob_hash FROM turn_items WHERE id = ?1",
                            [&item_id],
                            |row| row.get(0),
                        )
                        .map_err(storage_error)?;
                    tx.execute(
                        "UPDATE turn_items SET payload_text = ?2, blob_hash = ?3, raw_bytes = ?4,
                         compressed_bytes = ?5 WHERE id = ?1",
                        params![
                            item_id,
                            blob_hash.is_none().then_some(text.as_str()),
                            blob_hash,
                            raw_bytes,
                            compressed_bytes
                        ],
                    )
                    .map_err(storage_error)?;
                    let indexed_body = &prompt[..prompt.floor_char_boundary(PREVIEW_BYTES)];
                    if !indexed_body.is_empty() {
                        let fts_updated = tx
                            .execute(
                                "UPDATE fts_entries SET body = ?2
                                 WHERE rowid = (SELECT fts_rowid FROM fts_item_rows WHERE item_id = ?1)",
                                params![&item_id, indexed_body],
                            )
                            .map_err(storage_error)?;
                        if fts_updated == 0 {
                            let thread_key = thread_id.to_string();
                            tx.execute(
                                "INSERT INTO fts_entries (thread_id, item_id, body) VALUES (?1, ?2, ?3)",
                                params![&thread_key, &item_id, indexed_body],
                            )
                            .map_err(storage_error)?;
                            let fts_rowid: i64 = tx
                                .query_row("SELECT last_insert_rowid()", [], |row| row.get(0))
                                .map_err(storage_error)?;
                            tx.execute(
                                "INSERT INTO fts_item_rows (item_id, thread_id, fts_rowid) VALUES (?1, ?2, ?3)",
                                params![&item_id, &thread_key, fts_rowid],
                            )
                            .map_err(storage_error)?;
                        }
                    } else {
                        tx.execute(
                            "DELETE FROM fts_entries
                             WHERE rowid = (SELECT fts_rowid FROM fts_item_rows WHERE item_id = ?1)",
                            [&item_id],
                        )
                        .map_err(storage_error)?;
                        tx.execute("DELETE FROM fts_item_rows WHERE item_id = ?1", [&item_id])
                            .map_err(storage_error)?;
                    }
                    if let Some(old_blob_hash) = old_blob_hash {
                        tx.execute(
                            &format!("DELETE FROM blob_store WHERE hash = ?1
                             AND {BLOBS_WITHOUT_TURN_ITEMS} AND {BLOBS_WITHOUT_CANVAS_FRAMES}"),
                            [&old_blob_hash],
                        )
                        .map_err(storage_error)?;
                    }
                }
            }
                Ok(changed != 0)
            })
        })
        .await
    }

    pub async fn list_queued_runs(&self, thread_id: Uuid) -> CoreResult<Vec<QueuedRunSummary>> {
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT id, thread_id, ordinal, provider, model, effort, status, prompt,
                    provider_session_id, input_tokens, output_tokens, cache_read_tokens,
                    cache_creation_tokens, reasoning_tokens, duration_ms, error_message,
                    started_at, completed_at,
                    coalesce(json_extract(inputs.input_json, '$.held'), 0),
                    coalesce(json_extract(inputs.input_json, '$.priority'), 0) AS priority
                 FROM runs LEFT JOIN queued_run_inputs AS inputs ON inputs.run_id = runs.id
                 WHERE thread_id = ?1 AND status = ?2 ORDER BY priority DESC, ordinal",
                params![thread_id.to_string(), encode(&RunStatus::Queued)?],
                |row| {
                    Ok(QueuedRunSummary {
                        run: run_row(row)?,
                        held: row.get(18)?,
                        priority: row.get(19)?,
                    })
                },
            )
        })
        .await
    }

    pub async fn mutate_queued_run(
        &self,
        thread_id: Uuid,
        run_id: Uuid,
        action: QueuedRunAction,
    ) -> CoreResult<()> {
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                let conflict = || CoreError::Conflict(format!("run {run_id} is no longer queued"));
                if action == QueuedRunAction::Withdraw {
                    return cancel_queued(tx, thread_id, run_id)?.then_some(()).ok_or_else(conflict);
                }
                let status = encode(&RunStatus::Queued)?;
                let priority = if action == QueuedRunAction::Promote {
                    let max: i64 = tx.query_row(
                        "SELECT coalesce(max(coalesce(json_extract(inputs.input_json, '$.priority'), 0)), 0)
                         FROM runs JOIN queued_run_inputs AS inputs ON inputs.run_id = runs.id
                         WHERE runs.thread_id = ?1 AND runs.status = ?2",
                        params![thread_id.to_string(), status],
                        |row| row.get(0),
                    ).map_err(storage_error)?;
                    Some(max.checked_add(1).ok_or_else(|| CoreError::Conflict("queue priority exhausted".into()))?)
                } else {
                    None
                };
                let held = if action == QueuedRunAction::Hold { "true" } else { "false" };
                let changed = tx.execute(
                    "UPDATE queued_run_inputs SET input_json = json_set(input_json,
                         '$.held', json(?4), '$.priority', coalesce(?5, json_extract(input_json, '$.priority'), 0))
                     WHERE run_id = (SELECT id FROM runs WHERE id = ?1 AND thread_id = ?2 AND status = ?3)",
                    params![run_id.to_string(), thread_id.to_string(), status, held, priority],
                ).map_err(storage_error)?;
                (changed != 0).then_some(()).ok_or_else(conflict)
            })
        }).await
    }

    pub async fn cancel_queued_run(&self, thread_id: Uuid, run_id: Uuid) -> CoreResult<bool> {
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| cancel_queued(tx, thread_id, run_id))
        })
        .await
    }

    /// Records the workspace tree from before the run and returns the run's baseline. The first
    /// save wins: a run resumed after a restart already holds the interrupted turn's edits, so
    /// its new snapshot must not replace the tree that verify and rollback compare against.
    pub async fn save_run_checkpoint(
        &self,
        run_id: Uuid,
        thread_id: Uuid,
        pre_tree: String,
    ) -> CoreResult<String> {
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                tx.execute(
                    "INSERT INTO run_checkpoints (run_id, thread_id, pre_tree, created_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(run_id) DO NOTHING",
                    params![
                        run_id.to_string(),
                        thread_id.to_string(),
                        pre_tree,
                        timestamp(Utc::now())
                    ],
                )
                .map_err(storage_error)?;
                tx.query_row(
                    "SELECT pre_tree FROM run_checkpoints WHERE run_id = ?1",
                    [run_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(storage_error)
            })
        })
        .await
    }

    pub async fn get_run_checkpoint(
        &self,
        thread_id: Uuid,
        run_id: Uuid,
    ) -> CoreResult<Option<String>> {
        self.with_reader(move |connection| {
            connection
                .query_row(
                    "SELECT pre_tree FROM run_checkpoints WHERE thread_id = ?1 AND run_id = ?2",
                    params![thread_id.to_string(), run_id.to_string()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)
        })
        .await
    }

    pub async fn list_run_checkpoints(&self, thread_id: Uuid) -> CoreResult<Vec<Uuid>> {
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT run_id FROM run_checkpoints WHERE thread_id = ?1 ORDER BY created_at, run_id",
                [thread_id.to_string()],
                |row| parse(row, 0),
            )
        }).await
    }

    pub async fn previous_run(&self, thread_id: Uuid, before: Uuid) -> CoreResult<Option<Run>> {
        self.with_reader(move |connection| connection.query_row(
            "SELECT id, thread_id, ordinal, provider, model, effort, status, prompt, provider_session_id,
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, reasoning_tokens,
                duration_ms, error_message, started_at, completed_at
             FROM runs WHERE thread_id = ?1 AND ordinal > 0
                AND model != 'shell'
                AND ordinal < (SELECT ordinal FROM runs WHERE id = ?2)
                AND (status = ?3 OR provider_session_id IS NOT NULL)
             ORDER BY ordinal DESC LIMIT 1",
            params![thread_id.to_string(), before.to_string(), encode(&RunStatus::Completed)?],
            run_row,
        ).optional().map_err(storage_error)).await
    }

    pub async fn start_queued_run(
        &self,
        id: Uuid,
        selection: ModelSelection,
        session: Option<String>,
    ) -> CoreResult<Run> {
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                let now = timestamp(Utc::now());
                let run = tx
                    .query_row(
                        "UPDATE runs SET status = ?2, provider_session_id = ?3,
                        started_at = CASE WHEN restart_resumes > 0 THEN started_at ELSE ?4 END
                     WHERE id = ?1 AND status = ?5 AND NOT EXISTS (
                         SELECT 1 FROM queued_run_inputs
                         WHERE run_id = ?1 AND json_extract(input_json, '$.held') = 1
                     )
                     RETURNING id, thread_id, ordinal, provider, model, effort, status, prompt,
                        provider_session_id, input_tokens, output_tokens, cache_read_tokens,
                        cache_creation_tokens, reasoning_tokens, duration_ms, error_message,
                        started_at, completed_at",
                        params![
                            id.to_string(),
                            encode(&RunStatus::Running)?,
                            session,
                            now,
                            encode(&RunStatus::Queued)?
                        ],
                        run_row,
                    )
                    .map_err(storage_error)?;
                tx.execute(
                    "UPDATE threads SET status = ?2, model_selection = ?3, provider_session_id = ?4,
                        updated_at = ?5 WHERE id = ?1",
                    params![
                        run.thread_id.to_string(),
                        encode(&ThreadStatus::Running)?,
                        encode(&selection)?,
                        session,
                        now
                    ],
                )
                .map_err(storage_error)?;
                // The inputs stay until the run finishes so a restart can queue the run again.
                Ok(run)
            })
        })
        .await
    }

    pub async fn cancel_queued_runs(&self, thread_id: Uuid) -> CoreResult<Vec<Uuid>> {
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
                let ids: Vec<Uuid> = query_all(
                    tx,
                    "UPDATE runs SET status = ?2, completed_at = ?3, error_message = 'Interrupted'
                     WHERE thread_id = ?1 AND status = ?4 RETURNING id",
                    params![
                        thread_id.to_string(),
                        encode(&RunStatus::Cancelled)?,
                        timestamp(Utc::now()),
                        encode(&RunStatus::Queued)?
                    ],
                    |row| parse(row, 0),
                )?;
                if !ids.is_empty() {
                    let id_strings: Vec<String> = ids.iter().map(Uuid::to_string).collect();
                    let encoded_ids = encode(&id_strings)?;
                    tx.execute(
                        "DELETE FROM queued_run_inputs WHERE run_id IN (SELECT value FROM json_each(?1))",
                        [&encoded_ids],
                    )
                    .map_err(storage_error)?;
                    tx.execute(
                        "DELETE FROM swarm_wake_deliveries WHERE thread_id = ?1 AND run_id IN (SELECT value FROM json_each(?2))",
                        params![thread_id.to_string(), &encoded_ids],
                    )
                    .map_err(storage_error)?;
                }
                Ok(ids)
            })
        })
        .await
    }

    pub async fn finish_run_and_thread(
        &self,
        finish: FinishRunParams,
        followup: Option<FollowupRunParams>,
    ) -> CoreResult<FinishedRunOutcome> {
        let cfg = self.storage_cfg.clone();
        self.with_writer(move |connection| {
            immediate_tx(connection, |tx| {
            let now = timestamp(Utc::now());
            require_change(
                tx.execute(
                    "UPDATE runs SET status = ?2, provider_session_id = COALESCE(?3, provider_session_id),
                        input_tokens = ?4, output_tokens = ?5, cache_read_tokens = ?6,
                        cache_creation_tokens = ?7, reasoning_tokens = ?8, duration_ms = ?9,
                        error_message = ?10, completed_at = ?11 WHERE id = ?1",
                    params![
                        finish.run_id.to_string(),
                        encode(&finish.status)?,
                        finish.provider_session_id,
                        finish.input_tokens,
                        finish.output_tokens,
                        finish.cache_read_tokens,
                        finish.cache_creation_tokens,
                        finish.reasoning_tokens,
                        finish.duration_ms,
                        finish.error_message,
                        now,
                    ],
                ),
                "run",
                finish.run_id,
            )?;
            tx.execute(
                "DELETE FROM queued_run_inputs WHERE run_id = ?1",
                [finish.run_id.to_string()],
            )
            .map_err(storage_error)?;
            require_change(
                tx.execute(
                    "UPDATE threads SET status = ?2, updated_at = ?3 WHERE id = ?1",
                    params![
                        finish.thread_id.to_string(),
                        encode(&finish.thread_status)?,
                        now,
                    ],
                ),
                "thread",
                finish.thread_id,
            )?;
            let enqueued = if let Some(mut followup) = followup {
                followup.run.ordinal = tx
                    .query_row(
                        "SELECT coalesce(max(ordinal), 0) + 1 FROM runs WHERE thread_id = ?1",
                        [followup.run.thread_id.to_string()],
                        |row| row.get(0),
                    )
                    .map_err(storage_error)?;
                insert_run(tx, &followup.run)?;
                tx.execute(
                    "INSERT INTO queued_run_inputs (run_id, input_json) VALUES (?1, ?2)",
                    params![followup.run.id.to_string(), encode(&followup.input)?],
                )
                .map_err(storage_error)?;
                let item = insert_item(
                    tx,
                    followup.item,
                    &cfg,
                    ItemPosition {
                        id: Uuid::new_v4(),
                        ordinal: None,
                        created_at: Utc::now(),
                    },
                    true,
                )?;
                Some((followup.run, item))
            } else {
                None
            };
            let has_queued_runs: bool = tx
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM runs JOIN queued_run_inputs AS inputs ON inputs.run_id = runs.id
                        WHERE runs.thread_id = ?1 AND runs.status = ?2
                            AND coalesce(json_extract(inputs.input_json, '$.held'), 0) = 0
                    )",
                    params![finish.thread_id.to_string(), encode(&RunStatus::Queued)?],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
                Ok(FinishedRunOutcome {
                    followup: enqueued,
                    has_queued_runs,
                })
            })
        })
        .await
    }
}

fn cancel_queued(tx: &Connection, thread_id: Uuid, run_id: Uuid) -> CoreResult<bool> {
    let changed = tx
        .execute(
            "UPDATE runs SET status = ?3, completed_at = ?4, error_message = 'Interrupted'
                     WHERE id = ?1 AND thread_id = ?2 AND status = ?5",
            params![
                run_id.to_string(),
                thread_id.to_string(),
                encode(&RunStatus::Cancelled)?,
                timestamp(Utc::now()),
                encode(&RunStatus::Queued)?
            ],
        )
        .map_err(storage_error)?
        != 0;
    if changed {
        tx.execute(
            "DELETE FROM queued_run_inputs WHERE run_id = ?1",
            [run_id.to_string()],
        )
        .map_err(storage_error)?;
        tx.execute(
            "DELETE FROM swarm_wake_deliveries WHERE thread_id = ?1 AND run_id = ?2",
            params![thread_id.to_string(), run_id.to_string()],
        )
        .map_err(storage_error)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3_core::{InteractionMode, ProviderId, RuntimeMode, Thread, ThreadStatus};

    async fn fixture() -> (SqliteStore, Uuid) {
        let store = SqliteStore::open_in_memory(StorageConfig::default()).unwrap();
        let project = store
            .create_project("Queue tests".into(), "/tmp/queue-tests".into())
            .await
            .unwrap();
        let now = Utc::now();
        let thread = store
            .create_thread(Thread {
                id: Uuid::new_v4(),
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "Queue".into(),
                model_selection: ModelSelection::default(),
                runtime_mode: RuntimeMode::AutoAcceptEdits,
                interaction_mode: InteractionMode::Plan,
                status: ThreadStatus::Idle,
                worktree_path: None,
                branch: None,
                provider_session_id: None,
                archived: false,
                pinned: false,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        (store, thread.id)
    }

    #[tokio::test]
    async fn queue_mutations_control_selection_and_withdrawal() {
        let (store, thread_id) = fixture().await;
        let first = queued_run(thread_id);
        let second = queued_run(thread_id);
        for run in [first.clone(), second.clone()] {
            let input: QueuedRunInput = serde_json::from_value(serde_json::json!({
                "model_selection": mock_selection(),
                "attachment_ids": [],
                "notify_parent": false,
                "wake_depth": 0
            }))
            .unwrap();
            assert!(!input.held);
            assert_eq!(input.priority, 0);
            let run_id = run.id;
            store
                .enqueue_run(
                    run,
                    NewTurnItem {
                        thread_id,
                        run_id,
                        kind: t3_core::TurnItemKind::UserMessage,
                        summary: None,
                        payload: serde_json::json!({"text": "queued"}),
                        searchable_text: None,
                    },
                    input,
                )
                .await
                .unwrap();
            store.with_writer(move |tx| tx.execute(
                "UPDATE queued_run_inputs SET input_json = json_remove(input_json, '$.held', '$.priority') WHERE run_id = ?1",
                [run_id.to_string()],
            ).map_err(storage_error)).await.unwrap();
        }
        assert_eq!(
            store.next_queued_run(thread_id).await.unwrap().unwrap().id,
            first.id
        );
        store
            .mutate_queued_run(thread_id, second.id, QueuedRunAction::Hold)
            .await
            .unwrap();
        store
            .mutate_queued_run(thread_id, second.id, QueuedRunAction::Promote)
            .await
            .unwrap();
        let list = store.list_queued_runs(thread_id).await.unwrap();
        assert_eq!(list[0].id, second.id);
        assert_eq!(list[0].priority, 1);
        assert!(!list[0].held);
        assert_eq!(
            store.next_queued_run(thread_id).await.unwrap().unwrap().id,
            second.id
        );

        store
            .mutate_queued_run(thread_id, second.id, QueuedRunAction::Hold)
            .await
            .unwrap();
        assert!(store.list_queued_runs(thread_id).await.unwrap()[0].held);
        assert_eq!(
            store.next_queued_run(thread_id).await.unwrap().unwrap().id,
            first.id
        );
        assert!(
            store
                .start_queued_run(second.id, mock_selection(), None)
                .await
                .is_err()
        );
        store
            .mutate_queued_run(thread_id, second.id, QueuedRunAction::Unhold)
            .await
            .unwrap();
        assert_eq!(
            store.next_queued_run(thread_id).await.unwrap().unwrap().id,
            second.id
        );
        store
            .start_queued_run(second.id, mock_selection(), None)
            .await
            .unwrap();
        assert!(matches!(
            store
                .mutate_queued_run(thread_id, second.id, QueuedRunAction::Withdraw)
                .await,
            Err(CoreError::Conflict(_))
        ));
        store
            .mutate_queued_run(thread_id, first.id, QueuedRunAction::Hold)
            .await
            .unwrap();
        let finished = store
            .finish_run_and_thread(
                FinishRunParams {
                    run_id: second.id,
                    thread_id,
                    status: RunStatus::Completed,
                    thread_status: ThreadStatus::Completed,
                    provider_session_id: None,
                    input_tokens: None,
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                    reasoning_tokens: None,
                    duration_ms: 1,
                    error_message: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(!finished.has_queued_runs);
        assert!(store.next_queued_run(thread_id).await.unwrap().is_none());
        store
            .mutate_queued_run(thread_id, first.id, QueuedRunAction::Withdraw)
            .await
            .unwrap();
        assert!(store.list_queued_runs(thread_id).await.unwrap().is_empty());
        assert_eq!(
            store.list_runs(thread_id).await.unwrap()[0].status,
            RunStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn updating_queued_run_updates_user_history_and_search_index() {
        let (store, thread_id) = fixture().await;
        let run = queued_run(thread_id);
        let item = NewTurnItem {
            thread_id,
            run_id: run.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": "stale prompt"}),
            searchable_text: None,
        };
        let input = QueuedRunInput {
            model_selection: mock_selection(),
            attachment_ids: Vec::new(),
            notify_parent: true,
            wake_depth: 0,
            mode_ceiling: None,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
            held: false,
            priority: 0,
        };
        let (run, item) = store.enqueue_run(run, item, input.clone()).await.unwrap();

        assert!(
            store
                .update_queued_run(thread_id, run.id, "coalesced prompt needle".into(), input,)
                .await
                .unwrap()
        );

        let history = store.list_turn_items(thread_id, 10, 0).await.unwrap();
        let updated = history.iter().find(|entry| entry.id == item.id).unwrap();
        assert_eq!(updated.payload["text"], "coalesced prompt needle");
        let hits = store.search_fts("needle", 10).await.unwrap();
        assert!(hits.iter().any(|hit| hit.item_id == Some(item.id)));
        assert!(store.search_fts("stale", 10).await.unwrap().is_empty());
        store
            .with_reader(move |connection| {
                let plan: Vec<String> = connection
                    .prepare(
                        "EXPLAIN QUERY PLAN SELECT fts_rowid FROM fts_item_rows WHERE item_id = ?1",
                    )
                    .map_err(storage_error)?
                    .query_map([item.id.to_string()], |row| row.get(3))
                    .map_err(storage_error)?
                    .collect::<Result<_, _>>()
                    .map_err(storage_error)?;
                assert!(
                    plan.iter().any(|detail| {
                        detail.contains("fts_item_rows") && detail.contains("item_id")
                    }),
                    "unexpected mapping query plan: {plan:?}"
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn coalescing_legacy_queued_run_preserves_raw_provider() {
        let (store, thread_id) = fixture().await;
        let run = queued_run(thread_id);
        let item = NewTurnItem {
            thread_id,
            run_id: run.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": "queued"}),
            searchable_text: None,
        };
        let mut raw_input = serde_json::to_value(QueuedRunInput {
            model_selection: mock_selection(),
            attachment_ids: Vec::new(),
            notify_parent: true,
            wake_depth: 0,
            mode_ceiling: None,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
            held: false,
            priority: 0,
        })
        .unwrap();
        raw_input["model_selection"]["provider"] = serde_json::json!("antigravity");
        let (run, _) = store
            .enqueue_run(run, item, serde_json::from_value(raw_input).unwrap())
            .await
            .unwrap();

        let queued = store.queued_run(thread_id, run.id).await.unwrap().unwrap();
        assert_eq!(
            queued.input.model_selection.provider.as_str(),
            "antigravity"
        );
        assert!(
            store
                .update_queued_run(thread_id, run.id, "coalesced wake".into(), queued.input)
                .await
                .unwrap()
        );

        let provider: String = store
            .with_reader(move |connection| {
                connection
                    .query_row(
                        "SELECT json_extract(input_json, '$.model_selection.provider')
                         FROM queued_run_inputs WHERE run_id = ?1",
                        [run.id.to_string()],
                        |row| row.get(0),
                    )
                    .map_err(storage_error)
            })
            .await
            .unwrap();
        assert_eq!(provider, "antigravity");
    }

    #[tokio::test]
    async fn updating_queued_run_deletes_unreferenced_old_payload_blob() {
        let (store, thread_id) = fixture().await;
        let run = queued_run(thread_id);
        let old_text = "large queued prompt payload ".repeat(5_000);
        let item = NewTurnItem {
            thread_id,
            run_id: run.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": old_text}),
            searchable_text: None,
        };
        let input = QueuedRunInput {
            model_selection: mock_selection(),
            attachment_ids: Vec::new(),
            notify_parent: true,
            wake_depth: 0,
            mode_ceiling: None,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
            held: false,
            priority: 0,
        };
        let (run, item) = store.enqueue_run(run, item, input.clone()).await.unwrap();
        let old_hash: String = store
            .with_reader(move |connection| {
                connection
                    .query_row(
                        "SELECT blob_hash FROM turn_items WHERE id = ?1",
                        [item.id.to_string()],
                        |row| row.get(0),
                    )
                    .map_err(storage_error)
            })
            .await
            .unwrap();

        store
            .update_queued_run(thread_id, run.id, "replacement".into(), input)
            .await
            .unwrap();

        let remains: bool = store
            .with_reader(move |connection| {
                connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM blob_store WHERE hash = ?1)",
                        [&old_hash],
                        |row| row.get(0),
                    )
                    .map_err(storage_error)
            })
            .await
            .unwrap();
        assert!(!remains);
    }

    fn queued_run(thread_id: Uuid) -> Run {
        Run {
            id: Uuid::new_v4(),
            thread_id,
            ordinal: 1,
            provider: ProviderId::Mock,
            model: "mock".into(),
            effort: None,
            status: RunStatus::Queued,
            prompt: "queued".into(),
            provider_session_id: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_creation_tokens: None,
            reasoning_tokens: None,
            duration_ms: None,
            error_message: None,
            started_at: Utc::now(),
            completed_at: None,
        }
    }

    #[tokio::test]
    async fn lists_and_cancels_only_matching_queued_run() {
        let (store, thread_id) = fixture().await;
        let run = store.create_run(queued_run(thread_id)).await.unwrap();
        assert_eq!(store.list_queued_runs(thread_id).await.unwrap().len(), 1);
        assert!(
            !store
                .cancel_queued_run(Uuid::new_v4(), run.id)
                .await
                .unwrap()
        );
        assert!(store.cancel_queued_run(thread_id, run.id).await.unwrap());
        assert!(store.list_queued_runs(thread_id).await.unwrap().is_empty());
        assert!(!store.cancel_queued_run(thread_id, run.id).await.unwrap());
    }

    fn mock_selection() -> ModelSelection {
        ModelSelection {
            provider: ProviderId::Mock,
            model: "mock".into(),
            ..ModelSelection::default()
        }
    }

    /// Queues and starts a run as the coordinator does, optionally recording the session the
    /// provider reported for it.
    async fn running_run(store: &SqliteStore, thread_id: Uuid, session: Option<&str>) -> Uuid {
        let run = queued_run(thread_id);
        let item = NewTurnItem {
            thread_id,
            run_id: run.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": "queued"}),
            searchable_text: None,
        };
        let (run, _) = store
            .enqueue_run(
                run,
                item,
                QueuedRunInput {
                    model_selection: mock_selection(),
                    attachment_ids: Vec::new(),
                    notify_parent: true,
                    wake_depth: 2,
                    mode_ceiling: Some((RuntimeMode::ApprovalRequired, InteractionMode::Plan)),
                    verify_fix_depth: 0,
                    last_verify_signature: None,
                    verify_dead_ends: Vec::new(),
                    fallback_attempts: 0,
                    held: false,
                    priority: 0,
                },
            )
            .await
            .unwrap();
        store
            .start_queued_run(run.id, mock_selection(), None)
            .await
            .unwrap();
        if let Some(session) = session {
            store
                .update_thread_session_id(thread_id, session.into())
                .await
                .unwrap();
        }
        run.id
    }

    async fn run_status(store: &SqliteStore, thread_id: Uuid) -> (RunStatus, Option<String>) {
        let run = store.list_runs(thread_id).await.unwrap().remove(0);
        (run.status, run.error_message)
    }

    #[tokio::test]
    async fn restart_queues_a_run_with_a_session_once_with_its_inputs() {
        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, Some("session-1")).await;

        let recovered = store.recover_interrupted_runs().unwrap();
        assert_eq!(recovered.resumed, vec![run_id]);
        assert!(recovered.cancelled.is_empty());
        assert_eq!(
            store.get_thread(thread_id).await.unwrap().status,
            ThreadStatus::Interrupted
        );
        let queued = store.next_queued_run(thread_id).await.unwrap().unwrap();
        assert_eq!(queued.id, run_id);
        assert_eq!(queued.restart_session.as_deref(), Some("session-1"));
        assert!(queued.input.notify_parent);
        assert_eq!(queued.input.wake_depth, 2);
        assert_eq!(
            queued.input.mode_ceiling,
            Some((RuntimeMode::ApprovalRequired, InteractionMode::Plan))
        );

        // The resumed run is interrupted again: the second restart cancels it.
        let started = store
            .list_runs(thread_id)
            .await
            .unwrap()
            .remove(0)
            .started_at;
        let resumed = store
            .start_queued_run(run_id, mock_selection(), Some("session-1".into()))
            .await
            .unwrap();
        assert_eq!(resumed.started_at, started);
        let recovered = store.recover_interrupted_runs().unwrap();
        assert!(recovered.resumed.is_empty());
        assert_eq!(recovered.cancelled, vec![run_id]);
        assert_eq!(
            run_status(&store, thread_id).await,
            (RunStatus::Cancelled, Some(INTERRUPTED_BY_RESTART.into()))
        );
        assert!(store.next_queued_run(thread_id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn second_restart_at_limit_only_returns_recorded_orphan_processes() {
        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, Some("session-1")).await;

        assert_eq!(
            store.recover_interrupted_runs().unwrap().orphan_processes,
            Vec::new()
        );
        store
            .start_queued_run(run_id, mock_selection(), Some("session-1".into()))
            .await
            .unwrap();
        let recovered = store.recover_interrupted_runs().unwrap();

        assert_eq!(recovered.cancelled, vec![run_id]);
        assert!(recovered.orphan_processes.is_empty());
    }

    #[tokio::test]
    async fn pending_orphan_cleanup_survives_an_additional_restart() {
        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, None).await;
        store
            .record_orphan_process(run_id, 4242, "Fri Nov 27 13:34:00 2026".into())
            .await
            .unwrap();

        let first = store.recover_interrupted_runs().unwrap();
        assert_eq!(first.cancelled, vec![run_id]);
        assert_eq!(first.orphan_processes.len(), 1);
        assert_eq!(first.orphan_processes[0].process_group_id, 4242);

        let second = store.recover_interrupted_runs().unwrap();
        assert_eq!(second.orphan_processes, first.orphan_processes);
        store
            .clear_orphan_cleanup(first.orphan_processes[0].clone())
            .await
            .unwrap();
        assert!(
            store
                .recover_interrupted_runs()
                .unwrap()
                .orphan_processes
                .is_empty()
        );
    }

    #[tokio::test]
    async fn clearing_one_orphan_group_preserves_another_group_for_the_same_run() {
        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, None).await;
        let first = OrphanProcess {
            run_id,
            process_group_id: 4242,
            start_time: "Sat Nov 7 09:05:01 2026".into(),
        };
        let second = OrphanProcess {
            run_id,
            process_group_id: 4343,
            start_time: "Sat Nov 7 09:06:01 2026".into(),
        };
        for process in [&first, &second] {
            store
                .record_orphan_process(
                    process.run_id,
                    process.process_group_id,
                    process.start_time.clone(),
                )
                .await
                .unwrap();
        }
        store.recover_interrupted_runs().unwrap();

        store.clear_orphan_cleanup(first).await.unwrap();

        assert_eq!(
            store.recover_interrupted_runs().unwrap().orphan_processes,
            vec![second]
        );
    }

    #[tokio::test]
    async fn normal_completion_clears_run_process_tracking() {
        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, None).await;
        store
            .record_orphan_process(run_id, 4242, "Sat Nov 7 09:05:01 2026".into())
            .await
            .unwrap();

        store.clear_run_orphan_processes(run_id).await.unwrap();

        assert!(
            store
                .recover_interrupted_runs()
                .unwrap()
                .orphan_processes
                .is_empty()
        );
    }

    #[tokio::test]
    async fn restart_cancels_runs_without_a_session_or_inputs() {
        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, None).await;
        assert_eq!(
            store.recover_interrupted_runs().unwrap().cancelled,
            vec![run_id]
        );
        assert_eq!(
            run_status(&store, thread_id).await,
            (RunStatus::Cancelled, Some(INTERRUPTED_BY_RESTART.into()))
        );

        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, Some("session-1")).await;
        store
            .with_writer(move |connection| {
                connection
                    .execute(
                        "DELETE FROM queued_run_inputs WHERE run_id = ?1",
                        [run_id.to_string()],
                    )
                    .map_err(storage_error)
            })
            .await
            .unwrap();
        assert_eq!(
            store.recover_interrupted_runs().unwrap().cancelled,
            vec![run_id]
        );
    }

    #[tokio::test]
    async fn restart_keeps_runs_that_ended_rate_limited() {
        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, Some("session-1")).await;
        store
            .finish_run(
                run_id,
                FinishRunOutcome {
                    status: RunStatus::RateLimited,
                    provider_session_id: None,
                    input_tokens: None,
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                    reasoning_tokens: None,
                    duration_ms: 1,
                    error_message: Some("usage limit".into()),
                },
            )
            .await
            .unwrap();
        store
            .update_thread_status(thread_id, ThreadStatus::RateLimited)
            .await
            .unwrap();
        assert_eq!(
            store.recover_interrupted_runs().unwrap(),
            RecoveredRuns::default()
        );
        assert_eq!(
            run_status(&store, thread_id).await,
            (RunStatus::RateLimited, Some("usage limit".into()))
        );
        assert_eq!(
            store.get_thread(thread_id).await.unwrap().status,
            ThreadStatus::RateLimited
        );
    }

    #[tokio::test]
    async fn stores_and_lists_run_checkpoints() {
        let (store, thread_id) = fixture().await;
        let run = store.create_run(queued_run(thread_id)).await.unwrap();
        assert_eq!(
            store.get_run_checkpoint(thread_id, run.id).await.unwrap(),
            None
        );
        store
            .save_run_checkpoint(run.id, thread_id, "tree-one".into())
            .await
            .unwrap();
        assert_eq!(
            store
                .get_run_checkpoint(thread_id, run.id)
                .await
                .unwrap()
                .as_deref(),
            Some("tree-one")
        );
        // A run resumed after a restart saves again; the pre-run baseline must survive.
        store
            .save_run_checkpoint(run.id, thread_id, "tree-two".into())
            .await
            .unwrap();
        assert_eq!(
            store
                .get_run_checkpoint(thread_id, run.id)
                .await
                .unwrap()
                .as_deref(),
            Some("tree-one")
        );
        assert_eq!(
            store.list_run_checkpoints(thread_id).await.unwrap(),
            vec![run.id]
        );
    }

    #[tokio::test]
    async fn finish_run_and_thread_updates_run_thread_and_enqueues_followup_atomically() {
        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, Some("session-1")).await;
        let followup_id = Uuid::new_v4();
        let mut followup_run = queued_run(thread_id);
        followup_run.id = followup_id;
        followup_run.prompt = "auto-fix".into();
        let followup_item = NewTurnItem {
            thread_id,
            run_id: followup_id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: Some("auto-fix".into()),
            payload: serde_json::json!({"text": "auto-fix"}),
            searchable_text: Some("auto-fix".into()),
        };
        let followup_input = QueuedRunInput {
            model_selection: mock_selection(),
            attachment_ids: Vec::new(),
            notify_parent: false,
            wake_depth: 0,
            mode_ceiling: None,
            verify_fix_depth: 1,
            last_verify_signature: Some("sig-1".into()),
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
            held: false,
            priority: 0,
        };

        let outcome = store
            .finish_run_and_thread(
                FinishRunParams {
                    run_id,
                    thread_id,
                    status: RunStatus::Completed,
                    thread_status: ThreadStatus::Completed,
                    provider_session_id: Some("session-1".into()),
                    input_tokens: Some(10),
                    output_tokens: Some(20),
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                    reasoning_tokens: None,
                    duration_ms: 42,
                    error_message: None,
                },
                Some(FollowupRunParams {
                    run: followup_run,
                    item: followup_item,
                    input: followup_input,
                }),
            )
            .await
            .unwrap();

        assert!(outcome.has_queued_runs);
        let (enqueued_run, _) = outcome.followup.expect("expected enqueued follow-up");
        assert_eq!(enqueued_run.id, followup_id);
        assert_eq!(enqueued_run.ordinal, 2);
        assert_eq!(
            store.get_thread(thread_id).await.unwrap().status,
            ThreadStatus::Completed
        );
        let runs = store.list_runs(thread_id).await.unwrap();
        assert_eq!(runs[0].status, RunStatus::Completed);
        assert_eq!(runs[1].id, followup_id);
        assert_eq!(runs[1].status, RunStatus::Queued);
        let next = store.next_queued_run(thread_id).await.unwrap().unwrap();
        assert_eq!(next.id, followup_id);
        assert_eq!(next.input.verify_fix_depth, 1);
    }

    #[tokio::test]
    async fn finish_run_and_thread_rolls_back_run_and_thread_if_followup_fails() {
        let (store, thread_id) = fixture().await;
        let run_id = running_run(&store, thread_id, None).await;
        let bogus_thread_id = Uuid::new_v4();
        let mut bad_followup = queued_run(bogus_thread_id);
        bad_followup.id = Uuid::new_v4();
        let bad_item = NewTurnItem {
            thread_id: bogus_thread_id,
            run_id: bad_followup.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": "bad"}),
            searchable_text: None,
        };
        let bad_input = QueuedRunInput {
            model_selection: mock_selection(),
            attachment_ids: Vec::new(),
            notify_parent: false,
            wake_depth: 0,
            mode_ceiling: None,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
            held: false,
            priority: 0,
        };

        let result = store
            .finish_run_and_thread(
                FinishRunParams {
                    run_id,
                    thread_id,
                    status: RunStatus::Completed,
                    thread_status: ThreadStatus::Completed,
                    provider_session_id: None,
                    input_tokens: None,
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_creation_tokens: None,
                    reasoning_tokens: None,
                    duration_ms: 10,
                    error_message: None,
                },
                Some(FollowupRunParams {
                    run: bad_followup,
                    item: bad_item,
                    input: bad_input,
                }),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(
            store.get_thread(thread_id).await.unwrap().status,
            ThreadStatus::Running
        );
        assert_eq!(run_status(&store, thread_id).await.0, RunStatus::Running);
    }

    #[tokio::test]
    async fn updating_queued_run_prunes_oversized_payload() {
        let cfg = StorageConfig {
            max_payload_bytes: 256,
            zstd_threshold_bytes: 64,
            ..StorageConfig::default()
        };
        let store = SqliteStore::open_in_memory(cfg.clone()).unwrap();
        let project = store
            .create_project("Prune queue".into(), "/tmp/prune-queue".into())
            .await
            .unwrap();
        let now = Utc::now();
        let thread = store
            .create_thread(Thread {
                id: Uuid::new_v4(),
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "Prune".into(),
                model_selection: ModelSelection::default(),
                runtime_mode: RuntimeMode::AutoAcceptEdits,
                interaction_mode: InteractionMode::Plan,
                status: ThreadStatus::Idle,
                worktree_path: None,
                branch: None,
                provider_session_id: None,
                archived: false,
                pinned: false,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        let run = queued_run(thread.id);
        let item = NewTurnItem {
            thread_id: thread.id,
            run_id: run.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": "initial"}),
            searchable_text: None,
        };
        let input = QueuedRunInput {
            model_selection: mock_selection(),
            attachment_ids: Vec::new(),
            notify_parent: false,
            wake_depth: 0,
            mode_ceiling: None,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
            held: false,
            priority: 0,
        };
        let (run, item) = store.enqueue_run(run, item, input.clone()).await.unwrap();

        let oversized = "oversized prompt ".repeat(100);
        let original_len = serde_json::to_string(&serde_json::json!({"text": &oversized}))
            .unwrap()
            .len();
        assert!(original_len > cfg.max_payload_bytes);

        assert!(
            store
                .update_queued_run(thread.id, run.id, oversized, input)
                .await
                .unwrap()
        );

        let history = store.list_turn_items(thread.id, 10, 0).await.unwrap();
        let updated = history.iter().find(|entry| entry.id == item.id).unwrap();
        let encoded_len = serde_json::to_string(&updated.payload).unwrap().len();
        assert!(encoded_len <= cfg.max_payload_bytes);
        assert_eq!(updated.raw_bytes, original_len);
    }

    #[tokio::test]
    async fn updating_queued_run_inserts_fts_when_initial_prompt_was_empty() {
        let (store, thread_id) = fixture().await;
        let run = queued_run(thread_id);
        let item = NewTurnItem {
            thread_id,
            run_id: run.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": ""}),
            searchable_text: None,
        };
        let input = QueuedRunInput {
            model_selection: mock_selection(),
            attachment_ids: Vec::new(),
            notify_parent: false,
            wake_depth: 0,
            mode_ceiling: None,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
            held: false,
            priority: 0,
        };
        let (run, item) = store.enqueue_run(run, item, input.clone()).await.unwrap();
        assert!(
            store
                .search_fts("freshneedle", 10)
                .await
                .unwrap()
                .is_empty()
        );

        assert!(
            store
                .update_queued_run(thread_id, run.id, "added freshneedle".into(), input.clone())
                .await
                .unwrap()
        );
        let hits = store.search_fts("freshneedle", 10).await.unwrap();
        assert!(hits.iter().any(|hit| hit.item_id == Some(item.id)));

        assert!(
            store
                .update_queued_run(thread_id, run.id, String::new(), input)
                .await
                .unwrap()
        );
        assert!(
            store
                .search_fts("freshneedle", 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn cancel_queued_runs_removes_all_queued_inputs() {
        let (store, thread_id) = fixture().await;
        let input = QueuedRunInput {
            model_selection: mock_selection(),
            attachment_ids: Vec::new(),
            notify_parent: false,
            wake_depth: 0,
            mode_ceiling: None,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
            held: false,
            priority: 0,
        };
        let run_a = queued_run(thread_id);
        let item_a = NewTurnItem {
            thread_id,
            run_id: run_a.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": "first"}),
            searchable_text: None,
        };
        let (run_a, _) = store
            .enqueue_run(run_a, item_a, input.clone())
            .await
            .unwrap();
        let run_b = queued_run(thread_id);
        let item_b = NewTurnItem {
            thread_id,
            run_id: run_b.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": "second"}),
            searchable_text: None,
        };
        let (run_b, _) = store.enqueue_run(run_b, item_b, input).await.unwrap();

        let cancelled = store.cancel_queued_runs(thread_id).await.unwrap();
        assert_eq!(cancelled.len(), 2);
        assert!(cancelled.contains(&run_a.id));
        assert!(cancelled.contains(&run_b.id));
        assert!(store.list_queued_runs(thread_id).await.unwrap().is_empty());
        let remaining_inputs: i64 = store
            .with_reader(|connection| {
                connection
                    .query_row("SELECT count(*) FROM queued_run_inputs", [], |row| {
                        row.get(0)
                    })
                    .map_err(storage_error)
            })
            .await
            .unwrap();
        assert_eq!(remaining_inputs, 0);
    }

    #[tokio::test]
    async fn cancelling_or_recovering_runs_deletes_swarm_wake_deliveries() {
        let (store, thread_id) = fixture().await;
        let input = QueuedRunInput {
            model_selection: mock_selection(),
            attachment_ids: Vec::new(),
            notify_parent: false,
            wake_depth: 8,
            mode_ceiling: None,
            verify_fix_depth: 0,
            last_verify_signature: None,
            verify_dead_ends: Vec::new(),
            fallback_attempts: 0,
            held: false,
            priority: 0,
        };
        let run_a = queued_run(thread_id);
        let item_a = NewTurnItem {
            thread_id,
            run_id: run_a.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": "wake a"}),
            searchable_text: None,
        };
        let (run_a, _) = store
            .enqueue_run(run_a, item_a, input.clone())
            .await
            .unwrap();
        let run_b = queued_run(thread_id);
        let item_b = NewTurnItem {
            thread_id,
            run_id: run_b.id,
            kind: t3_core::TurnItemKind::UserMessage,
            summary: None,
            payload: serde_json::json!({"text": "wake b"}),
            searchable_text: None,
        };
        let (run_b, _) = store.enqueue_run(run_b, item_b, input).await.unwrap();

        for (idx, run_id) in [run_a.id, run_b.id].into_iter().enumerate() {
            store
                .upsert_swarm_wake_delivery(SwarmWakeDeliveryRow {
                    thread_id,
                    run_id,
                    from_seq: idx as i64,
                    to_seq: (idx + 1) as i64,
                    redeliveries: 0,
                    wake_depth: 8,
                    mode_ceiling: None,
                })
                .await
                .unwrap();
        }
        assert_eq!(
            store
                .list_swarm_wake_deliveries(thread_id)
                .await
                .unwrap()
                .len(),
            2
        );

        assert!(store.cancel_queued_run(thread_id, run_a.id).await.unwrap());
        let after_single = store.list_swarm_wake_deliveries(thread_id).await.unwrap();
        assert_eq!(after_single.len(), 1);
        assert_eq!(after_single[0].run_id, run_b.id);

        let cancelled = store.cancel_queued_runs(thread_id).await.unwrap();
        assert_eq!(cancelled, vec![run_b.id]);
        assert!(
            store
                .list_swarm_wake_deliveries(thread_id)
                .await
                .unwrap()
                .is_empty()
        );

        let interrupted_id = running_run(&store, thread_id, None).await;
        store
            .upsert_swarm_wake_delivery(SwarmWakeDeliveryRow {
                thread_id,
                run_id: interrupted_id,
                from_seq: 2,
                to_seq: 3,
                redeliveries: 0,
                wake_depth: 8,
                mode_ceiling: None,
            })
            .await
            .unwrap();
        let recovered = store.recover_interrupted_runs().unwrap();
        assert_eq!(recovered.cancelled, vec![interrupted_id]);
        assert!(
            store
                .list_swarm_wake_deliveries(thread_id)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
