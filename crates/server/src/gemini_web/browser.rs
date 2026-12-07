//! Ego Lite (`ego-browser`) subprocess bridge for Gemini Web.

use super::state::{
    BlockedReason, GeminiWebEffort, GeminiWebModel, PageProbe, TurnStage,
    canonical_conversation_url, classify_ego_error,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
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
    busy_page_labels: &'a [String],
}

#[derive(Serialize)]
struct SubmitInput<'a> {
    task_space_id: i64,
    page_label: &'a str,
    expected_url: &'a str,
    model: &'a str,
    menu_matchers: &'a [&'a str],
    effort: Option<&'a str>,
    effort_matchers: &'a [&'a str],
    prompt: &'a str,
    image_paths: &'a [PathBuf],
    image_mime_types: &'a [String],
    image_sizes: &'a [u64],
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
  const modeBtn = document.querySelector('button[data-test-id="bard-mode-menu-button"]')
    || [...document.querySelectorAll('button')]
      .find(b => visible(b) && /モード選択|mode|model/i.test((b.getAttribute('aria-label') || '') + ' ' + (b.innerText || '')));
  const userNodes = [...document.querySelectorAll('user-query, [data-message-author-role="user"]')];
  const lastUserText = userNodes.length ? (userNodes[userNodes.length - 1].innerText || '').trim() : '';
  const modelNodes = [...document.querySelectorAll('model-response')];
  const modelTexts = modelNodes.map(node => {
    const body = node.querySelector('.markdown, [data-message-author-role="model"], message-content');
    return ((body || node).innerText || '').trim();
  });
  const latestModelText = modelTexts.length ? modelTexts[modelTexts.length - 1] : '';
  const latestCodeBlocks = modelNodes.length
    ? [...modelNodes[modelNodes.length - 1].querySelectorAll('code-block')].map(cb => ((cb.querySelector('code') || cb).innerText || '').trim())
    : [];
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
    latest_code_blocks: latestCodeBlocks,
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
    busy_page_labels: &[String],
) -> Result<PageProbe, BlockedReason> {
    let input = serde_json::to_string(&OpenInput {
        space_name: TASK_SPACE_NAME,
        target_url,
        task_space_id_hint,
        page_label_hint,
        busy_page_labels,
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

// Opening needs an exact URL: `/app` starts a new chat, so a tab left on
// `/app/<id>` by another thread must not be reused for it.
const sameUrl = (a, b) => {{
  const strip = (u) => String(u || '').split(/[?#]/)[0].replace(/\/+$/, '');
  return strip(a) === strip(b);
}};
// The task space has a fixed page budget, so reuse any tab no other active turn
// is using before opening a new one.
const busy = new Set(INPUT.busy_page_labels);
const free = (await task.tabs()).filter(t => !t.label || !busy.has(t.label));
const blank = (u) => !u || u === "about:blank" || u.startsWith("chrome://newtab");
const chosen = free.find(t => INPUT.page_label_hint && t.label === INPUT.page_label_hint)
  || free.find(t => sameUrl(INPUT.target_url, t.url))
  || free.find(t => blank(t.url))
  || free[0];
const page = !chosen
  ? await task.newPage()
  : chosen.label ? task.page(chosen.label) : await task.adopt(chosen.page);

const curUrl = await page.url().catch(() => "");
if (!sameUrl(INPUT.target_url, curUrl)) {{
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

/// Selects the requested Gemini Web model/effort (when needed) and submits `prompt`.
#[allow(clippy::too_many_arguments)]
pub async fn select_model_and_submit(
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
) -> Result<SubmitResponse, BlockedReason> {
    let effort_str = effort.map(GeminiWebEffort::as_str);
    let effort_matchers = effort.map_or(&[][..], GeminiWebEffort::menu_matchers);
    let input = serde_json::to_string(&SubmitInput {
        task_space_id,
        page_label,
        expected_url,
        model: model.as_str(),
        menu_matchers: model.menu_matchers(),
        effort: effort_str,
        effort_matchers,
        prompt,
        image_paths,
        image_mime_types,
        image_sizes,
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

const findAndClickModeButton = async () => {{
  const state = await page.evaluate((matchers) => {{
    const visible = (el) => !!el && el.getClientRects().length > 0;
    const btn = document.querySelector('button[data-test-id="bard-mode-menu-button"]')
      || [...document.querySelectorAll('button')]
        .find(b => visible(b) && /モード選択|mode|model/i.test((b.getAttribute('aria-label') || '') + ' ' + (b.innerText || '')));
    if (!btn) return {{ found: false, already: false }};
    const label = ((btn.innerText || '') + ' ' + (btn.getAttribute('aria-label') || '')).toLowerCase();
    const already = matchers.some(m => label.includes(m.toLowerCase()));
    return {{ found: true, already }};
  }}, INPUT.menu_matchers);
  return state;
}};

const openModeMenu = async () => {{
  const opened = await page.evaluate(() => {{
    const visible = (el) => !!el && el.getClientRects().length > 0;
    if (document.querySelector('.cdk-overlay-pane [role="menuitemradio"], .cdk-overlay-pane [role="menuitem"]')) {{
      return true;
    }}
    const btn = document.querySelector('button[data-test-id="bard-mode-menu-button"]')
      || [...document.querySelectorAll('button')]
        .find(b => visible(b) && /モード選択|mode|model/i.test((b.getAttribute('aria-label') || '') + ' ' + (b.innerText || '')));
    if (!btn) return false;
    btn.click();
    return true;
  }});
  if (opened) await page.waitForTimeout(350);
  return opened;
}};

const closeMenuIfOpen = async () => {{
  const hasOverlay = await page.evaluate(() => {{
    const visible = (el) => !!el && el.getClientRects().length > 0;
    return [...document.querySelectorAll('.cdk-overlay-pane [role="menuitemradio"], .cdk-overlay-pane [role="menuitem"], [role="menu"]')].some(visible);
  }});
  if (hasOverlay) {{
    await page.keyboard.press('Escape');
    await page.waitForTimeout(150);
  }}
}};

const modeState = await findAndClickModeButton();
if (modeState.found && !modeState.already) {{
  await openModeMenu();
  const picked = await page.evaluate((matchers) => {{
    const visible = (el) => !!el && el.getClientRects().length > 0;
    const items = [...document.querySelectorAll('[role="menuitemradio"], [role="menuitem"], [role="option"], gem-menu-item, .mat-mdc-menu-item, button')]
      .filter(el => visible(el) && el.closest('[role="menu"], .mat-mdc-menu-panel, .cdk-overlay-pane'));
    const target = items.find(el => {{
      const txt = ((el.innerText || '') + ' ' + (el.getAttribute('aria-label') || '')).toLowerCase();
      return matchers.some(m => txt.includes(m.toLowerCase()));
    }});
    if (!target) return {{ ok: false, selected: false }};
    const selected = target.getAttribute('aria-checked') === 'true' || target.classList.contains('selected');
    if (!selected) target.click();
    return {{ ok: true, selected }};
  }}, INPUT.menu_matchers);
  if (!picked.ok) {{
    await closeMenuIfOpen();
    throw new Error("mode option not found for " + INPUT.model);
  }}
  await page.waitForTimeout(250);
}}

if (INPUT.effort) {{
  const opened = await openModeMenu();
  if (opened) {{
    const thinkTrigger = await page.evaluate(() => {{
      const visible = (el) => !!el && el.getClientRects().length > 0;
      const el = document.querySelector('.cdk-overlay-pane gem-menu-item[value="thinking_level"]')
        || [...document.querySelectorAll('.cdk-overlay-pane [role="menuitem"], [role="menu"] [role="menuitem"]')]
          .find(item => visible(item) && /思考レベル|Thinking level/i.test(item.innerText || ''));
      if (!el || !visible(el)) return {{ found: false, disabled: false }};
      const disabled = el.getAttribute('aria-disabled') === 'true' || el.hasAttribute('disabled') || el.classList.contains('disabled');
      if (!disabled) el.click();
      return {{ found: true, disabled }};
    }});
    if (!thinkTrigger.found || thinkTrigger.disabled) {{
      await closeMenuIfOpen();
      if (INPUT.model !== "auto") {{
        throw new Error("thinking level menu unavailable for " + INPUT.model);
      }}
    }} else {{
      await page.waitForTimeout(350);
      const effortPicked = await page.evaluate((matchers) => {{
        const visible = (el) => !!el && el.getClientRects().length > 0;
        const lowered = matchers.map(m => m.toLowerCase());
        const items = [...document.querySelectorAll('.cdk-overlay-pane [role="menuitemradio"], .cdk-overlay-pane [role="menuitem"], .cdk-overlay-pane [role="option"], .cdk-overlay-pane gem-menu-item')]
          .filter(visible);
        const target = items.find(el => {{
          const firstLine = (el.innerText || '').trim().split('\n')[0].trim().toLowerCase();
          return lowered.includes(firstLine);
        }});
        if (!target) return {{ ok: false }};
        const selected = target.getAttribute('aria-checked') === 'true' || target.classList.contains('selected');
        if (!selected) target.click();
        return {{ ok: true }};
      }}, INPUT.effort_matchers);
      if (!effortPicked.ok) {{
        await closeMenuIfOpen();
        throw new Error("thinking level option not found for " + INPUT.effort);
      }}
      await page.waitForTimeout(250);
    }}
  }}
}}
await closeMenuIfOpen();

if (INPUT.image_paths.length) {{
  const imageInputSelector = 'input[type="file"][accept*="image"]';
  await page.setInputFiles(imageInputSelector, INPUT.image_paths);
  const selectedNames = await page.evaluate((selector) => {{
    const input = document.querySelector(selector);
    return input ? [...input.files].map(file => ({{ name: file.name, type: file.type, size: file.size }})) : null;
  }}, imageInputSelector);
  const expectedNames = INPUT.image_paths.map(path => path.split(/[\\/]/).pop());
  if (!selectedNames || selectedNames.length !== expectedNames.length
      || INPUT.image_mime_types.length !== expectedNames.length
      || INPUT.image_sizes.length !== expectedNames.length
      || expectedNames.some((name, index) => selectedNames[index].name !== name
        || selectedNames[index].type !== INPUT.image_mime_types[index]
        || selectedNames[index].size !== INPUT.image_sizes[index])) {{
    throw new Error("Gemini image attachment was not prepared");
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
const editorFilled = await page.evaluate((sel) => {{
  const el = document.querySelector(sel);
  return !!el && (el.innerText || '').trim().length > 0;
}}, editorSelector);
if (!editorFilled) {{
  await page.focus(editorSelector);
  await page.keyboard.insertText(INPUT.prompt);
}}

if (INPUT.image_paths.length) {{
  const expectedNames = INPUT.image_paths.map(path => path.split(/[\\/]/).pop());
  await page.waitForFunction((selectors) => {{
    const visible = (el) => !!el && el.getClientRects().length > 0;
    const input = document.querySelector(selectors.imageInputSelector);
    const editor = document.querySelector(selectors.editorSelector);
    if (!input || !editor || !input.files || input.files.length !== selectors.expectedNames.length) return false;

    let composer = input;
    while (composer && !composer.contains(editor)) composer = composer.parentElement;
    if (!composer || composer === document.body || composer === document.documentElement) return false;

    const attachmentNodes = [...composer.querySelectorAll('img, [aria-label], [title], [role="listitem"]')]
      .filter(visible);
    const hasNamedAttachments = selectors.expectedNames.every(name => attachmentNodes.some(el =>
      [el.getAttribute('aria-label'), el.getAttribute('title'), el.getAttribute('alt'), el.innerText]
        .some(value => value && value.trim() === name)));
    const previews = [...composer.querySelectorAll('img')]
      .filter(img => visible(img) && (img.currentSrc || img.src || '').startsWith('blob:'));
    const hasImagePreviews = previews.length >= selectors.expectedNames.length;
    const uploading = composer.querySelector('[aria-busy="true"], [role="progressbar"], [data-uploading="true"]');
    const sendEnabled = [...composer.querySelectorAll('button')].some(button => visible(button)
      && !button.disabled
      && (button.classList.contains('send-button')
        || /プロンプトを送信|送信|Send message|Send/i.test(button.getAttribute('aria-label') || '')));
    return !uploading && (hasNamedAttachments || hasImagePreviews) && sendEnabled;
  }}, {{
    imageInputSelector: 'input[type="file"][accept*="image"]',
    editorSelector,
    expectedNames
  }}, {{ timeout: 10000 }});
}}

let sendTarget = null;
for (let attempt = 0; attempt < 16; attempt++) {{
  sendTarget = await page.evaluate(() => {{
    const visible = (el) => !!el && el.getClientRects().length > 0;
    const byClass = document.querySelector('button.send-button:not([disabled])');
    if (byClass && visible(byClass)) {{
      return {{ kind: 'class', aria: byClass.getAttribute('aria-label') || null }};
    }}
    const btn = [...document.querySelectorAll('button[aria-label]')]
      .find(b => visible(b) && !b.disabled && /プロンプトを送信|送信|Send message|Send/i.test(b.getAttribute('aria-label') || ''));
    if (btn) {{
      return {{ kind: 'aria', aria: btn.getAttribute('aria-label') }};
    }}
    return null;
  }});
  if (sendTarget) break;
  await page.waitForTimeout(150);
}}
if (!sendTarget) {{
  throw new Error("send button not found or disabled");
}}
// Gemini shows the user turn optimistically and can roll it back into the
// composer, e.g. right after the previous answer finished. Delivery counts
// only once the composer is empty and the model has started answering.
const counts = (sel) => ({{
  users: document.querySelectorAll('user-query, [data-message-author-role="user"]').length,
  models: document.querySelectorAll('model-response').length,
  draft: ((document.querySelector(sel) || {{}}).innerText || '').trim().length,
  responding: [...document.querySelectorAll('button[aria-label]')]
    .some(b => b.getClientRects().length > 0 && /回答を停止|生成を停止|Stop response|Stop generating/i.test(b.getAttribute('aria-label') || '')),
}});
const before = await page.evaluate(counts, editorSelector);
let delivered = false;
for (let attempt = 0; attempt < 2 && !delivered; attempt++) {{
  if (attempt > 0) {{
    await page.waitForTimeout(2000);
    const draft = await page.evaluate(counts, editorSelector);
    if (draft.draft === 0) break;
  }}
  if (sendTarget.aria) {{
    await page.click(`button[aria-label="${{sendTarget.aria.replace(/"/g, '\\"')}}"]`, {{ label: "Send prompt to Gemini Web" }});
  }} else {{
    await page.click('button.send-button:not([disabled])', {{ label: "Send prompt to Gemini Web" }});
  }}
  delivered = await page.waitForFunction(
    ([sel, base]) => {{
      const users = document.querySelectorAll('user-query, [data-message-author-role="user"]').length;
      const models = document.querySelectorAll('model-response').length;
      const draft = ((document.querySelector(sel) || {{}}).innerText || '').trim().length;
      const responding = [...document.querySelectorAll('button[aria-label]')]
        .some(b => b.getClientRects().length > 0 && /回答を停止|生成を停止|Stop response|Stop generating/i.test(b.getAttribute('aria-label') || ''));
      return users > base.users && draft === 0 && (responding || models > base.models);
    }},
    [editorSelector, before],
    {{ timeout: 8000 }}
  ).then(() => true, () => false);
}}
if (!delivered) {{
  const alertText = await page.evaluate(() => [...document.querySelectorAll('[role="alert"], .mat-mdc-snack-bar-container')]
    .filter(a => a.getClientRects().length > 0).map(a => (a.innerText || '').trim()).join(' ').slice(0, 200));
  throw new Error("prompt was not sent: " + (alertText || "Gemini did not start answering after clicking send"));
}}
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

fn extract_rpc_marker_line<'a>(stdout: &'a str, stderr: &'a str) -> Option<&'a str> {
    stdout
        .lines()
        .rev()
        .chain(stderr.lines().rev())
        .find_map(|line| line.strip_prefix(RPC_MARKER))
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

    let json_line =
        extract_rpc_marker_line(&stdout, &stderr).ok_or_else(|| BlockedReason::DomChanged {
            stage,
            detail: format!(
                "missing RPC output marker from ego-browser (stdout={:?}, stderr={:?})",
                stdout.chars().take(120).collect::<String>(),
                stderr.chars().take(120).collect::<String>(),
            ),
        })?;

    serde_json::from_str::<T>(json_line).map_err(|e| BlockedReason::DomChanged {
        stage,
        detail: format!("invalid JSON from ego-browser: {e}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rpc_marker_from_stdout_or_stderr() {
        let payload = r#"{"url":"https://gemini.google.com/app"}"#;
        let line = format!("{RPC_MARKER}{payload}");
        assert_eq!(extract_rpc_marker_line(&line, ""), Some(payload));
        assert_eq!(extract_rpc_marker_line("", &line), Some(payload));
        assert_eq!(extract_rpc_marker_line("noise", "other"), None);
    }

    #[tokio::test]
    #[ignore = "requires live Ego Lite (ego-browser) binary"]
    async fn live_ego_browser_open_and_probe_smoke() {
        let bin = t3_core::ServerConfig::default()
            .resolved_ego_browser_bin()
            .expect("ego-browser not found");
        let probe = open_and_probe(&bin, "https://gemini.google.com/app", None, None, &[])
            .await
            .expect("live open_and_probe should succeed");
        assert!(probe.url.contains("gemini.google.com/app"));
        assert!(probe.has_editor);
        println!("LIVE_PROBE: {probe:?}");
    }
}
