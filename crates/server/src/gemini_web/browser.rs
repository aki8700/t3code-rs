//! Ego Lite (`ego-browser`) subprocess bridge for Gemini Web.

use super::state::{
    BlockedReason, GeminiWebModel, PageProbe, TurnStage, canonical_conversation_url,
    classify_ego_error,
};
use serde::{Deserialize, Serialize};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, sync::Mutex, time::timeout};

const RPC_MARKER: &str = "__T3_GEMINI_WEB__:";
const TASK_SPACE_NAME: &str = "T3 Gemini Web";
const RPC_TIMEOUT: Duration = Duration::from_secs(45);

static BROWSER_LOCK: Mutex<()> = Mutex::const_new(());

struct BrowserLockGuard {
    _in_process: tokio::sync::MutexGuard<'static, ()>,
    _file: Option<std::fs::File>,
}

async fn acquire_browser_lock() -> Result<BrowserLockGuard, BlockedReason> {
    let in_process = BROWSER_LOCK.lock().await;
    let file = if cfg!(test) {
        None
    } else {
        let locked = tokio::task::spawn_blocking(|| -> std::io::Result<std::fs::File> {
            let lock_path = std::env::temp_dir().join("t3-gemini-web.lock");
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(lock_path)?;
            file.lock()?;
            Ok(file)
        })
        .await
        .map_err(|e| BlockedReason::BrowserUnavailable {
            detail: e.to_string(),
        })?
        .map_err(|e| BlockedReason::BrowserUnavailable {
            detail: format!("lock file error: {e}"),
        })?;
        Some(locked)
    };
    Ok(BrowserLockGuard {
        _in_process: in_process,
        _file: file,
    })
}

/// Outcome of `select_model_and_submit`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SubmitResponse {
    #[serde(default)]
    pub url: String,
}

/// Outcome of `stop_generation`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct StopResponse {
    #[serde(default)]
    pub stopped: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub url: String,
}

#[derive(Serialize)]
struct OpenInput<'a> {
    space_name: &'a str,
    target_url: &'a str,
    task_space_id_hint: Option<i64>,
    page_label_hint: Option<&'a str>,
}

#[derive(Serialize)]
struct SubmitInput<'a> {
    task_space_id: i64,
    page_label: &'a str,
    expected_url: &'a str,
    model: &'a str,
    menu_matchers: &'a [&'a str],
    prompt: &'a str,
}

#[derive(Serialize)]
struct ProbeInput<'a> {
    task_space_id: i64,
    page_label: &'a str,
    expected_url: Option<&'a str>,
}

#[derive(Serialize)]
struct StopInput<'a> {
    task_space_id: i64,
    page_label: &'a str,
    expected_conversation_url: Option<&'a str>,
}

const DOM_HELPERS_JS: &str = r#"
function extractProbe() {
  const visible = (el) => !!el && el.getClientRects().length > 0;
  const editor = document.querySelector('rich-textarea .ql-editor[contenteditable="true"], [role="textbox"][contenteditable="true"]');
  const loginButton = [...document.querySelectorAll('a[href*="accounts.google.com"], button, a')]
    .some(el => visible(el) && /^(ログイン|Sign in)$/i.test((el.innerText || '').trim()));
  const loginDetected = location.hostname === 'accounts.google.com'
    || [...document.querySelectorAll('a[href*="accounts.google.com/ServiceLogin"]')].some(visible)
    || loginButton;
  const limitNode = [...document.querySelectorAll('[role="alert"], .mat-mdc-snack-bar-container, .error-container')]
    .find(el => visible(el) && /usage limit|reached your limit|利用上限|上限に達しました|try again later|しばらくしてから/i.test(el.innerText || ''));
  const stopBtn = [...document.querySelectorAll('button[aria-label]')]
    .find(b => visible(b) && /回答を停止|生成を停止|停止|Stop response|Stop generating|Stop/i.test(b.getAttribute('aria-label') || ''));
  const modeBtn = [...document.querySelectorAll('button')]
    .find(b => visible(b) && /モード選択|mode|model/i.test((b.getAttribute('aria-label') || '') + ' ' + (b.innerText || '')));
  const userNodes = [...document.querySelectorAll('user-query, [data-message-author-role="user"]')];
  const lastUserText = userNodes.length ? (userNodes[userNodes.length - 1].innerText || '').trim() : '';
  const modelNodes = [...document.querySelectorAll('model-response')];
  const modelTexts = modelNodes.map(node => {
    const body = node.querySelector('.markdown, [data-message-author-role="model"], message-content');
    return ((body || node).innerText || '').trim();
  });
  const latestModelText = modelTexts.length ? modelTexts[modelTexts.length - 1] : '';
  return {
    url: location.href,
    login_detected: loginDetected,
    usage_limit_text: limitNode ? (limitNode.innerText || '').trim().slice(0, 200) : null,
    responding: !!stopBtn,
    has_editor: !!editor && visible(editor),
    user_turns: userNodes.length,
    last_user_text: lastUserText.slice(0, 500),
    model_turns: modelNodes.length,
    latest_model_text: latestModelText,
    current_mode: modeBtn ? ((modeBtn.innerText || modeBtn.getAttribute('aria-label') || '').trim() || null) : null,
    dom_issue: null
  };
}
function urlsCompatible(expected, actual) {
  if (!expected) return true;
  const strip = (u) => String(u || '').split(/[?#]/)[0].replace(/\/+$/, '');
  const e = strip(expected);
  const a = strip(actual);
  if (e === a) return true;
  if (e.endsWith('/app') && a.includes('/app/')) return true;
  return false;
}
"#;

/// Opens or resumes the thread's Gemini Web page and probes its DOM state.
pub async fn open_and_probe(
    bin: &Path,
    target_url: &str,
    task_space_id_hint: Option<i64>,
    page_label_hint: Option<&str>,
) -> Result<PageProbe, BlockedReason> {
    let input = serde_json::to_string(&OpenInput {
        space_name: TASK_SPACE_NAME,
        target_url,
        task_space_id_hint,
        page_label_hint,
    })
    .map_err(|e| BlockedReason::BrowserUnavailable {
        detail: e.to_string(),
    })?;

    let script = format!(
        r#"const INPUT = {input};
{DOM_HELPERS_JS}
const spaces = await listTaskSpaces();
let entry = INPUT.task_space_id_hint != null ? spaces.find(s => s.id === INPUT.task_space_id_hint) : undefined;
if (!entry) entry = spaces.find(s => s.name === INPUT.space_name);
const task = !entry
  ? await taskSpace(INPUT.space_name)
  : entry.ownership === "user"
    ? await claimTaskSpace(entry.id)
    : entry.ownership === "agentDelegatedToUser"
      ? await takeOverTaskSpace(entry.id)
      : await taskSpace(entry.id);

const pages = await task.pages();
let page = INPUT.page_label_hint ? pages.find(p => p.label === INPUT.page_label_hint) : undefined;
if (!page) {{
  const tabs = await task.tabs();
  const matchingTab = tabs.find(t => urlsCompatible(INPUT.target_url, t.url));
  if (matchingTab) {{
    page = matchingTab.label ? task.page(matchingTab.label) : await task.adopt(matchingTab.page);
  }} else if (pages.length === 0 && tabs.length > 0) {{
    page = await task.adopt(tabs[0].page);
  }} else if (pages.length > 0) {{
    const p1 = pages[0];
    const p1Url = await p1.url().catch(() => "");
    if (!p1Url || p1Url === "about:blank" || urlsCompatible(INPUT.target_url, p1Url)) {{
      page = p1;
    }} else {{
      page = await task.newPage();
    }}
  }} else {{
    page = await task.newPage();
  }}
}}

const curUrl = await page.url().catch(() => "");
if (!urlsCompatible(INPUT.target_url, curUrl)) {{
  await page.goto(INPUT.target_url, {{ timeout: 25000 }});
}}
await page.waitForSelector('rich-textarea .ql-editor[contenteditable="true"], [role="textbox"][contenteditable="true"], a[href*="accounts.google.com/ServiceLogin"]', {{ timeout: 12000 }}).catch(() => {{}});
const probe = await page.evaluate(extractProbe);
console.log({marker} + JSON.stringify({{ task_space_id: task.spaceId, page_label: page.label, ...probe }}));
"#,
        marker =
            serde_json::to_string(RPC_MARKER).unwrap_or_else(|_| "\"__T3_GEMINI_WEB__:\"".into()),
    );

    run_ego_rpc(bin, TurnStage::Opening, &script).await
}

/// Selects the requested Gemini Web model (when needed) and submits `prompt`.
pub async fn select_model_and_submit(
    bin: &Path,
    task_space_id: i64,
    page_label: &str,
    expected_url: &str,
    model: GeminiWebModel,
    prompt: &str,
) -> Result<SubmitResponse, BlockedReason> {
    let input = serde_json::to_string(&SubmitInput {
        task_space_id,
        page_label,
        expected_url,
        model: model.as_str(),
        menu_matchers: model.menu_matchers(),
        prompt,
    })
    .map_err(|e| BlockedReason::BrowserUnavailable {
        detail: e.to_string(),
    })?;

    let script = format!(
        r#"const INPUT = {input};
{DOM_HELPERS_JS}
const task = await taskSpace(INPUT.task_space_id);
const page = task.page(INPUT.page_label);
const curUrl = await page.url();
if (!urlsCompatible(INPUT.expected_url, curUrl)) {{
  throw new Error("conversation URL mismatch before submit: " + curUrl);
}}

if (INPUT.model !== "auto") {{
  const modeMatch = await page.evaluate((matchers) => {{
    const visible = (el) => !!el && el.getClientRects().length > 0;
    const btn = [...document.querySelectorAll('button')]
      .find(b => visible(b) && /モード選択|mode|model/i.test((b.getAttribute('aria-label') || '') + ' ' + (b.innerText || '')));
    if (!btn) return {{ found: false, already: false }};
    const label = ((btn.innerText || '') + ' ' + (btn.getAttribute('aria-label') || '')).toLowerCase();
    const already = matchers.some(m => label.includes(m.toLowerCase()));
    if (!already) btn.click();
    return {{ found: true, already }};
  }}, INPUT.menu_matchers);
  if (modeMatch.found && !modeMatch.already) {{
    await page.waitForTimeout(350);
    const clicked = await page.evaluate((matchers) => {{
      const visible = (el) => !!el && el.getClientRects().length > 0;
      const items = [...document.querySelectorAll('[role="menuitem"], [role="menuitemradio"], [role="option"], .mat-mdc-menu-item, button')]
        .filter(el => visible(el) && el.closest('[role="menu"], .mat-mdc-menu-panel, .cdk-overlay-pane'));
      const target = items.find(el => {{
        const txt = ((el.innerText || '') + ' ' + (el.getAttribute('aria-label') || '')).toLowerCase();
        return matchers.some(m => txt.includes(m.toLowerCase()));
      }});
      if (!target) return false;
      target.click();
      return true;
    }}, INPUT.menu_matchers);
    if (!clicked) {{
      throw new Error("mode option not found for " + INPUT.model);
    }}
    await page.waitForTimeout(250);
  }}
}}

const editorSelector = 'rich-textarea .ql-editor[contenteditable="true"], [role="textbox"][contenteditable="true"]';
await page.waitForSelector(editorSelector, {{ state: "visible", timeout: 8000 }});
try {{
  await page.fill(editorSelector, INPUT.prompt);
}} catch {{
  await page.focus(editorSelector);
  await page.keyboard.insertText(INPUT.prompt);
}}
await page.waitForTimeout(150);

const sendSel = await page.evaluate(() => {{
  const visible = (el) => !!el && el.getClientRects().length > 0;
  const btn = [...document.querySelectorAll('button[aria-label]')]
    .find(b => visible(b) && !b.disabled && /プロンプトを送信|送信|Send message|Send/i.test(b.getAttribute('aria-label') || ''));
  if (!btn) return null;
  return btn.getAttribute('aria-label');
}});
if (!sendSel) {{
  throw new Error("send button not found or disabled");
}}
await page.click(`button[aria-label="${{sendSel.replace(/"/g, '\\"')}}"]`, {{ label: "Send prompt to Gemini Web" }});
await page.waitForTimeout(600);
const probe = await page.evaluate(extractProbe);
console.log({marker} + JSON.stringify({{
  url: probe.url,
  submitted: true,
  user_turns: probe.user_turns,
  model_turns: probe.model_turns,
  responding: probe.responding,
  latest_model_text: probe.latest_model_text,
  dom_issue: probe.dom_issue
}}));
"#,
        marker =
            serde_json::to_string(RPC_MARKER).unwrap_or_else(|_| "\"__T3_GEMINI_WEB__:\"".into()),
    );

    run_ego_rpc(bin, TurnStage::Submitting, &script).await
}

/// Re-reads the active page DOM after an uncertain submission error.
pub async fn reconcile_submission(
    bin: &Path,
    task_space_id: i64,
    page_label: &str,
    expected_url: &str,
) -> Result<PageProbe, BlockedReason> {
    probe_existing_page(
        bin,
        TurnStage::ReconcilingSubmission,
        task_space_id,
        page_label,
        Some(expected_url),
    )
    .await
}

/// Polls the current Gemini Web response without modifying the page.
pub async fn poll_response(
    bin: &Path,
    task_space_id: i64,
    page_label: &str,
    expected_url: Option<&str>,
) -> Result<PageProbe, BlockedReason> {
    probe_existing_page(
        bin,
        TurnStage::StreamingResponse,
        task_space_id,
        page_label,
        expected_url,
    )
    .await
}

async fn probe_existing_page(
    bin: &Path,
    stage: TurnStage,
    task_space_id: i64,
    page_label: &str,
    expected_url: Option<&str>,
) -> Result<PageProbe, BlockedReason> {
    let input = serde_json::to_string(&ProbeInput {
        task_space_id,
        page_label,
        expected_url,
    })
    .map_err(|e| BlockedReason::BrowserUnavailable {
        detail: e.to_string(),
    })?;

    let script = format!(
        r#"const INPUT = {input};
{DOM_HELPERS_JS}
const task = await taskSpace(INPUT.task_space_id);
const page = task.page(INPUT.page_label);
const probe = await page.evaluate(extractProbe);
console.log({marker} + JSON.stringify({{ task_space_id: task.spaceId, page_label: page.label, ...probe }}));
"#,
        marker =
            serde_json::to_string(RPC_MARKER).unwrap_or_else(|_| "\"__T3_GEMINI_WEB__:\"".into()),
    );

    run_ego_rpc(bin, stage, &script).await
}

/// Stops generation ONLY if the target page still points at `expected_conversation_url`.
pub async fn stop_generation(
    bin: &Path,
    task_space_id: i64,
    page_label: &str,
    expected_conversation_url: Option<&str>,
) -> Result<StopResponse, BlockedReason> {
    let canonical_expected = expected_conversation_url.and_then(canonical_conversation_url);
    let expected_ref = canonical_expected.as_deref().or(expected_conversation_url);
    let input = serde_json::to_string(&StopInput {
        task_space_id,
        page_label,
        expected_conversation_url: expected_ref,
    })
    .map_err(|e| BlockedReason::BrowserUnavailable {
        detail: e.to_string(),
    })?;

    let script = format!(
        r#"const INPUT = {input};
{DOM_HELPERS_JS}
const task = await taskSpace(INPUT.task_space_id);
const page = task.page(INPUT.page_label);
const curUrl = await page.url();
if (INPUT.expected_conversation_url && !urlsCompatible(INPUT.expected_conversation_url, curUrl)) {{
  console.log({marker} + JSON.stringify({{ stopped: false, reason: "conversation_mismatch", url: curUrl }}));
}} else {{
  const stopLabel = await page.evaluate(() => {{
    const visible = (el) => !!el && el.getClientRects().length > 0;
    const btn = [...document.querySelectorAll('button[aria-label]')]
      .find(b => visible(b) && /回答を停止|生成を停止|停止|Stop response|Stop generating|Stop/i.test(b.getAttribute('aria-label') || ''));
    return btn ? btn.getAttribute('aria-label') : null;
  }});
  if (!stopLabel) {{
    console.log({marker} + JSON.stringify({{ stopped: false, reason: "not_responding", url: curUrl }}));
  }} else {{
    await page.click(`button[aria-label="${{stopLabel.replace(/"/g, '\\"')}}"]`, {{ label: "Stop Gemini Web response" }});
    console.log({marker} + JSON.stringify({{ stopped: true, reason: null, url: curUrl }}));
  }}
}}
"#,
        marker =
            serde_json::to_string(RPC_MARKER).unwrap_or_else(|_| "\"__T3_GEMINI_WEB__:\"".into()),
    );

    run_ego_rpc(bin, TurnStage::Stopped, &script).await
}

async fn run_ego_rpc<T: for<'de> Deserialize<'de>>(
    bin: &Path,
    stage: TurnStage,
    script: &str,
) -> Result<T, BlockedReason> {
    let _lock = acquire_browser_lock().await?;

    let mut cmd = Command::new(bin);
    cmd.arg("nodejs")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| BlockedReason::BrowserUnavailable {
        detail: format!("failed to spawn {}: {e}", bin.display()),
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(script.as_bytes()).await.map_err(|e| {
            BlockedReason::BrowserUnavailable {
                detail: format!("failed to write script stdin: {e}"),
            }
        })?;
    }

    let output = timeout(RPC_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| BlockedReason::DomChanged {
            stage,
            detail: format!("ego-browser timed out after {}s", RPC_TIMEOUT.as_secs()),
        })?
        .map_err(|e| BlockedReason::BrowserUnavailable {
            detail: format!("ego-browser wait failed: {e}"),
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        let combined = if stderr.trim().is_empty() {
            stdout.as_ref()
        } else {
            stderr.as_ref()
        };
        return Err(classify_ego_error(stage, combined));
    }

    let json_line = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(RPC_MARKER))
        .ok_or_else(|| BlockedReason::DomChanged {
            stage,
            detail: format!(
                "missing RPC output marker from ego-browser (stdout={})",
                stdout.chars().take(160).collect::<String>()
            ),
        })?;

    serde_json::from_str::<T>(json_line).map_err(|e| BlockedReason::DomChanged {
        stage,
        detail: format!("invalid JSON from ego-browser: {e}"),
    })
}
