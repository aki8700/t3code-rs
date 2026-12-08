use crate::ServerState;
use serde_json::{Value, json};
use t3_core::{ProviderId, Run, Thread};

pub(super) async fn build_thread_context(
    state: &ServerState,
    thread: &Thread,
    runs: &[Run],
    breakdown: &[crate::coordinator::ItemBreakdown],
) -> Value {
    let mut context_window = t3_providers::context_window_for(
        thread.model_selection.provider.clone(),
        &thread.model_selection.model,
    );
    // Codex reports only per-turn totals on its stream, so its context size is always read from
    // the session file, which also reflects an in-place `/compact` without a new run.
    let is_codex = thread.model_selection.provider == ProviderId::Codex;
    let total_input_tokens: u64 = runs.iter().filter_map(|r| r.input_tokens).sum();
    let total_output_tokens: u64 = runs.iter().filter_map(|r| r.output_tokens).sum();
    let total_duration_ms: u64 = runs.iter().filter_map(|r| r.duration_ms).sum();
    let total_raw_bytes: u64 = breakdown.iter().map(|b| b.raw_bytes).sum();
    let run_costs: serde_json::Map<String, Value> = runs
        .iter()
        .map(|run| {
            let uncached_input = if run.provider == ProviderId::Codex {
                run.input_tokens
                    .unwrap_or(0)
                    .saturating_sub(run.cache_read_tokens.unwrap_or(0))
            } else {
                run.input_tokens.unwrap_or(0)
            };
            let cost = crate::usage::estimate_tokens_cost(
                run.provider.clone(),
                &run.model,
                uncached_input,
                run.output_tokens.unwrap_or(0),
                run.cache_read_tokens.unwrap_or(0),
                run.cache_creation_tokens.unwrap_or(0),
            );
            (run.id.to_string(), json!(cost))
        })
        .collect();
    let runs_have_tokens = runs
        .iter()
        .any(|r| r.input_tokens.is_some() || r.output_tokens.is_some());

    let matches_thread = |snap: &crate::coordinator::LiveContextUsage| {
        snap.provider == thread.model_selection.provider
            && snap.model == thread.model_selection.model
            && (thread.provider_session_id.is_none()
                || snap.session_id.is_none()
                || snap.session_id == thread.provider_session_id)
    };
    let live = if is_codex {
        None
    } else {
        state
            .coordinator
            .live_context(thread.id)
            .await
            .filter(matches_thread)
    };
    let stored = if live.is_none() && !is_codex {
        state
            .coordinator
            .stored_context(thread.id)
            .await
            .filter(matches_thread)
    } else {
        None
    };
    let session = if live.is_none()
        && stored.is_none()
        && matches!(
            thread.model_selection.provider,
            ProviderId::Claude | ProviderId::Codex
        )
        && let Some(session_id) = thread.provider_session_id.clone()
    {
        let home = state.usage_home.clone();
        let usage_cache = state.usage_cache.clone();
        let provider = thread.model_selection.provider.clone();
        tokio::task::spawn_blocking(move || {
            let mut cache = usage_cache.lock().ok()?;
            cache.session_context_usage(home.as_deref(), provider, &session_id)
        })
        .await
        .ok()
        .flatten()
    } else {
        None
    };

    let (source, used_tokens, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens) =
        if let Some(snap) = live {
            (
                crate::compact::UsageSource::Live,
                snap.context_tokens,
                snap.input_tokens,
                snap.output_tokens,
                snap.cache_read_tokens,
                snap.cache_write_tokens,
            )
        } else if let Some(snap) = stored {
            (
                crate::compact::UsageSource::Stored,
                snap.context_tokens,
                snap.input_tokens,
                snap.output_tokens,
                snap.cache_read_tokens,
                snap.cache_write_tokens,
            )
        } else if let Some(sess) = session {
            if let Some(window) = sess.context_window {
                context_window = window;
            }
            (
                crate::compact::UsageSource::Session,
                sess.context_tokens,
                sess.input_tokens,
                sess.output_tokens,
                sess.cache_read_tokens,
                sess.cache_write_tokens,
            )
        } else if !is_codex
            && let Some(last_run) = runs
                .iter()
                .rev()
                .find(|r| r.input_tokens.is_some() || r.output_tokens.is_some())
        {
            let inp = last_run.input_tokens.unwrap_or(0);
            let out = last_run.output_tokens.unwrap_or(0);
            (
                crate::compact::UsageSource::Run,
                inp.saturating_add(out),
                inp,
                out,
                0,
                0,
            )
        } else if total_raw_bytes > 0 {
            // Rough heuristic for mixed Japanese/code payloads (~3.5 bytes/token).
            let est = ((total_raw_bytes as f64) / 3.5).round() as u64;
            (crate::compact::UsageSource::Estimated, est, est, 0, 0, 0)
        } else {
            (crate::compact::UsageSource::Empty, 0, 0, 0, 0, 0)
        };

    // Per-run tokens are the more precise source; the snapshot only prices a thread that reports none.
    let estimated_cost_usd: f64 = if runs_have_tokens {
        run_costs.values().filter_map(Value::as_f64).sum()
    } else if source.is_fresh_for_auto_compact() {
        crate::usage::estimate_tokens_cost(
            thread.model_selection.provider.clone(),
            &thread.model_selection.model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
        )
    } else {
        0.0
    };

    let eval =
        crate::compact::evaluate_compaction(&crate::compact::CompactionEvalInput::for_model(
            thread.model_selection.provider.clone(),
            &thread.model_selection.model,
            context_window,
            used_tokens,
            source,
        ));
    let compaction = if let Some(econ) = eval.econ {
        json!({
            "utilization_pct": eval.utilization_pct,
            "one_time_cost": econ.one_time_cost,
            "saving_per_turn": econ.saving_per_turn,
            "break_even_turns": econ.break_even_turns,
            "worth_compacting": eval.worth_compacting,
            "recommended": eval.recommended,
        })
    } else {
        json!({
            "utilization_pct": eval.utilization_pct,
            "worth_compacting": eval.worth_compacting.unwrap_or(false),
            "recommended": eval.recommended,
        })
    };

    json!({
        "context_window": context_window,
        "used_tokens": used_tokens,
        "source": source.as_str(),
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "cache_read_tokens": cache_read_tokens,
        "cache_write_tokens": cache_write_tokens,
        "total_input_tokens": total_input_tokens,
        "total_output_tokens": total_output_tokens,
        "total_duration_ms": total_duration_ms,
        "total_raw_bytes": total_raw_bytes,
        "items_breakdown": breakdown,
        "run_costs": run_costs,
        "estimated_cost_usd": estimated_cost_usd,
        "compaction": compaction,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AuthConfig, ServerConfig};
    use chrono::Utc;
    use t3_core::{ModelSelection, RunStatus, Store};
    use uuid::Uuid;

    #[tokio::test]
    async fn build_thread_context_only_subtracts_cache_read_tokens_for_codex() {
        let dir = std::env::temp_dir().join(format!("t3-ctx-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = ServerState::new(
            ServerConfig {
                data_dir: dir.join("server"),
                auth: AuthConfig::Bearer {
                    token: "test-token".into(),
                },
                ..Default::default()
            },
            "http://127.0.0.1:0".into(),
        )
        .unwrap();
        let project = state
            .store
            .create_project("ctx-test".into(), dir.clone())
            .await
            .unwrap();
        let thread = state
            .store
            .create_thread(Thread {
                id: Uuid::new_v4(),
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "ctx".into(),
                model_selection: ModelSelection {
                    provider: ProviderId::Claude,
                    model: "claude-sonnet-4-5".into(),
                    effort: None,
                    agent: None,
                },
                runtime_mode: Default::default(),
                interaction_mode: Default::default(),
                status: Default::default(),
                worktree_path: None,
                branch: None,
                provider_session_id: None,
                archived: false,
                pinned: false,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();
        let now = Utc::now();
        let claude_run = Run {
            id: Uuid::new_v4(),
            thread_id: thread.id,
            ordinal: 1,
            provider: ProviderId::Claude,
            model: "claude-sonnet-4-5".into(),
            effort: None,
            status: RunStatus::Completed,
            prompt: "p1".into(),
            provider_session_id: None,
            input_tokens: Some(1_000),
            output_tokens: Some(0),
            cache_read_tokens: Some(500),
            cache_creation_tokens: Some(800),
            reasoning_tokens: None,
            duration_ms: None,
            error_message: None,
            started_at: now,
            completed_at: Some(now),
        };
        let codex_run = Run {
            id: Uuid::new_v4(),
            thread_id: thread.id,
            ordinal: 2,
            provider: ProviderId::Codex,
            model: "terra".into(),
            effort: None,
            status: RunStatus::Completed,
            prompt: "p2".into(),
            provider_session_id: None,
            input_tokens: Some(1_000),
            output_tokens: Some(0),
            cache_read_tokens: Some(400),
            cache_creation_tokens: Some(500),
            reasoning_tokens: None,
            duration_ms: None,
            error_message: None,
            started_at: now,
            completed_at: Some(now),
        };
        let ctx = build_thread_context(
            &state,
            &thread,
            &[claude_run.clone(), codex_run.clone()],
            &[],
        )
        .await;
        let expected_claude = crate::usage::estimate_tokens_cost(
            ProviderId::Claude,
            "claude-sonnet-4-5",
            1_000,
            0,
            500,
            800,
        );
        let expected_codex = crate::usage::estimate_tokens_cost(
            ProviderId::Codex,
            "terra",
            600,
            0,
            400,
            500,
        );
        let costs = ctx["run_costs"].as_object().unwrap();
        let got_claude = costs[&claude_run.id.to_string()].as_f64().unwrap();
        let got_codex = costs[&codex_run.id.to_string()].as_f64().unwrap();
        assert!((got_claude - expected_claude).abs() < 1e-12);
        assert!((got_codex - expected_codex).abs() < 1e-12);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
