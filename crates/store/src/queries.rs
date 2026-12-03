use super::*;
use rusqlite::{Connection, OpenFlags};
use t3_core::{McpToolProfile, OrchModelStat, RunStatus, ServerConfig};

#[derive(Debug, Clone, Copy, Default)]
pub struct LocalRunTokens {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct LocalRunRecord {
    pub provider: ProviderId,
    pub session: String,
    pub at: DateTime<Utc>,
    pub model: String,
    pub tokens: LocalRunTokens,
}

#[derive(Debug, Clone)]
pub struct StoredThreadContext {
    pub run_id: Uuid,
    pub provider: ProviderId,
    pub model: String,
    pub session_id: Option<String>,
    pub context_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct ThreadItemBreakdown {
    pub kind: String,
    pub count: u64,
    pub raw_bytes: u64,
}

fn open_read_write(path: &Path) -> CoreResult<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(storage_error)?;
    db.busy_timeout(Duration::from_secs(5))
        .map_err(storage_error)?;
    Ok(db)
}

/// Provider statistics omit the ordinal-zero rows that anchor thread metadata items and the
/// runs imported from T3 Code, whose ids are UUIDv5. The success rate counts finished runs only.
pub async fn orchestration_stats(config: &ServerConfig) -> CoreResult<Vec<OrchModelStat>> {
    let db_path = config.db_path();
    let completed = encode(&RunStatus::Completed)?;
    let failed = encode(&RunStatus::Failed)?;
    let rate_limited = encode(&RunStatus::RateLimited)?;
    tokio::task::spawn_blocking(move || {
        let db = open_read_write(&db_path)?;
        let mut query = db
            .prepare(
                "SELECT provider, model, count(*), sum(status = ?1), sum(status = ?2),
                    coalesce(1.0 * sum(status = ?1) / nullif(sum(status IN (?1, ?2, ?3)), 0), 0.0),
                    coalesce(avg(duration_ms), 0.0),
                    coalesce(sum(input_tokens), 0), coalesce(sum(output_tokens), 0),
                    coalesce(sum(cache_read_tokens), 0), coalesce(sum(cache_creation_tokens), 0),
                    coalesce(sum(reasoning_tokens), 0)
                 FROM runs WHERE ordinal <> 0 AND substr(id, 15, 1) <> '5'
                 GROUP BY provider, model ORDER BY count(*) DESC, provider, model",
            )
            .map_err(storage_error)?;
        let rows = query
            .query_map(params![completed, failed, rate_limited], |row| {
                Ok(OrchModelStat {
                    provider: decode(row, 0)?,
                    model: row.get(1)?,
                    total_runs: row.get(2)?,
                    completed_runs: row.get(3)?,
                    failed_runs: row.get(4)?,
                    success_rate: row.get(5)?,
                    avg_duration_ms: row.get(6)?,
                    total_input_tokens: row.get(7)?,
                    total_output_tokens: row.get(8)?,
                    total_cache_read_tokens: row.get(9)?,
                    total_cache_creation_tokens: row.get(10)?,
                    total_reasoning_tokens: row.get(11)?,
                })
            })
            .map_err(storage_error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(storage_error)
    })
    .await
    .map_err(storage_error)?
}

pub fn read_local_runs(path: &Path, since: DateTime<Utc>) -> CoreResult<Vec<LocalRunRecord>> {
    let result = (|| -> rusqlite::Result<Vec<LocalRunRecord>> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(5))?;
        let mut query = db.prepare(
            "SELECT provider, thread_id, model, input_tokens, output_tokens, cache_read_tokens,
                cache_creation_tokens, reasoning_tokens, coalesce(completed_at, started_at)
             FROM runs WHERE provider IN (?1, ?2, ?3)
             AND julianday(coalesce(completed_at, started_at)) >= julianday(?4)",
        )?;
        query
            .query_map(
                params![
                    r#""antigravity""#,
                    r#""opencode""#,
                    r#""mock""#,
                    since.to_rfc3339()
                ],
                |row| {
                    let raw_provider = row.get_ref(0)?.as_str()?;
                    let provider = serde_json::from_str(raw_provider)
                        .map_err(|error| conversion_error(0, Type::Text, error))?;
                    let input_tokens = row.get::<_, Option<u64>>(3)?.unwrap_or_default();
                    let cache_read_tokens = row.get::<_, Option<u64>>(5)?.unwrap_or_default();
                    let cache_creation_tokens = row.get::<_, Option<u64>>(6)?.unwrap_or_default();
                    let at = row
                        .get_ref(8)?
                        .as_str()?
                        .parse::<DateTime<Utc>>()
                        .map_err(|error| conversion_error(8, Type::Text, error))?;
                    Ok(LocalRunRecord {
                        provider,
                        session: row.get(1)?,
                        at,
                        model: row.get(2)?,
                        tokens: LocalRunTokens {
                            input_tokens: input_tokens
                                .saturating_sub(cache_read_tokens)
                                .saturating_sub(cache_creation_tokens),
                            output_tokens: row.get::<_, Option<u64>>(4)?.unwrap_or_default(),
                            cache_read_tokens,
                            cache_write_tokens: cache_creation_tokens,
                            reasoning_tokens: row.get::<_, Option<u64>>(7)?.unwrap_or_default(),
                        },
                    })
                },
            )?
            .collect()
    })();
    result.map_err(storage_error)
}

impl SqliteStore {
    pub async fn set_thread_pinned(&self, id: Uuid, pinned: bool) -> CoreResult<()> {
        self.with_writer(move |connection| {
            connection
                .execute(
                    "UPDATE threads SET pinned = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id.to_string(), pinned, timestamp(Utc::now())],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn thread_mcp_settings(&self, id: Uuid) -> (McpToolProfile, bool) {
        self.with_reader(move |connection| {
            let row: Option<(String, bool)> = connection
                .query_row(
                    "SELECT mcp_tool_profile, computer_use_enabled
                     FROM thread_mcp_settings WHERE thread_id = ?1",
                    [id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(storage_error)?;
            Ok(match row {
                Some((profile_json, computer_use)) => (
                    serde_json::from_str(&profile_json).unwrap_or(McpToolProfile::Base),
                    computer_use,
                ),
                None => (McpToolProfile::Base, false),
            })
        })
        .await
        .unwrap_or((McpToolProfile::Base, false))
    }

    pub async fn set_thread_mcp_settings(
        &self,
        id: Uuid,
        profile: McpToolProfile,
        computer_use_enabled: bool,
    ) -> CoreResult<()> {
        let encoded = encode(&profile)?;
        self.with_writer(move |connection| {
            connection
                .execute(
                    "INSERT INTO thread_mcp_settings (thread_id, mcp_tool_profile, computer_use_enabled, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(thread_id) DO UPDATE SET
                       mcp_tool_profile = excluded.mcp_tool_profile,
                       computer_use_enabled = excluded.computer_use_enabled,
                       updated_at = excluded.updated_at",
                    params![id.to_string(), encoded, computer_use_enabled, timestamp(Utc::now())],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn reset_thread_model_and_session(
        &self,
        id: Uuid,
        model: &ModelSelection,
    ) -> CoreResult<()> {
        let selection = encode(model)?;
        self.with_writer(move |connection| {
            connection
                .execute(
                    "UPDATE threads SET model_selection = ?2, provider_session_id = NULL, updated_at = ?3
                     WHERE id = ?1",
                    params![id.to_string(), selection, timestamp(Utc::now())],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn delete_thread(&self, id: Uuid) -> CoreResult<()> {
        self.with_writer(move |connection| {
            connection
                .pragma_update(None, "foreign_keys", true)
                .map_err(storage_error)?;
            connection
                .execute("DELETE FROM threads WHERE id = ?1", [id.to_string()])
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn count_turn_items(&self, id: Uuid) -> CoreResult<usize> {
        self.with_reader(move |connection| {
            connection
                .query_row(
                    "SELECT count(*) FROM turn_items WHERE thread_id = ?1",
                    [id.to_string()],
                    |row| row.get::<_, usize>(0),
                )
                .map_err(storage_error)
        })
        .await
    }

    pub async fn latest_assistant_ordinal(&self, id: Uuid) -> CoreResult<usize> {
        self.with_reader(move |connection| {
            connection
                .query_row(
                    "SELECT count(*) FROM turn_items WHERE thread_id = ?1 AND ordinal < (
                        SELECT max(ordinal) FROM turn_items WHERE thread_id = ?1 AND kind = ?2
                    )",
                    params![id.to_string(), r#""assistant_message""#],
                    |row| row.get::<_, usize>(0),
                )
                .map_err(storage_error)
        })
        .await
    }

    pub async fn find_turn_item_offset(
        &self,
        thread_id: Uuid,
        item_id: Uuid,
    ) -> CoreResult<(Option<usize>, usize)> {
        self.with_reader(move |connection| {
            let total: usize = connection
                .query_row(
                    "SELECT count(*) FROM turn_items WHERE thread_id = ?1",
                    [thread_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            let ordinal: Option<i64> = connection
                .query_row(
                    "SELECT ordinal FROM turn_items WHERE id = ?1 AND thread_id = ?2",
                    params![item_id.to_string(), thread_id.to_string()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?;
            let Some(ordinal) = ordinal else {
                return Ok((None, total));
            };
            let offset: usize = connection
                .query_row(
                    "SELECT count(*) FROM turn_items WHERE thread_id = ?1 AND ordinal < ?2",
                    params![thread_id.to_string(), ordinal],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            Ok((Some(offset), total))
        })
        .await
    }

    pub async fn find_turn_item_ordinal_offset(
        &self,
        thread_id: Uuid,
        target_ordinal: i64,
    ) -> CoreResult<(Option<usize>, usize)> {
        self.with_reader(move |connection| {
            let total: usize = connection
                .query_row(
                    "SELECT count(*) FROM turn_items WHERE thread_id = ?1",
                    [thread_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            let exists: Option<i64> = connection
                .query_row(
                    "SELECT ordinal FROM turn_items WHERE thread_id = ?1 AND ordinal = ?2",
                    params![thread_id.to_string(), target_ordinal],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?;
            if exists.is_none() {
                return Ok((None, total));
            }
            let offset: usize = connection
                .query_row(
                    "SELECT count(*) FROM turn_items WHERE thread_id = ?1 AND ordinal < ?2",
                    params![thread_id.to_string(), target_ordinal],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            Ok((Some(offset), total))
        })
        .await
    }

    pub async fn clear_thread_worktree(&self, child_id: Uuid) -> CoreResult<()> {
        self.with_writer(move |connection| {
            connection
                .execute(
                    "UPDATE threads SET worktree_path = NULL, branch = NULL, updated_at = ?2 WHERE id = ?1",
                    params![child_id.to_string(), timestamp(Utc::now())],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn stored_thread_context(&self, thread_id: Uuid) -> Option<StoredThreadContext> {
        self.with_reader(move |connection| {
            connection
                .query_row(
                    "SELECT run_id, provider, model, session_id, context_tokens,
                            input_tokens, output_tokens, cache_read_tokens, cache_write_tokens
                     FROM thread_context WHERE thread_id = ?1",
                    [thread_id.to_string()],
                    |row| {
                        let run_id_s: String = row.get(0)?;
                        let prov_s: String = row.get(1)?;
                        let run_id = Uuid::parse_str(&run_id_s).unwrap_or_default();
                        let provider =
                            serde_json::from_str::<ProviderId>(&prov_s).unwrap_or(ProviderId::Mock);
                        Ok(StoredThreadContext {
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
                .map_err(storage_error)
        })
        .await
        .ok()
        .flatten()
    }

    pub async fn persist_thread_context(
        &self,
        thread_id: Uuid,
        ctx: &StoredThreadContext,
    ) -> CoreResult<()> {
        let provider = encode(&ctx.provider)?;
        let id = thread_id.to_string();
        let run_id = ctx.run_id.to_string();
        let model = ctx.model.clone();
        let session_id = ctx.session_id.clone();
        let (ctx_tok, inp, out, cr, cw) = (
            ctx.context_tokens.min(i64::MAX as u64) as i64,
            ctx.input_tokens.min(i64::MAX as u64) as i64,
            ctx.output_tokens.min(i64::MAX as u64) as i64,
            ctx.cache_read_tokens.min(i64::MAX as u64) as i64,
            ctx.cache_write_tokens.min(i64::MAX as u64) as i64,
        );
        self.with_writer(move |connection| {
            connection
                .execute(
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
                    params![
                        id,
                        run_id,
                        provider,
                        model,
                        session_id,
                        ctx_tok,
                        inp,
                        out,
                        cr,
                        cw,
                        timestamp(Utc::now()),
                    ],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn clear_thread_context(&self, thread_id: Uuid) -> CoreResult<()> {
        self.with_writer(move |connection| {
            connection
                .execute(
                    "DELETE FROM thread_context WHERE thread_id = ?1",
                    [thread_id.to_string()],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn turn_items_breakdown(
        &self,
        thread_id: Uuid,
    ) -> CoreResult<Vec<ThreadItemBreakdown>> {
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT kind, count(*), coalesce(sum(raw_bytes), 0)
                 FROM turn_items WHERE thread_id = ?1 GROUP BY kind",
                [thread_id.to_string()],
                |row| {
                    let raw_kind: String = row.get(0)?;
                    let kind = serde_json::from_str::<String>(&raw_kind).unwrap_or(raw_kind);
                    Ok(ThreadItemBreakdown {
                        kind,
                        count: row.get::<_, i64>(1)?.max(0) as u64,
                        raw_bytes: row.get::<_, i64>(2)?.max(0) as u64,
                    })
                },
            )
        })
        .await
    }

    pub async fn upsert_provider_hold(&self, hold: ProviderHold) -> CoreResult<()> {
        let provider_key = encode(&hold.provider)?;
        let until_str = timestamp(hold.until);
        self.with_writer(move |connection| {
            connection
                .execute(
                    "INSERT INTO provider_holds (scope_key, provider, model, until, reason)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(scope_key) DO UPDATE SET
                        provider = excluded.provider,
                        model = excluded.model,
                        until = excluded.until,
                        reason = excluded.reason",
                    params![
                        hold.scope_key,
                        provider_key,
                        hold.model,
                        until_str,
                        hold.reason,
                    ],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn delete_provider_hold(&self, scope_key: &str) -> CoreResult<()> {
        let scope_key = scope_key.to_owned();
        self.with_writer(move |connection| {
            connection
                .execute(
                    "DELETE FROM provider_holds WHERE scope_key = ?1",
                    [scope_key],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn delete_provider_holds_for_provider(
        &self,
        provider: &ProviderId,
    ) -> CoreResult<()> {
        let provider_key = encode(provider)?;
        self.with_writer(move |connection| {
            connection
                .execute(
                    "DELETE FROM provider_holds WHERE provider = ?1",
                    [provider_key],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn list_active_provider_holds(
        &self,
        now: DateTime<Utc>,
    ) -> CoreResult<Vec<ProviderHold>> {
        let now_str = timestamp(now);
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT scope_key, provider, model, until, reason
                 FROM provider_holds
                 WHERE julianday(until) > julianday(?1)
                 ORDER BY until ASC, scope_key ASC",
                [now_str],
                |row| {
                    Ok(ProviderHold {
                        scope_key: row.get(0)?,
                        provider: decode(row, 1)?,
                        model: row.get(2)?,
                        until: parse(row, 3)?,
                        reason: row.get(4)?,
                    })
                },
            )
        })
        .await
    }

    pub async fn prune_expired_provider_holds(&self, now: DateTime<Utc>) -> CoreResult<usize> {
        let now_str = timestamp(now);
        self.with_writer(move |connection| {
            connection
                .execute(
                    "DELETE FROM provider_holds WHERE julianday(until) <= julianday(?1)",
                    [now_str],
                )
                .map_err(storage_error)
        })
        .await
    }

    pub async fn insert_routine_run(&self, record: RoutineRunRecord) -> CoreResult<()> {
        self.with_writer(move |connection| {
            connection
                .execute(
                    "INSERT INTO routine_runs (
                        id, routine_id, trigger_source, status, thread_id, summary, error, started_at, completed_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        record.id.to_string(),
                        record.routine_id,
                        record.trigger_source,
                        record.status,
                        record.thread_id.map(|id| id.to_string()),
                        record.summary,
                        record.error,
                        timestamp(record.started_at),
                        record.completed_at.map(timestamp),
                    ],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn update_routine_run(
        &self,
        id: Uuid,
        status: String,
        thread_id: Option<Uuid>,
        summary: Option<String>,
        error: Option<String>,
        completed_at: Option<DateTime<Utc>>,
    ) -> CoreResult<()> {
        self.with_writer(move |connection| {
            connection
                .execute(
                    "UPDATE routine_runs
                     SET status = ?2,
                         thread_id = COALESCE(?3, thread_id),
                         summary = ?4,
                         error = ?5,
                         completed_at = ?6
                     WHERE id = ?1",
                    params![
                        id.to_string(),
                        status,
                        thread_id.map(|tid| tid.to_string()),
                        summary,
                        error,
                        completed_at.map(timestamp),
                    ],
                )
                .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn list_routine_runs(
        &self,
        routine_id: Option<&str>,
        limit: usize,
    ) -> CoreResult<Vec<RoutineRunRecord>> {
        let routine_id = routine_id.map(str::to_owned);
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT id, routine_id, trigger_source, status, thread_id, summary, error, started_at, completed_at
                 FROM routine_runs
                 WHERE (?1 IS NULL OR routine_id = ?1)
                 ORDER BY started_at DESC, id DESC
                 LIMIT ?2",
                params![routine_id, sql_limit(limit)],
                |row| {
                    Ok(RoutineRunRecord {
                        id: parse(row, 0)?,
                        routine_id: row.get(1)?,
                        trigger_source: row.get(2)?,
                        status: row.get(3)?,
                        thread_id: row
                            .get::<_, Option<String>>(4)?
                            .map(|raw| {
                                Uuid::parse_str(&raw)
                                    .map_err(|err| conversion_error(4, Type::Text, err))
                            })
                            .transpose()?,
                        summary: row.get(5)?,
                        error: row.get(6)?,
                        started_at: parse(row, 7)?,
                        completed_at: row
                            .get::<_, Option<String>>(8)?
                            .map(|raw| {
                                DateTime::parse_from_rfc3339(&raw)
                                    .map(|dt| dt.with_timezone(&Utc))
                                    .map_err(|err| conversion_error(8, Type::Text, err))
                            })
                            .transpose()?,
                    })
                },
            )
        })
        .await
    }

    pub async fn has_provider_hold_notice(&self, run_id: Uuid, until: &str) -> CoreResult<bool> {
        let until = until.to_owned();
        let notice_kind = encode(&t3_core::TurnItemKind::SystemNotice)?;
        self.with_reader(move |connection| {
            let present: Option<i64> = connection
                .query_row(
                    "SELECT 1 FROM turn_items WHERE run_id=?1 AND kind=?2
                     AND json_extract(payload_text,'$.held_until')=?3 LIMIT 1",
                    params![run_id.to_string(), notice_kind, until],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?;
            Ok(present.is_some())
        })
        .await
    }

    pub async fn list_rate_limited_runs(
        &self,
    ) -> CoreResult<Vec<(String, String, String, String)>> {
        let rate_limited = encode(&RunStatus::RateLimited)?;
        let failed = encode(&RunStatus::Failed)?;
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT provider, model, error_message, completed_at FROM runs
                 WHERE completed_at IS NOT NULL AND
                   (status=?1 OR (status=?2 AND error_message GLOB 'usage_limit:*'))",
                params![rate_limited, failed],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
        })
        .await
    }

    pub async fn quota_prompt_context_ordinal(
        &self,
        run_id: Uuid,
        context_notice: &str,
    ) -> CoreResult<Option<i64>> {
        let user_kind = encode(&t3_core::TurnItemKind::UserMessage)?;
        let notice_kind = encode(&t3_core::TurnItemKind::SystemNotice)?;
        let context_notice = context_notice.to_owned();
        self.with_reader(move |connection| {
            connection
                .query_row(
                    "SELECT ordinal FROM turn_items
                     WHERE run_id=?1 AND (kind=?2 OR (kind=?3 AND summary=?4))
                     ORDER BY (kind=?3) DESC, ordinal LIMIT 1",
                    params![run_id.to_string(), user_kind, notice_kind, context_notice],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)
        })
        .await
    }

    pub async fn list_limited_swarm_turns(
        &self,
        thread_id: Option<Uuid>,
        context_notice: &str,
    ) -> CoreResult<Vec<String>> {
        let rate_limited = encode(&RunStatus::RateLimited)?;
        let failed = encode(&RunStatus::Failed)?;
        let notice_kind = encode(&t3_core::TurnItemKind::SystemNotice)?;
        let context_notice = context_notice.to_owned();
        self.with_reader(move |connection| {
            query_all(
                connection,
                "SELECT json_object('thread_id', m.thread_id, 'role', m.role, 'name', m.name,
                        'board_id', m.board_id, 'id', r.id, 'status', json(r.status),
                        'ended', r.completed_at, 'error', coalesce(r.error_message, ''), 'prompt', r.prompt,
                        'model_selection', json_object('provider', json(r.provider), 'model', r.model, 'effort', r.effort),
                        'latest', r.id=latest.id)
                 FROM swarm_members m JOIN threads t ON t.id=m.thread_id
                 JOIN runs latest ON latest.id=(
                     SELECT id FROM runs WHERE thread_id=m.thread_id ORDER BY ordinal DESC LIMIT 1)
                 JOIN runs r ON r.thread_id=m.thread_id
                 WHERE (?3 IS NULL OR m.thread_id=?3) AND t.archived=0 AND m.state<>'killed'
                   AND r.completed_at IS NOT NULL
                   AND (r.status=?1 OR (r.status=?2 AND r.error_message GLOB 'usage_limit:*'))
                   AND (r.id=latest.id OR (?3 IS NULL AND NOT EXISTS (
                       SELECT 1 FROM swarm_messages WHERE board_id=m.board_id AND sender='system' AND sender_run_id=r.id)
                       AND EXISTS (SELECT 1 FROM turn_items WHERE run_id=r.id AND kind=?4 AND summary=?5)))",
                params![
                    rate_limited,
                    failed,
                    thread_id.map(|id| id.to_string()),
                    notice_kind,
                    context_notice,
                ],
                |row| row.get(0),
            )
        })
        .await
    }

    pub async fn has_quota_notice(
        &self,
        board_id: Uuid,
        run_id: Uuid,
        ended: DateTime<Utc>,
        signature: &str,
    ) -> CoreResult<bool> {
        let signature = signature.to_owned();
        self.with_reader(move |connection| {
            let present: Option<()> = connection
                .query_row(
                    "SELECT 1 FROM swarm_messages WHERE board_id=?1 AND sender='system'
                     AND (sender_run_id=?2 OR (sender_run_id IS NULL AND created_at>=?3 AND instr(text,?4)>0)) LIMIT 1",
                    params![
                        board_id.to_string(),
                        run_id.to_string(),
                        timestamp(ended),
                        signature,
                    ],
                    |_| Ok(()),
                )
                .optional()
                .map_err(storage_error)?;
            Ok(present.is_some())
        })
        .await
    }
}

pub fn insert_test_rate_limited_run(
    db_path: &Path,
    run_id: Uuid,
    thread_id: Uuid,
    provider: &ProviderId,
    model: &str,
    error_message: &str,
    at: DateTime<Utc>,
) -> CoreResult<()> {
    let db = open_read_write(db_path)?;
    db.execute(
        "INSERT INTO runs (id, thread_id, ordinal, provider, model, status, prompt,
                           error_message, started_at, completed_at)
         VALUES (?1, ?2, 1, ?3, ?4, ?5, 'quota', ?6, ?7, ?8)",
        params![
            run_id.to_string(),
            thread_id.to_string(),
            encode(provider)?,
            model,
            encode(&RunStatus::RateLimited)?,
            error_message,
            at.to_rfc3339(),
            at.to_rfc3339(),
        ],
    )
    .map_err(storage_error)?;
    Ok(())
}

pub fn count_swarm_messages_for_run(
    db_path: &Path,
    board_id: Uuid,
    sender: &str,
    run_id: Uuid,
) -> CoreResult<i64> {
    let db = open_read_write(db_path)?;
    db.query_row(
        "SELECT count(*) FROM swarm_messages WHERE board_id=?1 AND sender=?2 AND sender_run_id=?3",
        params![board_id.to_string(), sender, run_id.to_string()],
        |row| row.get(0),
    )
    .map_err(storage_error)
}

pub fn count_swarm_messages_without_run_matching(
    db_path: &Path,
    board_id: Uuid,
    sender: &str,
    needle: &str,
) -> CoreResult<i64> {
    let db = open_read_write(db_path)?;
    db.query_row(
        "SELECT count(*) FROM swarm_messages WHERE board_id=?1 AND sender=?2
         AND sender_run_id IS NULL AND instr(text,?3)>0",
        params![board_id.to_string(), sender, needle],
        |row| row.get(0),
    )
    .map_err(storage_error)
}

pub fn corrupt_test_thread_and_run_status(
    db_path: &Path,
    thread_id: Uuid,
    status: &str,
    clear_completed_at: bool,
) -> CoreResult<()> {
    let db = open_read_write(db_path)?;
    let id = thread_id.to_string();
    let status = encode(&status)?;
    db.execute(
        "UPDATE threads SET status = ?1 WHERE id = ?2",
        [&status, &id],
    )
    .map_err(storage_error)?;
    let run_sql = if clear_completed_at {
        "UPDATE runs SET status = ?1, completed_at = NULL WHERE thread_id = ?2"
    } else {
        "UPDATE runs SET status = ?1 WHERE thread_id = ?2"
    };
    db.execute(run_sql, [&status, &id]).map_err(storage_error)?;
    Ok(())
}

pub fn set_thread_provider_session_id(
    db_path: &Path,
    thread_id: Uuid,
    session_id: &str,
) -> CoreResult<()> {
    let db = open_read_write(db_path)?;
    db.execute(
        "UPDATE threads SET provider_session_id = ?2 WHERE id = ?1",
        params![thread_id.to_string(), session_id],
    )
    .map_err(storage_error)?;
    Ok(())
}

pub fn count_system_swarm_notices_for_run(db_path: &Path, run_id: Uuid) -> CoreResult<i64> {
    let db = open_read_write(db_path)?;
    db.query_row(
        "SELECT count(*) FROM swarm_messages WHERE sender='system' AND sender_run_id=?1",
        [run_id.to_string()],
        |row| row.get(0),
    )
    .map_err(storage_error)
}

pub fn list_run_statuses_and_starts(
    db_path: &Path,
    thread_id: Uuid,
) -> CoreResult<Vec<(String, String)>> {
    let db = open_read_write(db_path)?;
    query_all(
        &db,
        "SELECT status, started_at FROM runs WHERE thread_id=?1 ORDER BY ordinal",
        [thread_id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

pub fn count_held_until_notices_for_run(db_path: &Path, run_id: Uuid) -> CoreResult<i64> {
    let db = open_read_write(db_path)?;
    let kind = encode(&t3_core::TurnItemKind::SystemNotice)?;
    db.query_row(
        "SELECT count(*) FROM turn_items WHERE run_id=?1 AND kind=?2
         AND json_type(payload_text,'$.held_until')='text'",
        params![run_id.to_string(), kind],
        |row| row.get(0),
    )
    .map_err(storage_error)
}

pub struct TestWriteBlocker(Connection);

impl TestWriteBlocker {
    pub fn begin_immediate(db_path: &Path) -> CoreResult<Self> {
        let db = open_read_write(db_path)?;
        db.execute_batch("BEGIN IMMEDIATE;")
            .map_err(storage_error)?;
        Ok(Self(db))
    }

    pub fn rollback(self) -> CoreResult<()> {
        self.0.execute_batch("ROLLBACK;").map_err(storage_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fixture() -> (Fixture, ServerConfig) {
        let dir = std::env::temp_dir().join(format!("t3-database-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = ServerConfig {
            data_dir: dir.clone(),
            ..Default::default()
        };
        Connection::open(config.db_path())
            .unwrap()
            .execute_batch(
                "CREATE TABLE runs (
                    id TEXT PRIMARY KEY, ordinal INTEGER, provider TEXT, model TEXT, status TEXT,
                    provider_session_id TEXT, input_tokens INTEGER, output_tokens INTEGER,
                    cache_read_tokens INTEGER, cache_creation_tokens INTEGER,
                    reasoning_tokens INTEGER, duration_ms INTEGER)",
            )
            .unwrap();
        (Fixture(dir), config)
    }

    fn insert(config: &ServerConfig, id: Uuid, status: RunStatus, session: &str, input: u64) {
        Connection::open(config.db_path())
            .unwrap()
            .execute(
                "INSERT INTO runs VALUES (?1, 1, ?2, 'm', ?3, ?4, ?5, ?6, NULL, NULL, NULL, 10)",
                params![
                    id.to_string(),
                    serde_json::to_string("claude").unwrap(),
                    encode(&status).unwrap(),
                    session,
                    input,
                    input / 10,
                ],
            )
            .unwrap();
    }

    #[tokio::test]
    async fn success_rate_counts_finished_native_runs_only() {
        let (_dir, config) = fixture();
        for status in [
            RunStatus::Completed,
            RunStatus::Completed,
            RunStatus::Completed,
            RunStatus::Failed,
            RunStatus::RateLimited,
            RunStatus::Cancelled,
            RunStatus::Running,
        ] {
            insert(&config, Uuid::new_v4(), status, "s", 0);
        }
        let imported = Uuid::parse_str("6ba7b810-9dad-51d1-80b4-00c04fd430c8").unwrap();
        assert_eq!(imported.get_version_num(), 5);
        insert(&config, imported, RunStatus::Failed, "legacy", 0);
        let stats = orchestration_stats(&config).await.unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(
            (
                stats[0].total_runs,
                stats[0].completed_runs,
                stats[0].failed_runs
            ),
            (7, 3, 1)
        );
        assert!((stats[0].success_rate - 3.0 / 5.0).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn missing_database_returns_storage_error_without_panicking() {
        let dir = std::env::temp_dir().join(format!("t3-missing-db-{}", Uuid::new_v4()));
        let config = ServerConfig {
            data_dir: dir,
            ..Default::default()
        };
        let err = orchestration_stats(&config).await.unwrap_err();
        assert!(matches!(err, CoreError::Storage(_)));
    }
}
