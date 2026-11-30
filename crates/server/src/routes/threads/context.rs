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
            let cost = crate::usage::estimate_tokens_cost(
                run.provider.clone(),
                &run.model,
                run.input_tokens
                    .unwrap_or(0)
                    .saturating_sub(run.cache_read_tokens.unwrap_or(0))
                    .saturating_sub(run.cache_creation_tokens.unwrap_or(0)),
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
                "live",
                snap.context_tokens,
                snap.input_tokens,
                snap.output_tokens,
                snap.cache_read_tokens,
                snap.cache_write_tokens,
            )
        } else if let Some(snap) = stored {
            (
                "stored",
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
                "session",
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
            ("run", inp.saturating_add(out), inp, out, 0, 0)
        } else if total_raw_bytes > 0 {
            // Rough heuristic for mixed Japanese/code payloads (~3.5 bytes/token).
            let est = ((total_raw_bytes as f64) / 3.5).round() as u64;
            ("estimated", est, est, 0, 0, 0)
        } else {
            ("empty", 0, 0, 0, 0, 0)
        };

    // Per-run tokens are the more precise source; the snapshot only prices a thread that reports none.
    let estimated_cost_usd: f64 = if runs_have_tokens {
        run_costs.values().filter_map(Value::as_f64).sum()
    } else if matches!(source, "live" | "stored" | "session") {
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

    let utilization_pct = if context_window > 0 {
        ((used_tokens as f64 / context_window as f64) * 100.0).min(100.0)
    } else {
        0.0
    };
    let compaction = if used_tokens >= 8_000 {
        let [input_rate, output_rate, cache_read_rate, cache_write_rate] =
            crate::usage::model_rates_per_million(
                thread.model_selection.provider.clone(),
                &thread.model_selection.model,
            )
            .unwrap_or([3.0, 15.0, 0.30, 3.75]);
        let prefix = (used_tokens * 15) / 100;
        let tail = (used_tokens * 20) / 100;
        let replaced = used_tokens.saturating_sub(prefix + tail);
        let summary = (replaced / 8).clamp(800, 4_000);
        let econ = t3_maki::compaction_econ(t3_maki::CompactionEconInput {
            prefix,
            replaced,
            summary,
            tail,
            instruction: 600,
            summarizer_reuses_prefix: true,
            prices: t3_maki::Prices {
                input: input_rate / 1_000_000.0,
                output: output_rate / 1_000_000.0,
                cache_read: cache_read_rate / 1_000_000.0,
                cache_write: cache_write_rate / 1_000_000.0,
            },
            remaining_turns: Some(6.0),
        });
        let recommended = utilization_pct >= 80.0 && econ.worth_compacting == Some(true);
        json!({
            "utilization_pct": utilization_pct,
            "one_time_cost": econ.one_time_cost,
            "saving_per_turn": econ.saving_per_turn,
            "break_even_turns": econ.break_even_turns,
            "worth_compacting": econ.worth_compacting,
            "recommended": recommended,
        })
    } else {
        json!({
            "utilization_pct": utilization_pct,
            "worth_compacting": false,
            "recommended": false,
        })
    };

    json!({
        "context_window": context_window,
        "used_tokens": used_tokens,
        "source": source,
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
