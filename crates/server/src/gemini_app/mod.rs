//! Direct, accessibility-only access to Gemini for Mac chats and tasks.
mod brief;
mod exchange;
mod native;
mod pool;
mod response;
pub use pool::prepare_pool;
#[cfg(all(test, unix))]
mod resume_tests;
mod screen;
mod task;

pub(crate) use brief::Instructions;

use crate::{ServerState, shell};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
    time::Duration,
};
use t3_core::{
    CoreError, CoreResult, ModelSelection, ProviderDriver, ProviderHealth, ProviderId,
    ServerConfig, Store, StreamEvent, TurnRequest,
};
use t3_store::SqliteStore;
use tokio::{
    process::Command,
    sync::Mutex,
    time::{Instant, timeout},
};
use uuid::Uuid;

const APP: &str = "com.google.GeminiMacOS";
/// Shortens the waits for the app to redraw. Tests drive a fake app that redraws at once.
pub static WAIT_DIVISOR: AtomicU32 = AtomicU32::new(if cfg!(test) { 25 } else { 1 });

struct DesktopState {
    session: Mutex<()>,
    /// The last prompt this process typed, so a draft it left behind can be cleared.
    last_typed: std::sync::Mutex<Option<String>>,
}

impl DesktopState {
    const fn new() -> Self {
        Self {
            session: Mutex::const_new(()),
            last_typed: std::sync::Mutex::new(None),
        }
    }
}

#[cfg(not(test))]
fn desktop_state() -> &'static DesktopState {
    static DESKTOP: DesktopState = DesktopState::new();
    &DESKTOP
}

/// Each test runs on its own thread and drives its own fake app.
#[cfg(test)]
fn desktop_state() -> &'static DesktopState {
    thread_local!(static DESKTOP: &'static DesktopState = Box::leak(Box::new(DesktopState::new())));
    DESKTOP.with(|desktop| *desktop)
}

async fn sleep(wait: Duration) {
    tokio::time::sleep(wait / WAIT_DIVISOR.load(Ordering::Relaxed)).await;
}

pub(super) struct DesktopLock {
    _in_process: tokio::sync::MutexGuard<'static, ()>,
    _file: Option<std::fs::File>,
}

pub(super) async fn acquire_desktop_lock() -> CoreResult<DesktopLock> {
    let in_process = desktop_state().session.lock().await;
    let file = if cfg!(test) {
        None
    } else {
        let locked = tokio::task::spawn_blocking(|| -> std::io::Result<std::fs::File> {
            let lock_path = std::env::temp_dir().join("t3-gemini-app.lock");
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(lock_path)?;
            file.lock()?;
            Ok(file)
        })
        .await
        .map_err(|error| CoreError::Internal(error.to_string()))?
        .map_err(|error| failure(&format!("デスクトップ操作ロックを取得できません: {error}")))?;
        Some(locked)
    };
    Ok(DesktopLock {
        _in_process: in_process,
        _file: file,
    })
}

#[derive(Deserialize)]
pub(crate) struct Request {
    prompt: String,
}

pub struct GeminiCliRequest<'a> {
    pub cua_bin: &'a Path,
    pub prompt: &'a str,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub conversation: Option<&'a str>,
    pub task: bool,
    pub folder: Option<&'a Path>,
    pub mcp_github: bool,
    pub auto_approve: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct GeminiCliResponse {
    pub answer: String,
    pub conversation: String,
    pub model: String,
    pub effort: String,
}

pub(crate) fn is_task_prompt(prompt: &str) -> bool {
    let trimmed = prompt.trim_start();
    trimmed.starts_with("--task")
        || trimmed.starts_with("--folder ")
        || trimmed.starts_with("--mcp-github")
        || trimmed.starts_with("@GitHub MCP Server")
}

pub async fn ask_direct(req: GeminiCliRequest<'_>) -> CoreResult<GeminiCliResponse> {
    validate_prompt(req.prompt)?;
    let task = req.task
        || req.folder.is_some()
        || req.mcp_github
        || req.prompt.trim_start().starts_with("@GitHub MCP Server");
    ask_app(
        req.cua_bin,
        Options {
            exchange_dir: None,
            prompt: req.prompt,
            model: req.model,
            effort: req.effort,
            new: false,
            task,
            folder: req.folder.map(Path::to_path_buf),
            mcp_github: req.mcp_github || req.prompt.trim_start().starts_with("@GitHub MCP Server"),
            auto_approve: req.auto_approve,
        },
        Conversation::Direct(req.conversation),
    )
    .await
}

pub(crate) async fn ask(
    state: &ServerState,
    id: Uuid,
    req: Request,
) -> CoreResult<shell::ShellExecOutput> {
    let mut options = Options::parse(&req.prompt)?;
    let prompt = options.prompt.to_owned();
    let thread = state.store.get_thread(id).await?;
    if thread.archived {
        return Err(CoreError::InvalidArgument("thread is archived".into()));
    }
    if options.task && options.folder.is_none() {
        let project = state.store.get_project(thread.project_id).await?;
        let dir = thread
            .worktree_path
            .clone()
            .unwrap_or(project.workspace_root);
        if dir.is_dir() {
            options.folder = Some(dir);
        }
    }
    let started_at = Utc::now();
    let started = Instant::now();
    let (answer, selection) = ask_thread(&state.config, &state.store, id, options).await?;
    let model = &selection.model;
    let effort = selection.effort.as_deref().unwrap_or("app");
    let mut result = shell::ShellExecOutput {
        command: format!("/gemini --model {model} --effort {effort} {prompt}"),
        cwd: String::new(),
        exit_code: Some(0),
        stdout: answer,
        stderr: String::new(),
        duration_ms: started.elapsed().as_millis() as u64,
        timed_out: false,
        cancelled: false,
        truncated: false,
        item_id: None,
    };
    shell::persist_thread_command_result(
        state,
        &thread,
        started_at,
        Utc::now(),
        &mut result,
        Some(&selection),
    )
    .await?;
    Ok(result)
}

pub(crate) struct Driver {
    config: ServerConfig,
    store: SqliteStore,
    always_task: bool,
    instructions: Option<Instructions>,
}

impl Driver {
    pub(crate) fn new(config: &ServerConfig, store: SqliteStore) -> Self {
        Self {
            config: config.clone(),
            store,
            always_task: false,
            instructions: None,
        }
    }

    /// Runs every turn in Gemini's Task mode, where it can read files and run commands.
    pub(crate) fn always_task(mut self, instructions: Option<Instructions>) -> Self {
        self.always_task = true;
        self.instructions = instructions;
        self
    }
}

/// Task mode without `--folder` never opens the folder dialog, which would take
/// the foreground. `always_task` therefore names the workspace in the prompt only.
fn turn_options<'a>(
    prompt: &'a str,
    selection: &'a ModelSelection,
    workspace_dir: &Path,
    always_task: bool,
) -> CoreResult<Options<'a>> {
    if !always_task && is_task_prompt(prompt) {
        let mut parsed = Options::parse(prompt)?;
        parsed.task = true;
        parsed.auto_approve = true;
        if parsed.folder.is_none() && workspace_dir.is_dir() {
            parsed.folder = Some(workspace_dir.to_path_buf());
        }
        parsed.model = parsed.model.or(Some(&selection.model));
        parsed.effort = parsed.effort.or(selection.effort.as_deref());
        return Ok(parsed);
    }
    Ok(Options {
        exchange_dir: None,
        prompt,
        model: Some(&selection.model),
        effort: selection.effort.as_deref(),
        new: false,
        task: always_task,
        folder: None,
        mcp_github: false,
        auto_approve: always_task,
    })
}

#[async_trait::async_trait]
impl ProviderDriver for Driver {
    fn provider_id(&self) -> ProviderId {
        ProviderId::GeminiApp
    }
    async fn health_check(&self) -> ProviderHealth {
        let bin = self.config.resolved_cua_bin();
        ProviderHealth {
            provider: self.provider_id(),
            available: bin.as_ref().is_some_and(|p| p.is_file()),
            binary_path: bin,
            version: None,
            models: t3_providers::ProviderRegistry::default_models(self.provider_id()),
            error: None,
        }
    }
    async fn run_turn(
        &self,
        req: TurnRequest,
        tx: tokio::sync::mpsc::UnboundedSender<StreamEvent>,
    ) -> CoreResult<()> {
        if !req.attachments.is_empty() {
            return Err(CoreError::InvalidArgument(
                "Gemini app accepts text only".into(),
            ));
        }
        let composed;
        let prompt = if self.always_task {
            composed = brief::compose(
                req.prompt.as_str(),
                &req.workspace_dir,
                self.instructions.as_ref(),
            );
            composed.as_str()
        } else {
            req.prompt.as_str()
        };
        if !self.always_task {
            validate_prompt(prompt)?;
        } else if prompt.len() > 1024 * 1024
            || prompt.contains('\0')
            || brief::user_request(req.prompt.as_str()).is_empty()
        {
            return Err(CoreError::InvalidArgument(
                "Gemini Task の依頼が空か不正、または1 MiBを超えています".into(),
            ));
        }
        let mut options = turn_options(
            prompt,
            &req.model_selection,
            &req.workspace_dir,
            self.always_task,
        )?;
        if self.always_task {
            options.exchange_dir = Some(brief::project_folder(
                brief::user_request(req.prompt.as_str()),
                &req.workspace_dir,
            ));
        }
        let (answer, _) = ask_thread(&self.config, &self.store, req.thread_id, options).await?;
        let _ = tx.send(StreamEvent::Completed {
            final_text: Some(answer),
        });
        Ok(())
    }
    // The coordinator drops run_turn (including its session lock and CUA child)
    // on interruption. Never press Stop on a different conversation.
    async fn interrupt(&self, _: Uuid) -> CoreResult<()> {
        Ok(())
    }
}

async fn ask_thread(
    cfg: &ServerConfig,
    store: &SqliteStore,
    id: Uuid,
    options: Options<'_>,
) -> CoreResult<(String, ModelSelection)> {
    if !cfg.computer_use_enabled {
        return Err(failure("T3 の computer_use_enabled を有効にしてください"));
    }
    let bin = cfg
        .resolved_cua_bin()
        .ok_or_else(|| failure("SwiftCUA をインストールしてください"))?;
    let reply = ask_app(&bin, options, Conversation::Thread { store, id }).await?;
    Ok((
        reply.answer,
        ModelSelection {
            provider: ProviderId::GeminiApp,
            model: reply.model,
            effort: Some(reply.effort),
            agent: None,
        },
    ))
}

enum Conversation<'a> {
    Direct(Option<&'a str>),
    Thread { store: &'a SqliteStore, id: Uuid },
}

async fn ask_app(
    bin: &Path,
    options: Options<'_>,
    conversation: Conversation<'_>,
) -> CoreResult<GeminiCliResponse> {
    if options.task {
        let result = task::ask_app_task(bin, options, conversation).await?;
        response::validate(&result.answer)?;
        return Ok(result);
    }
    let _guard = acquire_desktop_lock().await?;
    let prompt = options.prompt;
    let saved = match conversation {
        Conversation::Direct(_) => None,
        Conversation::Thread { store, id } => store.gemini_app_session(id).await?,
    };
    let model = options
        .model
        .or_else(|| saved.as_ref().map(|entry| entry.1.as_str()))
        .unwrap_or("hydrogen");
    let effort = options.effort.unwrap_or_else(|| {
        if model == "auto" {
            "app"
        } else {
            saved
                .as_ref()
                .map(|entry| entry.2.as_str())
                .unwrap_or("low")
        }
    });
    let resume = match conversation {
        Conversation::Direct(resume) => {
            validate_selection(&ModelSelection {
                provider: ProviderId::GeminiApp,
                model: model.to_owned(),
                effort: Some(effort.to_owned()),
                agent: None,
            })?;
            resume
        }
        Conversation::Thread { .. } => saved
            .as_ref()
            .filter(|_| !options.new)
            .map(|entry| entry.0.as_str()),
    };
    let mut desktop = Desktop::new(bin);
    let (conversation_id, prior_matches) =
        send(&mut desktop, prompt, resume, model, effort).await?;
    if let Conversation::Thread { store, id } = conversation {
        store
            .bind_gemini_app_session(id, conversation_id.clone(), model.into(), effort.into())
            .await?;
    }
    if resume.is_none() {
        desktop.sidebar(false).await?;
    }
    let answer = timeout(
        Duration::from_secs(15 * 60),
        wait_for_answer(&desktop, prompt, prior_matches),
    )
    .await
    .map_err(|_| failure("回答が15分以内に完了しませんでした"))??;
    // The accessibility text drops long code blocks (a diff came back as its
    // prose only), so prefer the app's own Markdown copy of the finished reply.
    let answer = copy_answer(&desktop).await.unwrap_or(answer);
    Ok(GeminiCliResponse {
        answer,
        conversation: conversation_id,
        model: model.into(),
        effort: effort.into(),
    })
}

/// Presses the newest 回答をコピー button and reads the Markdown from the clipboard,
/// restoring the user's previous plain-text clipboard afterwards.
async fn copy_answer(desktop: &Desktop<'_>) -> Option<String> {
    let snapshot = desktop.snapshot_query(None).await.ok()?;
    let controls = nodes(&snapshot);
    let copy = controls
        .iter()
        .rev()
        .copied()
        .find(|n| n["role"] == "AXButton" && n["identifier"] == "copy-button")?;
    let saved = clipboard().await;
    let _ = set_clipboard("").await;
    desktop.press_node(copy).await.ok()?;
    let mut copied = None;
    for _ in 0..10 {
        sleep(Duration::from_millis(200)).await;
        if let Some(text) = clipboard().await.filter(|t| !t.trim().is_empty()) {
            copied = Some(text);
            break;
        }
    }
    let _ = set_clipboard(saved.as_deref().unwrap_or("")).await;
    copied
}

async fn clipboard() -> Option<String> {
    let out = Command::new("pbpaste")
        .env("LANG", "en_US.UTF-8")
        .output()
        .await
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn set_clipboard(text: &str) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    // launchd starts t3d without LANG; pbcopy/pbpaste then mangle non-ASCII text.
    let mut child = Command::new("pbcopy")
        .env("LANG", "en_US.UTF-8")
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).await?;
    }
    child.wait().await.map(drop)
}

fn failure(message: &str) -> CoreError {
    CoreError::Provider(format!("Gemini Mac: {message}"))
}

struct Desktop<'a> {
    bin: &'a Path,
    window: Option<u64>,
    /// Time spent waiting for a sleeping or locked display.
    hidden_ms: AtomicU64,
}

impl<'a> Desktop<'a> {
    fn new(bin: &'a Path) -> Self {
        Self {
            bin,
            window: None,
            hidden_ms: AtomicU64::new(0),
        }
    }
}

impl Desktop<'_> {
    async fn call(&self, method: &str, mut params: Value) -> CoreResult<Value> {
        params["app"] = json!(APP);
        if let Some(window) = self.window {
            params["windowId"] = json!(window);
        }
        let args = params.to_string();
        let mut delays = [2, 5, 10].into_iter();
        let output = loop {
            let output = timeout(
                Duration::from_secs(8),
                Command::new(self.bin)
                    .kill_on_drop(true)
                    .args(["call", method, &args])
                    .output(),
            )
            .await
            .map_err(|_| failure("SwiftCUA が応答しません"))?
            .map_err(|_| failure("SwiftCUA を実行できません"))?;
            if output.status.success() {
                break output;
            }
            let error = String::from_utf8_lossy(&output.stderr);
            let code = error
                .trim_start()
                .strip_prefix('[')
                .and_then(|s| s.split_once(']'))
                .and_then(|(n, _)| n.parse::<i32>().ok());
            if code == Some(1006) && method == "getAppState" {
                let hidden = screen::wait_until_readable().await;
                if !hidden.is_zero() {
                    self.hidden_ms
                        .fetch_add(hidden.as_millis() as u64, Ordering::Relaxed);
                    continue;
                }
            }
            // 1007: the app is busy (AX -25204). 1006: SwiftUI briefly retracts the
            // window from the accessibility tree while it changes views.
            // A click that reports 1007 often took effect anyway; retrying a toggle
            // flips it back, so only snapshots are retried here.
            if matches!(code, Some(1006 | 1007))
                && method == "getAppState"
                && let Some(delay) = delays.next()
            {
                sleep(Duration::from_secs(delay)).await;
                continue;
            }
            let hint = code
                .map(|code| format!(" (エラー {code})"))
                .unwrap_or_default();
            return Err(failure(&format!(
                "SwiftCUA の {method} が失敗しました{hint}"
            )));
        };
        serde_json::from_slice(&output.stdout)
            .map_err(|_| failure("SwiftCUA の応答を読み取れません"))
    }

    async fn snapshot(&self) -> CoreResult<Value> {
        self.snapshot_query(Some("AXButton")).await
    }

    async fn snapshot_query(&self, query: Option<&str>) -> CoreResult<Value> {
        // The real SwiftCUA `query` filter does not match role names such as
        // "AXTextArea" (it returned 0 nodes while the composer was on screen), so
        // only use it for a known conversation identifier.
        let mut params = json!({"includeScreenshot":false, "disableDiff":true, "limit":6000});
        if let Some(id) = query.filter(|id| id.starts_with("sidebar.conversation.")) {
            params["query"] = json!(id);
        }
        let state = self.call("getAppState", params).await?;
        let window = state
            .pointer("/state/info/window/id")
            .and_then(Value::as_u64)
            .ok_or_else(|| failure("Gemini アプリのメインウインドウを開いてください"))?;
        if self.window.is_some_and(|previous| previous != window) {
            return Err(failure("操作対象のウインドウが変わりました"));
        }
        Ok(state)
    }

    async fn chat_window(&mut self) -> CoreResult<Value> {
        let initial = self.snapshot().await?;
        let primary = initial
            .pointer("/state/info/window/id")
            .and_then(Value::as_u64);
        let primary_was_ready = snapshot_complete(&initial) && chat_controls(&nodes(&initial));
        let mut saw_truncated = !snapshot_complete(&initial);
        let candidates = initial.pointer("/state/windows").and_then(Value::as_array);
        let others = candidates
            .into_iter()
            .flatten()
            .filter(|window| {
                window["layer"] == 0
                    && window["bounds"]["width"]
                        .as_f64()
                        .is_some_and(|width| width >= 300.0)
                    && window["bounds"]["height"]
                        .as_f64()
                        .is_some_and(|height| height >= 250.0)
            })
            .filter_map(|window| window["id"].as_u64())
            .filter(|id| Some(*id) != primary);
        for id in primary.into_iter().chain(others) {
            self.window = Some(id);
            let scoped = self.snapshot().await;
            let retry_truncated_primary = Some(id) == primary
                && primary_was_ready
                && scoped.as_ref().is_ok_and(|state| !snapshot_complete(state));
            let scoped = if retry_truncated_primary {
                saw_truncated = true;
                self.snapshot().await?
            } else {
                scoped?
            };
            let state = scoped;
            let controls = nodes(&state);
            let complete = snapshot_complete(&state);
            saw_truncated |= !complete;
            if chat_controls(&controls) && (complete || composer(&state).is_some()) {
                return Ok(state);
            }
            if !complete
                && !retry_truncated_primary
                && button(&controls, "sidebar_toggle").is_some()
                && button(&controls, "sidebar_header_search").is_some()
            {
                // An expanded history can exhaust SwiftCUA's snapshot deadline.
                self.sidebar(false).await?;
                return self.wait_for(chat_controls).await;
            }
        }
        if saw_truncated {
            Err(failure(
                "Gemini の画面を完全に取得できません。欠けた目印: 入力欄、モデル選択、送信状態",
            ))
        } else {
            Err(failure("Gemini のチャット画面を開いてください"))
        }
    }

    /// Picks the window for reading the history only. An open sidebar often hides the
    /// chat from SwiftCUA; closing it on every read would race its own animation.
    async fn history_window(&mut self) -> CoreResult<()> {
        let state = self.snapshot().await?;
        if button(&nodes(&state), "sidebar_header_search").is_some() {
            self.window = state
                .pointer("/state/info/window/id")
                .and_then(Value::as_u64);
            return Ok(());
        }
        self.chat_window().await.map(drop)
    }

    async fn wait_for(&self, ready: impl Fn(&[&Value]) -> bool) -> CoreResult<Value> {
        self.wait_for_query("AXButton", ready).await
    }

    async fn wait_for_query(
        &self,
        query: &str,
        ready: impl Fn(&[&Value]) -> bool,
    ) -> CoreResult<Value> {
        let mut last = String::new();
        for _ in 0..UI_WAIT_ATTEMPTS {
            let state = self.snapshot_query(Some(query)).await?;
            let controls = nodes(&state);
            if ready(&controls) {
                return Ok(state);
            }
            last = describe(&state, &controls);
            sleep(Duration::from_millis(250)).await;
        }
        Err(failure(&format!(
            "Gemini の入力欄または操作ボタンを確認できません（待機: {query}、最後の画面: {last}）"
        )))
    }

    /// Opens an empty chat. The app ignores presses while the sidebar moves, so a
    /// press without effect is repeated.
    async fn open_new_chat(&self) -> CoreResult<()> {
        let mut last = String::new();
        for _ in 0..PRESS_ATTEMPTS {
            let current = self.sidebar(false).await?;
            let controls = nodes(&current);
            if is_new_chat_ready(&current, &controls) {
                return Ok(());
            }
            if let Some(new) = new_chat_button(&controls) {
                self.press_node(new).await?;
            } else if let Ok(sidebar) = self.sidebar(true).await {
                let new = new_chat_button(&nodes(&sidebar))
                    .cloned()
                    .ok_or_else(|| failure("新規チャットのボタンが見つかりません"))?;
                self.press_node(&new).await?;
                self.sidebar(false).await?;
            } else if !snapshot_complete(&current) {
                self.press_key("Command+n").await?;
            } else {
                return Err(failure("新規チャットのボタンが見つかりません"));
            }
            for _ in 0..UI_WAIT_ATTEMPTS / PRESS_ATTEMPTS {
                let state = self.snapshot().await?;
                let controls = nodes(&state);
                if is_new_chat_ready(&state, &controls) {
                    return Ok(());
                }
                last = describe(&state, &controls);
                sleep(Duration::from_millis(250)).await;
            }
        }
        Err(failure(&format!(
            "Gemini の新規チャット画面を確認できません（最後の画面: {last}）"
        )))
    }

    async fn press_key(&self, key: &str) -> CoreResult<()> {
        self.action("pressKey", json!({"key": key})).await
    }

    async fn sidebar(&self, open: bool) -> CoreResult<Value> {
        // While the sidebar moves, a truncated snapshot can miss both the sidebar and
        // the chat. Only a visible composer proves that the sidebar is closed.
        let settled = |state: &Value| {
            let shown = button(&nodes(state), "sidebar_header_search").is_some();
            shown == open && (open || snapshot_complete(state) || composer(state).is_some())
        };
        let state = self.snapshot().await?;
        if settled(&state) {
            return Ok(state);
        }
        let controls = nodes(&state);
        let shown = button(&controls, "sidebar_header_search").is_some();
        let toggle = button(&controls, "sidebar_toggle").filter(|_| shown != open);
        if shown == open || toggle.is_some() {
            if let Some(toggle) = toggle {
                self.press_node(toggle).await?;
            }
            let mut last = String::new();
            let mut ignored = 0;
            for _ in 0..UI_WAIT_ATTEMPTS {
                let state = self.snapshot().await?;
                if settled(&state) {
                    return Ok(state);
                }
                let controls = nodes(&state);
                last = describe(&state, &controls);
                // The app drops a press that arrives while the sidebar still moves.
                // Press again only after several reads agree that nothing changed.
                let shown = button(&controls, "sidebar_header_search").is_some();
                let toggle = button(&controls, "sidebar_toggle")
                    .filter(|_| shown != open && (shown || snapshot_complete(&state)));
                ignored = if toggle.is_some() { ignored + 1 } else { 0 };
                if let Some(toggle) = toggle
                    && ignored == READS_BEFORE_REPRESS
                {
                    self.press_node(toggle).await?;
                    ignored = 0;
                }
                sleep(Duration::from_millis(250)).await;
            }
            return Err(failure(&format!(
                "サイドバーの開閉を確認できません（最後の画面: {last}）"
            )));
        }
        if !snapshot_complete(&state) {
            for key in ["Control+Command+s", "Command+Option+s"] {
                if self.press_key(key).await.is_ok()
                    && let Ok(next) = self
                        .wait_for(|controls| {
                            button(controls, "sidebar_header_search").is_some() == open
                        })
                        .await
                {
                    return Ok(next);
                }
            }
        }
        Err(failure("サイドバーを操作できません"))
    }

    async fn choose_model(&self, model: &str, effort: &str) -> CoreResult<()> {
        let current = self.sidebar(false).await?;
        let controls = nodes(&current);
        let selector = button(&controls, "tab_stop_model_selector")
            .ok_or_else(|| failure("モデル選択が見つかりません"))?;
        // A SwiftUI popover can open even when AXPress returns an error. Verify its state.
        if model_option(&controls, model).is_none() {
            let _ = self.press_node(selector).await;
        }
        let menu = self
            .wait_for(|controls| controls.iter().any(|node| node["role"] == "AXPopover"))
            .await?;
        let menu_controls = nodes(&menu);
        let Some(choice) = model_option(&menu_controls, model) else {
            // Left open, the menu would be closed by the press of the next attempt.
            let _ = self.press_key("Escape").await;
            return Err(failure(&format!(
                "指定モデル {model} はこの Gemini アカウントで選べません（表示中: {}）",
                popover_labels(&menu_controls).join(" / ")
            )));
        };
        if !has_state(choice, "selected") {
            self.press_node(choice).await?;
            let selected = self
                .wait_for(|controls| {
                    button(controls, "tab_stop_model_selector")
                        .is_some_and(|node| model_label(node, model))
                })
                .await?;
            let selected_controls = nodes(&selected);
            let selector = button(&selected_controls, "tab_stop_model_selector")
                .ok_or_else(|| failure("モデル選択を確認できません"))?;
            if effort == "app" {
                return Ok(());
            }
            let _ = self.press_node(selector).await;
        } else if effort == "app" {
            return self.press_node(choice).await;
        }
        let effort_menu = self
            .wait_for(|controls| effort_entry(controls).is_some())
            .await?;
        let effort_controls = nodes(&effort_menu);
        let entry = effort_entry(&effort_controls)
            .ok_or_else(|| failure("このモデルでは思考レベルを変更できません"))?;
        let _ = self.press_node(entry).await;
        let level_menu = self
            .wait_for(|controls| {
                effort_option(controls, "low").is_some()
                    || effort_option(controls, "high").is_some()
            })
            .await?;
        let level_controls = nodes(&level_menu);
        let level = effort_option(&level_controls, effort)
            .ok_or_else(|| failure("指定した思考レベルは選べません"))?;
        self.press_node(level).await?;
        self.wait_for(|controls| !controls.iter().any(|node| node["role"] == "AXPopover"))
            .await?;
        Ok(())
    }

    async fn action(&self, method: &str, params: Value) -> CoreResult<()> {
        if self.call(method, params).await?["accepted"] == true {
            Ok(())
        } else {
            Err(failure("アクセシビリティ操作が拒否されました"))
        }
    }

    async fn press(&self, index: u64) -> CoreResult<()> {
        self.action("click", json!({"elementIndex":index,"strategy":"ax"}))
            .await
    }

    /// Presses `node`, re-resolving it from a fresh snapshot when SwiftCUA reports
    /// a stale element index (`[1005]`, AX error -25202) because the UI changed.
    async fn press_node(&self, node: &Value) -> CoreResult<()> {
        let mut target = index(node)?;
        let id = node["identifier"].as_str();
        for _ in 0..3 {
            match self.press(target).await {
                // AX -25204: the press often lands while the app is busy animating.
                // Callers confirm the outcome by waiting for the next state.
                Err(error) if error.to_string().contains("(エラー 1007)") => return Ok(()),
                Err(error) if error.to_string().contains("(エラー 1008)") => {
                    let fresh = self.snapshot_query(id).await?;
                    let nodes = nodes(&fresh);
                    let Some(found) = same_element(&nodes, node) else {
                        return Err(error);
                    };
                    let fresh_target = index(found)?;
                    return match self
                        .action(
                            "click",
                            json!({"elementIndex": fresh_target, "strategy": "auto"}),
                        )
                        .await
                    {
                        Err(fallback) if fallback.to_string().contains("(エラー 1007)") => {
                            Ok(())
                        }
                        other => other,
                    };
                }
                Err(error) if error.to_string().contains("(エラー 1005)") => {
                    sleep(Duration::from_millis(500)).await;
                    let fresh = self.snapshot_query(id).await?;
                    let nodes = nodes(&fresh);
                    let Some(found) = same_element(&nodes, node) else {
                        return Err(error);
                    };
                    target = index(found)?;
                }
                result => return result,
            }
        }
        match self.press(target).await {
            Err(error) if error.to_string().contains("(エラー 1007)") => Ok(()),
            other => other,
        }
    }
}

fn walk<'a>(nodes: &'a [Value], out: &mut Vec<&'a Value>) {
    for node in nodes {
        out.push(node);
        if let Some(children) = node["children"].as_array() {
            walk(children, out);
        }
    }
}

fn nodes(state: &Value) -> Vec<&Value> {
    let mut out = Vec::new();
    if let Some(roots) = state
        .pointer("/state/accessibility/nodes")
        .and_then(Value::as_array)
    {
        walk(roots, &mut out);
    }
    out
}

fn composer(state: &Value) -> Option<&Value> {
    fn visit(nodes: &[Value]) -> Option<&Value> {
        nodes.iter().rev().find_map(|node| {
            // Answer rows can themselves contain code editors.
            if node["role"] == "AXRow" {
                return None;
            }
            if node["role"] == "AXTextArea" {
                return Some(node);
            }
            visit(node["children"].as_array()?)
        })
    }
    visit(state.pointer("/state/accessibility/nodes")?.as_array()?)
}

fn button<'a>(nodes: &[&'a Value], id: &str) -> Option<&'a Value> {
    nodes.iter().copied().find(|node| {
        node["role"] == "AXButton" && node["identifier"] == id && has_state(node, "enabled")
    })
}

fn new_chat_button<'a>(nodes: &[&'a Value]) -> Option<&'a Value> {
    if let Some(found) = button(nodes, "newChat_button") {
        return Some(found);
    }
    nodes.iter().copied().find(|node| {
        node["role"] == "AXButton"
            && has_state(node, "enabled")
            && [node["description"].as_str(), node["title"].as_str()]
                .into_iter()
                .flatten()
                .map(str::trim)
                .any(|label| {
                    matches!(label, "新しいチャット" | "チャットを新規作成")
                        || label.eq_ignore_ascii_case("new chat")
                        || label.eq_ignore_ascii_case("start new chat")
                })
    })
}

fn has_conversation_content(nodes: &[&Value]) -> bool {
    nodes
        .iter()
        .any(|node| matches!(node["role"].as_str(), Some("AXHeading" | "AXRow")))
}

fn is_new_chat_ready(state: &Value, nodes: &[&Value]) -> bool {
    button(nodes, "tempChat_button").is_some()
        || (snapshot_complete(state) && chat_controls(nodes) && !has_conversation_content(nodes))
}

fn snapshot_complete(state: &Value) -> bool {
    state.pointer("/state/accessibility/truncated") != Some(&Value::Bool(true))
}

fn chat_controls(nodes: &[&Value]) -> bool {
    button(nodes, "tab_stop_model_selector").is_some()
}

fn temporary_chat(field: &Value) -> bool {
    field["description"]
        .as_str()
        .is_some_and(is_temporary_label)
}

fn is_temporary_label(text: &str) -> bool {
    text.contains("一時チャット") || text.to_ascii_lowercase().contains("temporary chat")
}

fn empty_field(field: &Value) -> bool {
    field["value"]
        .as_str()
        .is_none_or(|value| value.trim().is_empty())
}

fn has_state(node: &Value, state: &str) -> bool {
    node["states"]
        .as_array()
        .is_some_and(|states| states.iter().any(|item| item == state))
}

fn index(node: &Value) -> CoreResult<u64> {
    node["index"]
        .as_u64()
        .ok_or_else(|| failure("操作対象を特定できません"))
}

fn matches_prompt(value: &Value, prompt: &str) -> bool {
    value
        .as_str()
        .is_some_and(|value| value.split_whitespace().eq(prompt.split_whitespace()))
}

fn answer(nodes: &[&Value], prompt: &str) -> Option<String> {
    let question = nodes.iter().rposition(|node| {
        node["role"] == "AXHeading" && matches_prompt(&node["description"], prompt)
    })?;
    for row in nodes[question + 1..]
        .iter()
        .filter(|node| node["role"] == "AXRow")
    {
        let Some(children) = row["children"].as_array() else {
            continue;
        };
        let mut parts = Vec::new();
        walk(children, &mut parts);
        let text = parts
            .iter()
            .filter(|node| {
                matches!(
                    node["role"].as_str(),
                    Some("AXTextArea" | "AXStaticText" | "AXHeading" | "AXLink")
                ) || (node["role"].as_str() == Some("AXButton")
                    && node["identifier"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("code-widget-")))
            })
            .filter_map(|node| {
                node["value"]
                    .as_str()
                    .or_else(|| node["description"].as_str())
            })
            .map(str::trim_end)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

/// Snapshots taken 250 ms apart while the app redraws. On a machine busy with a
/// build, the new-chat screen took longer than one second to appear.
const UI_WAIT_ATTEMPTS: usize = if cfg!(test) { 6 } else { 40 };
/// How often an ignored press is repeated before giving up.
const PRESS_ATTEMPTS: usize = 3;
/// Unchanged reads after which a sidebar press counts as ignored.
const READS_BEFORE_REPRESS: usize = 3;

struct Options<'a> {
    exchange_dir: Option<PathBuf>,
    prompt: &'a str,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    new: bool,
    task: bool,
    folder: Option<PathBuf>,
    mcp_github: bool,
    auto_approve: bool,
}

impl<'a> Options<'a> {
    fn parse(raw: &'a str) -> CoreResult<Self> {
        let mut options = Self {
            exchange_dir: None,
            prompt: raw.trim(),
            model: None,
            effort: None,
            new: false,
            task: false,
            folder: None,
            mcp_github: false,
            auto_approve: true,
        };
        while options.prompt.starts_with("--") {
            let body = options.prompt;
            let (flag, rest) = options
                .prompt
                .split_once(char::is_whitespace)
                .unwrap_or((options.prompt, ""));
            options.prompt = rest.trim_start();
            match flag {
                "--" if rest.starts_with("--") => break,
                "--new" if !options.new => options.new = true,
                "--task" if !options.task => options.task = true,
                "--mcp-github" if !options.mcp_github => {
                    options.mcp_github = true;
                    options.task = true;
                }
                "--no-auto-approve" => options.auto_approve = false,
                "--folder" if options.folder.is_none() => {
                    let (value, rest) = options
                        .prompt
                        .split_once(char::is_whitespace)
                        .unwrap_or((options.prompt, ""));
                    if value.is_empty() {
                        return Err(CoreError::InvalidArgument(
                            "--folder の指定が無効です".into(),
                        ));
                    }
                    options.prompt = rest.trim_start();
                    options.folder = Some(PathBuf::from(value));
                    options.task = true;
                }
                "--model" | "--effort" => {
                    let (value, rest) = options
                        .prompt
                        .split_once(char::is_whitespace)
                        .unwrap_or((options.prompt, ""));
                    options.prompt = rest.trim_start();
                    match flag {
                        "--model"
                            if options.model.is_none()
                                && matches!(
                                    value,
                                    "auto" | "hydrogen" | "neon" | "carbon" | "argon"
                                ) =>
                        {
                            options.model = Some(value)
                        }
                        "--effort"
                            if options.effort.is_none()
                                && matches!(value, "low" | "standard" | "high" | "app") =>
                        {
                            options.effort = Some(value)
                        }
                        _ => {
                            return Err(CoreError::InvalidArgument(format!(
                                "{flag} の指定が無効です"
                            )));
                        }
                    }
                }
                "--new" => return Err(CoreError::InvalidArgument("duplicate --new".into())),
                "--task" => return Err(CoreError::InvalidArgument("duplicate --task".into())),
                "--mcp-github" => {
                    return Err(CoreError::InvalidArgument("duplicate --mcp-github".into()));
                }
                "--folder" => return Err(CoreError::InvalidArgument("duplicate --folder".into())),
                _ => {
                    options.prompt = body;
                    break;
                }
            }
        }
        if options
            .prompt
            .trim_start()
            .starts_with("@GitHub MCP Server")
        {
            options.mcp_github = true;
            options.task = true;
        }
        validate_prompt(options.prompt)?;
        Ok(options)
    }
}

pub(crate) fn validate_prompt(prompt: &str) -> CoreResult<()> {
    if prompt.trim().is_empty() || prompt.len() > 16 * 1024 || prompt.contains('\0') {
        return Err(CoreError::InvalidArgument(
            "Gemini の質問は 1〜16384 バイトで入力してください".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_selection(selection: &ModelSelection) -> CoreResult<()> {
    if !matches!(
        selection.model.as_str(),
        "auto" | "hydrogen" | "neon" | "carbon" | "argon"
    ) || !matches!(
        selection.effort.as_deref(),
        None | Some("low" | "standard" | "high" | "app")
    ) {
        return Err(CoreError::InvalidArgument(
            "invalid Gemini app model or effort".into(),
        ));
    }
    Ok(())
}

fn by_label<'a>(nodes: &[&'a Value], test: impl Fn(&str) -> bool) -> Option<&'a Value> {
    nodes.iter().copied().find(|node| {
        node["role"] == "AXButton"
            && has_state(node, "enabled")
            && node["description"].as_str().is_some_and(&test)
    })
}

fn model_label(node: &Value, model: &str) -> bool {
    node["description"].as_str().is_some_and(|label| {
        label.to_ascii_lowercase().contains(model)
            || model == "auto" && label.contains("自動")
            // The app has shown 4 Hydrogen as "ヘリウム" and, since 1.159.5, "Helium".
            || model == "hydrogen"
                && (label.contains("ヘリウム") || label.to_ascii_lowercase().contains("helium"))
    })
}

/// The buttons in the open menu, so that an error shows what the app offers.
fn popover_labels<'a>(controls: &[&'a Value]) -> Vec<&'a str> {
    let mut children = Vec::new();
    for popover in controls.iter().filter(|node| node["role"] == "AXPopover") {
        if let Some(nodes) = popover["children"].as_array() {
            walk(nodes, &mut children);
        }
    }
    children
        .into_iter()
        .filter(|node| node["role"] == "AXButton")
        .filter_map(|node| node["description"].as_str())
        .collect()
}

fn model_option<'a>(nodes: &[&'a Value], model: &str) -> Option<&'a Value> {
    nodes.iter().copied().find(|node| {
        node["role"] == "AXButton"
            && node["identifier"].is_null()
            && has_state(node, "enabled")
            && model_label(node, model)
    })
}

fn effort_entry<'a>(nodes: &[&'a Value]) -> Option<&'a Value> {
    by_label(nodes, |label| {
        matches!(label, "思考レベル" | "Thinking level" | "Thinking Level")
    })
}

fn effort_option<'a>(nodes: &[&'a Value], effort: &str) -> Option<&'a Value> {
    let local = match effort {
        "low" => "低",
        "standard" => "標準",
        "high" => "高",
        _ => return None,
    };
    by_label(nodes, |label| {
        let prefix = label.split(['、', ',']).next().unwrap_or_default().trim();
        prefix == local
            || prefix.eq_ignore_ascii_case(effort)
            || effort == "standard" && prefix.eq_ignore_ascii_case("medium")
    })
}

/// Conversations listed before a prompt is sent.
async fn known_conversations(desktop: &Desktop<'_>) -> CoreResult<HashSet<String>> {
    let state = desktop.sidebar(true).await?;
    Ok(nodes(&state)
        .iter()
        .filter_map(|node| node["identifier"].as_str())
        .filter(|id| id.starts_with("sidebar.conversation."))
        .map(str::to_owned)
        .collect())
}

/// The conversation a prompt just created. Right after sending, the sidebar can
/// still highlight the previous conversation, so one in `known` is never accepted.
async fn new_conversation(desktop: &Desktop<'_>, known: &HashSet<String>) -> CoreResult<String> {
    desktop.sidebar(true).await?;
    let is_new =
        |rows: &[&Value]| selected_conversation(rows).is_some_and(|id| !known.contains(id));
    let linked = desktop.wait_for(is_new).await?;
    selected_conversation(&nodes(&linked))
        .map(str::to_owned)
        .ok_or_else(|| failure("送信した Gemini 会話を特定できません"))
}

fn selected_conversation<'a>(nodes: &[&'a Value]) -> Option<&'a str> {
    nodes
        .iter()
        .find(|node| {
            has_state(node, "selected")
                && node["identifier"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("sidebar.conversation."))
        })
        .and_then(|node| node["identifier"].as_str())
}

async fn select_conversation(desktop: &Desktop<'_>, conversation: &str) -> CoreResult<()> {
    let mut state = desktop.sidebar(true).await?;
    for attempt in 0..=3 {
        let rows = nodes(&state);
        if selected_conversation(&rows) == Some(conversation) {
            return Ok(());
        }
        if let Some(target) = button(&rows, conversation) {
            // AXPress can report an error during a transition even when it lands.
            let _ = desktop.press_node(target).await;
            for _ in 0..6 {
                let confirmed = desktop.snapshot_query(Some(conversation)).await?;
                if selected_conversation(&nodes(&confirmed)) == Some(conversation) {
                    return Ok(());
                }
                sleep(Duration::from_millis(250)).await;
            }
            return Err(failure(
                "Gemini で元の会話に切り替わったことを確認できません。元の会話を開いて再送してください",
            ));
        }
        if attempt == 3 || (attempt > 0 && snapshot_complete(&state)) {
            break;
        }
        // SwiftCUA filters after capture. A fresh read may include a row missed by
        // the previous capture, and the returned row still needs an exact ID match.
        sleep(Duration::from_millis(250)).await;
        state = desktop.snapshot_query(Some(conversation)).await?;
    }
    if !snapshot_complete(&state) {
        return Err(failure(
            "Gemini の履歴を完全に取得できません。Gemini で元の会話を開いて再送してください",
        ));
    }
    Err(failure(
        "このスレッドの Gemini 会話を履歴で特定できません。元の会話を開いて再送してください。削除済みなら `/gemini --new 元の質問`（タスクは `/gemini --new --task 元の質問`）で新規会話を始めてください。CLI では --conversation を外してください",
    ))
}

async fn composer_without_foreign_draft(desktop: &Desktop<'_>) -> CoreResult<u64> {
    let state = desktop.snapshot_query(Some("AXTextArea")).await?;
    let field = composer(&state).ok_or_else(|| {
        failure(&format!(
            "入力欄が見つかりません（最後の画面: {}）",
            describe(&state, &nodes(&state))
        ))
    })?;
    if !empty_field(field) {
        let own = field["value"].as_str().is_some_and(|draft| {
            desktop_state()
                .last_typed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref()
                == Some(draft)
        });
        if !own {
            return Err(failure("入力欄に下書きが残っています"));
        }
        // A previous bridge call typed this and failed before sending it.
        desktop
            .action("setValue", json!({"elementIndex":index(field)?,"value":""}))
            .await?;
    }
    if temporary_chat(field) {
        return Err(failure("Gemini の一時チャットを閉じてください"));
    }
    index(field)
}

async fn empty_composer(desktop: &Desktop<'_>) -> CoreResult<u64> {
    if button(
        &nodes(&desktop.snapshot_query(Some("stop_button")).await?),
        "stop_button",
    )
    .is_some()
    {
        return Err(failure("別の回答を生成中です"));
    }
    composer_without_foreign_draft(desktop).await
}

fn prompt_count(controls: &[&Value], prompt: &str) -> usize {
    controls
        .iter()
        .filter(|node| node["role"] == "AXHeading" && matches_prompt(&node["description"], prompt))
        .count()
}

async fn send(
    desktop: &mut Desktop<'_>,
    prompt: &str,
    resume: Option<&str>,
    model: &str,
    effort: &str,
) -> CoreResult<(String, usize)> {
    desktop.chat_window().await?;
    let known = match resume {
        Some(_) => HashSet::new(),
        None => known_conversations(desktop).await?,
    };
    // An open history sidebar makes SwiftCUA's snapshot hit its deadline before the
    // chat pane (122 nodes, truncated, no composer; closed: 47 nodes in 0.2 s).
    desktop.sidebar(false).await?;
    composer_without_foreign_draft(desktop).await?;
    if let Some(conversation) = resume {
        select_conversation(desktop, conversation).await?;
        desktop.sidebar(false).await?;
    } else {
        desktop.open_new_chat().await?;
    }
    desktop.choose_model(model, effort).await?;
    let headings = desktop.snapshot_query(Some("AXHeading")).await?;
    let prior_matches = prompt_count(&nodes(&headings), prompt);
    let field = empty_composer(desktop).await?;
    desktop
        .action("setValue", json!({"elementIndex":field,"value":prompt}))
        .await?;
    *desktop_state()
        .last_typed
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(prompt.to_owned());
    let mut drafted = false;
    for _ in 0..4 {
        let state = desktop.snapshot_query(Some("AXTextArea")).await?;
        if composer(&state).is_some_and(|field| field["value"].as_str() == Some(prompt)) {
            drafted = true;
            break;
        }
        sleep(Duration::from_millis(250)).await;
    }
    if !drafted {
        return Err(failure("入力した本文を確認できません"));
    }
    let drafted = desktop
        .wait_for_query("send_button", |controls| {
            button(controls, "send_button").is_some()
        })
        .await?;
    let drafted_nodes = nodes(&drafted);
    let submit = button(&drafted_nodes, "send_button")
        .ok_or_else(|| failure("送信ボタンが見つかりません"))?;
    desktop.press_node(submit).await?;

    if let Some(conversation) = resume {
        return Ok((conversation.to_owned(), prior_matches));
    }
    Ok((new_conversation(desktop, &known).await?, prior_matches))
}

async fn wait_for_answer(
    desktop: &Desktop<'_>,
    prompt: &str,
    prior_matches: usize,
) -> CoreResult<String> {
    let mut stable = StableAnswer::default();
    let mut retries = 0;
    let started = Instant::now();
    loop {
        let snapshot = desktop.snapshot_query(None).await?;
        let controls = nodes(&snapshot);
        if prompt_count(&controls, prompt) > prior_matches
            && let Some(question) = controls.iter().rposition(|node| {
                node["role"] == "AXHeading" && matches_prompt(&node["description"], prompt)
            })
        {
            let reply = &controls[question + 1..];
            if let Some(retry) = retry_card(reply) {
                stable = StableAnswer::default();
                if retries == 5 {
                    return Err(failure("Gemini で回答の生成に5回再試行しても失敗しました"));
                }
                let retry =
                    retry.ok_or_else(|| failure("Gemini のエラーに再試行ボタンがありません"))?;
                desktop.press_node(retry).await?;
                retries += 1;
                sleep(Duration::from_secs(2)).await;
                continue;
            }
            let response = answer(&controls, prompt);
            let stop = desktop.snapshot_query(Some("stop_button")).await?;
            if let Some(done) = stable.observe(
                response,
                button(&nodes(&stop), "stop_button").is_some(),
                started + started.elapsed() * WAIT_DIVISOR.load(Ordering::Relaxed),
            ) {
                return Ok(done);
            }
        } else {
            stable = StableAnswer::default();
        }
        sleep(Duration::from_secs(1)).await;
    }
}

// Only inspect the current question's response. Earlier error cards can remain
// in the conversation after a later turn succeeds.
/// One-line summary of a snapshot for failure messages.
fn describe(state: &Value, controls: &[&Value]) -> String {
    let has = |id: &str| controls.iter().any(|n| n["identifier"] == id);
    format!(
        "要素{} 打ち切り{} サイドバー{} 入力欄{} 送信{} 停止{}",
        controls.len(),
        state
            .pointer("/state/accessibility/truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        has("sidebar_header_search"),
        controls.iter().any(|n| n["role"] == "AXTextArea"),
        has("send_button"),
        has("stop_button"),
    )
}

/// Finds the element matching `node` (role, identifier, description) in a fresh snapshot.
fn same_element<'a>(nodes: &[&'a Value], node: &Value) -> Option<&'a Value> {
    if let Some(exact) = nodes.iter().copied().find(|candidate| {
        candidate["role"] == node["role"]
            && candidate["identifier"] == node["identifier"]
            && candidate["description"] == node["description"]
    }) {
        return Some(exact);
    }
    let id = node["identifier"].as_str().filter(|id| !id.is_empty())?;
    nodes
        .iter()
        .copied()
        .find(|candidate| candidate["role"] == node["role"] && candidate["identifier"] == id)
}

fn retry_card<'a>(reply: &[&'a Value]) -> Option<Option<&'a Value>> {
    let retry = reply.iter().rev().copied().find(|n| {
        n["role"] == "AXButton" && matches!(n["description"].as_str(), Some("再試行" | "Retry"))
    });
    let error = reply.iter().any(|node| {
        node["role"] == "AXStaticText"
            && [node["value"].as_str(), node["description"].as_str()]
                .into_iter()
                .flatten()
                .any(|text| {
                    let text = text.trim().to_lowercase();
                    [
                        "エラーが発生しました",
                        "コンテンツを生成できませんでした",
                        "something went wrong",
                        "an error occurred",
                        "error",
                    ]
                    .iter()
                    .filter_map(|label| text.strip_prefix(label))
                    .any(|suffix| {
                        let code = suffix.trim_matches(|c: char| {
                            c.is_whitespace() || "（()）。.:：".contains(c)
                        });
                        code == "1213" || code.is_empty() || retry.is_some()
                    })
                })
    });
    error.then_some(retry)
}

#[derive(Default)]
struct StableAnswer(Option<(String, Instant)>);

impl StableAnswer {
    fn observe(
        &mut self,
        response: Option<String>,
        generating: bool,
        now: Instant,
    ) -> Option<String> {
        let Some(text) = response.filter(|_| !generating) else {
            self.0 = None;
            return None;
        };
        if let Some((previous, since)) = &self.0
            && previous == &text
        {
            return (now.duration_since(*since) >= Duration::from_secs(20)).then_some(text);
        }
        self.0 = Some((text, now));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_task_enters_task_mode_behind_a_client_preamble() {
        let selection = ModelSelection {
            provider: ProviderId::GeminiApp,
            model: "neon".into(),
            effort: Some("high".into()),
            agent: None,
        };
        let dir = std::env::temp_dir();
        let prompt = "<t3_code_instructions>x</t3_code_instructions>\n--task 直して";

        let chat = turn_options(prompt, &selection, &dir, false).unwrap();
        assert!(!chat.task && !chat.auto_approve);

        let task = turn_options(prompt, &selection, &dir, true).unwrap();
        assert!(task.task && task.auto_approve);
        assert_eq!(task.folder, None, "a folder would open the dialog");
        assert_eq!((task.model, task.effort), (Some("neon"), Some("high")));
        assert_eq!(task.prompt, prompt);

        let flagged = turn_options("--task 直して", &selection, &dir, false).unwrap();
        assert!(flagged.task);
        assert_eq!(flagged.folder, Some(dir));
    }

    #[test]
    fn continue_is_pressed_only_on_the_backup_card() {
        let heading = json!({"role": "AXHeading", "description": "Backup can’t be completed"});
        let proceed = json!({
            "role": "AXButton", "identifier": "tab_stop_Continue",
            "description": "Continue", "states": ["enabled"],
        });
        assert!(task::continue_without_backup_button(&[&heading, &proceed]).is_some());
        assert!(task::continue_without_backup_button(&[&proceed]).is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn incomplete_scoped_window_is_read_again_before_clicking() {
        use std::os::unix::fs::PermissionsExt;
        for (scenario, expected_error) in [
            ("scoped_truncated_once", None),
            (
                "scoped_truncated_always",
                Some("画面を完全に取得できません"),
            ),
            (
                "scoped_truncated_window_changed",
                Some("操作対象のウインドウが変わりました"),
            ),
        ] {
            let dir = std::env::temp_dir().join(format!("gemini-cua-{}", Uuid::new_v4()));
            std::fs::create_dir(&dir).unwrap();
            let bin = dir.join("cua.py");
            let state_file = bin.with_extension("json");
            std::fs::write(&bin, include_bytes!("../../tests/fixtures/gemini_cua.py")).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(
                &state_file,
                json!({
                    "scenario":scenario,"busy":1,"sidebar":true,"chat":0,"draft":"",
                    "sent":"","menu":false,"retried":false,"model":"hydrogen",
                    "conversations":[[]],"submitted":[]
                })
                .to_string(),
            )
            .unwrap();
            let mut desktop = Desktop {
                bin: &bin,
                window: None,
                ..Desktop::new(&bin)
            };
            let result = desktop.chat_window().await;
            let persisted: Value =
                serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            if let Some(expected_error) = expected_error {
                let error = result.unwrap_err().to_string();
                assert!(error.contains(expected_error), "{scenario}: {error}");
            } else {
                let state = result.unwrap();
                assert!(snapshot_complete(&state));
                assert!(composer(&state).is_some());
                assert!(chat_controls(&nodes(&state)));
            }
            assert_eq!(persisted["clicks"].as_u64().unwrap_or(0), 0, "{scenario}");
            assert_eq!(persisted["scoped_reads"], 2, "{scenario}");
            assert_eq!(persisted["sidebar"], true, "{scenario}");
        }
    }

    #[test]
    fn options_parse_accepts_valid_flags_and_double_dash() {
        let opts = Options::parse("--model hydrogen --effort high hello world").unwrap();
        assert_eq!(opts.model, Some("hydrogen"));
        assert_eq!(opts.effort, Some("high"));
        assert!(!opts.new);
        assert_eq!(opts.prompt, "hello world");

        let divider = Options::parse("--model neon ---\nreview").unwrap();
        assert_eq!(divider.prompt, "---\nreview");
        assert_eq!(
            Options::parse("--literal text").unwrap().prompt,
            "--literal text"
        );

        let opts_new = Options::parse("--new --model auto hi").unwrap();
        assert!(opts_new.new);
        assert_eq!(opts_new.model, Some("auto"));
        assert_eq!(opts_new.prompt, "hi");

        let opts_dash = Options::parse("-- --flag-like prompt").unwrap();
        assert_eq!(opts_dash.prompt, "--flag-like prompt");
    }

    #[test]
    fn options_parse_rejects_invalid_inputs() {
        assert!(Options::parse("--model unknown hello").is_err());
        assert!(Options::parse("--effort ultra hello").is_err());
        assert!(Options::parse("   \n\t  ").is_err());
        assert!(Options::parse("--model hydrogen").is_err());
        assert!(Options::parse(&"a".repeat(16 * 1024)).is_ok());
        assert!(Options::parse(&"a".repeat(16 * 1024 + 1)).is_err());
        assert!(Options::parse("hello\0world").is_err());
    }

    #[test]
    fn model_label_and_effort_option_match_japanese_and_english() {
        let auto_ja = json!({"description": "自動"});
        let auto_en = json!({"description": "Auto"});
        assert!(model_label(&auto_ja, "auto"));
        assert!(model_label(&auto_en, "auto"));

        let controls = [
            json!({"role": "AXButton", "description": "低、高速", "states": ["enabled"]}),
            json!({"role": "AXButton", "description": "標準", "states": ["enabled"]}),
            json!({"role": "AXButton", "description": "高、深い推論", "states": ["enabled"]}),
        ];
        let refs: Vec<&Value> = controls.iter().collect();
        assert!(effort_option(&refs, "low").is_some());
        assert!(effort_option(&refs, "standard").is_some());
        assert!(effort_option(&refs, "high").is_some());
    }

    #[test]
    fn new_chat_button_matches_identifier_and_localized_labels() {
        let by_id =
            json!({"role": "AXButton", "identifier": "newChat_button", "states": ["enabled"]});
        let by_ja =
            json!({"role": "AXButton", "description": "新しいチャット", "states": ["enabled"]});
        let by_ja_alt =
            json!({"role": "AXButton", "description": "チャットを新規作成", "states": ["enabled"]});
        let by_en = json!({"role": "AXButton", "title": " New Chat ", "states": ["enabled"]});
        let by_en_alt =
            json!({"role": "AXButton", "description": "Start new chat", "states": ["enabled"]});
        let disabled =
            json!({"role": "AXButton", "description": "新しいチャット", "states": ["disabled"]});
        assert_eq!(new_chat_button(&[&by_ja, &by_id]), Some(&by_id));
        assert_eq!(new_chat_button(&[&disabled, &by_ja]), Some(&by_ja));
        assert_eq!(new_chat_button(&[&by_ja_alt]), Some(&by_ja_alt));
        assert_eq!(new_chat_button(&[&by_en]), Some(&by_en));
        assert_eq!(new_chat_button(&[&by_en_alt]), Some(&by_en_alt));
        assert_eq!(new_chat_button(&[&disabled]), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ask_direct_opens_sidebar_to_press_new_chat_when_toolbar_button_is_absent() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gemini-cua-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let bin = dir.join("cua.py");
        let state_file = bin.with_extension("json");
        std::fs::write(&bin, include_bytes!("../../tests/fixtures/gemini_cua.py")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            &state_file,
            json!({
                "scenario":"sidebar_new_chat","busy":1,"sidebar":false,"chat":0,"draft":"",
                "sent":"previous question","menu":false,"retried":true,"model":"hydrogen",
                "conversations":[["previous question"]],"submitted":[]
            })
            .to_string(),
        )
        .unwrap();
        let resp = ask_direct(GeminiCliRequest {
            cua_bin: &bin,
            prompt: "1+1",
            model: Some("hydrogen"),
            effort: Some("high"),
            conversation: None,
            task: false,
            folder: None,
            mcp_github: false,
            auto_approve: false,
        })
        .await
        .unwrap();
        let persisted: Value =
            serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(persisted["submitted"], json!(["1+1"]));
        assert_eq!(persisted["chat"], 1);
        assert_eq!(resp.conversation, "sidebar.conversation.1");
        assert!(resp.answer.contains("回答"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ask_direct_recovers_from_truncated_long_conversation_when_toolbar_is_cut_off() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gemini-cua-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let bin = dir.join("cua.py");
        let state_file = bin.with_extension("json");
        std::fs::write(&bin, include_bytes!("../../tests/fixtures/gemini_cua.py")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            &state_file,
            json!({
                "scenario":"truncated_long_chat","busy":1,"sidebar":false,"chat":0,"draft":"",
                "sent":"previous long chat","menu":false,"retried":true,"model":"hydrogen",
                "generating_chat0":true,
                "conversations":[["previous long chat"]],"submitted":[]
            })
            .to_string(),
        )
        .unwrap();
        let resp = ask_direct(GeminiCliRequest {
            cua_bin: &bin,
            prompt: "1+1",
            model: Some("hydrogen"),
            effort: Some("high"),
            conversation: None,
            task: false,
            folder: None,
            mcp_github: false,
            auto_approve: false,
        })
        .await
        .unwrap();
        let persisted: Value =
            serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(persisted["submitted"], json!(["1+1"]));
        assert_eq!(persisted["chat"], 1);
        assert_eq!(resp.conversation, "sidebar.conversation.1");
        assert!(resp.answer.contains("回答"));
    }

    #[tokio::test]
    async fn ask_direct_rejects_invalid_model() {
        let err = ask_direct(GeminiCliRequest {
            cua_bin: Path::new("/nonexistent/cua"),
            prompt: "hello",
            model: Some("unknown"),
            effort: None,
            conversation: None,
            task: false,
            folder: None,
            mcp_github: false,
            auto_approve: false,
        })
        .await
        .unwrap_err();
        assert!(matches!(err, CoreError::InvalidArgument(_)));
    }

    #[test]
    fn same_element_finds_a_moved_button_by_role_identifier_and_description() {
        let old = json!({"index": 37, "role": "AXButton", "identifier": "sidebar_toggle", "description": "サイドバーを切り替え"});
        let moved = json!({"index": 52, "role": "AXButton", "identifier": "sidebar_toggle", "description": "サイドバーを切り替え"});
        let other = json!({"index": 37, "role": "AXButton", "identifier": "newChat_button", "description": "新しいチャット"});
        assert_eq!(same_element(&[&other, &moved], &old), Some(&moved));
        assert_eq!(same_element(&[&other], &old), None);
    }

    #[test]
    fn retry_card_distinguishes_an_error_label_from_an_answer_about_errors() {
        let discussion =
            json!({"role":"AXStaticText","value":"The error 1213 comes from the app."});
        let card = json!({"role":"AXStaticText","value":"エラーが発生しました（1213）"});
        let button = json!({"role":"AXButton","description":"再試行"});
        assert!(retry_card(&[&discussion]).is_none());
        assert_eq!(retry_card(&[&card]), Some(None));
        assert_eq!(retry_card(&[&card, &button]), Some(Some(&button)));
    }

    #[test]
    fn changing_text_or_a_stop_button_resets_the_stability_window() {
        let mut stable = StableAnswer::default();
        let start = Instant::now();
        for (second, text, generating) in [
            (0, "a", false),
            (19, "a", false),
            (20, "ab", false),
            (38, "ab", true),
            (40, "ab", false),
            (59, "ab", false),
        ] {
            assert_eq!(
                stable.observe(
                    Some(text.into()),
                    generating,
                    start + Duration::from_secs(second)
                ),
                None
            );
        }
        assert_eq!(
            stable.observe(Some("ab".into()), false, start + Duration::from_secs(60)),
            Some("ab".into())
        );
    }

    #[test]
    fn answer_extracts_static_text_textarea_and_code_widget() {
        let prompt = "Write Rust add";
        let tree = json!([
            {"role": "AXHeading", "description": prompt},
            {
                "role": "AXRow",
                "children": [
                    {"role": "AXButton", "identifier": "code-widget-copy-1", "description": "pub fn add(a: i32, b: i32) -> i32 { a + b }"},
                    {"role": "AXTextArea", "value": "Explanation here"},
                    {"role": "AXButton", "identifier": "copy-button", "states": ["enabled"]}
                ]
            }
        ]);
        let mut flat = Vec::new();
        walk(tree.as_array().unwrap(), &mut flat);
        let extracted = answer(&flat, prompt).expect("answer should be extracted");
        assert!(extracted.contains("pub fn add(a: i32, b: i32)"));
        assert!(extracted.contains("Explanation here"));
    }

    #[test]
    fn options_parse_supports_task_folder_mcp_and_auto_approve() {
        let opts = Options::parse(
            "--task --folder /tmp/wt-a --mcp-github --model neon @GitHub MCP Server Fix #1",
        )
        .unwrap();
        assert!(opts.task);
        assert_eq!(opts.folder.as_deref(), Some(Path::new("/tmp/wt-a")));
        assert!(opts.mcp_github);
        assert!(opts.auto_approve);
        assert_eq!(opts.model, Some("neon"));
        assert_eq!(opts.prompt, "@GitHub MCP Server Fix #1");

        let no_auto = Options::parse("--task --no-auto-approve run check").unwrap();
        assert!(no_auto.task);
        assert!(!no_auto.auto_approve);

        let mention = Options::parse("@GitHub MCP Server check issue 2").unwrap();
        assert!(mention.task);
        assert!(mention.mcp_github);
    }

    #[test]
    fn is_task_prompt_detects_task_flags_and_mcp_mention() {
        assert!(is_task_prompt("--task do something"));
        assert!(is_task_prompt("  --folder /tmp/x do something"));
        assert!(is_task_prompt("--mcp-github check"));
        assert!(is_task_prompt("@GitHub MCP Server start"));
        assert!(!is_task_prompt("normal chat question"));
    }

    #[test]
    fn sidebar_row_status_classifies_running_approval_and_idle() {
        assert_eq!(
            task::sidebar_row_status("hello.txtファイルの内容確認、処理中"),
            task::TaskRowStatus::Running
        );
        assert_eq!(
            task::sidebar_row_status("Task, in progress"),
            task::TaskRowStatus::Running
        );
        assert_eq!(
            task::sidebar_row_status("Function Count Analysis、要確認"),
            task::TaskRowStatus::NeedsApproval
        );
        assert_eq!(
            task::sidebar_row_status("hello.txtファイルの内容確認"),
            task::TaskRowStatus::Idle
        );
        for done in ["承認処理の修正", "Working tree cleanup、準備完了"] {
            assert_eq!(task::sidebar_row_status(done), task::TaskRowStatus::Idle);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn task_finds_hydrogen_by_its_app_names_and_never_sends_with_another_model() {
        use std::os::unix::fs::PermissionsExt;
        for (shown, model, submitted) in [
            ("ヘリウム", "hydrogen", json!(["直して"])),
            (
                "日々の暮らしをサポート、Helium",
                "hydrogen",
                json!(["直して"]),
            ),
            ("日々の暮らしをサポート、Helium", "neon", json!([])),
        ] {
            let dir = std::env::temp_dir().join(format!("gemini-task-model-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("cua.py");
            let state_file = bin.with_extension("json");
            std::fs::write(&bin, include_bytes!("../../tests/fixtures/gemini_cua.py")).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(
                &state_file,
                json!({
                    "scenario": "task_parallel", "busy": 1, "sidebar": false, "chat": 0,
                    "draft": "", "sent": "", "menu": false, "retried": true,
                    "model": shown, "submitted": [], "conversations": [[]]
                })
                .to_string(),
            )
            .unwrap();
            let result = ask_direct(GeminiCliRequest {
                cua_bin: &bin,
                prompt: "直して",
                model: Some(model),
                effort: Some("high"),
                conversation: None,
                task: true,
                folder: None,
                mcp_github: false,
                auto_approve: true,
            })
            .await;
            let state: Value =
                serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert_eq!(state["submitted"], submitted, "{shown} {model}");
            match result {
                Ok(_) => assert_eq!(model, "hydrogen", "{shown}"),
                Err(error) => {
                    assert_eq!(model, "neon", "{shown}: {error}");
                    assert!(error.to_string().contains("Helium"), "{error}");
                    assert_eq!(state["menu"], false, "the model menu stays open");
                }
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn task_drops_the_remembered_folder_and_waits_for_a_slow_sidebar() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gemini-task-folder-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("cua.py");
        let state_file = bin.with_extension("json");
        std::fs::write(&bin, include_bytes!("../../tests/fixtures/gemini_cua.py")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            &state_file,
            json!({
                "scenario": "task_parallel", "slow_sidebar": true, "busy": 1,
                "sidebar": true, "chat": 0, "draft": "", "sent": "", "menu": false,
                "retried": true, "model": "hydrogen", "task_mode": true,
                "selected_folder": "/old/Claude", "submitted": [], "conversations": [[]]
            })
            .to_string(),
        )
        .unwrap();
        let result = ask_direct(GeminiCliRequest {
            cua_bin: &bin,
            prompt: "直して",
            model: Some("hydrogen"),
            effort: Some("app"),
            conversation: None,
            task: true,
            folder: None,
            mcp_github: false,
            auto_approve: true,
        })
        .await;
        let state: Value = serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        result.unwrap();
        assert_eq!(state["submitted"], json!(["直して"]));
        assert_eq!(state.get("conv_folders"), None, "{state}");
    }

    /// The app ignores presses while its sidebar moves. That must neither stop a task
    /// from starting nor lose one that is already running.
    #[cfg(unix)]
    #[tokio::test]
    async fn task_survives_presses_that_the_app_ignores() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gemini-task-flaky-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("cua.py");
        let state_file = bin.with_extension("json");
        std::fs::write(&bin, include_bytes!("../../tests/fixtures/gemini_cua.py")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            &state_file,
            json!({
                "scenario": "task_parallel", "flaky_ui": true, "busy": 1,
                "sidebar": false, "chat": 0, "draft": "", "sent": "前の依頼", "menu": false,
                "retried": true, "model": "hydrogen", "task_mode": true,
                "submitted": [], "conversations": [["前の依頼"]]
            })
            .to_string(),
        )
        .unwrap();
        let result = ask_direct(GeminiCliRequest {
            cua_bin: &bin,
            prompt: "直して",
            model: Some("hydrogen"),
            effort: Some("app"),
            conversation: None,
            task: true,
            folder: None,
            mcp_github: false,
            auto_approve: true,
        })
        .await;
        let state: Value = serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            result.unwrap().conversation,
            "sidebar.conversation.1",
            "{state}"
        );
        assert_eq!(state["submitted"], json!(["直して"]), "sent exactly once");
        assert!(state["ignored_total"].as_u64().unwrap() >= 6, "{state}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn task_mode_runs_two_tasks_in_parallel_with_folder_and_auto_approve() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gemini-task-par-{}", Uuid::new_v4()));
        let folder_a = dir.join("wt-a");
        let folder_b = dir.join("wt-b");
        std::fs::create_dir_all(&folder_a).unwrap();
        std::fs::create_dir_all(&folder_b).unwrap();
        let bin = dir.join("cua.py");
        let state_file = bin.with_extension("json");
        std::fs::write(&bin, include_bytes!("../../tests/fixtures/gemini_cua.py")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            &state_file,
            json!({
                "scenario": "task_parallel",
                "busy": 1,
                "sidebar": false,
                "chat": 0,
                "draft": "",
                "sent": "",
                "menu": false,
                "retried": true,
                "model": "hydrogen",
                "task_mode": false,
                "folder_menu": false,
                "recent_folders": [
                    folder_a.to_string_lossy(),
                    folder_b.to_string_lossy()
                ],
                "selected_folder": null,
                "pending_sheet": false,
                "mention_popover": false,
                "submitted": [],
                "conversations": [[]],
                "conv_running_polls": {},
                "conv_folders": {},
                "conv_approved": {},
                "dispatch_while_running": false
            })
            .to_string(),
        )
        .unwrap();

        let (res_a, res_b) = tokio::join!(
            ask_direct(GeminiCliRequest {
                cua_bin: &bin,
                prompt: "@GitHub MCP Server task one",
                model: Some("hydrogen"),
                effort: Some("app"),
                conversation: None,
                task: true,
                folder: Some(&folder_a),
                mcp_github: true,
                auto_approve: true,
            }),
            ask_direct(GeminiCliRequest {
                cua_bin: &bin,
                prompt: "@GitHub MCP Server task two",
                model: Some("hydrogen"),
                effort: Some("app"),
                conversation: None,
                task: true,
                folder: Some(&folder_b),
                mcp_github: true,
                auto_approve: true,
            })
        );
        let a = res_a.unwrap();
        let b = res_b.unwrap();
        let persisted: Value =
            serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();

        assert_ne!(a.conversation, b.conversation);
        assert_eq!(persisted["dispatch_while_running"], true, "{persisted}");
        let conv_a = a
            .conversation
            .strip_prefix("sidebar.conversation.")
            .unwrap();
        let conv_b = b
            .conversation
            .strip_prefix("sidebar.conversation.")
            .unwrap();
        assert_eq!(persisted["conv_approved"][conv_a], true, "{persisted}");
        assert_eq!(persisted["conv_approved"][conv_b], true, "{persisted}");
        assert!(a.answer.contains("回答"));
        assert!(b.answer.contains("回答"));
    }
}
