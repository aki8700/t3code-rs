//! In-place context compaction for Codex sessions.
//!
//! `codex exec resume` hands `/compact` to the model as ordinary prompt text, so the
//! compaction goes through the app-server `thread/compact/start` RPC instead. The session id
//! stays the same, which keeps the next `exec resume` turn on the compacted history.

use std::{path::Path, time::Duration};

use serde_json::{Value, json};
use t3_core::{CoreError, CoreResult, ProviderId};
use t3_maki::{CompactionEconInput, CompactionEconResult, Prices, compaction_econ};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    process::ChildStdin,
};

use crate::limits::{MAX_LINE_BYTES, prepare_probe_cmd, read_capped_line, resolve_cli_bin};

pub(crate) const COMPACTION_MIN_TOKENS: u64 = 8_000;
pub(crate) const AUTO_COMPACT_UTILIZATION_PCT: f64 = 80.0;
pub(crate) const AUTO_COMPACT_ANTIGRAVITY_UTILIZATION_PCT: f64 = 35.0;
pub(crate) const COMPACTION_INSTRUCTION_TOKENS: u64 = 600;
pub(crate) const COMPACTION_DEFAULT_REMAINING_TURNS: f64 = 6.0;
const FALLBACK_RATES_PER_MILLION: [f64; 4] = [3.0, 15.0, 0.30, 3.75];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UsageSource {
    Live,
    Stored,
    Session,
    Run,
    Estimated,
    Empty,
}

impl UsageSource {
    pub(crate) fn is_fresh_for_auto_compact(self) -> bool {
        matches!(self, Self::Live | Self::Stored | Self::Session)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Stored => "stored",
            Self::Session => "session",
            Self::Run => "run",
            Self::Estimated => "estimated",
            Self::Empty => "empty",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompactionRoute {
    CodexInPlace,
    ClaudeSlashCompact,
    AntigravitySlashCompact,
    OpenCodeFork,
    Unsupported,
}

pub(crate) fn compaction_route(provider: &ProviderId) -> CompactionRoute {
    match provider {
        ProviderId::Codex => CompactionRoute::CodexInPlace,
        ProviderId::Claude => CompactionRoute::ClaudeSlashCompact,
        ProviderId::Antigravity => CompactionRoute::AntigravitySlashCompact,
        ProviderId::OpenCode => CompactionRoute::OpenCodeFork,
        ProviderId::GeminiApp
        | ProviderId::GeminiWeb
        | ProviderId::Mock
        | ProviderId::Unknown(_) => CompactionRoute::Unsupported,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CompactionEvalInput {
    pub(crate) provider: ProviderId,
    pub(crate) model_rates_per_million: Option<[f64; 4]>,
    pub(crate) context_window: u64,
    pub(crate) used_tokens: u64,
    pub(crate) usage_source: UsageSource,
    pub(crate) remaining_turns: f64,
    pub(crate) instruction_tokens: u64,
}

impl CompactionEvalInput {
    pub(crate) fn for_model(
        provider: ProviderId,
        model: &str,
        context_window: u64,
        used_tokens: u64,
        usage_source: UsageSource,
    ) -> Self {
        let model_rates_per_million =
            crate::usage::model_rates_per_million(provider.clone(), model);
        let remaining_turns = if provider == ProviderId::Antigravity {
            12.0
        } else {
            COMPACTION_DEFAULT_REMAINING_TURNS
        };
        Self {
            provider,
            model_rates_per_million,
            context_window,
            used_tokens,
            usage_source,
            remaining_turns,
            instruction_tokens: COMPACTION_INSTRUCTION_TOKENS,
        }
    }
}

#[derive(Debug)]
pub(crate) struct CompactionEval {
    pub(crate) utilization_pct: f64,
    pub(crate) econ: Option<CompactionEconResult>,
    pub(crate) worth_compacting: Option<bool>,
    pub(crate) recommended: bool,
    pub(crate) should_auto_compact: bool,
    pub(crate) route: CompactionRoute,
}

/// Single pure compaction decision shared by the thread context UI recommendation and the
/// pre-turn auto-compaction hook. Unknown rates, stale/estimated usage, or unsupported providers
/// fail safe (`should_auto_compact == false`).
pub(crate) fn evaluate_compaction(input: &CompactionEvalInput) -> CompactionEval {
    let route = compaction_route(&input.provider);
    let utilization_pct = if input.context_window > 0 {
        ((input.used_tokens as f64 / input.context_window as f64) * 100.0).min(100.0)
    } else {
        0.0
    };
    if input.used_tokens < COMPACTION_MIN_TOKENS {
        return CompactionEval {
            utilization_pct,
            econ: None,
            worth_compacting: Some(false),
            recommended: false,
            should_auto_compact: false,
            route,
        };
    }
    let [input_rate, output_rate, cache_read_rate, cache_write_rate] = input
        .model_rates_per_million
        .unwrap_or(FALLBACK_RATES_PER_MILLION);
    let prefix = (input.used_tokens * 15) / 100;
    let tail = (input.used_tokens * 20) / 100;
    let replaced = input.used_tokens.saturating_sub(prefix + tail);
    let summary = (replaced / 8).clamp(800, 4_000);
    let econ = compaction_econ(CompactionEconInput {
        prefix,
        replaced,
        summary,
        tail,
        instruction: input.instruction_tokens,
        summarizer_reuses_prefix: true,
        prices: Prices {
            input: input_rate / 1_000_000.0,
            output: output_rate / 1_000_000.0,
            cache_read: cache_read_rate / 1_000_000.0,
            cache_write: cache_write_rate / 1_000_000.0,
        },
        remaining_turns: Some(input.remaining_turns),
    });
    let worth_compacting = econ.worth_compacting;
    let threshold = if input.provider == ProviderId::Antigravity {
        AUTO_COMPACT_ANTIGRAVITY_UTILIZATION_PCT
    } else {
        AUTO_COMPACT_UTILIZATION_PCT
    };
    let recommended = utilization_pct >= threshold && worth_compacting == Some(true);
    let should_auto_compact = recommended
        && route != CompactionRoute::Unsupported
        && input.usage_source.is_fresh_for_auto_compact()
        && input.model_rates_per_million.is_some();
    CompactionEval {
        utilization_pct,
        econ: Some(econ),
        worth_compacting,
        recommended,
        should_auto_compact,
        route,
    }
}

const COMPACT_TIMEOUT: Duration = Duration::from_secs(180);
const EXIT_GRACE: Duration = Duration::from_secs(5);

const ID_INITIALIZE: i64 = 1;
const ID_RESUME: i64 = 2;
const ID_COMPACT: i64 = 3;

pub(crate) async fn compact_codex_session(
    bin: &Path,
    session_id: &str,
    cwd: &Path,
) -> CoreResult<()> {
    compact_with_timeout(bin, session_id, cwd, COMPACT_TIMEOUT).await
}

async fn compact_with_timeout(
    bin: &Path,
    session_id: &str,
    cwd: &Path,
    timeout: Duration,
) -> CoreResult<()> {
    let Some(bin) = &resolve_cli_bin(bin) else {
        return Err(CoreError::Provider(
            "Codex CLI が見つかりません。設定の codex_bin を確認してください。".into(),
        ));
    };
    let mut cmd = prepare_probe_cmd(bin);
    cmd.arg("app-server").current_dir(cwd);
    let mut child = cmd
        .spawn()
        .map_err(|error| CoreError::Provider(format!("Codex CLI の起動に失敗しました: {error}")))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| CoreError::Provider("Codex CLI の標準入力を開けません".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::Provider("Codex CLI の標準出力を開けません".into()))?;

    let result = tokio::time::timeout(
        timeout,
        drive(&mut stdin, BufReader::new(stdout), session_id, cwd),
    )
    .await;

    // The server exits on stdin EOF; give it a moment to flush the session file before killing it.
    drop(stdin);
    if tokio::time::timeout(EXIT_GRACE, child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }

    result.unwrap_or_else(|_| {
        Err(CoreError::Provider(
            "Codex の圧縮がタイムアウトしました".into(),
        ))
    })
}

async fn drive<R: tokio::io::AsyncBufRead + Unpin>(
    stdin: &mut ChildStdin,
    mut reader: R,
    session_id: &str,
    cwd: &Path,
) -> CoreResult<()> {
    send(
        stdin,
        json!({
            "jsonrpc": "2.0", "id": ID_INITIALIZE, "method": "initialize",
            "params": { "clientInfo": { "name": "t3code-rs", "version": crate::VERSION } }
        }),
    )
    .await?;

    let mut compacted = false;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let read = read_capped_line(&mut reader, &mut buf).await?;
        if read == 0 {
            return Err(CoreError::Provider(
                "Codex app-server が圧縮の完了前に終了しました".into(),
            ));
        }
        if buf.len() > MAX_LINE_BYTES {
            continue;
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&buf) else {
            continue;
        };

        // Responses carry an id and no method; server-initiated requests carry both.
        if msg.get("method").is_none()
            && let Some(id) = msg.get("id").and_then(Value::as_i64)
        {
            if let Some(error) = msg.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Codex の RPC 実行に失敗しました");
                return Err(CoreError::Provider(message.to_owned()));
            }
            match id {
                ID_INITIALIZE => {
                    send(stdin, json!({ "jsonrpc": "2.0", "method": "initialized" })).await?;
                    send(
                        stdin,
                        json!({
                            "jsonrpc": "2.0", "id": ID_RESUME, "method": "thread/resume",
                            "params": {
                                "threadId": session_id,
                                "cwd": cwd.to_string_lossy(),
                                "excludeTurns": true
                            }
                        }),
                    )
                    .await?;
                }
                ID_RESUME => {
                    send(
                        stdin,
                        json!({
                            "jsonrpc": "2.0", "id": ID_COMPACT, "method": "thread/compact/start",
                            "params": { "threadId": session_id }
                        }),
                    )
                    .await?;
                }
                _ => {}
            }
            continue;
        }

        let Some(params) = msg.get("params") else {
            continue;
        };
        if params.get("threadId").and_then(Value::as_str) != Some(session_id) {
            continue;
        }
        match msg.get("method").and_then(Value::as_str) {
            Some("item/completed")
                if params.pointer("/item/type").and_then(Value::as_str)
                    == Some("contextCompaction") =>
            {
                compacted = true;
            }
            Some("turn/completed") => {
                if compacted {
                    return Ok(());
                }
                let reason = params
                    .pointer("/turn/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("圧縮が実行されませんでした");
                return Err(CoreError::Provider(reason.to_owned()));
            }
            _ => {}
        }
    }
}

async fn send(stdin: &mut ChildStdin, value: Value) -> CoreResult<()> {
    let mut line = serde_json::to_vec(&value).map_err(|e| CoreError::Internal(e.to_string()))?;
    line.push(b'\n');
    stdin
        .write_all(&line)
        .await
        .map_err(|e| CoreError::Provider(format!("Codex への書き込みに失敗しました: {e}")))?;
    stdin
        .flush()
        .await
        .map_err(|e| CoreError::Provider(format!("Codex への書き込みに失敗しました: {e}")))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};
    use uuid::Uuid;

    /// A stand-in `codex` that speaks just enough app-server JSON-RPC over stdio. `script`
    /// runs after the shared prelude, which logs every request line it receives.
    fn fake_codex(script: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("t3-compact-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("codex");
        fs::write(
            &bin,
            format!("#!/bin/sh\nlog=\"$(dirname \"$0\")/received.log\"\n{script}\n"),
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        (dir, bin)
    }

    const HAPPY: &str = r#"
read init; echo '{"id":1,"result":{}}'
read initialized
read resume; echo '{"id":2,"result":{}}'
read compact; echo '{"id":3,"result":{}}'
echo '{"method":"item/completed","params":{"threadId":"sess-1","item":{"type":"contextCompaction"}}}'
echo '{"method":"turn/completed","params":{"threadId":"sess-1","turn":{"status":"completed"}}}'
printf '%s\n' "$init" "$initialized" "$resume" "$compact" > "$log"
"#;

    #[tokio::test]
    async fn compacts_the_session_in_place() {
        let (dir, bin) = fake_codex(HAPPY);
        compact_with_timeout(&bin, "sess-1", &dir, Duration::from_secs(10))
            .await
            .unwrap();
        let log = fs::read_to_string(dir.join("received.log")).unwrap();
        let methods: Vec<Value> = log
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["method"].clone())
            .collect();
        assert_eq!(
            methods,
            [
                "initialize",
                "initialized",
                "thread/resume",
                "thread/compact/start"
            ]
        );
        let resume: Value = serde_json::from_str(log.lines().nth(2).unwrap()).unwrap();
        assert_eq!(resume["params"]["threadId"], "sess-1");
    }

    #[tokio::test]
    async fn reports_a_json_rpc_error() {
        let (dir, bin) = fake_codex(
            r#"read init; echo '{"id":1,"result":{}}'
read initialized
read resume; echo '{"id":2,"error":{"code":-32600,"message":"no rollout found"}}'"#,
        );
        let error = compact_with_timeout(&bin, "sess-1", &dir, Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no rollout found"), "{error}");
    }

    #[tokio::test]
    async fn turn_without_compaction_is_an_error() {
        let (dir, bin) = fake_codex(
            r#"read init; echo '{"id":1,"result":{}}'
read initialized
read resume; echo '{"id":2,"result":{}}'
read compact; echo '{"id":3,"result":{}}'
echo '{"method":"turn/completed","params":{"threadId":"sess-1","turn":{"status":"failed","error":{"message":"context window exceeded"}}}}'"#,
        );
        let error = compact_with_timeout(&bin, "sess-1", &dir, Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("context window exceeded"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn ignores_other_threads_and_survives_early_exit() {
        let (dir, bin) = fake_codex(
            r#"read init; echo '{"id":1,"result":{}}'
read initialized
read resume; echo '{"id":2,"result":{}}'
read compact; echo '{"id":3,"result":{}}'
echo '{"method":"turn/completed","params":{"threadId":"other","turn":{"status":"completed"}}}'"#,
        );
        let error = compact_with_timeout(&bin, "sess-1", &dir, Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("完了前に終了"), "{error}");
    }

    #[tokio::test]
    async fn times_out_when_the_server_goes_silent() {
        let (dir, bin) = fake_codex("read init; sleep 30");
        let error = compact_with_timeout(&bin, "sess-1", &dir, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("タイムアウト"), "{error}");
    }

    /// Manual check against the real CLI (spends a little quota):
    /// `T3_TEST_CODEX_SESSION=<id> T3_TEST_CODEX_CWD=<dir> cargo test -p t3-server --lib real_codex -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn real_codex_compacts_an_existing_session() {
        let session = std::env::var("T3_TEST_CODEX_SESSION").unwrap();
        let cwd = std::env::var("T3_TEST_CODEX_CWD").unwrap();
        let bin = std::env::var("T3_TEST_CODEX_BIN").unwrap_or("/opt/homebrew/bin/codex".into());
        compact_codex_session(Path::new(&bin), &session, Path::new(&cwd))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn missing_binary_is_reported() {
        let error = compact_with_timeout(
            Path::new("/nonexistent/codex"),
            "sess-1",
            Path::new("/tmp"),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("見つかりません"), "{error}");
    }

    #[test]
    fn unified_compaction_eval_handles_providers_rates_and_freshness() {
        let base = CompactionEvalInput {
            provider: ProviderId::Codex,
            model_rates_per_million: Some([2.5, 15.0, 0.25, 2.5]),
            context_window: 400_000,
            used_tokens: 360_000,
            usage_source: UsageSource::Session,
            remaining_turns: COMPACTION_DEFAULT_REMAINING_TURNS,
            instruction_tokens: COMPACTION_INSTRUCTION_TOKENS,
        };
        let ok = evaluate_compaction(&base);
        assert!(ok.recommended);
        assert!(ok.should_auto_compact);
        assert_eq!(ok.route, CompactionRoute::CodexInPlace);

        // Below 80% threshold does not trigger.
        let low = evaluate_compaction(&CompactionEvalInput {
            used_tokens: 300_000,
            ..base.clone()
        });
        assert!(!low.recommended);
        assert!(!low.should_auto_compact);

        // Zero context window does not trigger.
        let zero_win = evaluate_compaction(&CompactionEvalInput {
            context_window: 0,
            ..base.clone()
        });
        assert!(!zero_win.should_auto_compact);

        // Too few remaining turns makes compaction uneconomic.
        let short = evaluate_compaction(&CompactionEvalInput {
            remaining_turns: 0.5,
            ..base.clone()
        });
        assert!(!short.recommended);
        assert!(!short.should_auto_compact);

        // Unknown pricing fails safe for auto-compaction.
        let no_rates = evaluate_compaction(&CompactionEvalInput {
            model_rates_per_million: None,
            ..base.clone()
        });
        assert!(no_rates.recommended);
        assert!(!no_rates.should_auto_compact);

        // Stale / heuristic usage sources fail safe for auto-compaction.
        for source in [UsageSource::Run, UsageSource::Estimated, UsageSource::Empty] {
            let stale = evaluate_compaction(&CompactionEvalInput {
                usage_source: source,
                ..base.clone()
            });
            assert!(!stale.should_auto_compact, "{source:?}");
        }

        // Provider routing differences.
        assert_eq!(
            evaluate_compaction(&CompactionEvalInput {
                provider: ProviderId::Claude,
                ..base.clone()
            })
            .route,
            CompactionRoute::ClaudeSlashCompact
        );
        assert_eq!(
            evaluate_compaction(&CompactionEvalInput {
                provider: ProviderId::OpenCode,
                ..base.clone()
            })
            .route,
            CompactionRoute::OpenCodeFork
        );
        let agy_eval = evaluate_compaction(&CompactionEvalInput::for_model(
            ProviderId::Antigravity,
            "gemini-4-neon-high",
            512_000,
            185_000,
            UsageSource::Session,
        ));
        assert_eq!(agy_eval.route, CompactionRoute::AntigravitySlashCompact);
        assert!(agy_eval.should_auto_compact);
        let agy_low = evaluate_compaction(&CompactionEvalInput::for_model(
            ProviderId::Antigravity,
            "gemini-4-neon-high",
            512_000,
            120_000,
            UsageSource::Session,
        ));
        assert_eq!(agy_low.route, CompactionRoute::AntigravitySlashCompact);
        assert!(!agy_low.should_auto_compact);
        for unsupported in [ProviderId::GeminiApp, ProviderId::Mock] {
            let eval = evaluate_compaction(&CompactionEvalInput {
                provider: unsupported.clone(),
                ..base.clone()
            });
            assert_eq!(eval.route, CompactionRoute::Unsupported);
            assert!(!eval.should_auto_compact, "{unsupported:?}");
        }
    }

    fn write_codex_rollout(home: &Path, session_id: &str, used_tokens: u64, window: u64) {
        let dir = home.join(".codex/sessions/2026/11/26");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("rollout-2026-11-26T10-00-00-{session_id}.jsonl"));
        let line1 = json!({"type": "session_meta", "payload": {"id": session_id}}).to_string();
        let line2 = json!({
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "model_context_window": window,
                    "last_token_usage": {
                        "input_tokens": used_tokens,
                        "cached_input_tokens": 0,
                        "cache_write_input_tokens": 0,
                        "output_tokens": 0,
                        "reasoning_output_tokens": 0,
                        "total_tokens": used_tokens
                    },
                    "total_token_usage": {
                        "input_tokens": used_tokens,
                        "cached_input_tokens": 0,
                        "cache_write_input_tokens": 0,
                        "output_tokens": 0,
                        "reasoning_output_tokens": 0,
                        "total_tokens": used_tokens
                    }
                }
            }
        })
        .to_string();
        fs::write(path, format!("{line1}\n{line2}\n")).unwrap();
    }

    fn write_dual_fake_codex(dir: &Path, compact_body: &str, exec_log: &Path) -> PathBuf {
        let bin = dir.join("fake-codex-dual");
        let script = format!(
            concat!(
                "#!/bin/sh\n",
                "set -eu\n",
                "if [ \"${{1:-}}\" = \"app-server\" ]; then\n",
                "{compact_body}\n",
                "  exit 0\n",
                "fi\n",
                "body=\"$(cat)\"\n",
                "printf '%s | %s\\n' \"$*\" \"$body\" >> \"{exec_log}\"\n",
                "printf '%s\\n' '{{\"type\":\"thread.started\",\"thread_id\":\"codex-sess-1\"}}'\n",
                "printf '%s\\n' '{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"ok\"}}}}'\n",
                "printf '%s\\n' '{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":100,\"cached_input_tokens\":0,\"cache_write_input_tokens\":0,\"output_tokens\":20,\"reasoning_output_tokens\":0}}}}'\n",
            ),
            compact_body = compact_body,
            exec_log = exec_log.display()
        );
        fs::write(&bin, script).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    async fn seed_codex_thread(
        state: &crate::ServerState,
        workspace: &Path,
        session_id: &str,
    ) -> t3_core::Thread {
        use t3_core::{
            InteractionMode, ModelSelection, NewTurnItem, Run, RunStatus, RuntimeMode, Store,
            Thread, ThreadStatus, TurnItemKind,
        };
        let project = state
            .store
            .create_project("AutoCompact test".into(), workspace.to_path_buf())
            .await
            .unwrap();
        let now = chrono::Utc::now();
        let selection = ModelSelection {
            provider: ProviderId::Codex,
            model: "gpt-6.2-sol".into(),
            ..ModelSelection::default()
        };
        let thread = state
            .store
            .create_thread(Thread {
                id: Uuid::new_v4(),
                project_id: project.id,
                parent_thread_id: None,
                relationship: None,
                title: "compact-thread".into(),
                model_selection: selection.clone(),
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: InteractionMode::Default,
                status: ThreadStatus::Completed,
                worktree_path: None,
                branch: None,
                provider_session_id: Some(session_id.into()),
                archived: false,
                pinned: false,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        let prev_run_id = Uuid::new_v4();
        state
            .store
            .create_run(Run {
                id: prev_run_id,
                thread_id: thread.id,
                ordinal: 1,
                provider: ProviderId::Codex,
                model: selection.model,
                effort: None,
                status: RunStatus::Completed,
                prompt: "prior prompt".into(),
                provider_session_id: Some(session_id.into()),
                input_tokens: Some(170_000),
                output_tokens: Some(1_000),
                cache_read_tokens: None,
                cache_creation_tokens: None,
                reasoning_tokens: None,
                duration_ms: Some(100),
                error_message: None,
                started_at: now,
                completed_at: Some(now),
            })
            .await
            .unwrap();
        state
            .store
            .append_turn_item(NewTurnItem {
                thread_id: thread.id,
                run_id: prev_run_id,
                kind: TurnItemKind::AssistantMessage,
                summary: Some("prior history".into()),
                payload: json!({"text": "prior history"}),
                searchable_text: Some("prior history".into()),
            })
            .await
            .unwrap();
        thread
    }

    async fn wait_for_completed_runs(
        state: &crate::ServerState,
        thread_id: Uuid,
        expected_total: usize,
    ) {
        use t3_core::{RunStatus, Store};
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let runs = state.store.list_runs(thread_id).await.unwrap();
                if runs.len() >= expected_total
                    && runs.iter().all(|r| r.status == RunStatus::Completed)
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("runs did not complete in time");
    }

    #[tokio::test]
    async fn auto_compact_disabled_by_default_and_respects_opt_out() {
        use t3_core::{ServerConfig, Store, TurnItemKind};
        let dir = std::env::temp_dir().join(format!("t3-ac-optout-{}", Uuid::new_v4()));
        let home = dir.join("home");
        let ws = dir.join("ws");
        fs::create_dir_all(&ws).unwrap();
        write_codex_rollout(&home, "codex-sess-1", 360_000, 400_000);
        let compact_marker = dir.join("compact-called.txt");
        let exec_log = dir.join("exec.log");
        let bin = write_dual_fake_codex(
            &dir,
            &format!("  echo called >> \"{}\"", compact_marker.display()),
            &exec_log,
        );
        let mut cfg = ServerConfig {
            data_dir: dir.join("server"),
            port: 0,
            enabled_providers: vec![ProviderId::Codex],
            ..ServerConfig::default()
        };
        assert!(!cfg.auto_compact_enabled);
        cfg.providers.codex_bin = bin;
        let state = crate::ServerState::new(cfg, "http://127.0.0.1".into()).unwrap();
        state.coordinator.set_session_home(Some(home));
        let thread = seed_codex_thread(&state, &ws, "codex-sess-1").await;

        state
            .coordinator
            .send(
                thread.id,
                crate::coordinator::Message {
                    prompt: "normal follow-up".into(),
                    ..Default::default()
                },
                true,
            )
            .await
            .unwrap();
        wait_for_completed_runs(&state, thread.id, 2).await;

        assert!(
            !compact_marker.exists(),
            "auto-compact must not fire when disabled"
        );
        let items = state.store.list_turn_items(thread.id, 50, 0).await.unwrap();
        assert!(!items.iter().any(|it| {
            it.kind == TurnItemKind::SystemNotice && it.payload["type"] == "auto_compact"
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auto_compact_failure_preserves_session_and_falls_back_to_normal_turn() {
        use t3_core::{ServerConfig, Store, TurnItemKind};
        let dir = std::env::temp_dir().join(format!("t3-ac-fail-{}", Uuid::new_v4()));
        let home = dir.join("home");
        let ws = dir.join("ws");
        fs::create_dir_all(&ws).unwrap();
        write_codex_rollout(&home, "codex-sess-1", 360_000, 400_000);
        let exec_log = dir.join("exec.log");
        let bin = write_dual_fake_codex(
            &dir,
            r#"  read init; echo '{"id":1,"result":{}}'
  read initialized
  read resume; echo '{"id":2,"error":{"code":-32600,"message":"compact rpc failed"}}'"#,
            &exec_log,
        );
        let mut cfg = ServerConfig {
            data_dir: dir.join("server"),
            port: 0,
            enabled_providers: vec![ProviderId::Codex],
            auto_compact_enabled: true,
            ..ServerConfig::default()
        };
        cfg.providers.codex_bin = bin;
        let state = crate::ServerState::new(cfg, "http://127.0.0.1".into()).unwrap();
        state.coordinator.set_session_home(Some(home));
        let thread = seed_codex_thread(&state, &ws, "codex-sess-1").await;

        state
            .coordinator
            .send(
                thread.id,
                crate::coordinator::Message {
                    prompt: "continue after compact failure".into(),
                    ..Default::default()
                },
                true,
            )
            .await
            .unwrap();
        wait_for_completed_runs(&state, thread.id, 2).await;

        let updated = state.store.get_thread(thread.id).await.unwrap();
        assert_eq!(updated.provider_session_id.as_deref(), Some("codex-sess-1"));
        let exec_text = fs::read_to_string(&exec_log).unwrap();
        assert!(exec_text.contains("resume codex-sess-1"), "{exec_text}");
        let items = state.store.list_turn_items(thread.id, 50, 0).await.unwrap();
        assert!(items.iter().any(|it| it.payload["text"] == "prior history"));
        assert!(items.iter().any(|it| {
            it.kind == TurnItemKind::SystemNotice
                && it.payload["type"] == "auto_compact"
                && it.payload["phase"] == "started"
        }));
        assert!(items.iter().any(|it| {
            it.kind == TurnItemKind::SystemNotice
                && it.payload["type"] == "auto_compact"
                && it.payload["phase"] == "failed"
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn requests_arriving_during_auto_compact_are_queued_and_run_in_order() {
        use t3_core::{FollowUpBehavior, ServerConfig, Store, TurnItemKind};
        let dir = std::env::temp_dir().join(format!("t3-ac-queue-{}", Uuid::new_v4()));
        let home = dir.join("home");
        let ws = dir.join("ws");
        fs::create_dir_all(&ws).unwrap();
        write_codex_rollout(&home, "codex-sess-1", 360_000, 400_000);
        let started_flag = dir.join("compact-started.flag");
        let exec_log = dir.join("exec.log");
        let bin = write_dual_fake_codex(
            &dir,
            &format!(
                r#"  read init; echo '{{"id":1,"result":{{}}}}'
  read initialized
  read resume; echo '{{"id":2,"result":{{}}}}'
  read compact; echo '{{"id":3,"result":{{}}}}'
  touch "{flag}"
  sleep 0.4
  echo '{{"method":"item/completed","params":{{"threadId":"codex-sess-1","item":{{"type":"contextCompaction"}}}}}}'
  echo '{{"method":"turn/completed","params":{{"threadId":"codex-sess-1","turn":{{"status":"completed"}}}}}}'"#,
                flag = started_flag.display()
            ),
            &exec_log,
        );
        let mut cfg = ServerConfig {
            data_dir: dir.join("server"),
            port: 0,
            enabled_providers: vec![ProviderId::Codex],
            follow_up_behavior: FollowUpBehavior::Steer,
            auto_compact_enabled: true,
            ..ServerConfig::default()
        };
        cfg.providers.codex_bin = bin;
        let state = crate::ServerState::new(cfg, "http://127.0.0.1".into()).unwrap();
        state.coordinator.set_session_home(Some(home));
        let thread = seed_codex_thread(&state, &ws, "codex-sess-1").await;

        let run1 = state
            .coordinator
            .send(
                thread.id,
                crate::coordinator::Message {
                    prompt: "first-during-compact".into(),
                    ..Default::default()
                },
                true,
            )
            .await
            .unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            while !started_flag.exists() {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("compaction did not start");

        let run2 = state
            .coordinator
            .send(
                thread.id,
                crate::coordinator::Message {
                    prompt: "second-queued-during-compact".into(),
                    ..Default::default()
                },
                true,
            )
            .await
            .unwrap();
        assert_ne!(
            run1, run2,
            "second request must be queued, not steered into compaction"
        );

        wait_for_completed_runs(&state, thread.id, 3).await;

        let exec_lines: Vec<String> = fs::read_to_string(&exec_log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(exec_lines.len(), 2, "{exec_lines:?}");
        assert!(exec_lines[0].contains("first-during-compact"));
        assert!(exec_lines[1].contains("second-queued-during-compact"));
        let items = state.store.list_turn_items(thread.id, 50, 0).await.unwrap();
        assert!(items.iter().any(|it| {
            it.kind == TurnItemKind::SystemNotice
                && it.payload["type"] == "auto_compact"
                && it.payload["phase"] == "completed"
        }));
        let _ = fs::remove_dir_all(&dir);
    }
}
