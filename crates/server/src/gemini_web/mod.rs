//! Gemini Web provider backed by Ego Lite (`ego-browser`).

mod browser;
pub mod state;
pub mod tools;

pub use self::state::validate_selection;
use self::{
    state::{
        BlockedReason, GeminiWebEffort, GeminiWebModel, PageProbe, ReconcileVerdict, TurnStage,
        canonical_conversation_url, check_probe_ready, compute_text_delta, evaluate_reconciliation,
        parse_conversation_id,
    },
    tools::{
        TurnToolGate, execute_readonly_tool, format_tool_results_message, maybe_prepare_prompt,
        parse_tool_call_blocks, parse_tool_calls,
    },
};

use serde_json::json;
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use t3_core::{
    Attachment, CoreError, CoreResult, ProviderDriver, ProviderHealth, ProviderId, ServerConfig,
    StreamEvent, TurnItemKind, TurnRequest,
};
use t3_store::{GeminiWebSession, SqliteStore};
use tokio::{
    sync::{Mutex, mpsc::UnboundedSender},
    time::{Instant, sleep},
};
use uuid::Uuid;

struct TemporaryImageDirectory(PathBuf);

impl Drop for TemporaryImageDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TurnImages {
    _directory: Option<TemporaryImageDirectory>,
    paths: Vec<PathBuf>,
    mime_types: Vec<String>,
    sizes: Vec<u64>,
}

const GEMINI_APP_HOME: &str = "https://gemini.google.com/app";
const MAX_TOOL_ROUNDS: usize = 3;
const TURN_TIMEOUT: Duration = Duration::from_secs(600);
/// Gemini accepts follow-ups in a new conversation only after about 2–3 minutes
/// (measured 2026-12-07); retry for up to 5 minutes.
const FOLLOW_UP_RETRY_DELAY: Duration = Duration::from_secs(30);
const FOLLOW_UP_RETRIES: u32 = 10;

fn poll_interval(config: &ServerConfig) -> Duration {
    Duration::from_millis(
        config
            .providers
            .gemini_web_poll_ms
            .map_or(1200, |ms| ms.clamp(10, 5000)),
    )
}

#[derive(Clone)]
struct ActiveTurn {
    task_space_id: Option<i64>,
    page_label: Option<String>,
    conversation_url: Option<String>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct ActiveTurnRegistry {
    turns: Mutex<HashMap<Uuid, ActiveTurn>>,
}

impl ActiveTurnRegistry {
    async fn insert(&self, run_id: Uuid, cancelled: Arc<AtomicBool>, url: Option<String>) {
        self.turns.lock().await.insert(
            run_id,
            ActiveTurn {
                task_space_id: None,
                page_label: None,
                conversation_url: url,
                cancelled,
            },
        );
    }

    async fn update_target(
        &self,
        run_id: Uuid,
        task_space_id: Option<i64>,
        page_label: Option<String>,
        conversation_url: Option<String>,
    ) {
        if let Some(entry) = self.turns.lock().await.get_mut(&run_id) {
            if task_space_id.is_some() {
                entry.task_space_id = task_space_id;
            }
            if page_label.is_some() {
                entry.page_label = page_label;
            }
            if conversation_url.is_some() {
                entry.conversation_url = conversation_url;
            }
        }
    }

    /// Pages held by other in-flight turns, which a new turn must not take over.
    async fn busy_pages(&self, except: Uuid) -> Vec<String> {
        self.turns
            .lock()
            .await
            .iter()
            .filter(|(id, _)| **id != except)
            .filter_map(|(_, turn)| turn.page_label.clone())
            .collect()
    }

    async fn get(&self, run_id: Uuid) -> Option<ActiveTurn> {
        self.turns.lock().await.get(&run_id).cloned()
    }

    async fn remove(&self, run_id: Uuid) {
        self.turns.lock().await.remove(&run_id);
    }
}

struct ActiveTurnGuard {
    registry: Arc<ActiveTurnRegistry>,
    run_id: Uuid,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        let registry = Arc::clone(&self.registry);
        let run_id = self.run_id;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                registry.remove(run_id).await;
            });
        }
    }
}

/// `ProviderDriver` implementation driving Gemini Web via Ego Lite.
pub(crate) struct Driver {
    config: ServerConfig,
    store: SqliteStore,
    active: Arc<ActiveTurnRegistry>,
}

impl Driver {
    pub(crate) fn new(config: &ServerConfig, store: SqliteStore) -> Self {
        Self {
            config: config.clone(),
            store,
            active: Arc::new(ActiveTurnRegistry::default()),
        }
    }

    fn emit_blocked(tx: &UnboundedSender<StreamEvent>, reason: BlockedReason) {
        let _ = tx.send(StreamEvent::Failed {
            message: reason.user_message(),
            reset_at: reason
                .retry_after()
                .map(|wait| (chrono::Utc::now() + wait).to_rfc3339()),
            error_code: Some(reason.error_code().to_owned()),
        });
    }
}

#[async_trait::async_trait]
impl ProviderDriver for Driver {
    fn provider_id(&self) -> ProviderId {
        ProviderId::GeminiWeb
    }

    async fn health_check(&self) -> ProviderHealth {
        let bin = self.config.resolved_ego_browser_bin();
        let available = bin.as_ref().is_some_and(|p| p.is_file());
        ProviderHealth {
            provider: self.provider_id(),
            available,
            binary_path: bin,
            version: None,
            models: t3_providers::ProviderRegistry::default_models(self.provider_id()),
            error: (!available)
                .then(|| "ego-browser が見つかりません (`T3_EGO_BROWSER_BIN` または `~/.local/bin/ego-browser` を確認してください)".to_owned()),
        }
    }

    async fn run_turn(&self, req: TurnRequest, tx: UnboundedSender<StreamEvent>) -> CoreResult<()> {
        let images = checked_image_paths(&req.attachments, &self.config.attachments_dir())?;
        let (model, effort) = validate_selection(&req.model_selection)?;
        let raw_prompt = req.prompt.as_str();
        if raw_prompt.trim().is_empty() {
            return Err(CoreError::InvalidArgument(
                "Gemini Web に送る質問を入力してください".into(),
            ));
        }

        let Some(bin) = self.config.resolved_ego_browser_bin() else {
            Self::emit_blocked(
                &tx,
                BlockedReason::BrowserUnavailable {
                    detail: "ego-browser binary not found".into(),
                },
            );
            return Ok(());
        };

        let saved_session = self.store.gemini_web_session(req.thread_id).await?;
        let resume_url = saved_session
            .as_ref()
            .map(|s| s.conversation_url.clone())
            .or_else(|| {
                req.resume_session_id
                    .as_deref()
                    .and_then(canonical_conversation_url)
            });

        let target_url = resume_url
            .clone()
            .unwrap_or_else(|| GEMINI_APP_HOME.to_owned());

        let cancelled = Arc::new(AtomicBool::new(false));
        self.active
            .insert(req.run_id, Arc::clone(&cancelled), resume_url.clone())
            .await;
        let _guard = ActiveTurnGuard {
            registry: Arc::clone(&self.active),
            run_id: req.run_id,
        };

        let probe = match browser::open_and_probe(
            &bin,
            &target_url,
            saved_session.as_ref().and_then(|s| s.task_space_id),
            saved_session.as_ref().and_then(|s| s.page_label.as_deref()),
            &self.active.busy_pages(req.run_id).await,
        )
        .await
        {
            Ok(probe) => probe,
            Err(reason) => {
                Self::emit_blocked(&tx, reason);
                return Ok(());
            }
        };

        self.active
            .update_target(
                req.run_id,
                probe.task_space_id,
                probe.page_label.clone(),
                canonical_conversation_url(&probe.url),
            )
            .await;

        if let Some(reason) = check_probe_ready(TurnStage::Opening, &probe) {
            Self::emit_blocked(&tx, reason);
            return Ok(());
        }

        let Some(task_space_id) = probe.task_space_id else {
            Self::emit_blocked(
                &tx,
                BlockedReason::DomChanged {
                    stage: TurnStage::Opening,
                    detail: "missing task_space_id from ego-browser".into(),
                },
            );
            return Ok(());
        };
        let page_label = probe.page_label.clone().unwrap_or_else(|| "p1".into());

        let mut current_url =
            canonical_conversation_url(&probe.url).unwrap_or_else(|| probe.url.clone());
        let mut session_emitted = false;
        if parse_conversation_id(&current_url).is_some() {
            let _ = tx.send(StreamEvent::SessionStarted {
                provider_session_id: current_url.clone(),
            });
            session_emitted = true;
        }

        let (initial_prompt, _tools_requested) = maybe_prepare_prompt(raw_prompt, req.is_swarm);
        let mut tool_gate = TurnToolGate::new(
            current_url.clone(),
            probe.model_turns,
            saved_session
                .as_ref()
                .map(|s| s.executed_tool_ids.clone())
                .unwrap_or_default(),
        );

        let mut next_prompt = initial_prompt;
        let mut baseline_user_turns = probe.user_turns;
        let mut baseline_model_turns = probe.model_turns;
        let mut last_answer = String::new();

        for round in 0..=MAX_TOOL_ROUNDS {
            if cancelled.load(Ordering::Acquire) {
                return Ok(());
            }

            let mut rejected_follow_ups = 0;
            let submit_result = loop {
                let result = submit_or_reconcile(
                    &bin,
                    task_space_id,
                    &page_label,
                    &current_url,
                    model,
                    (round == 0).then_some(effort).flatten(),
                    &next_prompt,
                    if round == 0 { &images.paths } else { &[] },
                    if round == 0 { &images.mime_types } else { &[] },
                    if round == 0 { &images.sizes } else { &[] },
                    baseline_user_turns,
                    baseline_model_turns,
                )
                .await;
                match result {
                    Err(reason)
                        if reason.follow_up_rejected()
                            && rejected_follow_ups < FOLLOW_UP_RETRIES
                            && !cancelled.load(Ordering::Acquire) =>
                    {
                        rejected_follow_ups += 1;
                        tracing::info!(run_id = %req.run_id, attempt = rejected_follow_ups, "Gemini Web rejected a follow-up in a new conversation; retrying");
                        sleep(FOLLOW_UP_RETRY_DELAY).await;
                    }
                    result => break result,
                }
            };
            if cancelled.load(Ordering::Acquire) {
                return Ok(());
            }

            match submit_result {
                Ok(after_submit_url) => {
                    if let Some(canon) = canonical_conversation_url(&after_submit_url) {
                        current_url = canon;
                    } else if !after_submit_url.is_empty() {
                        current_url = after_submit_url;
                    }
                }
                Err(reason) => {
                    Self::emit_blocked(&tx, reason);
                    return Ok(());
                }
            }

            if !session_emitted && parse_conversation_id(&current_url).is_some() {
                let _ = tx.send(StreamEvent::SessionStarted {
                    provider_session_id: current_url.clone(),
                });
                session_emitted = true;
                self.active
                    .update_target(
                        req.run_id,
                        Some(task_space_id),
                        Some(page_label.clone()),
                        Some(current_url.clone()),
                    )
                    .await;
            }

            let poll_out = match poll_until_stable(
                &bin,
                task_space_id,
                &page_label,
                &current_url,
                baseline_model_turns,
                poll_interval(&self.config),
                &cancelled,
                &tx,
            )
            .await
            {
                Ok(out) => out,
                Err(reason) => {
                    Self::emit_blocked(&tx, reason);
                    return Ok(());
                }
            };

            if cancelled.load(Ordering::Acquire) {
                return Ok(());
            }

            if parse_conversation_id(&current_url).is_none()
                && let Some(canon) = canonical_conversation_url(&poll_out.url)
            {
                current_url = canon;
            }
            if !session_emitted && parse_conversation_id(&current_url).is_some() {
                let _ = tx.send(StreamEvent::SessionStarted {
                    provider_session_id: current_url.clone(),
                });
                session_emitted = true;
            }

            let answer = poll_out.latest_model_text.clone();
            last_answer = answer.clone();
            baseline_user_turns = poll_out.user_turns;
            baseline_model_turns = poll_out.model_turns;

            self.active
                .update_target(
                    req.run_id,
                    Some(task_space_id),
                    Some(page_label.clone()),
                    canonical_conversation_url(&current_url),
                )
                .await;

            tool_gate.update_conversation(current_url.clone(), baseline_model_turns);
            persist_session(
                &self.store,
                req.thread_id,
                &current_url,
                model,
                task_space_id,
                &page_label,
                baseline_model_turns,
                tool_gate.executed_ids_vec(),
            )
            .await?;

            let mut calls = parse_tool_calls(&answer);
            if calls.is_empty() {
                calls = parse_tool_call_blocks(&poll_out.latest_code_blocks);
            }
            if calls.is_empty() || round == MAX_TOOL_ROUNDS {
                break;
            }

            let mut results = Vec::new();
            for call in calls {
                let fp = TurnToolGate::call_fingerprint(&call.tool, &call.args);
                if let Err(rejection) =
                    tool_gate.check_execution(&current_url, baseline_model_turns, &fp)
                {
                    let _ = tx.send(StreamEvent::Item {
                        kind: TurnItemKind::ToolResult,
                        summary: Some(format!("{} skipped", call.tool)),
                        payload: json!({
                            "tool": call.tool,
                            "fingerprint": fp,
                            "skipped": true,
                            "reason": rejection.message(),
                        }),
                    });
                    continue;
                }

                let _ = tx.send(StreamEvent::Item {
                    kind: TurnItemKind::ToolCall,
                    summary: Some(format!("gemini-web tool: {}", call.tool)),
                    payload: json!({
                        "tool": call.tool,
                        "args": call.args,
                        "fingerprint": fp,
                    }),
                });
                let result = execute_readonly_tool(&req.workspace_dir, &call);
                tool_gate.mark_executed(fp);
                let _ = tx.send(StreamEvent::Item {
                    kind: TurnItemKind::ToolResult,
                    summary: Some(format!(
                        "{} ({})",
                        result.tool,
                        if result.ok { "ok" } else { "error" }
                    )),
                    payload: json!({
                        "tool": result.tool,
                        "fingerprint": result.fingerprint,
                        "ok": result.ok,
                        "output": result.output,
                    }),
                });
                results.push(result);
            }

            persist_session(
                &self.store,
                req.thread_id,
                &current_url,
                model,
                task_space_id,
                &page_label,
                baseline_model_turns,
                tool_gate.executed_ids_vec(),
            )
            .await?;

            if results.is_empty() {
                break;
            }

            // Before posting tool results back, verify the browser is still on the same conversation.
            match browser::poll_response(&bin, task_space_id, &page_label, Some(&current_url)).await
            {
                Ok(check) => {
                    let actual_url = canonical_conversation_url(&check.url).unwrap_or(check.url);
                    if let Err(rejection) = tool_gate.check_delivery(&actual_url) {
                        Self::emit_blocked(
                            &tx,
                            BlockedReason::DomChanged {
                                stage: TurnStage::RunningTool,
                                detail: rejection.message(),
                            },
                        );
                        return Ok(());
                    }
                }
                Err(reason) => {
                    Self::emit_blocked(&tx, reason);
                    return Ok(());
                }
            }

            next_prompt = format_tool_results_message(&results);
        }

        let _ = tx.send(StreamEvent::Completed {
            final_text: Some(last_answer),
        });
        Ok(())
    }

    async fn interrupt(&self, run_id: Uuid) -> CoreResult<()> {
        let Some(turn) = self.active.get(run_id).await else {
            return Ok(());
        };
        turn.cancelled.store(true, Ordering::Release);
        if let (Some(bin), Some(space_id), Some(page_label)) = (
            self.config.resolved_ego_browser_bin(),
            turn.task_space_id,
            turn.page_label,
        ) {
            match browser::stop_generation(
                &bin,
                space_id,
                &page_label,
                turn.conversation_url.as_deref(),
            )
            .await
            {
                Ok(resp) => {
                    tracing::debug!(
                        %run_id,
                        stopped = resp.stopped,
                        reason = ?resp.reason,
                        url = %resp.url,
                        "Gemini Web stop_generation result"
                    );
                }
                Err(error) => {
                    tracing::debug!(%run_id, error = %error.user_message(), "Gemini Web stop_generation failed");
                }
            }
        }
        Ok(())
    }
}

fn checked_image_paths(
    attachments: &[Attachment],
    attachments_dir: &Path,
) -> CoreResult<TurnImages> {
    if attachments
        .iter()
        .any(|attachment| !attachment.mime_type.starts_with("image/"))
    {
        return Err(CoreError::InvalidArgument(
            "Gemini Web は画像添付のみ対応しています".into(),
        ));
    }
    if attachments.is_empty() {
        return Ok(TurnImages {
            _directory: None,
            paths: Vec::new(),
            mime_types: Vec::new(),
            sizes: Vec::new(),
        });
    }

    let root = std::fs::canonicalize(attachments_dir)
        .map_err(|_| CoreError::InvalidArgument("Gemini Web の画像添付を読み込めません".into()))?;
    let directory = std::env::temp_dir().join(format!("t3-gemini-web-images-{}", Uuid::new_v4()));
    std::fs::create_dir(&directory)
        .map_err(|_| CoreError::InvalidArgument("Gemini Web の画像添付を準備できません".into()))?;
    let directory = TemporaryImageDirectory(directory);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory.0, std::fs::Permissions::from_mode(0o700)).map_err(
            |_| CoreError::InvalidArgument("Gemini Web の画像添付を準備できません".into()),
        )?;
    }
    let mut paths = Vec::with_capacity(attachments.len());
    let mut mime_types = Vec::with_capacity(attachments.len());
    let mut sizes = Vec::with_capacity(attachments.len());
    for (index, attachment) in attachments.iter().enumerate() {
        let unreadable = || {
            CoreError::InvalidArgument(format!(
                "画像「{}」を読み込めません。ファイルを再添付してください",
                attachment.filename
            ))
        };
        let path = attachment
            .storage_path
            .canonicalize()
            .map_err(|_| unreadable())?;
        if !path.starts_with(&root) {
            return Err(unreadable());
        }
        let metadata = std::fs::metadata(&path).map_err(|_| unreadable())?;
        if !metadata.is_file() || metadata.len() != attachment.size_bytes {
            return Err(unreadable());
        }
        let bytes = std::fs::read(&path).map_err(|_| unreadable())?;
        if bytes.len() as u64 != attachment.size_bytes
            || blake3::hash(&bytes).to_hex().as_str() != attachment.blake3_hash
        {
            return Err(unreadable());
        }
        let Some(extension) = image_extension(&attachment.mime_type) else {
            return Err(unreadable());
        };
        let staged_path = directory
            .0
            .join(format!("image-{}.{}", index + 1, extension));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut staged_file = options.open(&staged_path).map_err(|_| unreadable())?;
        staged_file.write_all(&bytes).map_err(|_| unreadable())?;
        paths.push(staged_path);
        mime_types.push(attachment.mime_type.clone());
        sizes.push(attachment.size_bytes);
    }
    Ok(TurnImages {
        _directory: Some(directory),
        paths,
        mime_types,
        sizes,
    })
}

fn image_extension(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "image/avif" => Some("avif"),
        "image/bmp" => Some("bmp"),
        "image/gif" => Some("gif"),
        "image/heic" => Some("heic"),
        "image/heif" => Some("heif"),
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/svg+xml" => Some("svg"),
        "image/tiff" => Some("tiff"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn submit_or_reconcile(
    bin: &Path,
    task_space_id: i64,
    page_label: &str,
    expected_url: &str,
    model: GeminiWebModel,
    effort: Option<GeminiWebEffort>,
    prompt: &str,
    image_paths: &[PathBuf],
    image_mime_types: &[String],
    image_sizes: &[u64],
    baseline_user_turns: usize,
    baseline_model_turns: usize,
) -> Result<String, BlockedReason> {
    match browser::select_model_and_submit(
        bin,
        task_space_id,
        page_label,
        expected_url,
        model,
        effort,
        prompt,
        image_paths,
        image_mime_types,
        image_sizes,
    )
    .await
    {
        Ok(resp) => Ok(resp.url),
        Err(
            reason @ (BlockedReason::BrowserPrompt { .. }
            | BlockedReason::LoginRequired { .. }
            | BlockedReason::UsageLimit { .. }
            | BlockedReason::BrowserUnavailable { .. }),
        ) => Err(reason),
        Err(submit_err) => {
            // Uncertain submission failure (e.g., timeout after click): reconcile against DOM.
            let probe = browser::reconcile_submission(bin, task_space_id, page_label, expected_url)
                .await
                .map_err(|_| submit_err.clone())?;
            let prefix: String = prompt.chars().take(48).collect();
            match evaluate_reconciliation(
                &probe,
                &prefix,
                baseline_user_turns,
                baseline_model_turns,
            ) {
                ReconcileVerdict::AlreadySubmitted {
                    conversation_url, ..
                } => Ok(conversation_url),
                ReconcileVerdict::Blocked(reason) => Err(reason),
                ReconcileVerdict::NotSubmitted => Err(submit_err),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn poll_until_stable(
    bin: &Path,
    task_space_id: i64,
    page_label: &str,
    expected_url: &str,
    baseline_model_turns: usize,
    interval: Duration,
    cancelled: &AtomicBool,
    tx: &UnboundedSender<StreamEvent>,
) -> Result<PageProbe, BlockedReason> {
    let deadline = Instant::now() + TURN_TIMEOUT;
    let mut emitted_text = String::new();
    let mut stable_ticks: u8 = 0;

    loop {
        if cancelled.load(Ordering::Acquire) {
            return Ok(PageProbe::default());
        }
        if Instant::now() >= deadline {
            return Err(BlockedReason::DomChanged {
                stage: TurnStage::StreamingResponse,
                detail: "Gemini Web response timed out".into(),
            });
        }

        let probe =
            browser::poll_response(bin, task_space_id, page_label, Some(expected_url)).await?;
        if probe.login_detected || probe.url.contains("accounts.google.com") {
            return Err(BlockedReason::LoginRequired {
                detail: format!("url={}", probe.url),
            });
        }
        if let Some(limit) = probe
            .usage_limit_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Err(BlockedReason::UsageLimit {
                detail: limit.to_owned(),
            });
        }

        let has_new_turn =
            probe.model_turns > baseline_model_turns && !probe.latest_model_text.trim().is_empty();
        if has_new_turn
            && let Some(delta) = compute_text_delta(&emitted_text, &probe.latest_model_text)
        {
            emitted_text.clone_from(&probe.latest_model_text);
            stable_ticks = 0;
            let _ = tx.send(StreamEvent::AssistantDelta { text: delta });
        }

        if has_new_turn && !probe.responding {
            stable_ticks = stable_ticks.saturating_add(1);
            if stable_ticks >= 2 {
                return Ok(probe);
            }
        } else {
            stable_ticks = 0;
        }

        sleep(interval).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn persist_session(
    store: &SqliteStore,
    thread_id: Uuid,
    conversation_url: &str,
    model: GeminiWebModel,
    task_space_id: i64,
    page_label: &str,
    last_model_turns: usize,
    executed_tool_ids: Vec<String>,
) -> CoreResult<()> {
    let Some(conversation_id) = parse_conversation_id(conversation_url) else {
        return Ok(());
    };
    let canonical =
        canonical_conversation_url(conversation_url).unwrap_or_else(|| conversation_url.to_owned());
    store
        .upsert_gemini_web_session(GeminiWebSession {
            thread_id,
            conversation_url: canonical,
            conversation_id,
            model: model.as_str().to_owned(),
            task_space_id: Some(task_space_id),
            page_label: Some(page_label.to_owned()),
            last_model_turns,
            executed_tool_ids,
        })
        .await
}
