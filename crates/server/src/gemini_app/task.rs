use super::*;
use std::path::Path;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskRowStatus {
    Running,
    NeedsApproval,
    Idle,
}

/// Gemini appends the status to the title ("タイトル、処理中"). Only that suffix
/// counts: a title may itself contain words such as "承認" or "working".
pub(crate) fn sidebar_row_status(description: &str) -> TaskRowStatus {
    let Some((_, status)) = description.rsplit_once(['、', ',']) else {
        return TaskRowStatus::Idle;
    };
    match status.trim().to_ascii_lowercase().as_str() {
        "処理中" | "running" | "working" | "in progress" => TaskRowStatus::Running,
        "要確認" | "確認待ち" | "承認待ち" | "needs attention" | "waiting for approval" => {
            TaskRowStatus::NeedsApproval
        }
        _ => TaskRowStatus::Idle,
    }
}

pub(super) async fn ask_app_task(
    bin: &Path,
    options: Options<'_>,
    conversation: Conversation<'_>,
) -> CoreResult<GeminiCliResponse> {
    let exchange = options
        .exchange_dir
        .as_deref()
        .map(|dir| exchange::Exchange::create(dir, options.prompt))
        .transpose()?;
    let prompt = exchange
        .as_ref()
        .map_or_else(|| options.prompt.to_owned(), exchange::Exchange::prompt);
    validate_prompt(&prompt)?;
    let folder = options.folder.clone();
    let mcp_github = options.mcp_github;
    let auto_approve = options.auto_approve;
    let new = options.new;

    let _lease;
    // Phase A: hold SESSION only for task creation, folder selection, and submission.
    let (conversation_id, prior_matches, model, effort) = {
        let _guard = acquire_desktop_lock().await?;
        _lease = native::task_lease().await?;
        let saved = match &conversation {
            Conversation::Direct(_) => None,
            Conversation::Thread { store, id } => store.gemini_app_session(*id).await?,
        };
        let model = options
            .model
            .or_else(|| saved.as_ref().map(|entry| entry.1.as_str()))
            .unwrap_or("hydrogen")
            .to_owned();
        let effort = options
            .effort
            .unwrap_or_else(|| {
                if model == "auto" {
                    "app"
                } else {
                    saved
                        .as_ref()
                        .map(|entry| entry.2.as_str())
                        .unwrap_or("low")
                }
            })
            .to_owned();
        let resume = match &conversation {
            Conversation::Direct(resume) => {
                validate_selection(&ModelSelection {
                    provider: ProviderId::GeminiApp,
                    model: model.clone(),
                    effort: Some(effort.clone()),
                    agent: None,
                })?;
                *resume
            }
            Conversation::Thread { .. } => saved
                .as_ref()
                .filter(|_| !new)
                .map(|entry| entry.0.as_str()),
        };
        let mut desktop = Desktop::new(bin);
        let ready = if resume.is_none() && exchange.is_some() && !new {
            pool::take(&mut desktop).await?
        } else {
            None
        };
        let resume = resume.or(ready.as_deref());
        let mut attempt = 1;
        let draft = loop {
            let prepared = prepare(
                &mut desktop,
                &prompt,
                resume,
                folder.as_deref(),
                mcp_github,
                auto_approve,
                &model,
                &effort,
            )
            .await;
            match prepared {
                Ok(draft) => break draft,
                // Nothing has been sent yet, so starting over is safe.
                Err(error) if attempt < PREPARE_ATTEMPTS => {
                    tracing::warn!(%error, attempt, "preparing the Gemini task again");
                    attempt += 1;
                    sleep(task_poll_interval() * (attempt - 1)).await;
                }
                Err(error) => return Err(error),
            }
        };
        // A reported error does not mean that the press missed. From here on the
        // prompt may be running, so it is never sent again.
        if mcp_github || matches!(native::submit(&prompt).await?, native::Press::Unavailable) {
            if !mcp_github {
                confirm_draft(&desktop, &prompt).await?;
            }
            // Generic button handling can press again after an AX error.
            let _ = desktop.press(index(&draft.submit)?).await;
        }

        let conversation_id = if let Some(existing) = resume {
            existing.to_owned()
        } else {
            submitted_conversation(&desktop, &draft.known)
                .await
                .map_err(|err| {
                    failure(&format!(
                        "MAYBE_SENT: 再送せず Gemini の履歴を確認してください ({err})"
                    ))
                })?
        };
        if let Conversation::Thread { store, id } = &conversation {
            store
                .bind_gemini_app_session(
                    *id,
                    conversation_id.clone(),
                    model.clone(),
                    effort.clone(),
                )
                .await?;
        }
        (conversation_id, draft.prior_matches, model, effort)
    };

    // Phase B: poll sidebar status under short-lived DesktopLock so other tasks can run in parallel.
    let mut deadline = Instant::now() + TASK_LIMIT;
    let poll_interval = task_poll_interval();
    let mut next_ui_check = Instant::now() + Duration::from_secs(12);
    let mut retries = 0usize;
    let mut unreadable_since: Option<Instant> = None;
    let mut unanswered_since = None;
    loop {
        if Instant::now() >= deadline {
            return Err(failure("タスクが60分以内に完了しませんでした"));
        }
        sleep(poll_interval).await;
        if let Some(job) = &exchange
            && let Some(answer) = job.answer()?
        {
            return Ok(GeminiCliResponse {
                answer,
                conversation: conversation_id,
                model,
                effort,
            });
        }
        if exchange.is_some() && Instant::now() < next_ui_check {
            continue;
        }
        next_ui_check = Instant::now() + Duration::from_secs(12);
        let _guard = if exchange.is_some() {
            let Ok(guard) = timeout(poll_interval, acquire_desktop_lock()).await else {
                continue;
            };
            guard?
        } else {
            acquire_desktop_lock().await?
        };
        let mut desktop = Desktop::new(bin);
        let tick = poll_task_once(
            &mut desktop,
            &conversation_id,
            &prompt,
            prior_matches,
            auto_approve,
            &mut retries,
            &mut unanswered_since,
        )
        .await;
        deadline += Duration::from_millis(desktop.hidden_ms.load(Ordering::Relaxed));
        match tick {
            Ok(Tick::Done(answer)) => {
                let answer = match &exchange {
                    Some(job) => job.answer()?.unwrap_or(answer),
                    None => answer,
                };
                return Ok(GeminiCliResponse {
                    answer,
                    conversation: conversation_id,
                    model,
                    effort,
                });
            }
            Ok(Tick::Failed(error)) => return Err(error),
            Ok(Tick::Pending) => {
                unreadable_since = None;
            }
            // The task keeps running in the app whether or not its window can be read.
            Err(error) => {
                if unreadable_since.get_or_insert_with(Instant::now).elapsed() >= UNREADABLE_LIMIT {
                    return Err(error);
                }
                tracing::warn!(%error, "could not read the Gemini task; trying again");
            }
        }
    }
}

struct Draft {
    known: HashSet<String>,
    prior_matches: usize,
    submit: Value,
}

/// Everything up to, but not including, the press on the send button.
#[allow(clippy::too_many_arguments)]
async fn prepare(
    desktop: &mut Desktop<'_>,
    prompt: &str,
    resume: Option<&str>,
    folder: Option<&Path>,
    mcp_github: bool,
    auto_approve: bool,
    model: &str,
    effort: &str,
) -> CoreResult<Draft> {
    desktop.window = None;
    if dismiss_open_panel_if_present(desktop.bin).await {
        sleep(Duration::from_millis(500)).await;
    }
    desktop.chat_window().await?;
    let known = match resume {
        Some(_) => HashSet::new(),
        None => known_conversations(desktop).await?,
    };
    desktop.sidebar(false).await?;
    if auto_approve {
        let _ = auto_approve_if_present(desktop).await;
    }
    composer_without_foreign_draft(desktop).await?;

    if let Some(existing) = resume {
        select_conversation(desktop, existing).await?;
        desktop.sidebar(false).await?;
    } else {
        desktop.open_new_chat().await?;
        ensure_task_mode(desktop).await?;
        if let Some(dir) = folder {
            select_folder(desktop, dir, auto_approve).await?;
        } else {
            clear_folder(desktop).await?;
        }
    }
    choose_task_model(desktop, model, effort).await?;
    let headings = desktop.snapshot_query(Some("AXHeading")).await?;
    let prior_matches = prompt_count(&nodes(&headings), prompt);
    enter_task_prompt(desktop, prompt, mcp_github).await?;
    let drafted = desktop
        .wait_for_query("send_button", |controls| {
            button(controls, "send_button").is_some()
        })
        .await?;
    let submit = button(&nodes(&drafted), "send_button")
        .cloned()
        .ok_or_else(|| failure("送信ボタンが見つかりません"))?;
    Ok(Draft {
        known,
        prior_matches,
        submit,
    })
}

/// Finds the conversation of a prompt that was already sent. Failing here would
/// lose a running task, so a window that cannot be read is tried again.
async fn submitted_conversation(
    desktop: &Desktop<'_>,
    known: &HashSet<String>,
) -> CoreResult<String> {
    let mut attempt = 1;
    loop {
        match new_conversation(desktop, known).await {
            Err(error) if attempt < PREPARE_ATTEMPTS => {
                tracing::warn!(%error, attempt, "looking for the sent Gemini task again");
                attempt += 1;
                sleep(task_poll_interval() * (attempt - 1)).await;
            }
            result => return result,
        }
    }
}

/// How often the steps around sending are tried before the turn fails.
const PREPARE_ATTEMPTS: u32 = 3;

/// Longest a task may run. Multi-file work has taken more than 15 minutes.
const TASK_LIMIT: Duration = Duration::from_secs(60 * 60);

/// How long the window may be unreadable (closed, minimized, redrawing) while the
/// task itself keeps running in the app.
const UNREADABLE_LIMIT: Duration = Duration::from_secs(15 * 60);

/// How long a task may wait on a question that auto-approval cannot answer.
const UNANSWERED_LIMIT: Duration = Duration::from_secs(60);

/// What one look at a running task found. An `Err` beside it means only that the
/// window could not be read this time.
enum Tick {
    Pending,
    Done(String),
    Failed(CoreError),
}

async fn poll_task_once(
    desktop: &mut Desktop<'_>,
    conversation_id: &str,
    prompt: &str,
    prior_matches: usize,
    auto_approve: bool,
    retries: &mut usize,
    unanswered_since: &mut Option<Instant>,
) -> CoreResult<Tick> {
    if desktop.window.is_none() {
        desktop.history_window().await?;
    }
    let sb = desktop.sidebar(true).await?;
    let sb_nodes = nodes(&sb);
    if auto_approve && let Some(sheet_ok) = approve_sheet_button(&sb_nodes) {
        desktop.press_node(sheet_ok).await?;
        sleep(Duration::from_millis(400)).await;
        return Ok(Tick::Pending);
    }
    let Some(row) = button(&sb_nodes, conversation_id) else {
        return Ok(Tick::Pending);
    };
    let status = sidebar_row_status(row["description"].as_str().unwrap_or_default());
    if status != TaskRowStatus::NeedsApproval {
        *unanswered_since = None;
    }
    match status {
        TaskRowStatus::Running => Ok(Tick::Pending),
        TaskRowStatus::NeedsApproval => {
            switch_to_conversation(desktop, row, conversation_id).await?;
            desktop.sidebar(false).await?;
            if auto_approve {
                if auto_approve_if_present(desktop).await? {
                    *unanswered_since = None;
                } else if unanswered_since.get_or_insert_with(Instant::now).elapsed()
                    > UNANSWERED_LIMIT
                {
                    return Ok(Tick::Failed(failure(
                        "Gemini が自動で答えられない確認を待っています。アプリで該当チャットを確認してください",
                    )));
                }
            }
            Ok(Tick::Pending)
        }
        TaskRowStatus::Idle => {
            switch_to_conversation(desktop, row, conversation_id).await?;
            let chat_state = desktop.sidebar(false).await?;
            let controls = nodes(&chat_state);
            if auto_approve && auto_approve_if_present(desktop).await? {
                return Ok(Tick::Pending);
            }
            let reply_slice = controls
                .iter()
                .rposition(|node| {
                    node["role"] == "AXHeading" && matches_prompt(&node["description"], prompt)
                })
                .map(|idx| &controls[idx + 1..])
                .unwrap_or(&controls[..]);
            if prompt_count(&controls, prompt) > prior_matches
                && let Some(retry) = retry_card(reply_slice)
            {
                if *retries >= 5 {
                    return Ok(Tick::Failed(failure(
                        "Gemini で回答の生成に5回再試行しても失敗しました",
                    )));
                }
                let Some(retry) = retry else {
                    return Ok(Tick::Failed(failure(
                        "Gemini のエラーに再試行ボタンがありません",
                    )));
                };
                desktop.press_node(retry).await?;
                *retries += 1;
                return Ok(Tick::Pending);
            }
            if button(&controls, "stop_button").is_some() {
                return Ok(Tick::Pending);
            }
            if prompt_count(&controls, prompt) <= prior_matches {
                return Ok(Tick::Pending);
            }
            Ok(answer(&controls, prompt).map_or(Tick::Pending, Tick::Done))
        }
    }
}

async fn switch_to_conversation(
    desktop: &Desktop<'_>,
    row: &Value,
    conversation_id: &str,
) -> CoreResult<()> {
    if has_state(row, "selected") {
        return Ok(());
    }
    for _ in 0..PRESS_ATTEMPTS {
        let _ = desktop.press_node(row).await;
        for _ in 0..READS_BEFORE_REPRESS {
            sleep(Duration::from_millis(300)).await;
            let state = desktop.snapshot().await?;
            if selected_conversation(&nodes(&state)) == Some(conversation_id) {
                return Ok(());
            }
        }
    }
    Err(failure("Gemini の会話を切り替えられません"))
}

fn task_poll_interval() -> Duration {
    if cfg!(test) {
        return Duration::from_millis(50);
    }
    std::env::var("T3_GEMINI_POLL_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(3))
}

async fn ensure_task_mode(desktop: &Desktop<'_>) -> CoreResult<()> {
    let (attempts, interval) = if cfg!(test) {
        (3, Duration::from_millis(20))
    } else {
        (12, Duration::from_millis(250))
    };
    let mut assign_idx = None;
    for attempt in 0..attempts {
        let state = desktop.snapshot().await?;
        let controls = nodes(&state);
        if folder_button(&controls).is_some() {
            return Ok(());
        }
        if let Some(assign) = button(&controls, "chat-input-mode-assign") {
            if has_state(assign, "selected") {
                return Ok(());
            }
            assign_idx = Some(index(assign)?);
            break;
        }
        if attempt + 1 < attempts {
            sleep(interval).await;
        }
    }
    let assign_idx =
        assign_idx.ok_or_else(|| failure("Gemini の Task モード切替ボタンが見つかりません"))?;
    desktop.press(assign_idx).await?;
    desktop
        .wait_for(|controls| {
            button(controls, "chat-input-mode-assign")
                .is_some_and(|node| has_state(node, "selected"))
                || folder_button(controls).is_some()
        })
        .await?;
    Ok(())
}

fn folder_button<'a>(controls: &[&'a Value]) -> Option<&'a Value> {
    controls.iter().copied().find(|node| {
        node["role"] == "AXButton"
            && has_state(node, "enabled")
            && node["description"]
                .as_str()
                .is_some_and(|d| matches!(d.trim(), "フォルダ" | "Folder"))
    })
}

fn clear_folder_button<'a>(controls: &[&'a Value]) -> Option<&'a Value> {
    controls.iter().copied().find(|node| {
        node["role"] == "AXButton"
            && has_state(node, "enabled")
            && node["description"]
                .as_str()
                .is_some_and(|d| matches!(d.trim(), "削除" | "Remove" | "Clear"))
    })
}

fn normalize_folder_candidates(folder: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let canonical = folder
        .canonicalize()
        .unwrap_or_else(|_| folder.to_path_buf());
    out.push(canonical.to_string_lossy().into_owned());
    let raw = folder.to_string_lossy().into_owned();
    if !out.contains(&raw) {
        out.push(raw);
    }
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
        let home_canon = home.canonicalize().unwrap_or(home);
        if let Ok(rel) = canonical.strip_prefix(&home_canon) {
            let tilde = format!("~/{}", rel.to_string_lossy());
            if !out.contains(&tilde) {
                out.push(tilde);
            }
        }
    }
    out
}

/// A new task starts with the previous task's folder still connected.
async fn clear_folder(desktop: &Desktop<'_>) -> CoreResult<()> {
    let state = desktop.snapshot().await?;
    if let Some(clear) = clear_folder_button(&nodes(&state)) {
        desktop.press_node(clear).await?;
        desktop
            .wait_for(|controls| clear_folder_button(controls).is_none())
            .await?;
    }
    Ok(())
}

async fn select_folder(desktop: &Desktop<'_>, folder: &Path, auto_approve: bool) -> CoreResult<()> {
    clear_folder(desktop).await?;
    let mut menu_state = None;
    for attempt in 0..2 {
        let state = desktop.snapshot().await?;
        let controls = nodes(&state);
        let btn = folder_button(&controls)
            .ok_or_else(|| failure("Task モードのフォルダ選択ボタンが見つかりません"))?;
        if attempt == 0
            && !cfg!(test)
            && let Some(win_id) = desktop.window
        {
            let btn_idx = index(btn)?.to_string();
            let _ = run_cua_cli(
                desktop.bin,
                &[
                    "--activate",
                    "click",
                    "--app",
                    APP,
                    "--window",
                    &win_id.to_string(),
                    "--element",
                    &btn_idx,
                    "--strategy",
                    "auto",
                ],
            )
            .await;
        } else {
            let _ = desktop.press_node(btn).await;
        }
        for _ in 0..6 {
            sleep(Duration::from_millis(250)).await;
            let state = desktop.snapshot().await?;
            if nodes(&state).iter().any(|node| node["role"] == "AXMenu") {
                menu_state = Some(state);
                break;
            }
        }
        if menu_state.is_some() {
            break;
        }
    }
    let menu_state =
        menu_state.ok_or_else(|| failure("Task モードのフォルダメニューが開きません"))?;
    let menu_nodes = nodes(&menu_state);
    let candidates = normalize_folder_candidates(folder);
    if let Some(recent) = menu_nodes.iter().copied().find(|node| {
        node["role"] == "AXMenuItem"
            && node["value"]
                .as_str()
                .is_some_and(|val| candidates.iter().any(|c| c == val))
    }) {
        desktop.press_node(recent).await?;
    } else {
        let add_item = menu_nodes
            .iter()
            .copied()
            .find(|node| {
                node["role"] == "AXMenuItem"
                    && (node["identifier"] == "performAction"
                        || node["title"].as_str().is_some_and(|t| {
                            t.contains("新しいフォルダを追加") || t.contains("Add")
                        }))
            })
            .ok_or_else(|| failure("フォルダ追加メニューが見つかりません"))?;
        desktop.press_node(add_item).await?;
        pick_folder_in_open_panel(desktop, folder).await?;
    }

    for _ in 0..16 {
        if auto_approve {
            let _ = auto_approve_if_present(desktop).await?;
        }
        let state = desktop.snapshot().await?;
        if clear_folder_button(&nodes(&state)).is_some() {
            return Ok(());
        }
        sleep(Duration::from_millis(250)).await;
    }
    Err(failure(
        "Task モードで指定フォルダを割り当てできませんでした",
    ))
}

async fn choose_task_model(desktop: &Desktop<'_>, model: &str, effort: &str) -> CoreResult<()> {
    if cfg!(test) {
        return desktop.choose_model(model, effort).await;
    }
    let switched = native::model(model).await;
    if switched && effort == "app" {
        return Ok(());
    }
    let state = desktop.snapshot().await?;
    let controls = nodes(&state);
    let Some(selector) = button(&controls, "tab_stop_model_selector") else {
        return Ok(());
    };
    let _ = desktop.press_node(selector).await;
    sleep(Duration::from_millis(300)).await;
    let after = desktop.snapshot().await?;
    if nodes(&after).iter().any(|node| node["role"] == "AXPopover") {
        let _ = desktop.choose_model(model, effort).await;
    }
    Ok(())
}

async fn pick_folder_in_open_panel(desktop: &Desktop<'_>, folder: &Path) -> CoreResult<()> {
    let main_id = desktop.window;
    let mut open_win_id = None;
    for _ in 0..10 {
        if let Ok(ws) = list_windows(desktop.bin).await
            && let Some(win) = ws.iter().find(|w| {
                w["isOnScreen"] == true
                    && (w["title"] == "開く"
                        || w["title"] == "Open"
                        || main_id.is_some_and(|id| {
                            w["id"].as_u64() != Some(id)
                                && w["bounds"]["width"].as_f64().is_some_and(|x| x > 600.0)
                        }))
            })
        {
            open_win_id = win["id"].as_u64();
            break;
        }
        sleep(Duration::from_millis(250)).await;
    }
    let open_id = open_win_id.ok_or_else(|| failure("フォルダ選択ダイアログが開きません"))?;

    let result = pick_folder_in_open_panel_inner(desktop, main_id, open_id, folder).await;
    if result.is_err() {
        dismiss_open_panel_if_present(desktop.bin).await;
    }
    result
}

async fn pick_folder_in_open_panel_inner(
    desktop: &Desktop<'_>,
    main_id: Option<u64>,
    open_id: u64,
    folder: &Path,
) -> CoreResult<()> {
    let open_id_str = open_id.to_string();
    let mut go_win_id = None;
    for _ in 0..3 {
        run_cua_cli(
            desktop.bin,
            &[
                "--activate",
                "press-key",
                "--app",
                APP,
                "--window",
                &open_id_str,
                "--key",
                "Command+Shift+g",
            ],
        )
        .await?;
        for _ in 0..6 {
            sleep(Duration::from_millis(200)).await;
            if let Ok(ws) = list_windows(desktop.bin).await
                && let Some(win) = ws.iter().find(|w| {
                    w["isOnScreen"] == true
                        && w["id"].as_u64() != Some(open_id)
                        && main_id.is_none_or(|id| w["id"].as_u64() != Some(id))
                        && w["bounds"]["width"]
                            .as_f64()
                            .is_some_and(|width| (300.0..=550.0).contains(&width))
                })
            {
                go_win_id = win["id"].as_u64();
                break;
            }
        }
        if go_win_id.is_some() {
            break;
        }
    }
    let go_id = go_win_id.ok_or_else(|| failure("フォルダへ移動ダイアログが開きません"))?;
    let go_id_str = go_id.to_string();
    let target = folder.to_string_lossy().into_owned();
    run_cua_cli(
        desktop.bin,
        &[
            "--activate",
            "press-key",
            "--app",
            APP,
            "--window",
            &go_id_str,
            "--key",
            "Command+a",
        ],
    )
    .await?;
    run_cua_cli(
        desktop.bin,
        &[
            "--activate",
            "paste",
            "--app",
            APP,
            "--window",
            &go_id_str,
            "--text",
            &target,
        ],
    )
    .await?;
    sleep(Duration::from_millis(300)).await;
    run_cua_cli(
        desktop.bin,
        &[
            "--activate",
            "press-key",
            "--app",
            APP,
            "--window",
            &go_id_str,
            "--key",
            "Return",
        ],
    )
    .await?;
    sleep(Duration::from_millis(600)).await;

    let open_desktop = Desktop {
        bin: desktop.bin,
        window: Some(open_id),
        ..Desktop::new(desktop.bin)
    };
    let panel_state = open_desktop
        .call(
            "getAppState",
            json!({"includeScreenshot":false, "disableDiff":true, "limit":6000}),
        )
        .await?;
    let panel_nodes = nodes(&panel_state);
    let ok_btn = button(&panel_nodes, "OKButton")
        .ok_or_else(|| failure("フォルダを選択ボタンが見つかりません"))?;
    open_desktop.press_node(ok_btn).await?;
    sleep(Duration::from_millis(600)).await;
    Ok(())
}

async fn dismiss_open_panel_if_present(bin: &Path) -> bool {
    let Ok(ws) = list_windows(bin).await else {
        return false;
    };
    let mut dismissed = false;
    for win in ws.iter().filter(|w| {
        w["isOnScreen"] == true
            && matches!(w["title"].as_str(), Some("開く" | "Open"))
            && w["id"].as_u64().is_some()
    }) {
        let Some(id) = win["id"].as_u64() else {
            continue;
        };
        let panel = Desktop {
            bin,
            window: Some(id),
            ..Desktop::new(bin)
        };
        if let Ok(state) = panel
            .call(
                "getAppState",
                json!({"includeScreenshot": false, "disableDiff": true, "limit": 600}),
            )
            .await
            && let Some(cancel) = button(&nodes(&state), "CancelButton")
        {
            let _ = panel.press_node(cancel).await;
            dismissed = true;
            sleep(Duration::from_millis(250)).await;
            continue;
        }
        let _ = run_cua_cli(
            bin,
            &[
                "--activate",
                "press-key",
                "--app",
                APP,
                "--window",
                &id.to_string(),
                "--key",
                "Escape",
            ],
        )
        .await;
        dismissed = true;
        sleep(Duration::from_millis(250)).await;
    }
    dismissed
}

async fn list_windows(bin: &Path) -> CoreResult<Vec<Value>> {
    let output = timeout(
        Duration::from_secs(5),
        Command::new(bin)
            .kill_on_drop(true)
            .args(["windows", "--app", APP, "--json"])
            .output(),
    )
    .await
    .map_err(|_| failure("SwiftCUA windows が応答しません"))?
    .map_err(|_| failure("SwiftCUA windows を実行できません"))?;
    if !output.status.success() {
        return Err(failure("SwiftCUA windows が失敗しました"));
    }
    let parsed: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| failure("SwiftCUA windows の応答を読み取れません"))?;
    Ok(parsed["windows"].as_array().cloned().unwrap_or_default())
}

async fn run_cua_cli(bin: &Path, args: &[&str]) -> CoreResult<()> {
    let output = timeout(
        Duration::from_secs(8),
        Command::new(bin).kill_on_drop(true).args(args).output(),
    )
    .await
    .map_err(|_| failure("SwiftCUA が応答しません"))?
    .map_err(|_| failure("SwiftCUA を実行できません"))?;
    if !output.status.success() {
        return Err(failure("SwiftCUA の操作が失敗しました"));
    }
    Ok(())
}

async fn enter_task_prompt(
    desktop: &Desktop<'_>,
    prompt: &str,
    mcp_github: bool,
) -> CoreResult<()> {
    let field = empty_composer(desktop).await?;
    if !mcp_github {
        if !native::type_prompt(prompt).await? {
            desktop
                .action("setValue", json!({"elementIndex": field, "value": prompt}))
                .await?;
        }
        return confirm_draft(desktop, prompt).await;
    }

    let body = prompt
        .trim_start()
        .strip_prefix("@GitHub MCP Server")
        .unwrap_or(prompt)
        .trim_start();
    desktop
        .action(
            "setValue",
            json!({"elementIndex": field, "value": "@GitHub"}),
        )
        .await?;

    let mut connector = None;
    for _ in 0..8 {
        sleep(Duration::from_millis(250)).await;
        let state = desktop.snapshot().await?;
        let controls = nodes(&state);
        if let Some(btn) = controls.iter().copied().find(|node| {
            node["role"] == "AXButton"
                && has_state(node, "enabled")
                && node["description"]
                    .as_str()
                    .is_some_and(|d| d.contains("GitHub MCP Server"))
        }) {
            connector = Some(index(btn)?);
            break;
        }
    }

    if let Some(btn_idx) = connector {
        if !cfg!(test)
            && let Some(win_id) = desktop.window
        {
            let btn_idx_str = btn_idx.to_string();
            let _ = run_cua_cli(
                desktop.bin,
                &[
                    "--activate",
                    "click",
                    "--app",
                    APP,
                    "--window",
                    &win_id.to_string(),
                    "--element",
                    &btn_idx_str,
                    "--strategy",
                    "auto",
                ],
            )
            .await;
        } else {
            desktop.press(btn_idx).await?;
        }
        for attempt in 0..6 {
            sleep(Duration::from_millis(200)).await;
            let state = desktop.snapshot().await?;
            let controls = nodes(&state);
            if !controls.iter().any(|node| node["role"] == "AXPopover") {
                break;
            }
            if attempt == 2
                && let Some(btn) = controls.iter().copied().find(|node| {
                    node["role"] == "AXButton"
                        && has_state(node, "enabled")
                        && node["description"]
                            .as_str()
                            .is_some_and(|d| d.contains("GitHub MCP Server"))
                })
            {
                let _ = desktop.press_node(btn).await;
            }
        }
        if !body.is_empty() {
            let suffix = format!(" {body}");
            let pasted = if !cfg!(test)
                && let Some(win_id) = desktop.window
            {
                run_cua_cli(
                    desktop.bin,
                    &[
                        "--activate",
                        "paste",
                        "--app",
                        APP,
                        "--window",
                        &win_id.to_string(),
                        "--text",
                        &suffix,
                    ],
                )
                .await
                .is_ok()
            } else {
                false
            };
            if !pasted
                && desktop
                    .action("typeText", json!({"text": suffix}))
                    .await
                    .is_err()
            {
                let state = desktop.snapshot().await?;
                if let Some(area) = composer(&state) {
                    let current = area["value"].as_str().unwrap_or_default();
                    let next = format!("{current}{suffix}");
                    desktop
                        .action(
                            "setValue",
                            json!({"elementIndex": index(area)?, "value": next}),
                        )
                        .await?;
                }
            }
        }
        return Ok(());
    }

    // Fallback when popover is unavailable (e.g. non-connector environment)
    desktop
        .action("setValue", json!({"elementIndex": field, "value": prompt}))
        .await?;
    confirm_draft(desktop, prompt).await
}

async fn confirm_draft(desktop: &Desktop<'_>, prompt: &str) -> CoreResult<()> {
    for _ in 0..4 {
        let state = desktop.snapshot_query(Some("AXTextArea")).await?;
        if composer(&state).is_some_and(|field| field["value"].as_str() == Some(prompt)) {
            return Ok(());
        }
        sleep(Duration::from_millis(250)).await;
    }
    Err(failure("入力した本文を確認できません"))
}

fn approve_sheet_button<'a>(controls: &[&'a Value]) -> Option<&'a Value> {
    controls.iter().copied().find(|node| {
        node["role"] == "AXButton"
            && node["identifier"] == "action-button-1"
            && has_state(node, "enabled")
            && node["description"].as_str().is_some_and(|d| {
                matches!(
                    d.trim(),
                    "許可" | "OK" | "Allow" | "Approve" | "続行" | "Continue"
                )
            })
    })
}

/// The card shown when the connected folder is too large for Gemini to back up.
pub(super) fn continue_without_backup_button<'a>(controls: &[&'a Value]) -> Option<&'a Value> {
    controls
        .iter()
        .any(|node| {
            node["role"] == "AXHeading"
                && node["description"]
                    .as_str()
                    .is_some_and(|label| label.starts_with("Backup can"))
        })
        .then(|| button(controls, "tab_stop_Continue"))
        .flatten()
}

pub(super) async fn auto_approve_if_present(desktop: &Desktop<'_>) -> CoreResult<bool> {
    let state = desktop.snapshot().await?;
    let controls = nodes(&state);
    if let Some(sheet_ok) = approve_sheet_button(&controls) {
        desktop.press_node(sheet_ok).await?;
        sleep(Duration::from_millis(400)).await;
        return Ok(true);
    }

    if let Some(proceed) = continue_without_backup_button(&controls) {
        desktop.press_node(proceed).await?;
        sleep(Duration::from_millis(400)).await;
        return Ok(true);
    }

    if let Some(inline_approve) = controls.iter().copied().find(|node| {
        node["role"] == "AXButton"
            && has_state(node, "enabled")
            && !node["identifier"]
                .as_str()
                .is_some_and(|id| id.starts_with("sidebar"))
            && [node["description"].as_str(), node["title"].as_str()]
                .into_iter()
                .flatten()
                .map(str::trim)
                .any(|label| {
                    matches!(
                        label,
                        "許可"
                            | "承認"
                            | "Allow"
                            | "Approve"
                            | "実行を許可"
                            | "一度だけ許可"
                            | "常に許可"
                    )
                })
    }) {
        desktop.press_node(inline_approve).await?;
        sleep(Duration::from_millis(400)).await;
        return Ok(true);
    }
    Ok(false)
}
