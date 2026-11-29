// t3code-rs web UI — vanilla ES modules (no build step, zero external requests).
import {
  $, $$, h, ls, svgNode, iconEl, hydrateIcons, ibtn,
  IS_MAC, kbd, fmtAgo, fmtDur, fmtBytes, fmtNum, fmtTok, fmtCompact, fmtShare, fmtUsd, 
  debounce, clip, oneLine, isCoarse,
  cleanTitle, pstr, toast, copyText, isDesktop, ipc, wireDesktop,
  PROVIDER_FALLBACK, provLabel, provDot, TIERS, EFFORT_FALLBACK, STATUS_LABEL,
  MODES, MODE_LABEL, MODE_HINT, TERMINAL_RUN, isBusy, authLabel, THEMES, resolveTheme,
} from './js/util.js';
import {
  U_PERIODS, U_METRICS, U_KINDS, uId, uSum, normalizeUsage, uText, normalizeLimits,
  LIMIT_CRITICAL, limitIsReset, limitIsOut, fmtLeft, fmtDurationJa, fmtResetIn, fmtResetAt,
  limitSource, limitState, bucketTick, bucketTitle, rangeText, niceScale, monotonePath, axisMarks,
} from './js/usage-data.js';
import { createTimelineView } from './js/timeline-view.js';
import { wireRailResizer } from './js/rail.js';
import {
  ctxSection,
} from './js/context-ui.js';
import { loadShellHistory } from './js/commands.js';
import {
  createGenerationFence, createNotificationGate,
} from './js/ui-guards.js';
import {
  threadCmp, searchTerms, groupHits,
  normalizeMonitor, limitsSummaryData, isWorktreeChild,
} from './js/thread-helpers.js';
import { createSwarmPanel } from './js/swarm-panel.js';
import { createApiClient } from './js/api-client.js';
import { createOverlays } from './js/ui-overlays.js';
import { createWsClient } from './js/ws-client.js';
import { createDiffPanel } from './js/diff-panel.js';
import { createContextPanel } from './js/context-panel.js';
import { createSidebarView } from './js/sidebar-view.js';
import { createComposerShell } from './js/composer-shell.js';

// ───────────────────────── state ─────────────────────────
const S = {
  meta: null,
  pauseAll: false,
  providers: [],
  projects: [],
  projectId: ls.get('t3.project', ''),
  threads: [],
  showArchived: ls.get('t3.archived', '0') === '1',
  threadId: null,
  detail: null,           // { thread, runs, items, children, handoffs, attachments }
  live: new Map(),        // threadId -> { runId, assistant, reasoning }
  pending: new Map(),     // threadId -> PendingRequest[]
  showKids: ls.get('t3.kids', '0') === '1', // unfold delegated / forked children by default
  kidsOpen: new Map(),    // thread id -> explicit fold state chosen by the user
  collapsedProjects: new Set(ls.json('t3.pcollapsed', [])),
  expandedProjects: new Set(), // projects showing all threads
  showEmpty: ls.get('t3.pempty', '0') === '1', // unfold the "no threads" project group
  expandedMsgs: new Set(), // long user messages the reader unfolded
  loadingOlder: null, // thread id whose older page is being fetched
  behavior: ls.get('t3.behavior', '') === 'queue' ? 'queue' : 'steer',
  atts: [],               // composer attachments
  drafts: new Map(),      // threadId | 'new' -> { text, atts }
  // composer selection. isolation applies only when a new thread is created.
  compose: { sel: null, mode: 'approval-required', plan: false, isolation: 'shared', baseRef: '' },
  heroSel: ls.json('t3.sel', null),
  optimistic: [],
  stick: true,
  rail: (() => {
    const saved = ls.get('t3.rail', null);
    if (saved === 'none' || saved === '') return null;
    if (['context', 'diff', 'swarm'].includes(saved)) return saved;
    return innerWidth > 1180 ? 'context' : null;
  })(), // which panel owns the right rail
  swarms: new Map(),      // threadId -> SwarmBoardSnapshot
  liveUsage: new Map(),   // threadId -> { runId, context_tokens, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens }
  diffStat: null,         // { threadId, add, del, files }
  diffData: null,         // { threadId, data }
  diffError: null,        // { threadId, message }
  parentDiff: null,       // { parentId, childId, branch, data } while showing a parent↔child diff
  diffScope: ls.get('t3.diffScope', 'all') === 'latest' ? 'latest' : 'all',
  ignoreWs: ls.get('t3.ws', '1') !== '0',
  dbStats: null,
  usage: { days: 7, metric: 'cost', tab: 'model', hidden: new Set(), cache: new Map(), errors: new Map(), pending: new Map(), refreshing: new Set(), onchange: null },
  limits: { data: null, error: '', pending: null, refreshing: false, redeeming: false, fetchedAt: 0, onchange: null },
  subscribed: new Set(),
  ws: null, wsOk: false,
  token: ls.get('t3.token', ''),
  theme: ls.get('t3.theme', 'system'),
  shellHistory: loadShellHistory(ls),
  workspaceMeta: new Map(), // projectId -> { commands, files } (GET workspace-meta, cached)
};

// Wave 1 (P0-2 / P1-2 / P1-3): pure guards from web/js/ui-guards.js; app.js only wires them in.
const uiFence = createGenerationFence();
const notifyGate = createNotificationGate();

const threadById = (id) => S.threads.find((t) => t.id === id) || (S.detail?.thread?.id === id ? S.detail.thread : null)
  || S.detail?.children?.find((t) => t.id === id) || null;
const curThread = () => S.detail?.thread || null;
/** 'rate-limited' はサイドバー・タイムライン・モニターすべてで「制限中」と表示する。 */
const statusLabel = (st) => (st === 'rate-limited' ? '制限中' : (STATUS_LABEL[st] || st));
const projectById = (id) => S.projects.find((p) => p.id === id) || null;
const projectTitle = (id) => projectById(id)?.title || '';

const providerInfo = (id) => S.providers.find((x) => x.provider === id) || null;
const findModelSpec = (sel) => providerInfo(sel?.provider)?.models?.find((m) => m.id === sel.model) || null;
const modelLabel = (sel) => findModelSpec(sel)?.label || sel?.model || 'モデル未選択';
const tierNum = (spec) => { const m = /tier(\d)/.exec(spec?.tier || ''); return m ? Number(m[1]) : null; };
function effortLevels(sel) {
  const spec = findModelSpec(sel);
  return spec ? spec.effort_levels || [] : EFFORT_FALLBACK;
}
function withEffort(sel, wanted) {
  const levels = effortLevels(sel);
  const out = { provider: sel.provider, model: sel.model };
  const spec = findModelSpec(sel);
  const e = [wanted, spec?.default_effort, 'high'].find((x) => x && levels.includes(x)) || levels.at(-1);
  if (e) out.effort = e;
  if (sel.agent) out.agent = sel.agent;
  return out;
}
const sameSel = (a, b) => !!a && !!b && a.provider === b.provider && a.model === b.model && (a.effort || '') === (b.effort || '') && (a.agent || '') === (b.agent || '');

function defaultSelection(projectId) {
  const known = (s) => s?.provider && s.model && (!S.providers.length || providerInfo(s.provider));
  const first = S.providers.find((p) => p.available && p.models?.length);
  const sel = [projectById(projectId)?.default_model, S.heroSel, S.meta?.default_model,
    first && { provider: first.provider, model: first.models[0].id }].find(known) || { provider: 'claude', model: '' };
  return withEffort(sel, sel.effort);
}

// ───────────────────────── API & Overlays ─────────────────────────
let tokenPromptShown = false;
const { api, attachmentBlobUrl, clearBlobCache } = createApiClient({
  getToken: () => S.token,
  onUnauthorized: promptToken,
});
const overlays = createOverlays({ $, $$, h, ibtn });
const { openModal, openPopover, closePopover, getPopover, placePopover, wireOverlayListeners } = overlays;

function promptToken() {
  if (tokenPromptShown) return;
  tokenPromptShown = true;
  openModal('認証が必要です', (body, close) => {
    const inp = h('input', { class: 'inp', type: 'password', placeholder: 'Bearer トークン', autocomplete: 'off' });
    body.append(h('form', {
      class: 'form',
      onsubmit: (e) => { e.preventDefault(); S.token = inp.value.trim(); ls.set('t3.token', S.token); close(); location.reload(); },
    },
    h('p', { class: 'muted', text: 'サーバーが Bearer 認証で動作しています。トークンはこのブラウザの localStorage にのみ保存され、サーバー以外へは送信されません。（Cloudflare Access / Tailscale 経由なら通常は不要です）' }),
    field('トークン', inp),
    h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit', text: '保存して再読み込み' }))));
    setTimeout(() => inp.focus(), 0);
  }, { onclose: () => { tokenPromptShown = false; } });
}

// ───────────────────────── theme ─────────────────────────
const darkQuery = matchMedia('(prefers-color-scheme: dark)');
const resolvedTheme = () => resolveTheme(S.theme, darkQuery.matches);
function applyTheme() {
  if (!THEMES.some(([id]) => id === S.theme)) S.theme = 'system';
  const root = document.documentElement;
  root.dataset.theme = resolvedTheme();
  $('meta[name="theme-color"]').content = getComputedStyle(root).getPropertyValue('--canvas').trim();
  $('#theme-name').textContent = S.theme === 'system' ? '自動' : THEMES.find(([id]) => id === S.theme)[1].replace(/^T3 Code \((.+)\)$/, '$1');
}
darkQuery.addEventListener('change', () => { if (S.theme === 'system') applyTheme(); });
function setTheme(id) { S.theme = id; ls.set('t3.theme', id); applyTheme(); }
function themeMenu(anchor) {
  const list = h('div', { class: 'menu', role: 'menu' }, THEMES.map(([id, label]) => {
    const swatch = h('span', { class: 'swatch', dataset: { theme: id === 'system' ? (darkQuery.matches ? 'dark' : 'light') : id } }, h('i'), h('i'), h('i'));
    return h('button', {
      type: 'button', role: 'menuitemradio', class: `menu-item${S.theme === id ? ' on' : ''}`, 'aria-checked': String(S.theme === id), dataset: { themeId: id },
      onclick: () => { setTheme(id); $$('.menu-item', list).forEach((b) => { const on = b.dataset.themeId === id; b.classList.toggle('on', on); b.setAttribute('aria-checked', String(on)); }); },
    }, swatch, h('span', { text: label }), iconEl('check', 'tick'));
  }));
  openPopover(anchor, list, { cls: 'menu-pop', align: 'start' });
}

// ───────────────────────── model / permission panels ─────────────────────────
function segmented(options, value, onChange, { label, disabled = false, cls = '' } = {}) {
  const box = h('div', { class: `seg ${cls}`, role: 'radiogroup', 'aria-label': label });
  for (const [v, text, title] of options) {
    box.append(h('button', {
      type: 'button', role: 'radio', title, disabled, dataset: { v }, class: v === value ? 'on' : '', 'aria-checked': String(v === value), text,
      onclick: () => {
        $$('button', box).forEach((b) => { const on = b.dataset.v === v; b.classList.toggle('on', on); b.setAttribute('aria-checked', String(on)); });
        onChange(v);
      },
    }));
  }
  return box;
}

/** Spotlight filter + provider pills + model list + effort bar. Used by the composer popover and the fork / delegate dialogs. */
function modelPanel({ value, onChange }) {
  let sel = withEffort(value || defaultSelection(S.projectId), value?.effort);
  let filter = 'all'; let cursor = 0; let rows = [];
  const ids = S.providers.length ? S.providers.map((p) => p.provider) : PROVIDER_FALLBACK;
  if (sel.provider && !ids.includes(sel.provider)) ids.push(sel.provider);
  const search = h('input', { class: 'mp-search', type: 'text', placeholder: 'モデルを絞り込み…', autocomplete: 'off', spellcheck: false, autocapitalize: 'off', 'aria-label': 'モデルを絞り込み' });
  const pills = h('div', { class: 'mp-pills', role: 'tablist' });
  const list = h('div', { class: 'mp-list', role: 'listbox', 'aria-label': 'モデル' });
  const effortBox = h('div', { class: 'mp-effort' });
  const el = h('div', { class: 'mp' }, h('div', { class: 'mp-searchrow' }, iconEl('search'), search), pills, list, effortBox);

  const commit = (next) => { sel = next; onChange?.({ ...sel }); drawList(false); drawEffort(); };
  function drawPills() {
    pills.replaceChildren(...[['all', 'すべて'], ...ids.map((id) => [id, provLabel(id)])].map(([id, text]) => h('button', {
      type: 'button', role: 'tab', class: filter === id ? 'on' : '', 'aria-selected': String(filter === id), dataset: { prov: id },
      onclick: () => { filter = id; cursor = 0; drawPills(); drawList(false); },
    }, id === 'all' ? null : provDot(id), text)));
  }
  function drawList(scroll = true) {
    const q = search.value.trim().toLowerCase();
    rows = [];
    for (const id of ids) {
      if (filter !== 'all' && filter !== id) continue;
      const info = providerInfo(id);
      const models = [...(info?.models || [])];
      if (sel.provider === id && sel.model && !models.some((m) => m.id === sel.model)) models.push({ id: sel.model, label: sel.model });
      for (const m of models) {
        if (q && !`${m.label} ${m.id} ${provLabel(id)}`.toLowerCase().includes(q)) continue;
        rows.push({ provider: id, spec: m, info });
      }
    }
    const raw = search.value.trim();
    if (raw && filter !== 'all' && !rows.some((r) => r.spec.id === raw)) rows.push({ provider: filter, spec: { id: raw, label: raw }, info: providerInfo(filter), custom: true });
    cursor = Math.min(cursor, Math.max(0, rows.length - 1));
    const keep = list.scrollTop;
    const nodes = [];
    let group = null;
    rows.forEach((r, i) => {
      if (filter === 'all' && r.provider !== group) {
        group = r.provider;
        nodes.push(h('div', { class: 'mp-group' }, provLabel(group), r.info && !r.info.available ? h('em', { text: '未導入' }) : null));
      }
      const on = sel.provider === r.provider && sel.model === r.spec.id;
      const tier = tierNum(r.spec);
      nodes.push(h('button', {
        type: 'button', role: 'option', 'aria-selected': String(on), dataset: { model: r.spec.id, provider: r.provider },
        class: `mp-row${on ? ' on' : ''}${i === cursor && q ? ' cur' : ''}${r.info && !r.info.available ? ' off' : ''}`,
        title: r.info?.error || r.spec.id,
        onclick: () => commit(withEffort({ provider: r.provider, model: r.spec.id }, sel.effort)),
      }, provDot(r.provider),
      h('span', { class: 'mp-name', text: r.custom ? `「${r.spec.id}」をモデルIDとして使う` : r.spec.label || r.spec.id }),
      r.spec.is_local ? h('span', { class: 'tag', text: 'local' }) : null,
      tier != null && TIERS[tier] ? h('span', { class: `tier t${tier}`, text: TIERS[tier].label }) : null,
      iconEl('check', 'tick')));
    });
    if (!rows.length) nodes.push(h('div', { class: 'mp-none', text: filter === 'all' ? '一致するモデルがありません（任意のIDを使うにはプロバイダを選択）' : 'モデルID を入力してください' }));
    list.replaceChildren(...nodes);
    list.scrollTop = keep;
    if (scroll) requestAnimationFrame(() => { const t = $('.mp-row.cur', list) || $('.mp-row.on', list); if (t) list.scrollTop = Math.max(0, t.offsetTop - list.offsetTop - list.clientHeight / 2); });
  }
  function drawEffort() {
    const levels = effortLevels(sel);
    effortBox.replaceChildren();
    if (!levels.length) return;
    effortBox.append(h('span', { class: 'mp-lab', text: 'Effort' }),
      segmented(levels.map((l) => [l, l]), sel.effort, (v) => { sel = { ...sel, effort: v }; onChange?.({ ...sel }); }, { label: '推論強度', cls: 'effort' }));
  }
  search.addEventListener('input', () => { cursor = 0; drawList(false); });
  search.addEventListener('keydown', (e) => {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault(); if (!rows.length) return;
      cursor = (cursor + (e.key === 'ArrowDown' ? 1 : -1) + rows.length) % rows.length;
      $$('.mp-row', list).forEach((b, i) => { b.classList.toggle('cur', i === cursor); if (i === cursor) b.scrollIntoView({ block: 'nearest' }); });
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const r = rows[cursor];
      if (r) commit(withEffort({ provider: r.provider, model: r.spec.id }, sel.effort));
    }
  });
  drawPills(); drawList(); drawEffort();
  return { el, search, get: () => ({ ...sel }) };
}

/**
 * 3-stage permission switch + Plan toggle. onMode / onPlan may resolve to false to reject the change.
 * confirmFull asks inline before switching to full access (used on existing threads).
 */
function permPanel({ mode, plan, maxMode = 'full-access', planForced = false, confirmFull = false, note, onMode, onPlan }) {
  const max = MODES.indexOf(maxMode);
  let current = mode;
  const hint = h('p', { class: `perm-hint${mode === 'full-access' ? ' danger' : ''}`, text: MODE_HINT[mode] });
  const confirmBox = h('div', { class: 'perm-confirm', role: 'alert', hidden: true });
  const show = (v) => {
    $$('button', seg).forEach((b) => { const on = b.dataset.v === v; b.classList.toggle('on', on); b.setAttribute('aria-checked', String(on)); });
    hint.textContent = MODE_HINT[v]; hint.classList.toggle('danger', v === 'full-access');
  };
  const apply = async (v) => {
    const prev = current; current = v; show(v);
    if (await onMode?.(v) === false) { current = prev; show(prev); }
  };
  const seg = segmented(MODES.map((m) => [m, MODE_LABEL[m], MODE_HINT[m]]), mode, (v) => {
    confirmBox.hidden = true;
    if (confirmFull && v === 'full-access' && current !== v) {
      show(current);
      confirmBox.replaceChildren(h('span', { text: 'このスレッドをフルアクセスにしますか？ 承認なしですべて実行されます。' }),
        h('div', { class: 'actions' },
          h('button', { type: 'button', class: 'btn xs', text: 'キャンセル', onclick: () => { confirmBox.hidden = true; } }),
          h('button', { type: 'button', class: 'btn xs warn', text: 'フルアクセスにする', onclick: () => { confirmBox.hidden = true; apply('full-access'); } })));
      confirmBox.hidden = false;
      placePopover();
      return;
    }
    apply(v);
  }, { label: '実行権限', cls: 'perm' });
  $$('button', seg).forEach((b) => { b.disabled = MODES.indexOf(b.dataset.v) > max; });
  const chk = h('input', { type: 'checkbox', checked: plan || planForced, disabled: planForced, onchange: async (e) => { const box = e.target; if (await onPlan?.(box.checked) === false) box.checked = !box.checked; } });
  return h('div', { class: 'perm-panel' }, h('span', { class: 'mp-lab', text: '権限' }), seg, hint, confirmBox,
    h('label', { class: 'switch plan-switch' }, chk, h('i'), h('span', {}, h('b', { text: 'Plan モード' }), h('small', { text: planForced ? '親が Plan のため子も Plan になります' : '変更せずに調査と計画だけを行います' }))),
    note ? h('p', { class: 'perm-note', text: note }) : null);
}

/** Changes permission / plan of an existing thread; resolves false when the server did not apply it. */
async function patchPerm(id, change) {
  const t = curThread()?.id === id ? curThread() : threadById(id);
  if (!t) return false;
  const body = { runtime_mode: t.runtime_mode, interaction_mode: t.interaction_mode, ...change };
  try {
    const r = await api(`/api/threads/${id}`, { method: 'PATCH', json: body });
    if (r?.runtime_mode !== body.runtime_mode || r?.interaction_mode !== body.interaction_mode) {
      toast('サーバーが権限の変更を反映しませんでした（サーバーの更新が必要です）', 'err', 6000);
      return false;
    }
    const i = S.threads.findIndex((x) => x.id === id);
    if (i >= 0) S.threads[i] = r;
    if (S.detail?.thread?.id === id) S.detail.thread = r;
    renderComposer();
    if (shownRail() === 'context') renderContextPanel();
    toast('権限設定を変更しました', 'ok', 2000);
    return true;
  } catch (e) { toast(`権限の変更に失敗: ${e.message}`, 'err'); return false; }
}

function composerPerm() {
  const t = curThread();
  if (!t) {
    return permPanel({
      mode: S.compose.mode, plan: S.compose.plan,
      onMode: (v) => { S.compose.mode = v; renderComposer(); },
      onPlan: (v) => { S.compose.plan = v; renderComposer(); },
    });
  }
  return permPanel({
    mode: t.runtime_mode, plan: t.interaction_mode === 'plan', confirmFull: true, note: '変更は次の実行から適用されます',
    onMode: (v) => patchPerm(t.id, { runtime_mode: v }),
    onPlan: (v) => patchPerm(t.id, { interaction_mode: v ? 'plan' : 'default' }),
  });
}

function setComposeSel(sel) {
  S.compose.sel = sel;
  if (!curThread()) { S.heroSel = sel; ls.set('t3.sel', JSON.stringify(sel)); }
  renderComposer();
  if (shownRail() === 'context') renderContextPanel();
}
function openModelPopover(anchor, initialQuery = '') {
  const panel = modelPanel({ value: S.compose.sel, onChange: setComposeSel });
  const el = openPopover(anchor, h('div', { class: 'pop-stack' }, panel.el, composerPerm()), { cls: 'model-pop' });
  if (!el) return;
  if (initialQuery) {
    panel.search.value = initialQuery;
    panel.search.dispatchEvent(new Event('input'));
  }
  placePopover();
  if (!isCoarse()) panel.search.focus({ preventScroll: true });
}

const sidebarView = createSidebarView({
  state: S,
  api,
  curThread,
  projectById,
  threadById,
  statusLabel,
  openThread: (...args) => openThread(...args),
  goHome: (...args) => goHome(...args),
  syncSubscriptions: () => syncSubscriptions(),
  closePopover,
  onRenderHeader: () => renderHeader(),
  onRenderHero: () => renderHero(),
  onRenderHeroRecent: () => renderHeroRecent(),
});
const {
  monogram,
  orderedProjects,
  preferActiveProject,
  revealActiveRow,
  renderSidebar,
  renderSidebarSoon,
  loadThreads,
  loadThreadsSoon,
  loadProjects,
  loadWorkspaceMeta,
  workspaceMetaFor,
  patchThread,
  closeDrawer,
  toggleSidebar,
  wireSidebar,
} = sidebarView;

// ───────────────────────── navigation ─────────────────────────
function setHash(hash) {
  try { history.replaceState(null, '', hash || location.pathname + location.search); } catch { location.hash = hash; }
}

/** Draft state for a new thread: hero + composer. The thread is created on first send. */
function goHome(projectId) {
  closePopover(); closeDrawer(); hideCommandPalette();
  stashDraft();
  if (S.threadId) clearBlobCache();
  S.threadId = null; S.detail = null; S.diffStat = null; S.diffData = null; S.diffError = null;
  diffPanel.clearOpenFiles();
  if (projectId && projectById(projectId)) { S.projectId = projectId; ls.set('t3.project', projectId); } else preferActiveProject();
  loadWorkspaceMeta(S.projectId);
  S.compose = { sel: defaultSelection(S.projectId), mode: 'approval-required', plan: false, isolation: 'shared', baseRef: '' };
  setHash('');
  restoreDraft();
  syncSubscriptions();
  renderAll();
  if (S.rail === 'diff') loadDiff();
  if (!isCoarse()) ta().focus();
}

async function openThread(id, { push = true } = {}) {
  if (!id) return;
  closePopover(); closeDrawer(); hideCommandPalette();
  if (push) setHash(`#/t/${id}`);
  if (id !== S.threadId) {
    // A newer thread retires every in-flight response for the old one.
    uiFence.invalidate('detail'); uiFence.invalidate('diff');
    stashDraft();
    S.threadId = id;
    swarmPanel.activate(id);
    S.detail = null; S.diffStat = null; S.diffData = null; S.diffError = null; S.parentDiff = null;
    diffPanel.clearOpenFiles();
    clearBlobCache();
    restoreDraft();
    $('#main').dataset.view = 'thread';
    tl().replaceChildren(h('div', { class: 'loading', text: '読み込み中…' }));
    renderHeader(); renderApprovals(); renderSwarm(); renderContextPanel();
  }
  S.stick = true;
  syncSubscriptions();
  loadSwarm(id);
  await loadDetail(id, { reset: true });
  loadWorkspaceMeta(S.projectId);
  if (id === S.threadId) revealActiveRow();
}

const PAGE_SIZE = 150;
/** Accepts both the paginated { items, has_more, total_items } reply and a legacy full { items } one. */
function normalizeDetail(d) {
  d.items = [...(d.items || [])].sort((a, b) => a.ordinal - b.ordinal);
  d.has_more = d.has_more === true;
  d.total_items = Number(d.total_items) || d.items.length;
  d.attachments ||= [];
  return d;
}
const mergeById = (a, b) => [...new Map([...a, ...b].map((x) => [x.id, x])).values()];
/** Keeps already loaded older pages across a refresh, provided the new window still touches them. */
function keepOlderPages(d, prev) {
  if (!d.has_more || prev?.thread?.id !== d.thread.id || !prev.items.length || !d.items.length) return d;
  const fresh = new Set(d.items.map((x) => x.id));
  if (!prev.items.some((x) => fresh.has(x.id))) return d;
  const first = d.items[0].ordinal;
  const older = prev.items.filter((x) => x.ordinal < first && !fresh.has(x.id));
  if (!older.length) return d;
  d.items = [...older, ...d.items];
  d.has_more = prev.has_more;
  d.attachments = mergeById(prev.attachments, d.attachments);
  return d;
}

async function loadDetail(id, { reset = false } = {}) {
  const token = uiFence.next('detail');
  let d;
  try { d = normalizeDetail(await api(`/api/threads/${id}?limit=${PAGE_SIZE}`)); } catch (e) {
    if (!uiFence.isCurrent('detail', token)) return;
    if (id === S.threadId) {
      toast(`スレッドを読み込めません: ${e.message}`, 'err');
      if (e.status === 404) goHome();
      else if (!S.detail) tl().replaceChildren(h('div', { class: 'loading', text: '読み込みに失敗しました' }));
    }
    return;
  }
  if (!uiFence.isCurrent('detail', token) || id !== S.threadId) return;
  S.detail = keepOlderPages(d, S.detail);
  // Restore an in-flight turn's streamed text after a reload. A longer
  // client-side live text is never overwritten by a shorter server one.
  if (d.live?.run_id && isBusy(d.thread.status)) {
    const cur = S.live.get(id);
    const next = { runId: d.live.run_id, assistant: d.live.assistant || '', reasoning: d.live.reasoning || '' };
    if (cur?.runId === next.runId) {
      if ((cur.assistant || '').length > next.assistant.length) next.assistant = cur.assistant;
      if ((cur.reasoning || '').length > next.reasoning.length) next.reasoning = cur.reasoning;
    }
    S.live.set(id, next);
  }
  pruneOptimistic(d);
  S.projectId = d.thread.project_id; ls.set('t3.project', S.projectId);
  const i = S.threads.findIndex((t) => t.id === id);
  if (i >= 0) S.threads[i] = d.thread; else S.threads.push(d.thread);
  if (reset) S.compose.sel = { ...d.thread.model_selection };
  renderAll();
  if (reset) {
    scrollBottom(true);
    if (S.rail === 'diff') loadDiff(); else refreshDiffStat();
  }
}

/** Prepends the previous page and keeps the reader's place. Resolves true when something was added. */
async function loadOlder(limit = PAGE_SIZE) {
  const d = S.detail;
  if (!d?.has_more || S.loadingOlder === d.thread.id || !d.items.length) return false;
  const id = d.thread.id;
  S.loadingOlder = id;
  const btn = $('#load-older');
  if (btn) { btn.disabled = true; btn.textContent = '読み込み中…'; }
  try {
    const r = await api(`/api/threads/${id}?before_ordinal=${d.items[0].ordinal}&limit=${limit}`);
    if (S.detail?.thread?.id !== id) return false;
    const cur = S.detail;
    const first = cur.items[0].ordinal;
    const older = (r.items || []).filter((x) => x.ordinal < first).sort((a, b) => a.ordinal - b.ordinal);
    cur.items = [...older, ...cur.items];
    cur.has_more = r.has_more === true && older.length > 0;
    cur.attachments = mergeById(cur.attachments, r.attachments || []);
    S.loadingOlder = null;
    renderKeepingAnchor();
    return older.length > 0;
  } catch (e) {
    toast(`以前の履歴を読み込めません: ${e.message}`, 'err');
    S.loadingOlder = null;
    if (S.detail?.thread?.id === id) renderKeepingAnchor();
    return false;
  } finally { if (S.loadingOlder === id) S.loadingOlder = null; }
}

function pruneOptimistic(d) {
  const users = d.items.filter((x) => x.kind === 'user_message');
  S.optimistic = S.optimistic.filter((o) => {
    if (o.threadId !== d.thread.id) return true;
    return !users.some((u) => Date.parse(u.created_at) >= Number(o.key) - 10000
      && (o.text.startsWith('📎') || pstr(u.payload, 'text', 'prompt', 'content', 'message').trim() === o.text));
  });
}
const loadDetailSoon = debounce(() => { if (S.threadId) loadDetail(S.threadId); }, 250);

function renderAll() {
  $('#main').dataset.view = S.threadId ? 'thread' : 'hero';
  renderSidebar();
  renderHeader();
  renderTimeline();
  renderHero();
  renderApprovals();
  renderComposer();
  renderQueueStrip();
  renderStatPill();
  renderSwarm();
  renderContextMeters();
  renderContextPanel();
}

// ───────────────────────── topbar ─────────────────────────
const latestRun = () => { const r = S.detail?.runs || []; return r.length ? r[r.length - 1] : null; };

function renderPauseAll() {
  const btn = $('#btn-pause-all');
  if (!btn) return;
  btn.textContent = S.pauseAll ? '再開' : '一時停止';
  btn.title = S.pauseAll ? '自動実行の保留を解除します' : '実行中のターンを終えてから、自動実行を保留します';
  btn.setAttribute('aria-pressed', String(S.pauseAll));
}

async function refreshPauseAll() {
  try {
    const state = await api('/api/pause-all');
    if (typeof state.paused === 'boolean' && state.paused !== S.pauseAll) {
      S.pauseAll = state.paused;
      renderPauseAll();
    }
  } catch { /* The rest of the workspace remains usable if this request fails. */ }
}

function renderHeader() {
  renderPauseAll();
  const t = curThread();
  const box = $('#tb-title');
  const kidsBtn = $('#btn-children');
  const kids = (t && S.detail?.children) || [];
  kidsBtn.hidden = !kids.length;
  $('.n', kidsBtn).textContent = String(kids.length);
  kidsBtn.setAttribute('aria-label', `子スレッド ${kids.length} 件`);
  $$('.thread-only').forEach((b) => { b.hidden = !S.threadId; b.disabled = !t; });
  renderDiffBadge();
  if (box.querySelector('input.title-edit') && box.dataset.id === t?.id) return; // don't clobber an inline rename
  box.dataset.id = t?.id || '';
  const project = projectById(t ? t.project_id : S.projectId);
  const badge = project ? h('span', { class: 'proj-pill', title: project.workspace_root }, monogram(project, 'sm'), h('span', { text: project.title })) : null;
  if (!t) {
    box.replaceChildren(...[h('span', { class: 'tb-draft', text: S.threadId ? '' : '新規スレッド' }), S.threadId ? null : badge].filter(Boolean));
    return;
  }
  const parent = t.parent_thread_id ? threadById(t.parent_thread_id) : null;
  box.replaceChildren(...[
    t.parent_thread_id ? h('button', { class: 'crumb', type: 'button', title: '親スレッドを開く', onclick: () => openThread(t.parent_thread_id) },
      h('span', { text: clip(parent ? cleanTitle(parent.title) : t.parent_thread_id.slice(0, 8), 20) }), h('span', { class: 'sep', text: '/' })) : null,
    h('button', { type: 'button', id: 'thread-title', class: 'title-btn', title: 'クリックして名前を変更', text: cleanTitle(t.title), onclick: renameInline }),
    badge,
    t.branch ? h('span', { class: 'branch-pill', title: t.worktree_path ? `worktree: ${t.worktree_path}` : 'ブランチ' }, iconEl('fork'), h('span', { text: t.branch }), t.worktree_path ? h('em', { text: 'worktree' }) : null) : null,
    ['idle', 'completed'].includes(t.status) ? null : h('span', { class: `status-pill s-${t.status}`, text: statusLabel(t.status) }),
  ].filter(Boolean));
}

function childrenMenu(anchor) {
  const kids = S.detail?.children || [];
  if (!kids.length) return;
  const parent = curThread();
  const rows = [...kids].sort(threadCmp).map((k) => {
    const openBtn = h('button', {
      type: 'button', role: 'menuitem', class: 'menu-item kid-item', title: cleanTitle(k.title), dataset: { child: k.id },
      onclick: () => openThread(k.id),
    }, provDot(k.model_selection?.provider, `${k.status === 'running' ? 'live' : ''} s-${k.status}`), h('span', { class: 't', text: cleanTitle(k.title) }), h('small', { text: statusLabel(k.status) }));
    const acts = isWorktreeChild(k, parent) ? h('span', { class: 'kid-acts' },
      h('button', {
        type: 'button', class: 'btn xs', text: '親との差分', title: '親スレッドとの差分を表示',
        onclick: (e) => { e.stopPropagation(); showParentDiff(parent.id, k.id); },
      }),
      mergeConfirmControl(parent.id, k, 'btn xs')) : null;
    return h('div', { class: 'kid-row' }, openBtn, acts);
  });
  openPopover(anchor, h('div', { class: 'menu kids-list', role: 'menu', 'aria-label': '子スレッド' }, rows), { cls: 'kids-pop', below: true });
}

// isWorktreeChild lives in web/js/thread-helpers.js (Wave 2 / G-6).

/** インライン 2 段階確認の「親へマージ」コントロール（window.confirm は使わない）。 */
function mergeConfirmControl(parentId, child, btnClass = 'btn xs') {
  const wrap = h('span', { class: 'merge-ctl' });
  const showIdle = () => {
    wrap.replaceChildren(h('button', {
      type: 'button', class: btnClass, text: '親へマージ', title: 'この子スレッドを親スレッドへマージする',
      onclick: (e) => { e.stopPropagation(); showArmed(); },
    }));
  };
  const showArmed = () => {
    const go = h('button', {
      type: 'button', class: `${btnClass} primary`, text: 'マージ実行',
      onclick: (e) => { e.stopPropagation(); doMerge(parentId, child, go, cancel); },
    });
    const cancel = h('button', {
      type: 'button', class: btnClass, text: 'キャンセル',
      onclick: (e) => { e.stopPropagation(); showIdle(); },
    });
    wrap.replaceChildren(h('span', { class: 'merge-q', text: '本当にマージ？' }), go, cancel);
    setTimeout(() => { if (wrap.isConnected && wrap.contains(go) && !go.disabled) showIdle(); }, 10000);
  };
  showIdle();
  return wrap;
}

async function doMerge(parentId, child, goBtn, cancelBtn) {
  goBtn.disabled = true;
  if (cancelBtn) cancelBtn.disabled = true;
  try {
    const r = await api(`/api/threads/${parentId}/children/${child.id}/merge`, { method: 'POST', json: {} });
    if (r.merged) {
      toast('親へマージしました', 'ok');
      closePopover();
      await loadThreads();
      loadDetailSoon();
      refreshDiffSoon();
    } else {
      const files = r.conflict_files || [];
      toast(files.length ? `マージ競合: ${files.slice(0, 3).join(', ')}${files.length > 3 ? ` 他 ${files.length - 3} 件` : ''}` : 'マージできませんでした（競合）', 'err', 6000);
      goBtn.disabled = false;
      if (cancelBtn) cancelBtn.disabled = false;
    }
  } catch (e) {
    toast(`マージに失敗: ${e.message}`, 'err');
    goBtn.disabled = false;
    if (cancelBtn) cancelBtn.disabled = false;
  }
}

function renameInline() {
  const t = curThread(); const btn = $('#thread-title');
  if (!t || !btn) return;
  const inp = h('input', { class: 'title-edit', value: t.title, 'aria-label': 'スレッド名', maxLength: 200, spellcheck: false });
  let done = false;
  const finish = (save) => {
    if (done) return; done = true;
    const name = inp.value.trim();
    inp.remove(); renderHeader();
    if (save && name && name !== t.title) {
      const b = $('#thread-title'); if (b && S.threadId === t.id) b.textContent = name;
      patchThread(t.id, { title: name });
    }
  };
  inp.addEventListener('keydown', (e) => {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.key === 'Enter') { e.preventDefault(); finish(true); } else if (e.key === 'Escape') { e.preventDefault(); finish(false); }
  });
  inp.addEventListener('blur', () => finish(true));
  btn.replaceWith(inp);
  inp.focus(); inp.select();
}

// ───────────────────────── hero (new thread) ─────────────────────────
function renderHero() {
  const hero = $('#hero'); const extra = $('#hero-extra');
  if (S.threadId) { hero.replaceChildren(); extra.replaceChildren(); return; }
  const project = projectById(S.projectId);
  hero.replaceChildren(...[
    h('h1', { text: '何を作りますか？' }),
    h('p', { class: 'hero-sub' }, project ? [h('b', { text: project.title }), h('span', { class: 'path', text: project.workspace_root })] : 'まずプロジェクト（作業ディレクトリ）を追加してください'),
    h('div', { class: 'proj-chips', role: 'radiogroup', 'aria-label': 'プロジェクト' },
      Object.values(orderedProjects()).flat().map((p) => h('button', {
        type: 'button', role: 'radio', class: `proj-chip${p.id === S.projectId ? ' on' : ''}`, 'aria-checked': String(p.id === S.projectId), title: p.workspace_root, dataset: { project: p.id },
        onclick: () => {
          S.projectId = p.id; ls.set('t3.project', p.id);
          loadWorkspaceMeta(p.id);
          S.compose.sel = defaultSelection(p.id);
          renderSidebar(); renderHeader(); renderHero(); renderComposer(); ta().focus();
        },
      }, monogram(p, 'sm'), h('span', { text: p.title }))),
      h('button', { type: 'button', class: 'proj-chip add', onclick: projectDialog }, iconEl('plus'), h('span', { text: '追加' }))),
  ]);
  const base = h('input', { class: 'inp sm', placeholder: 'ベース ref（空欄で現在のブランチ）', value: S.compose.baseRef, hidden: S.compose.isolation !== 'worktree', spellcheck: false, autocapitalize: 'off', 'aria-label': 'ベース ref', oninput: (e) => { S.compose.baseRef = e.target.value; } });
  extra.replaceChildren(
    h('div', { class: 'iso-row' }, h('span', { class: 'muted', text: '作業ツリー' }),
      segmented([['shared', '共有', '現在の作業ディレクトリをそのまま使う'], ['worktree', 'git worktree', '別ブランチの作業ツリーを作る']], S.compose.isolation,
        (v) => { S.compose.isolation = v; base.hidden = v !== 'worktree'; }, { label: '作業ツリー', cls: 'mini' }), base),
    h('button', { type: 'button', class: 'swarm-cta', id: 'btn-swarm-cta', title: '入力欄の先頭に /swarm を挿入', onclick: insertSwarmCommand },
      iconEl('swarm'), h('code', { text: '/swarm' }), h('span', { text: 'で複数エージェントの協調を始める' })),
    h('div', { id: 'hero-recent' }));
  renderHeroRecent();
}
function renderHeroRecent() {
  const box = $('#hero-recent');
  if (!box) return;
  const recent = S.threads.filter((t) => !t.archived).sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at)).slice(0, 4);
  box.replaceChildren(...[
    recent.length ? h('div', { class: 'recent' }, h('span', { class: 'recent-lab', text: '最近のスレッド' }), recent.map((t) => h('button', { type: 'button', class: 'recent-chip', title: cleanTitle(t.title), onclick: () => openThread(t.id) },
      provDot(t.model_selection?.provider, `s-${t.status}`), h('span', { class: 't', text: cleanTitle(t.title) }), h('small', { text: fmtAgo(t.updated_at) })))) : null,
    h('div', { class: 'hero-keys' },
      [['/', 'コマンド'], ['!', 'シェル実行']].map(([k, l]) => h('span', {}, h('kbd', { text: k }), l)),
      [['K', '検索'], ['N', '新規'], ['B', 'サイドバー'], ['I', 'コンテキスト'], ['D', '差分'], ['U', '使用量']].map(([k, l]) => h('span', {}, h('kbd', { text: kbd(k) }), l))),
  ].filter(Boolean));
}

// ───────────────────────── timeline ─────────────────────────
const timelineView = createTimelineView({
  state: S,
  api,
  attachmentBlobUrl,
  curThread,
  threadById,
  latestRun,
  statusLabel,
  openThread: (...args) => openThread(...args),
  openModal,
  setRail: (...args) => setRail(...args),
  loadDetailSoon: () => loadDetailSoon(),
  refreshDiffSoon: () => refreshDiffSoon(),
  renderSidebarSoon: () => renderSidebarSoon(),
  loadOlder: (...args) => loadOlder(...args),
});
const {
  badge,
  outputBlock,
  tl,
  scroller,
  nearBottom,
  scrollBottom,
  openAttachment,
  appendItem,
  runGroup,
  renderTimeline,
  renderKeepingAnchor,
  optimisticEl,
  renderLive,
  tickTimer,
  jumpToItem,
  renderApprovals,
  dropPending,
} = timelineView;
setInterval(() => { if (isBusy(curThread()?.status)) tickTimer(); }, 1000);

// ───────────────────────── composer ─────────────────────────
const composerShell = createComposerShell({
  state: S,
  api,
  curThread,
  projectById,
  workspaceMetaFor,
  modelLabel,
  effortLevels,
  withEffort,
  sameSel,
  setComposeSel,
  composerPerm,
  patchPerm,
  patchThread,
  openPopover,
  openModal,
  openModelPopover,
  projectDialog,
  settingsDialog,
  forkDialog,
  delegateDialog,
  searchDialog,
  usageDialog,
  monitorDialog,
  themeMenu,
  setTheme,
  goHome,
  openThread,
  loadThreads,
  loadDetail,
  loadDetailSoon,
  refreshDiffSoon: () => refreshDiffSoon(),
  renderSidebarSoon,
  loadSwarm: (...args) => loadSwarm(...args),
  setRail: (...args) => setRail(...args),
  loadDiff: (...args) => loadDiff(...args),
  toggleDiff: () => toggleDiff(),
  toggleContext: () => toggleContext(),
  syncLimitAlert,
  renderContextMeters: () => renderContextMeters(),
  scrollBottom,
  optimisticEl,
  badge,
  outputBlock,
  interrupt,
  downloadThreadMarkdown,
  copyThreadMarkdown,
});
const {
  ta,
  autosize,
  stashDraft,
  restoreDraft,
  renderComposer,
  syncSendEnabled,
  renderQueueStrip,
  insertSwarmCommand,
  hideCommandPalette,
  shellAppendChunk,
  shellFinish,
  focusSlashPalette,
  wireComposer,
} = composerShell;

async function interrupt() {
  const t = curThread(); if (!t) return;
  try { await api(`/api/threads/${t.id}/interrupt`, { method: 'POST' }); toast('停止を要求しました'); } catch (e) { toast(`停止に失敗: ${e.message}`, 'err'); }
}

// ───────────────────────── マルチスレッド稼働モニター（Tier 4 Item 6） ─────────────────────────
let monitorOpen = false;
let monitorSeq = 0;
let monitorBody = null;
let monitorClose = null;
/** ダイアログが開いている間だけ WS イベントで ~300ms デバウンス再取得する。 */
const refreshMonitorSoon = debounce(() => { if (monitorOpen) loadMonitor(); }, 300);

function monitorDialog() {
  openModal('稼働モニター', (body, close) => {
    monitorOpen = true;
    monitorBody = body;
    monitorClose = close;
    body.replaceChildren(h('div', { class: 'dp-empty', text: '読み込み中…' }));
    loadMonitor();
  }, {
    cls: 'wide',
    onclose: () => { monitorOpen = false; monitorSeq++; monitorBody = null; monitorClose = null; },
  });
}

async function loadMonitor() {
  const body = monitorBody;
  if (!body || !monitorOpen) return;
  const my = ++monitorSeq;
  try {
    const d = await api('/api/monitor');
    if (my !== monitorSeq || !monitorOpen) return;
    renderMonitor(body, d);
  } catch (e) {
    if (my !== monitorSeq || !monitorOpen) return;
    body.replaceChildren(h('div', { class: 'dp-empty errtxt', text: `モニターを取得できません: ${e.message}` }),
      h('button', { type: 'button', class: 'btn xs', text: '再試行', onclick: () => loadMonitor() }));
  }
}

function renderMonitor(body, d) {
  const { pending, runs, queued, shells } = normalizeMonitor(d);

  const pendingRows = pending.map((r) => {
    const t = threadById(r.thread_id);
    const p = r.payload;
    const summary = r.title || pstr(p, 'command', 'cmd', 'path', 'file_path', 'description') || r.kind || '承認リクエスト';
    const btns = [];
    const act = async (approved) => {
      btns.forEach((b) => { b.disabled = true; });
      try {
        await api(`/api/threads/${r.thread_id}/respond`, { method: 'POST', json: { request_id: r.id, approved, payload: {} } });
        dropPending(r.thread_id, r.id);
        toast(approved ? '承認しました' : '拒否しました', approved ? 'ok' : '');
        loadMonitor();
      } catch (e) { btns.forEach((b) => { b.disabled = false; }); toast(`応答に失敗: ${e.message}`, 'err'); }
    };
    const ok = h('button', { type: 'button', class: 'btn xs primary', text: '許可', onclick: () => act(true) });
    const no = h('button', { type: 'button', class: 'btn xs danger-ghost', text: '拒否', onclick: () => act(false) });
    btns.push(ok, no);
    return h('div', { class: 'mon-row' },
      h('div', { class: 'mon-main' },
        h('span', { class: 'mon-title', text: t ? cleanTitle(t.title) : (r.thread_id || '').slice(0, 8) }),
        h('span', { class: 'mon-sub', text: summary }),
        h('span', { class: 'sbadge warn', text: r.kind || '承認待ち' })),
      h('div', { class: 'mon-acts' }, no, ok));
  });

  const runRows = runs.map((r) => {
    const t = threadById(r.thread_id);
    const ms = r.model_selection || {};
    const model = `${provLabel(ms.provider)} / ${ms.model || ''}${ms.effort ? ` · ${ms.effort}` : ''}`;
    const pend = Number(r.pending_count) || 0;
    const stopBtn = h('button', {
      type: 'button', class: 'btn xs danger-ghost', text: '停止',
      onclick: async () => {
        stopBtn.disabled = true;
        try { await api(`/api/threads/${r.thread_id}/interrupt`, { method: 'POST' }); toast('停止を要求しました'); loadMonitor(); }
        catch (e) { toast(`停止に失敗: ${e.message}`, 'err'); stopBtn.disabled = false; }
      },
    });
    return h('div', { class: 'mon-row' },
      h('div', { class: 'mon-main' },
        h('span', { class: 'mon-title', text: t ? cleanTitle(t.title) : (r.title || (r.thread_id || '').slice(0, 8)) }),
        h('span', { class: 'mon-sub', text: model }),
        r.status === 'rate-limited' ? h('span', { class: 'flag warn', text: '制限中' })
          : r.status ? h('span', { class: 'sbadge', text: statusLabel(r.status) }) : null,
        pend ? h('span', { class: 'flag warn', text: `承認待ち ${pend} 件` }) : null),
      h('div', { class: 'mon-acts' },
        h('button', {
          type: 'button', class: 'btn xs', text: '開く',
          onclick: () => { monitorClose?.(); openThread(r.thread_id); },
        }),
        stopBtn));
  });

  const queuedRows = queued.map((id) => {
    const t = threadById(id);
    return h('div', { class: 'mon-row' },
      h('div', { class: 'mon-main' }, h('span', { class: 'mon-title', text: t ? cleanTitle(t.title) : id.slice(0, 8) })),
      h('div', { class: 'mon-acts' }, h('button', {
        type: 'button', class: 'btn xs', text: '開く',
        onclick: () => { monitorClose?.(); openThread(id); },
      })));
  });

  const section = (title, countBadge, rows, emptyText) => ctxSection(title,
    countBadge != null ? h('span', { class: 'sbadge', text: String(countBadge) }) : null,
    rows.length
      ? h('div', { class: 'ctx-card mon-card' }, rows)
      : h('div', { class: 'ctx-card ctx-muted-card', text: emptyText }));
  body.replaceChildren(
    h('div', { class: 'mon-head' },
      h('span', { class: 'sbadge', text: `実行中シェル ${shells} 件` }),
      h('span', { class: 'grow' }),
      h('button', { type: 'button', class: 'btn xs', text: '更新', onclick: () => loadMonitor() })),
    section('承認待ちリクエスト', pending.length || null, pendingRows, '承認待ちのリクエストはありません'),
    section('実行中スレッド', runs.length || null, runRows, '実行中のスレッドはありません'),
    section('キュー待ちスレッド', queued.length || null, queuedRows, 'キュー待ちのスレッドはありません'),
  );
}

// ───────────────────────── session stats pill ─────────────────────────
async function loadDbStats() {
  try { S.dbStats = await api('/api/stats/db'); } catch { S.dbStats = null; }
  renderStatPill();
}
const loadDbStatsSoon = debounce(loadDbStats, 800);

function renderStatPill() {
  const box = $('#stat-pill');
  const parts = [];
  if (!S.wsOk) parts.push(h('span', { class: 'sp off', text: '再接続中…' }));
  const runs = S.detail?.runs;
  if (runs) {
    const sum = (k) => runs.reduce((a, r) => a + (Number(r[k]) || 0), 0);
    parts.push(h('span', { class: 'sp', title: 'このスレッドの Run 数', dataset: { utab: 'model' }, text: `${fmtNum(runs.length)} runs` }));
    const up = sum('input_tokens'); const down = sum('output_tokens');
    if (up || down) parts.push(h('span', { class: 'sp', title: 'このスレッドの入力 / 出力トークン', dataset: { utab: 'model' }, text: `↑${fmtTok(up)} ↓${fmtTok(down)}` }));
    const estCost = Number(S.detail?.context?.estimated_cost_usd) || 0;
    if (estCost > 0) parts.push(h('span', { class: 'sp', title: 'このスレッドの推定コスト', dataset: { utab: 'model' }, text: fmtUsd(estCost) }));
  } else if (S.dbStats) {
    parts.push(h('span', { class: 'sp', dataset: { utab: 'system' }, text: `${fmtNum(S.dbStats.threads_count)} スレッド` }), h('span', { class: 'sp', dataset: { utab: 'model' }, text: `${fmtNum(S.dbStats.runs_count)} runs` }));
  }
  if (S.meta) {
    const clean = S.meta.telemetry_enabled === false && S.meta.privacy?.telemetry_enabled !== true;
    parts.push(h('span', { class: `sp shield ${clean ? 'good' : 'bad'}`, dataset: { utab: 'system' } }, iconEl(clean ? 'shield' : 'alert'), clean ? 'ゼロテレメトリ' : 'テレメトリ有効'));
  }
  if (!parts.length) parts.push(h('span', { class: 'sp', text: '使用量' }));
  box.replaceChildren(...parts);
}

// ───────────────────────── dialogs ─────────────────────────
function field(label, control, hint) {
  return h('div', { class: 'field' }, h('div', { class: 'lab', text: label }), control, hint ? h('div', { class: 'hint', text: hint }) : null);
}

function projectDialog() {
  closeDrawer();
  openModal('プロジェクト', (body, close) => {
    const title = h('input', { class: 'inp', placeholder: '例: t3code-rs', required: true, 'aria-label': '名前' });
    const root = h('input', { class: 'inp mono', placeholder: '/Users/you/src/project', required: true, autocapitalize: 'off', spellcheck: false, 'aria-label': 'ワークスペースのパス' });
    const list = h('div', { class: 'plist' });
    const renderList = () => {
      list.replaceChildren(h('div', { class: 'sec-h', text: `登録済み (${S.projects.length})` }), ...S.projects.map((p) => h('div', { class: 'pl-row' },
        monogram(p),
        h('div', { class: 'pl-main' }, h('b', { text: p.title }), h('small', { text: p.workspace_root })),
        h('button', {
          class: 'btn xs', type: 'button', text: '編集',
          onclick: () => projectEditDialog(p, renderList),
        }),
        h('button', {
          class: 'btn xs danger-ghost', type: 'button', text: '削除',
          onclick: async (e) => {
            const b = e.currentTarget;
            // two-step confirm (window.confirm is unavailable in some webviews)
            if (!b.dataset.armed) { b.dataset.armed = '1'; b.textContent = '本当に削除'; setTimeout(() => { delete b.dataset.armed; b.textContent = '削除'; }, 3000); return; }
            try {
              await api(`/api/projects/${p.id}`, { method: 'DELETE' });
              await loadProjects(); await loadThreads(); renderList();
              if (curThread() && !projectById(curThread().project_id)) goHome();
            } catch (err) { toast(`削除に失敗: ${err.message}`, 'err'); }
          },
        }))));
    };
    renderList();
    body.append(h('form', {
      class: 'form',
      onsubmit: async (e) => {
        e.preventDefault();
        try {
          const p = await api('/api/projects', { method: 'POST', json: { title: title.value.trim(), workspace_root: root.value.trim() } });
          S.showEmpty = true; // a new project has no threads yet, so show where it went
          await loadProjects();
          close(); goHome(p.id); toast('プロジェクトを追加しました', 'ok');
        } catch (err) { toast(`追加に失敗: ${err.message}`, 'err'); }
      },
    }, field('名前', title), field('ワークスペースのパス', root, 'サーバーから見える絶対パス（git リポジトリ推奨）。削除してもファイルは消えません。'),
    h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit', text: '追加' }))), list);
    setTimeout(() => title.focus(), 0);
  });
}

/** Edit a project's title, default model, resident instructions and post-edit verify command (PATCH /api/projects/:id). */
function projectEditDialog(p, refreshList) {
  openModal('プロジェクト設定', (body, close) => {
    const title = h('input', { class: 'inp', value: p.title || '', 'aria-label': '名前' });
    let modelChanged = false;
    let clearModel = false;
    const picker = modelPanel({ value: p.default_model || defaultSelection(p.id), onChange: () => { modelChanged = true; } });
    const pickerWrap = h('div', { class: 'mp-embed' }, picker.el);
    const clearChk = h('input', {
      type: 'checkbox',
      onchange: (e) => { clearModel = e.target.checked; pickerWrap.classList.toggle('dim', clearModel); },
    });
    const instructions = h('textarea', { class: 'inp', rows: 3, placeholder: '初回ターンに自動付与するプロジェクト固有のルールや前提…', value: p.instructions || '', 'aria-label': '常駐指示' });
    const verify = h('input', { class: 'inp mono', placeholder: '例: cargo check / npm test（空欄で無効）', value: p.verify_command || '', autocapitalize: 'off', spellcheck: false, 'aria-label': '自動検証コマンド' });
    const go = h('button', { class: 'btn primary', type: 'submit', text: '保存' });
    body.append(h('form', {
      class: 'form',
      onsubmit: async (e) => {
        e.preventDefault(); if (e.submitter !== go) return;
        go.disabled = true;
        // Empty instructions / verify_command are sent as '' so the server clears them to null.
        const patch = { title: title.value.trim() || p.title, instructions: instructions.value.trim(), verify_command: verify.value.trim() };
        if (clearModel) patch.default_model = null;
        else if (modelChanged) patch.default_model = picker.get();
        try {
          await api(`/api/projects/${p.id}`, { method: 'PATCH', json: patch });
          await loadProjects();
          refreshList?.();
          close();
          toast('プロジェクト設定を保存しました', 'ok');
          if (p.id === S.projectId) { renderHero(); renderComposer(); }
        } catch (err) { go.disabled = false; toast(`保存に失敗: ${err.message}`, 'err'); }
      },
    },
    field('名前', title),
    field('既定モデル', h('div', { class: 'stack' },
      pickerWrap,
      h('label', { class: 'switch' }, clearChk, h('i'), h('span', { text: '既定モデルをクリア' })))),
    field('常駐指示', instructions, '初回ターンに自動で付与されます。空欄で無効。'),
    field('編集後の自動検証コマンド', verify, '編集ターン完了後に自動実行します。空欄で無効。'),
    h('div', { class: 'actions' }, go)));
    setTimeout(() => title.focus(), 0);
  }, { cls: 'form-modal' });
}

/** Runtime settings (GET/PATCH /api/settings). Opened from the sidebar and `/settings`. */
async function settingsDialog() {
  let data;
  try {
    data = await api('/api/settings');
  } catch (e) {
    toast(`設定を読み込めません: ${e.message}`, 'err');
    return;
  }
  const orig = data?.settings || data || {};
  const enabled = Array.isArray(data?.enabled_providers) && data.enabled_providers.length
    ? data.enabled_providers
    : (S.providers.length ? S.providers.map((p) => p.provider) : PROVIDER_FALLBACK);
  // Normalize once so the "changed?" comparison below is not fooled by null effort/agent.
  const normFallback = (m) => ({ provider: m.provider, model: m.model, ...(m.effort ? { effort: m.effort } : {}), ...(m.agent ? { agent: m.agent } : {}) });
  const origFallbacks = Array.isArray(orig.fallback_models) ? orig.fallback_models.map(normFallback) : [];
  const normNum = (v, fb) => { const n = Math.round(Number(v)); return Number.isFinite(n) ? Math.min(10, Math.max(0, n)) : fb; };
  const origBehavior = orig.follow_up_behavior === 'queue' ? 'queue' : 'steer';
  const origFixes = normNum(orig.verify_max_auto_fixes, 2);
  const origResume = orig.auto_resume_limited_threads !== false;
  const origRetries = Math.min(2, normNum(orig.rate_limit_max_retries, 2));
  const origMcp = orig.antigravity_mcp_enabled === true;
  const origProbe = orig.antigravity_quota_probe === true;

  let behavior = origBehavior;
  let modelChanged = false;
  let fallbacks = origFallbacks.map((m) => ({ ...m }));
  const picker = modelPanel({ value: orig.default_model || defaultSelection(S.projectId), onChange: () => { modelChanged = true; } });
  const behaviorSeg = segmented([
    ['steer', '割り込み', '実行中のターンに割り込んで指示を送る'],
    ['queue', 'キュー', '現在のターン終了後に送る'],
  ], behavior, (v) => { behavior = v; }, { label: '実行中メッセージの既定動作' });
  const fixesInp = h('input', { class: 'inp num', type: 'number', min: 0, max: 10, step: 1, inputmode: 'numeric', value: String(origFixes), 'aria-label': '検証失敗時の自動修正上限' });
  const retriesInp = h('input', { class: 'inp num', type: 'number', min: 0, max: 2, step: 1, inputmode: 'numeric', value: String(origRetries), 'aria-label': '容量エラー時の最大リトライ回数' });
  const resumeChk = h('input', { type: 'checkbox', checked: origResume, 'aria-label': 'レート制限時の自動再開' });
  const mcpChk = h('input', { type: 'checkbox', checked: origMcp, 'aria-label': 'Antigravity ネイティブ MCP 注入' });
  const probeChk = h('input', { type: 'checkbox', checked: origProbe, 'aria-label': 'Antigravity クォータ直接照会' });

  // Ordered fallback models: provider select + model id input to add, ↑ / ↓ / 削除 per row.
  const fbList = h('div', { class: 'fb-list' });
  const renderFallbacks = () => {
    fbList.replaceChildren(
      ...fallbacks.map((m, i) => h('div', { class: 'fb-row' },
        provDot(m.provider),
        h('span', { class: 'fb-model', text: `${provLabel(m.provider)} / ${m.model}` }),
        h('button', { type: 'button', class: 'btn xs', text: '↑', title: '上に移動', 'aria-label': `${m.model} を上に移動`, disabled: i === 0, onclick: () => { [fallbacks[i - 1], fallbacks[i]] = [fallbacks[i], fallbacks[i - 1]]; renderFallbacks(); } }),
        h('button', { type: 'button', class: 'btn xs', text: '↓', title: '下に移動', 'aria-label': `${m.model} を下に移動`, disabled: i === fallbacks.length - 1, onclick: () => { [fallbacks[i], fallbacks[i + 1]] = [fallbacks[i + 1], fallbacks[i]]; renderFallbacks(); } }),
        h('button', { type: 'button', class: 'btn xs danger-ghost', text: '削除', 'aria-label': `${m.model} を削除`, onclick: () => { fallbacks.splice(i, 1); renderFallbacks(); } }))),
      fallbacks.length ? null : h('p', { class: 'muted', text: 'フォールバックモデルはありません' }));
  };
  renderFallbacks();
  const fbProv = h('select', { class: 'inp sm', 'aria-label': 'フォールバックのプロバイダ' }, enabled.map((id) => h('option', { value: id, text: provLabel(id) })));
  const fbModel = h('input', { class: 'inp sm mono', placeholder: 'モデル ID（例: gpt-6-sol）', autocapitalize: 'off', spellcheck: false, 'aria-label': 'フォールバックのモデル' });
  const fbAdd = h('button', {
    type: 'button', class: 'btn sm', text: '追加',
    onclick: () => {
      const model = fbModel.value.trim();
      if (!model) { fbModel.focus(); return; }
      fallbacks.push({ provider: fbProv.value, model });
      fbModel.value = '';
      renderFallbacks();
    },
  });

  openModal('ランタイム設定', (body, close) => {
    const go = h('button', { class: 'btn primary', type: 'submit', text: '保存' });
    body.append(h('form', {
      class: 'form',
      onsubmit: async (e) => {
        e.preventDefault(); if (e.submitter !== go) return;
        go.disabled = true;
        // Partial update: only fields that changed from the loaded values are sent.
        const patch = {};
        if (modelChanged) patch.default_model = picker.get();
        if (behavior !== origBehavior) patch.follow_up_behavior = behavior;
        const fixes = normNum(fixesInp.value, origFixes);
        if (fixes !== origFixes) patch.verify_max_auto_fixes = fixes;
        if (resumeChk.checked !== origResume) patch.auto_resume_limited_threads = resumeChk.checked;
        const retries = Math.min(2, normNum(retriesInp.value, origRetries));
        if (retries !== origRetries) patch.rate_limit_max_retries = retries;
        if (JSON.stringify(fallbacks) !== JSON.stringify(origFallbacks)) patch.fallback_models = fallbacks;
        if (mcpChk.checked !== origMcp) patch.antigravity_mcp_enabled = mcpChk.checked;
        if (probeChk.checked !== origProbe) patch.antigravity_quota_probe = probeChk.checked;
        if (!Object.keys(patch).length) { close(); toast('変更はありません', '', 1800); return; }
        try {
          await api('/api/settings', { method: 'PATCH', json: patch });
          if (patch.default_model !== undefined || patch.follow_up_behavior !== undefined) {
            S.meta = {
              ...(S.meta || {}),
              ...(patch.default_model !== undefined ? { default_model: patch.default_model } : {}),
              ...(patch.follow_up_behavior !== undefined ? { follow_up_behavior: patch.follow_up_behavior } : {}),
            };
          }
          if (patch.follow_up_behavior !== undefined && !ls.get('t3.behavior', '')) S.behavior = patch.follow_up_behavior;
          close();
          toast('設定を保存しました（即時反映）', 'ok');
          renderComposer();
        } catch (err) { go.disabled = false; toast(`保存に失敗: ${err.message}`, 'err'); }
      },
    },
    field('既定モデル', h('div', { class: 'mp-embed' }, picker.el)),
    field('実行中メッセージの既定動作', behaviorSeg, '実行中に新しいメッセージを送ったときの動作。割り込みは現在のターンを止めて指示を送り、キューはターン終了後に送ります。'),
    field('検証失敗時の自動修正上限', fixesInp, '検証が失敗したときに自動で修正を試みる回数の上限（0〜10）。'),
    field('レート制限時の自動再開', h('label', { class: 'switch' }, resumeChk, h('i'), h('span', { text: 'レート制限で停止したスレッドを自動で再開する' }))),
    field('容量エラー時の最大リトライ回数', retriesInp, '一時的な容量制限だけを同じプロバイダで最大 2 回再試行します。アカウントのクォータ上限は再試行しません。'),
    field('クォータ枯渇時のフォールバックモデル', h('div', { class: 'stack' }, fbList, h('div', { class: 'fb-add' }, fbProv, fbModel, fbAdd)), 'プロバイダのクォータが枯渇したときに上から順に試します。'),
    field('Antigravity MCP', h('label', { class: 'switch' }, mcpChk, h('i'), h('span', { text: 'ネイティブ MCP 注入を有効にする' })), '有効にする前に `t3d setup-agy-mcp` で MCP 連携を設定してください。'),
    field('Antigravity クォータ照会', h('label', { class: 'switch' }, probeChk, h('i'), h('span', { text: 'Antigravity のクォータを直接照会する' }))),
    h('div', { class: 'actions' }, go)));
    setTimeout(() => picker.search.focus(), 0);
  }, { cls: 'form-modal' });
}

function forkDialog() {
  const t = curThread(); if (!t) return;
  openModal('分岐・モデル切替', (body, close) => {
    const title = h('input', { class: 'inp', value: `${cleanTitle(t.title)} (分岐)`, 'aria-label': 'タイトル' });
    const picker = modelPanel({ value: S.compose.sel || t.model_selection });
    const memo = h('textarea', { class: 'inp', rows: 3, placeholder: '空欄ならサーバー側が会話履歴から引き継ぎ要約を作成します', 'aria-label': '引き継ぎメモ' });
    const go = h('button', { class: 'btn primary', type: 'submit', text: '分岐して開く' });
    body.append(h('form', {
      class: 'form',
      onsubmit: async (e) => {
        e.preventDefault(); if (e.submitter !== go) return;
        go.disabled = true;
        const req = { title: title.value.trim() || undefined, target_model: picker.get() };
        if (memo.value.trim()) req.handoff_summary = memo.value.trim();
        try {
          const r = await api(`/api/threads/${t.id}/fork`, { method: 'POST', json: req });
          const nt = r.thread || r;
          close(); toast('分岐しました', 'ok');
          await loadThreads(); await openThread(nt.id);
        } catch (err) { go.disabled = false; toast(`分岐に失敗: ${err.message}`, 'err'); }
      },
    }, h('p', { class: 'muted', text: `現在: ${provLabel(t.model_selection?.provider)} / ${t.model_selection?.model}。会話の文脈を引き継いだ新しいスレッドを、選んだプロバイダ・モデルで作ります。元のスレッドはそのまま残ります。` }),
    field('新スレッドのタイトル', title), field('分岐先のモデル', h('div', { class: 'mp-embed' }, picker.el)), field('引き継ぎメモ（任意）', memo),
    h('div', { class: 'actions' }, go)));
  }, { cls: 'form-modal' });
}

function delegateDialog(initialTask = '') {
  const t = curThread(); if (!t) return;
  const taskText = typeof initialTask === 'string' ? initialTask : '';
  openModal('並列委譲（子スレッド）', (body, close) => {
    const draft = taskText || ta().value.trim();
    const title = h('input', { class: 'inp', placeholder: '例: テストを書く', 'aria-label': 'タイトル' });
    const task = h('textarea', { class: 'inp', rows: 4, required: true, placeholder: '子エージェントへの指示（背景・完了条件を含める）', value: draft, 'aria-label': 'タスク' });
    const picker = modelPanel({ value: S.compose.sel || t.model_selection });
    let isolation = 'shared'; let mode = t.runtime_mode || 'approval-required'; let plan = t.interaction_mode === 'plan';
    const base = h('input', { class: 'inp mono', placeholder: 'ベース ref（空欄で現在のブランチ）', hidden: true, spellcheck: false, 'aria-label': 'ベース ref' });
    const iso = segmented([['shared', '共有 (shared)'], ['worktree', 'git worktree（並列編集向け）']], isolation, (v) => { isolation = v; base.hidden = v !== 'worktree'; }, { label: '作業ツリー' });
    const go = h('button', { class: 'btn primary', type: 'submit', text: '委譲を開始' });
    body.append(h('form', {
      class: 'form',
      onsubmit: async (e) => {
        e.preventDefault(); if (e.submitter !== go) return;
        if (!task.value.trim()) { task.focus(); return; }
        go.disabled = true;
        const spec = {
          parent_thread_id: t.id, title: title.value.trim() || oneLine(task.value, 40), task: task.value.trim(),
          model_selection: picker.get(), isolation, base_ref: base.value.trim() || null, runtime_mode: mode, interaction_mode: plan ? 'plan' : 'default',
        };
        try {
          const r = await api(`/api/threads/${t.id}/delegate`, { method: 'POST', json: spec });
          close(); toast(`子スレッドを開始しました: ${r.thread ? cleanTitle(r.thread.title) : ''}`, 'ok');
          if (draft && ta().value.trim() === draft) { ta().value = ''; autosize(); syncSendEnabled(); }
          await loadThreads(); loadDetailSoon();
        } catch (err) { go.disabled = false; toast(`委譲に失敗: ${err.message}`, 'err'); }
      },
    }, field('タイトル', title), field('タスク', task), field('子のモデル', h('div', { class: 'mp-embed' }, picker.el)),
    field('作業ツリー', h('div', { class: 'stack' }, iso, base), 'worktree は親と別ブランチで編集するため、複数の子を同時に走らせても衝突しません'),
    permPanel({ mode, plan, maxMode: t.runtime_mode, planForced: t.interaction_mode === 'plan', onMode: (v) => { mode = v; }, onPlan: (v) => { plan = v; } }),
    h('div', { class: 'actions' }, go)));
    setTimeout(() => task.focus(), 0);
  }, { cls: 'form-modal' });
}

// Search helpers (plainSnippet, searchTerms) live in web/js/thread-helpers.js (Wave 2 / G-6).
/** Text nodes with <mark> around every query term (works for trigram and 1–2 character LIKE searches alike). */
function highlight(text, terms) {
  if (!terms.length) return [text];
  const re = new RegExp(`(${terms.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`, 'giu');
  return text.split(re).map((part, i) => (i % 2 ? h('mark', { text: part }) : part)).filter((x) => x !== '');
}
// aroundMatch lives in web/js/thread-helpers.js (Wave 2 / G-6).
// groupHits lives in web/js/thread-helpers.js (Wave 2 / G-6).

function searchDialog(initialQuery = '') {
  const open = $('dialog.search');
  if (open) { open.close(); return; }
  const query = typeof initialQuery === 'string' ? initialQuery : '';
  closeDrawer();
  openModal('全文検索', (body, close) => {
    const inp = h('input', { class: 'srch-input', type: 'text', enterKeyHint: 'search', placeholder: '会話・コマンド出力を検索（日本語対応）', autocomplete: 'off', spellcheck: false, 'aria-label': '検索語', value: query });
    const list = h('ul', { class: 'hits', role: 'listbox' });
    const note = h('div', { class: 'srch-note', role: 'status' });
    let options = []; let sel = 0; let seq = 0;
    const select = (i, scroll) => {
      sel = i;
      options.forEach((o, k) => { o.el.classList.toggle('sel', k === i); o.el.setAttribute('aria-selected', String(k === i)); });
      if (scroll) options[i]?.el.scrollIntoView({ block: 'nearest' });
    };
    const go = async (x) => { close(); await openThread(x.thread_id); if (x.item_id) await jumpToItem(x.item_id); };
    const draw = (groups, terms) => {
      options = [];
      const option = (el, target) => {
        const i = options.length;
        el.setAttribute('role', 'option');
        el.addEventListener('click', () => go(target));
        el.addEventListener('mousemove', () => { if (sel !== i) select(i); });
        options.push({ el, target });
        return el;
      };
      list.replaceChildren(...groups.map((g) => {
        const th = threadById(g.thread_id);
        const head = h('div', { class: 'ht' }, th ? provDot(th.model_selection?.provider) : null, h('span', { class: 'ht-title' }, highlight(g.title, terms)), th ? h('em', { text: projectTitle(th.project_id) }) : null, h('small', { text: fmtAgo(g.updated_at) }));
        const li = h('li', { class: 'hit-group', role: 'presentation', dataset: { thread: g.thread_id } });
        if (!g.snippets.length) li.append(option(h('div', { class: 'hit' }, head), { thread_id: g.thread_id }));
        else {
          head.addEventListener('click', () => go({ thread_id: g.thread_id, item_id: g.snippets[0].item_id }));
          li.append(head, ...g.snippets.map((s) => option(h('div', { class: 'hit sub' }, h('div', { class: 'sn' }, highlight(s.text, terms))), { thread_id: g.thread_id, item_id: s.item_id })));
        }
        return li;
      }));
      if (options.length) select(0);
    };
    const recent = () => {
      draw(S.threads.filter((t) => !t.archived).sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at)).slice(0, 8)
        .map((t) => ({ thread_id: t.id, title: cleanTitle(t.title), updated_at: t.updated_at, snippets: [] })), []);
      note.textContent = options.length ? '最近のスレッド' : 'スレッドはまだありません';
    };
    const run = debounce(async () => {
      const q = inp.value.trim();
      const my = ++seq;
      if (!q) { recent(); return; }
      try {
        const r = await api(`/api/search?q=${encodeURIComponent(q)}&limit=60`);
        if (my !== seq) return;
        const terms = searchTerms(q);
        const groups = groupHits(Array.isArray(r) ? r : [], terms);
        draw(groups, terms);
        note.textContent = groups.length ? `${groups.length}スレッド` : '一致なし';
      } catch (e) { note.textContent = `検索に失敗: ${e.message}`; }
    }, 120);
    inp.addEventListener('input', run);
    inp.addEventListener('keydown', (e) => {
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault(); if (!options.length) return;
        select((sel + (e.key === 'ArrowDown' ? 1 : -1) + options.length) % options.length, true);
      } else if (e.key === 'Enter' && options[sel]) { e.preventDefault(); go(options[sel].target); }
    });
    body.append(h('div', { class: 'srch-row' }, iconEl('search'), inp, h('kbd', { text: 'esc' })), note, list);
    if (query.trim()) run(); else recent();
    setTimeout(() => inp.focus(), 0);
  }, { cls: 'search' });
}

// ───────────────────────── usage: data (T3 Code UsagePage) ─────────────────────────


function loadUsage(days, { refresh = false } = {}) {
  const u = S.usage;
  if (!refresh && u.pending.has(days)) return u.pending.get(days);
  const token = uiFence.next(`usage:${days}`);
  if (refresh) u.refreshing.add(days);
  const latest = () => uiFence.isCurrent(`usage:${days}`, token); // an older response must never overwrite a newer one
  const p = api(`/api/usage?days=${days}&tz_offset_mins=${-new Date().getTimezoneOffset()}${refresh ? '&refresh=1' : ''}`)
    .then(normalizeUsage)
    .then((d) => { if (latest()) { u.cache.set(days, d); u.errors.delete(days); } })
    .catch((e) => { if (latest()) u.errors.set(days, e.message || String(e)); })
    .finally(() => {
      if (!latest()) return;
      u.pending.delete(days); u.refreshing.delete(days);
      renderUsagePill(); u.onchange?.(days);
    });
  u.pending.set(days, p);
  u.onchange?.(days);
  return p;
}
const loadUsageSoon = debounce(() => { loadUsage(7); if (S.usage.onchange && S.usage.days !== 7) loadUsage(S.usage.days); }, 5000);

function renderUsagePill() {
  const d = S.usage.cache.get(7);
  const pill = $('#usage-pill');
  const btn = $('#btn-usage');
  const hint = `使用量を開く (${kbd('U')})`;
  const limits = limitsSummary(Date.now());
  btn.classList.toggle('limit-out', limits.exhausted);
  const tooltip = (head) => [head, limits.text, hint].filter(Boolean).join('\n');
  if (!d) {
    const err = S.usage.errors.get(7);
    pill.textContent = err ? '–' : '…';
    btn.title = tooltip(err ? `使用量を取得できません: ${err}` : '');
    return;
  }
  const t = d.totals;
  pill.textContent = `${t.cost_usd > 0 || !t.total_tokens ? fmtUsd(t.cost_usd) : `${fmtCompact(t.total_tokens)} tok`} · 7日`;
  btn.title = tooltip(`過去7日間: ${fmtUsd(t.cost_usd)}（API 推定）· ${fmtCompact(t.total_tokens)} トークン · ${fmtNum(t.sessions)} セッション`);
}

// ───────────────────────── usage: limits (T3 Code UsageLimits) ─────────────────────────


function loadUsageLimits({ refresh = false } = {}) {
  const l = S.limits;
  if (l.pending && (!refresh || l.refreshing)) return l.pending;
  const token = uiFence.next('limits');
  const latest = () => uiFence.isCurrent('limits', token); // an older response must never overwrite a newer one
  l.refreshing = refresh;
  l.pending = api(`/api/usage/limits${refresh ? '?refresh=1' : ''}`)
    .then(normalizeLimits)
    .then((d) => { if (latest()) { l.data = d; l.error = ''; l.fetchedAt = Date.now(); } })
    .catch((e) => { if (latest()) l.error = e.message || String(e); })
    .finally(() => {
      if (!latest()) return;
      l.pending = null; l.refreshing = false;
      renderLimitSurfaces();
    });
  l.onchange?.();
  return l.pending;
}
const loadUsageLimitsSoon = debounce(() => loadUsageLimits(), 5000);
/** Everything that shows limits; also run on a timer so countdowns and passed resets stay current. */
function renderLimitSurfaces() { renderUsagePill(); syncLimitAlert(); S.limits.onchange?.(); if (shownRail() === 'context') renderContextPanel(); }


/** The sidebar tooltip line (tightest live window per provider) and whether anything is used up. */
function limitsSummary(now) {
  return limitsSummaryData(S.limits.data?.providers || [], now);
}

/** Pill above the textarea while the selected provider is out of quota or nearly so. A live region: touched only on change. */
function syncLimitAlert() {
  const box = $('#limit-alert');
  const id = uId(S.compose.sel?.provider || curThread()?.model_selection?.provider);
  const p = S.limits.data?.providers.find((x) => x.id === id);
  const now = Date.now();
  const live = p?.windows.filter((w) => !limitIsReset(w, now)) || [];
  // among used-up windows the one that blocks longest matters; otherwise the tightest one
  const out = live.filter((w) => w.remaining <= 0).sort((a, b) => b.resetsAt - a.resetsAt)[0];
  const w = out || live.filter((x) => x.remaining <= LIMIT_CRITICAL).sort((a, b) => a.remaining - b.remaining)[0];
  let text = '';
  if (w) {
    // a limit observed at run time has no quota name, only the fact that it was hit
    const pooled = p.windows.filter((x) => x.kind === w.kind).length > 1; // e.g. one 5-hour window per model pool
    const name = pooled ? `${w.label} ` : w.kind === 'session' ? 'セッション' : w.label;
    const what = w.id === 'runtime' ? w.label : `${name}上限${out ? '到達' : 'が残りわずか'}`;
    const left = fmtResetIn(w.resetsAt, now);
    const when = left.startsWith('あと') ? `${left}でリセット` : left;
    text = `${p.label} ${what}（残り ${fmtLeft(w.remaining)}${when ? ` · ${when}` : ''}）`;
  }
  const inThread = !!curThread();
  const key = text && `${out ? 'out' : 'low'}:${inThread ? 'thread' : 'home'}:${text}`;
  if ((box.dataset.key || '') === key) return;
  box.dataset.key = key;
  const focused = box.contains(document.activeElement);
  box.replaceChildren(...(text ? [h('button', {
    type: 'button', class: `limit-pill${out ? ' out' : ''}`, title: '使用量の「上限」を開く', onclick: () => usageDialog({ metric: 'limits' }),
  }, iconEl('alert'), h('span', { class: 'limit-pill-text', text }), h('span', { class: 'limit-pill-more', text: '— 詳細' })),
  h('button', {
    type: 'button', class: 'limit-switch', title: inThread ? '別モデルへ分岐する' : 'モデルを切り替える',
    onclick: () => { if (inThread) forkDialog(); else openModelPopover($('#btn-model')); },
  }, iconEl('split'), h('span', { text: inThread ? '別モデルへ分岐' : 'モデル切替' }))] : []));
  if (focused) $('button', box)?.focus();
}


/** The thick bar: remaining fill, hatched refill region, even-pace tick, and the countdown / reset-credit pill. */
function limitBar(p, w, st, now) {
  const { upcoming, expired, timeLeft } = st;
  const fill = h('span', { class: 'u-lwin-fill' });
  fill.style.width = w.remaining > 0 ? `max(2px, ${w.remaining}%)` : '0';
  let used = null;
  if (st.refill) { used = h('span', { class: 'u-lwin-used' }); used.style.width = `${st.refill}%`; }
  const pill = upcoming || p.credits ? h('span', { class: 'u-lwin-pill', 'aria-hidden': 'true' },
    upcoming ? [iconEl('refresh'), h('span', { class: 'u-lwin-in', text: fmtDurationJa(w.resetsAt - now, ' ') })] : null,
    upcoming && p.credits ? h('span', { text: '·' }) : null,
    p.credits ? [iconEl('ticket'), h('span', { class: 'u-lwin-credits', text: String(p.credits.count) })] : null) : null;
  const label = [
    `${p.label} ${w.label}: 残り ${fmtLeft(w.remaining)}`,
    timeLeft == null ? null : `均等なペースなら残り ${timeLeft}%`,
    upcoming ? `${fmtDurationJa(w.resetsAt - now)}後にリセット` : expired ? 'リセット済' : 'リセット時刻不明',
    p.credits ? `リセットクレジット ${p.credits.count} 件` : null,
    '詳細を表示',
  ].filter(Boolean).join(' · ');
  const bar = h('button', {
    type: 'button', class: `u-lwin-bar${timeLeft == null ? '' : ' paced'}`, 'aria-label': label, 'aria-haspopup': 'dialog', 'aria-expanded': 'false',
    dataset: { win: `${p.id}:${w.id || w.label}` }, onclick: (e) => openLimitPopover(e.currentTarget, p, w),
  },
  h('span', { class: 'u-lwin-track', 'aria-hidden': 'true' }, h('span', { class: 'u-lwin-layers' }, fill, used)),
  timeLeft == null ? null : h('span', { class: 'u-lwin-tick', 'aria-hidden': 'true' }),
  pill);
  if (timeLeft != null) bar.style.setProperty('--tick', `clamp(3px, ${timeLeft}%, calc(100% - 3px))`);
  return bar;
}

/** One quota window as its own card: label and big remaining share on the left, the bar on the right. */
function limitCard(p, w, now) {
  const st = limitState(w, now);
  let note = null;
  if (st.pace) {
    note = iconEl(st.pace.icon, `u-lwin-pace ${st.pace.cls}`);
    for (const [k, v] of Object.entries({ role: 'img', title: st.pace.title, 'aria-label': st.pace.title })) note.setAttribute(k, v);
  } else if (st.expired) note = h('span', { class: 'u-lwin-note', text: 'リセット済' });
  return h('div', { class: 'u-lwin-card', dataset: { window: w.id || w.label } },
    h('div', { class: 'u-lwin-meta' },
      h('span', { class: 'u-lwin-label', text: w.label }),
      h('div', { class: 'u-lwin-stat' }, h('b', { class: `u-lwin-pct${st.level}`, text: fmtLeft(w.remaining) }), h('span', { class: 'u-lwin-unit', text: '残り' }), note)),
    limitBar(p, w, st, now));
}

/** A provider section: header, then one card per window. */
function limitPool(p, now) {
  const source = limitSource(p.source);
  const pool = h('section', { class: 'u-lpool', 'aria-label': `${p.label} の上限`, dataset: { provider: p.id } },
    h('header', { class: 'u-lpool-head' }, uDot(p.color), h('h3', { text: p.label }),
      p.plan ? h('span', { class: 'u-limit-plan', text: p.plan }) : null,
      source ? h('span', { class: 'u-limit-source', title: `取得元: ${p.source}`, text: source }) : null,
      p.windows.some((w) => limitIsOut(w, now)) ? h('span', { class: 'u-limit-status', text: '上限到達' }) : null),
    p.windows.map((w) => limitCard(p, w, now)),
    p.message ? h('p', { class: 'u-limit-msg', text: p.message }) : null);
  pool.style.setProperty('--pc', p.color);
  return pool;
}

/** Detail panel of one window (UsageLimitsPooled popover), with the reset-credit action when the provider holds any. */
function limitDetail(p, w, now) {
  const st = limitState(w, now);
  const rows = (list) => h('dl', { class: 'u-lpop-rows' }, list.filter(Boolean).flatMap(([k, v]) => [h('dt', { text: k }), h('dd', { text: v })]));
  const reset = !w.resetsAt ? null : st.upcoming
    ? `${fmtResetAt(w.resetsAt, now)} · ${fmtDurationJa(w.resetsAt - now)}後` : `${fmtResetAt(w.resetsAt, now)}（リセット済）`;
  const c = p.credits;
  return [
    h('header', { class: 'u-lpop-head' }, uDot(p.color), h('div', {}, h('b', { text: p.label }), h('small', { text: w.label }))),
    p.plan ? rows([['プラン', p.plan]]) : null,
    rows([
      ['残り', fmtLeft(w.remaining)],
      reset && ['リセット', reset],
      st.timeLeft != null && ['均等なペース', `現時点で残り ${st.timeLeft}%`],
      st.refill && ['回復量', `プールの +${Math.round(st.refill)}%`],
    ]),
    c ? h('footer', { class: 'u-lpop-foot' },
      h('span', { text: `${c.count} 件を保有${c.nextExpiresAt > now ? ` · ${fmtDurationJa(c.nextExpiresAt - now)}後に期限切れ` : ''}` }),
      h('button', {
        type: 'button', class: 'btn sm', disabled: S.limits.redeeming, text: S.limits.redeeming ? '適用中…' : 'リセットを使用',
        onclick: () => {
          const anchor = getPopover()?.anchor;
          closePopover();
          anchor?.focus(); // the confirm dialog hands focus back here when it closes
          confirmResetCredit(p);
        },
      })) : null,
  ].filter(Boolean);
}

function openLimitPopover(anchor, p, w, { focus = true } = {}) {
  const el = openPopover(anchor, limitDetail(p, w, Date.now()), { cls: 'u-lpop', align: 'center', below: 'auto' });
  if (!el) return;
  el.setAttribute('aria-label', `${p.label} ${w.label} の詳細`);
  el.tabIndex = -1;
  if (focus) el.focus({ preventScroll: true });
}

function confirmResetCredit(p) {
  openModal('リセットクレジットを使用しますか？', (body, close) => {
    const cancel = h('button', { type: 'button', class: 'btn', text: 'キャンセル', onclick: close });
    const ok = h('button', {
      type: 'button', class: 'btn primary', text: 'リセットを使用',
      onclick: () => {
        if (S.limits.redeeming) return;
        ok.disabled = true; cancel.disabled = true; ok.textContent = '適用中…';
        redeemResetCredit(p, close);
      },
    });
    body.append(h('div', { class: 'form' },
      h('p', { text: `${p.label} のリセットクレジットを 1 件消費して、使用上限をリセットします。（保有: ${p.credits.count} 件）` }),
      h('div', { class: 'actions' }, cancel, ok)));
    cancel.focus();
  }, { cls: 'limit-confirm' });
}

const RESET_OUTCOMES = {
  reset: ['ok', 'リセットを適用しました。'],
  nothingToReset: ['info', 'リセットする上限がありません。'],
  noCredit: ['warn', '使用できるリセットクレジットがありません。'],
  alreadyRedeemed: ['info', 'このリセットは適用済みです。'],
};

async function redeemResetCredit(p, close) {
  const l = S.limits;
  l.redeeming = true;
  let res; let failure;
  try { res = await api('/api/usage/limits/reset-credit', { method: 'POST', json: { provider: p.rawProvider || p.id } }); } catch (e) { failure = e; }
  // a limits request that is still in flight may predate the redemption: drop its answer
  uiFence.invalidate('limits'); l.pending = null; l.refreshing = false; l.redeeming = false;
  close();
  let data = null;
  try { if (res?.limits) data = normalizeLimits(res.limits); } catch { /* unusable payload: fetch it again below */ }
  if (data) { l.data = data; l.error = ''; l.fetchedAt = Date.now(); renderLimitSurfaces(); } else loadUsageLimits({ refresh: true });
  if (failure) { toast(`リセットを適用できませんでした: ${failure.message || failure}`, 'err', 6000); return; }
  const [kind, fallback] = Object.hasOwn(RESET_OUTCOMES, res?.outcome) ? RESET_OUTCOMES[res.outcome] : ['warn', 'リセットの結果を確認できませんでした。'];
  toast(uText(res?.message, 400) || fallback, kind, 6000);
}

function limitsView(d) {
  const now = Date.now();
  const pools = d.providers.filter((p) => p.windows.length);
  const notes = d.providers.filter((p) => !p.windows.length);
  if (!d.providers.length) return uEmpty('上限を確認できるプロバイダがありません');
  return h('div', { class: 'u-limits' },
    pools.map((p) => limitPool(p, now)),
    notes.length ? h('section', { class: 'u-limit-notes', 'aria-label': '上限を表示できないプロバイダ' },
      h('h3', { text: '上限を表示できないプロバイダ' }),
      h('ul', {}, notes.map((p) => h('li', { dataset: { provider: p.id, status: p.status } },
        h('div', { class: 'u-limit-note-head' }, uDot(p.color), h('b', { text: p.label }),
          h('span', { class: 'u-limit-source', text: p.status === 'unsupported' ? '非対応' : p.status === 'unavailable' ? '取得不可' : '情報なし' })),
        p.message ? h('p', { text: p.message }) : null,
        p.status === 'unavailable' ? h('p', { text: '更新ボタンで再試行できます。' }) : null)))) : null);
}

const limitsSkeleton = () => h('div', { class: 'u-limits u-skel', 'aria-busy': 'true', 'aria-label': '上限を取得中' },
  h('i', { class: 'card' }), h('i', { class: 'card' }), h('p', { class: 'muted', text: '上限を取得中…' }));

// ───────────────────────── usage: view ─────────────────────────
const uMetricKey = () => (S.usage.metric === 'cost' ? 'cost_usd' : 'total_tokens');
const uShareKey = () => (S.usage.metric === 'cost' ? 'cost_share' : 'token_share');
const uFormat = (v) => (S.usage.metric === 'cost' ? fmtUsd(v) : fmtCompact(v));

/** Applies the provider filter and the active metric to one payload. */
function usageView(d) {
  const key = uMetricKey();
  const rank = (a, b) => b[key] - a[key] || b.total_tokens - a.total_tokens;
  const ranked = [...d.providers].sort(rank);
  const visible = ranked.filter((p) => !S.usage.hidden.has(p.id));
  const filtered = visible.length !== ranked.length;
  const totals = filtered ? { ...uSum(visible), reasoning_tokens: 0 } : d.totals;
  // the server's shares are authoritative until the filter changes the denominator
  const share = (row) => (!filtered && row[uShareKey()]) || (totals[key] > 0 ? Math.min(1, row[key] / totals[key]) : 0);
  const models = d.models.filter((m) => !S.usage.hidden.has(m.id)).sort(rank);
  const columns = d.buckets.map((b) => {
    const parts = visible.map((p) => ({ p, cost_usd: b.by.get(p.id)?.cost_usd || 0, total_tokens: b.by.get(p.id)?.total_tokens || 0 }));
    return { bucket: b, parts, cost_usd: parts.reduce((a, x) => a + x.cost_usd, 0), total_tokens: parts.reduce((a, x) => a + x.total_tokens, 0) };
  });
  return { key, ranked, visible, filtered, totals, share, models, columns, hourly: d.window.hourly };
}

const uTint = (el, color) => { el.style.background = color; return el; };
const uDot = (color) => uTint(h('i', { class: 'u-dot', 'aria-hidden': 'true' }), color);
function uBar(fraction, color, cls = '') {
  const fill = uTint(h('i'), color);
  fill.style.width = fraction > 0 ? `max(4px, ${Math.min(100, fraction * 100)}%)` : '0';
  return h('div', { class: `u-bar ${cls}`, 'aria-hidden': 'true' }, fill);
}
const uEmpty = (text = 'この期間の利用はありません') => h('div', { class: 'u-empty', text });


function tickText(v, step) {
  if (S.usage.metric === 'tokens') return v === 0 ? '0' : fmtCompact(v);
  if (v === 0) return '$0';
  let digits = 0;
  while (digits < 4 && Math.abs(step * 10 ** digits - Math.round(step * 10 ** digits)) > 1e-6) digits += 1;
  if (digits === 1) digits = 2;
  return `$${v.toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits })}`;
}


/** UsageProviderChart: overlapping monotone areas, one per provider, each from the zero baseline. */
function usageChart(view) {
  const { columns, visible, key, hourly } = view;
  const n = columns.length;
  const scale = niceScale(Math.max(0, ...columns.flatMap((c) => c.parts.map((x) => x[key]))));
  const px = (i) => (n > 1 ? (i / (n - 1)) * 100 : 50); // percent
  const py = (v) => (1 - v / scale.max) * 100;
  const at = (el, v) => { el.style.top = `${py(v)}%`; return el; };
  const yaxis = h('div', { class: 'u-yaxis', 'aria-hidden': 'true' },
    scale.labeled ? scale.ticks.map((v) => at(h('span', { text: tickText(v, scale.step) }), v)) : null);
  const graph = svgNode('svg', { class: 'u-svg', viewBox: '0 0 1000 1000', preserveAspectRatio: 'none', 'aria-hidden': 'true' });
  const series = visible.map((p, k) => ({ p, values: columns.map((c) => c.parts[k][key]) }))
    .filter((s) => s.values.some((v) => v > 0))
    .sort((a, b) => b.values.reduce((x, y) => x + y, 0) - a.values.reduce((x, y) => x + y, 0)); // small series paint on top
  for (const s of series) {
    const pts = s.values.map((v, i) => [px(i) * 10, py(v) * 10]);
    if (pts.length === 1) pts.splice(0, 1, [0, pts[0][1]], [1000, pts[0][1]]);
    const line = monotonePath(pts);
    const area = svgNode('path', { class: 'u-area', d: `${line}L${pts.at(-1)[0]} 1000L${pts[0][0]} 1000Z`, 'fill-opacity': '0.12', stroke: 'none' });
    const stroke = svgNode('path', { class: 'u-line', d: line, fill: 'none', 'stroke-width': '2', 'vector-effect': 'non-scaling-stroke', 'stroke-linejoin': 'round', 'stroke-linecap': 'round' });
    area.style.fill = s.p.color; stroke.style.stroke = s.p.color;
    area.dataset.provider = s.p.id; stroke.dataset.provider = s.p.id;
    graph.append(area, stroke);
  }
  const cross = h('div', { class: 'u-cross', hidden: true, 'aria-hidden': 'true' });
  const dots = series.map((s) => { const d = h('i', { class: 'u-hdot', hidden: true, 'aria-hidden': 'true', dataset: { provider: s.p.id } }); d.style.color = s.p.color; return d; });
  const tip = h('div', { class: 'u-tip', role: 'status', hidden: true });
  const plot = h('div', {
    class: 'u-plot', tabindex: 0, role: 'group',
    'aria-label': `${hourly ? '時間別' : '日別'}の${S.usage.metric === 'cost' ? 'コスト' : 'トークン'}グラフ。左右キーで期間を移動`,
  }, scale.ticks.map((v) => at(h('div', { class: `u-grid${v === 0 ? ' base' : ''}`, 'aria-hidden': 'true' }), v)), graph, cross, dots,
  n && scale.labeled ? null : uEmpty(), tip);

  let active = -1;
  const hide = () => { active = -1; tip.hidden = true; cross.hidden = true; dots.forEach((d) => { d.hidden = true; }); };
  const show = (i, x, y) => {
    if (i !== active) {
      active = i;
      const c = columns[i];
      cross.style.left = `${px(i)}%`;
      dots.forEach((d, k) => { d.style.left = `${px(i)}%`; d.style.top = `${py(series[k].values[i])}%`; });
      const line = (cls, head, row) => h('div', { class: cls }, head, h('span', { class: 'u-tip-v' },
        h('b', { text: fmtUsd(row.cost_usd) }), h('small', { text: `${fmtNum(Math.round(row.total_tokens))} tok` })));
      const used = c.parts.filter((p) => p.cost_usd > 0 || p.total_tokens > 0);
      tip.replaceChildren(h('div', { class: 'u-tip-h', text: bucketTitle(c.bucket, hourly) }),
        ...(used.length ? used.map((p) => line('u-tip-row', h('span', { class: 'u-tip-l' }, uDot(p.p.color), p.p.label), p)) : [h('div', { class: 'u-tip-l', text: '利用なし' })]),
        line('u-tip-row total', h('span', { class: 'u-tip-l', text: '合計' }), c));
    }
    cross.hidden = false; tip.hidden = false;
    dots.forEach((d) => { d.hidden = false; });
    const w = tip.offsetWidth; const th = tip.offsetHeight;
    const left = x + 14 + w <= plot.clientWidth ? x + 14 : x - 14 - w;
    const top = y + 12 + th <= plot.clientHeight ? y + 12 : y - 12 - th;
    tip.style.left = `${Math.max(0, Math.min(left, plot.clientWidth - w))}px`;
    tip.style.top = `${Math.max(0, Math.min(top, plot.clientHeight - th))}px`;
  };
  const point = (e) => {
    const r = plot.getBoundingClientRect();
    if (!n || !r.width) return;
    const x = e.clientX - r.left;
    show(Math.max(0, Math.min(n - 1, Math.round((x / r.width) * (n - 1)))), x, e.clientY - r.top);
  };
  plot.addEventListener('pointermove', point);
  plot.addEventListener('pointerdown', point);
  plot.addEventListener('pointerleave', (e) => { if (e.pointerType === 'mouse') hide(); }); // touch keeps the tooltip until it taps elsewhere
  plot.addEventListener('blur', hide);
  plot.addEventListener('keydown', (e) => {
    if (!n || (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight')) return;
    e.preventDefault();
    const i = active < 0 ? n - 1 : Math.max(0, Math.min(n - 1, active + (e.key === 'ArrowLeft' ? -1 : 1)));
    show(i, (px(i) / 100) * plot.clientWidth, 8);
  });

  const xaxis = h('div', { class: 'u-xaxis', 'aria-hidden': 'true' }, axisMarks(columns, hourly).map((i) => {
    const x = px(i);
    const el = h('span', { class: x < 4 ? 'start' : x > 96 ? 'end' : '', text: bucketTick(columns[i].bucket, hourly) });
    el.style.left = `${x}%`;
    return el;
  }));
  return { el: h('div', { class: 'u-chart-box' }, h('div', { class: 'u-chart' }, yaxis, plot), xaxis), hide, plot };
}

/** Left hero column: headline metric and the ranked provider list, which doubles as the filter. */
function usageSummary(view, rerender) {
  const cost = S.usage.metric === 'cost';
  const t = view.totals;
  const providers = view.ranked.map((p) => {
    const off = S.usage.hidden.has(p.id);
    const share = off ? 0 : view.share(p);
    return h('button', {
      type: 'button', class: `u-prov${off ? ' off' : ''}`, dataset: { provider: p.id }, 'aria-pressed': String(!off),
      title: off ? `${p.label} を表示する` : `${p.label} を非表示にする`,
      onclick: () => { off ? S.usage.hidden.delete(p.id) : S.usage.hidden.add(p.id); rerender(); },
    },
    h('span', { class: 'u-prov-top' }, uDot(p.color), h('span', { class: 'u-prov-name', text: p.label }), h('span', { class: 'u-prov-val', text: off ? '–' : uFormat(p[view.key]) })),
    uBar(share, p.color),
    h('span', { class: 'u-prov-sub' }, h('span', { text: off ? '非表示' : `${fmtNum(p.sessions)} セッション` }), h('span', { text: off ? '' : fmtShare(share) })));
  });
  return h('div', { class: 'u-summary' },
    h('div', { class: 'u-headline' },
      h('p', { class: 'u-big', text: uFormat(t[view.key]) }),
      h('p', { class: 'u-sub', text: cost ? `${fmtNum(t.sessions)} セッション · API 推定` : `${fmtNum(t.sessions)} セッション · ${fmtNum(t.requests)} リクエスト` }),
      view.filtered ? h('button', { type: 'button', class: 'link u-reset', text: '絞り込み中 — すべて表示', onclick: () => { S.usage.hidden.clear(); rerender(); } }) : null),
    providers.length ? providers : uEmpty('プロバイダのデータがありません'));
}

function usageTotals(view) {
  const t = view.totals;
  const stat = (label, value, title) => h('div', { title }, h('dt', { text: label }), h('dd', { text: value }));
  const mix = U_KINDS.map((k) => ({ ...k, value: t[k.key] })).filter((k) => k.value > 0);
  const mixSum = mix.reduce((a, k) => a + k.value, 0);
  const prompt = t.input_tokens + t.cache_read_tokens + t.cache_write_tokens;
  const exact = (v) => `${fmtNum(v)} tok`;
  return [
    h('section', { class: 'u-section' },
      h('div', { class: 'u-thead' }, h('h3', { text: '合計' }),
        prompt > 0 ? h('span', { class: 'u-hit', title: `キャッシュ読込 ÷ (入力 + キャッシュ読込 + キャッシュ書込)\n${fmtNum(t.cache_read_tokens)} / ${fmtNum(prompt)} tok` }, 'キャッシュヒット率 ', h('b', { text: fmtShare(t.cache_read_tokens / prompt) })) : null),
      h('dl', { class: 'u-totals' },
        stat('処理トークン', fmtCompact(t.total_tokens), exact(t.total_tokens)),
        stat('入力', fmtCompact(t.input_tokens), exact(t.input_tokens)),
        stat('出力', fmtCompact(t.output_tokens), t.reasoning_tokens ? `${exact(t.output_tokens)}（うち推論 ${fmtNum(t.reasoning_tokens)}）` : exact(t.output_tokens)),
        stat('キャッシュ読込', fmtCompact(t.cache_read_tokens), exact(t.cache_read_tokens)),
        stat('キャッシュ書込', fmtCompact(t.cache_write_tokens), exact(t.cache_write_tokens)))),
    S.usage.metric === 'tokens' && mixSum > 0 ? h('section', { class: 'u-section u-mix' }, h('h3', { text: '種類別トークン' }),
      h('div', { class: 'u-mixbar', 'aria-hidden': 'true' }, mix.map((k) => {
        const seg = uTint(h('i', { title: `${k.label} · ${fmtCompact(k.value)} · ${fmtShare(k.value / mixSum)}` }), k.color);
        seg.style.flexGrow = String(k.value / mixSum);
        return seg;
      })),
      h('ul', {}, mix.map((k) => h('li', {}, uDot(k.color), h('span', { class: 'muted', text: k.label }), h('span', { text: fmtCompact(k.value) }))))) : null,
  ];
}

function usageModels(view) {
  if (!view.models.length) return uEmpty();
  const peak = Math.max(0, ...view.models.map((m) => m[view.key]));
  return h('ol', { class: 'u-models' }, view.models.map((m, i) => h('li', { class: 'u-model' },
    h('span', { class: 'u-rank', text: String(i + 1) }),
    h('span', { class: 'u-model-name', title: `${m.label} / ${m.model} · ${fmtNum(m.sessions)} セッション · ${fmtNum(m.requests)} リクエスト` }, uDot(m.color), h('code', { text: m.model })),
    h('span', { class: 'u-model-val', text: uFormat(m[view.key]) }),
    h('span', { class: 'u-model-share', text: fmtShare(view.share(m)) }),
    uBar(peak > 0 ? m[view.key] / peak : 0, m.color),
    h('span', { class: 'u-chips' }, U_KINDS.map((k) => h('span', { class: 'u-chip', title: `${k.label}: ${fmtNum(m[k.key])} tok` }, k.label, h('b', { text: fmtCompact(m[k.key]) })))))));
}

function usageTimeline(view) {
  const rows = view.columns.filter((c) => c.total_tokens > 0 || c.cost_usd > 0).reverse();
  if (!rows.length) return uEmpty();
  const peak = Math.max(0, ...rows.map((c) => c[view.key]));
  return h('table', { class: 'u-times' },
    h('thead', {}, h('tr', {}, h('th', { text: view.hourly ? '時間' : '日付' }), h('th', { class: 'u-t-bar', text: 'プロバイダ内訳' }), h('th', { text: 'トークン' }), h('th', { text: '推定コスト' }))),
    h('tbody', {}, rows.map((c) => {
      const bar = h('div', { class: 'u-hbar' }, c.parts.filter((x) => x[view.key] > 0).map((x) => {
        const seg = uTint(h('i', { title: `${x.p.label}: ${fmtUsd(x.cost_usd)} · ${fmtNum(x.total_tokens)} tok` }), x.p.color);
        seg.style.flexGrow = String(x[view.key] / c[view.key]);
        return seg;
      }));
      bar.style.width = c[view.key] > 0 ? `max(4px, ${(c[view.key] / peak) * 100}%)` : '0';
      return h('tr', {}, h('th', { scope: 'row', text: bucketTitle(c.bucket, view.hourly, true) }), h('td', { class: 'u-t-bar' }, bar),
        h('td', { class: 'muted', title: `${fmtNum(c.total_tokens)} tok`, text: fmtCompact(c.total_tokens) }), h('td', { text: fmtUsd(c.cost_usd) }));
    })));
}

const usageSkeleton = () => h('div', { class: 'u-hero u-skel', 'aria-busy': 'true', 'aria-label': '使用量を読み込み中' },
  h('div', { class: 'u-summary' }, ['big', 'sub', 'row', 'row', 'row', 'row'].map((c) => h('i', { class: c }))),
  h('div', {}, h('i', { class: 'chart' }), h('p', { class: 'muted', text: '使用量を集計しています…' })));

/** Opens the usage modal. A string selects a breakdown tab; { metric: 'limits' } opens the Limits view. */
function usageDialog(arg) {
  const { tab, metric } = typeof arg === 'string' ? { tab: arg } : arg || {};
  const u = S.usage;
  const l = S.limits;
  if (tab) u.tab = tab;
  if ($('dialog.usage[open]')) return;
  closeDrawer();
  if (metric) u.metric = metric;
  else if (tab && u.metric === 'limits') u.metric = 'cost'; // breakdown tabs do not exist in the Limits view
  const range = h('span', { class: 'u-range' });
  const top = h('div', { class: 'u-top' });
  const tabs = h('div', { class: 'u-tabs' });
  const panel = h('div', { class: 'u-panel' });
  const foot = h('p', { class: 'u-foot' });
  let system = null; // the DB / privacy panel loads on first use
  let chart = null;
  let drawn = []; // what the top half currently shows
  let breakdown = null;
  let period = null;
  const inLimits = () => u.metric === 'limits';

  const refresh = ibtn('refresh', '使用量を再スキャン', () => {
    if (inLimits()) { loadUsageLimits({ refresh: true }); return; }
    if (u.refreshing.has(u.days)) return;
    loadUsage(u.days, { refresh: true });
    if (u.tab === 'system') system?.load();
  }, 'sm u-refresh');

  const renderBreakdown = () => {
    const d = u.cache.get(u.days);
    const hourly = d ? d.window.hourly : u.days === 1;
    const focused = tabs.contains(document.activeElement);
    tabs.replaceChildren(segmented([['model', 'モデル別'], ['time', hourly ? '時間別' : '日別'], ['system', 'DB・プライバシー']], u.tab,
      (v) => { u.tab = v; renderBreakdown(); }, { label: '内訳の表示', cls: 'mini' }));
    if (focused) $('button.on', tabs)?.focus();
    if (u.tab === 'system') {
      system ||= systemPanel();
      if (panel.firstChild !== system.el) panel.replaceChildren(system.el);
    } else if (d) panel.replaceChildren(u.tab === 'model' ? usageModels(usageView(d)) : usageTimeline(usageView(d)));
    else panel.replaceChildren(uEmpty(u.errors.has(u.days) ? '使用量を取得できないため表示できません' : '読み込み中…'));
  };

  const setBusy = (busy, label) => {
    refresh.classList.toggle('busy', busy);
    refresh.setAttribute('aria-busy', String(busy));
    refresh.title = label; refresh.setAttribute('aria-label', label);
  };
  const errorBanner = (text, retry) => h('div', { class: 'u-error', role: 'alert' }, h('span', { text }),
    h('button', { type: 'button', class: 'btn xs', text: '再試行', onclick: retry }));

  const renderLimits = () => {
    const d = l.data;
    const busy = !!l.pending;
    range.textContent = '';
    setBusy(busy, '上限を再取得');
    const checked = d ? new Date(d.checkedAt || l.fetchedAt) : null;
    const direct = d?.providers.some((p) => p.source === 'antigravity-api');
    foot.textContent = `Claude / Codex の上限は各 CLI の公式インターフェース経由で取得しています（認証ファイルの直接読取なし）。${direct ? 'Antigravity は Antigravity API へ直接照会しています。' : ''}テレメトリ送信はありません${checked ? ` · 最終確認 ${checked.toLocaleTimeString('ja-JP', { hour12: false })}` : ''}`;
    // countdowns have minute resolution, so an unchanged minute needs no rebuild
    const state = [d, l.error, u.metric, !d && busy, l.redeeming, Math.floor(Date.now() / 60000)];
    if (state.every((v, i) => v === drawn[i])) return;
    drawn = state;
    chart = null;
    const focused = top.contains(document.activeElement) ? document.activeElement.dataset.win : null;
    const curPop = getPopover();
    const open = curPop && top.contains(curPop.anchor) ? { win: curPop.anchor.dataset.win, focus: curPop.el.contains(document.activeElement) } : null;
    if (open) closePopover();
    const banner = l.error && (d || !busy)
      ? errorBanner(`上限の${d ? '更新' : '取得'}に失敗しました: ${l.error}${d ? '（前回の結果を表示中）' : ''}`, () => loadUsageLimits({ refresh: true })) : null;
    top.replaceChildren(...[banner, d ? limitsView(d) : banner ? null : limitsSkeleton()].filter(Boolean));
    const barOf = (win) => top.querySelector(`.u-lwin-bar[data-win="${CSS.escape(win)}"]`);
    if (focused) barOf(focused)?.focus();
    // an open detail panel follows its window into the rebuilt view, with the new numbers
    const anchor = open && barOf(open.win);
    if (anchor) {
      const p = d.providers.find((x) => open.win.startsWith(`${x.id}:`) && x.windows.length);
      const w = p?.windows.find((x) => open.win === `${p.id}:${x.id || x.label}`);
      if (w) openLimitPopover(anchor, p, w, { focus: open.focus });
    }
  };

  const renderTop = () => {
    const d = u.cache.get(u.days);
    const error = u.errors.get(u.days);
    range.textContent = d ? rangeText(d.window) : '';
    setBusy(u.pending.has(u.days), '使用量を再スキャン');
    foot.textContent = d ? `コストは API 料金からの推定です${d.scannedAt ? ` · 最終スキャン ${new Date(d.scannedAt).toLocaleString('ja-JP')}` : ''}` : '';
    const banner = error ? errorBanner(`使用量の${d ? '更新' : '取得'}に失敗しました: ${error}${d ? '（前回の結果を表示中）' : ''}`, () => loadUsage(u.days)) : null;
    // starting a re-fetch changes nothing here; rebuilding would drop the tooltip under the pointer
    const state = [d, error, u.metric, [...u.hidden].join()];
    if (state.every((v, i) => v === drawn[i])) return;
    drawn = state;
    chart = null;
    if (!d) { top.replaceChildren(banner || usageSkeleton()); return; }
    const view = usageView(d);
    chart = usageChart(view);
    const focused = top.contains(document.activeElement) ? document.activeElement.dataset.provider : null;
    const title = `${view.hourly ? '時間別' : '日別'}${u.metric === 'cost' ? 'コスト' : '処理トークン'}`;
    top.replaceChildren(...[banner,
      h('section', { class: 'u-hero' }, usageSummary(view, () => { renderTop(); renderBreakdown(); }),
        h('div', { class: 'u-main' }, h('h3', { text: title }), chart.el)),
      ...usageTotals(view)].filter(Boolean));
    if (focused) top.querySelector(`.u-prov[data-provider="${CSS.escape(focused)}"]`)?.focus();
  };
  const render = () => {
    const limits = inLimits();
    period.hidden = limits;
    breakdown.hidden = limits;
    if (!limits && getPopover() && top.contains(getPopover().anchor)) closePopover();
    if (limits) renderLimits(); else { renderTop(); renderBreakdown(); }
  };
  const onchange = (days) => { if (days === u.days && !inLimits()) render(); };
  const onlimits = () => { if (inLimits()) render(); };
  const selectMetric = (v) => {
    u.metric = v;
    render();
    if (v === 'limits') loadUsageLimits(); else if (!u.cache.has(u.days)) loadUsage(u.days);
  };

  const head = (close) => h('div', { class: 'u-head' },
    h('div', { class: 'u-title' }, h('h2', { text: '使用量' }), range),
    h('div', { class: 'u-controls' },
      period = segmented(U_PERIODS, String(u.days), (v) => { u.days = Number(v); render(); loadUsage(u.days); }, { label: '期間', cls: 'mini u-period' }),
      segmented(U_METRICS, u.metric, selectMetric, { label: '指標', cls: 'mini u-metric' })),
    h('div', { class: 'u-actions' }, refresh, ibtn('close', '閉じる (Esc)', close, 'sm u-close')));

  openModal('使用量', (body, _close, dlg) => {
    breakdown = h('section', { class: 'u-section u-breakdown' }, h('div', { class: 'u-bhead' }, h('h3', { text: '内訳' }), tabs), panel);
    body.append(top, breakdown, foot);
    dlg.addEventListener('pointerdown', (e) => { if (chart && !chart.plot.contains(e.target)) chart.hide(); });
    body.addEventListener('scroll', () => getPopover()?.place(), { passive: true });
    dlg.tabIndex = -1; dlg.focus();
    u.onchange = onchange;
    l.onchange = onlimits;
    render();
    if (inLimits()) loadUsageLimits(); else loadUsage(u.days);
    if (tab === 'system') system.ready.then(() => tabs.parentElement.scrollIntoView({ block: 'start' })); // deep link from the stat pill
  }, { cls: 'usage', head, onclose: () => { if (u.onchange === onchange) u.onchange = null; if (l.onchange === onlimits) l.onchange = null; } });
}

// ───────────────────────── usage: DB / privacy tab ─────────────────────────
const scard = (l, v) => h('div', { class: 'scard' }, h('div', { class: 'sl', text: l }), h('div', { class: 'sv', text: v }));

function systemPanel() {
  const el = h('div', { class: 'u-system' }, h('div', { class: 'loading', text: '読み込み中…' }));
  let seq = 0;
  const load = async () => {
    const my = ++seq;
    const [meta, orch, db] = await Promise.allSettled([api('/api/meta'), api('/api/stats/orch'), api('/api/stats/db')]);
    if (my !== seq) return;
    const out = [];
    // ── privacy
    out.push(h('div', { class: 'sec-h', text: 'プライバシー / 認証' }));
    if (meta.status === 'fulfilled') {
      const m = meta.value; const pv = m.privacy || {};
      const noTelemetry = m.telemetry_enabled === false && pv.telemetry_enabled !== true;
      const noCreds = pv.reads_provider_credentials !== true;
      S.meta = m;
      const authMode = pv.auth_mode || m.auth_identity?.method;
      out.push(h('div', { class: 'privacy-badges' },
        h('span', { class: `pbadge ${noTelemetry ? 'good' : 'bad'}`, text: noTelemetry ? '✓ テレメトリ完全無効' : '✗ テレメトリが有効です' }),
        h('span', { class: `pbadge ${noCreds ? 'good' : 'bad'}`, text: noCreds ? '✓ 認証ファイル不読' : '✗ 認証情報を読み取ります' }),
        h('span', { class: 'pbadge info', text: `認証: ${authLabel(authMode)}` }),
        pv.passed != null ? h('span', { class: `pbadge ${pv.passed ? 'good' : 'bad'}`, text: pv.passed ? '✓ プライバシー監査 PASS' : '✗ プライバシー監査 FAIL' }) : null));
      const rows = [['バージョン', m.version], ['認証ユーザー', m.auth_identity ? [m.auth_identity.email, m.auth_identity.subject].filter(Boolean).join(' / ') : '（なし）'],
        ['バインド', pv.bind_host], ['既定モデル', m.default_model ? `${provLabel(m.default_model.provider)} / ${m.default_model.model}` : null],
        ['追加指示の既定', m.follow_up_behavior === 'queue' ? 'Queue (予約)' : m.follow_up_behavior ? 'Steer (割り込み)' : null],
        ['許可された外部通信', (pv.allowed_outbound_urls || []).length ? pv.allowed_outbound_urls.join(', ') : 'なし（完全ローカル）']].filter((r) => r[1]);
      const dl = h('dl', { class: 'kv' });
      rows.forEach(([k, v]) => dl.append(h('dt', { text: k }), h('dd', { text: String(v) })));
      out.push(dl);
      if ((pv.notes || []).length) out.push(h('ul', { class: 'notes' }, pv.notes.map((n) => h('li', { text: n }))));
    } else out.push(h('div', { class: 'errtxt', text: `取得に失敗: ${meta.reason.message}` }));
    // ── providers
    if (S.providers.length) {
      out.push(h('div', { class: 'sec-h', text: 'プロバイダ' }), h('div', { class: 'provs' }, S.providers.map((p) => h('div', { class: `prov-card${p.available ? '' : ' off'}`, title: p.error || p.binary_path || '' },
        provDot(p.provider), h('b', { text: provLabel(p.provider) }), h('small', { text: p.available ? p.version || '利用可能' : p.error || '未導入' })))));
    }
    // ── storage
    out.push(h('div', { class: 'sec-h', text: 'ストレージ（SQLite + zstd 圧縮）' }));
    if (db.status === 'fulfilled') {
      const d = db.value;
      S.dbStats = d;
      const raw = Number(d.raw_payload_bytes) || 0; const st = Number(d.stored_payload_bytes) || 0;
      const ratio = st > 0 ? raw / st : 0;
      const saved = Math.max(0, raw - st);
      const pct = raw > 0 ? (saved / raw) * 100 : 0;
      const bar = (v, cls) => { const i = h('i', { class: cls }); i.style.width = `${raw > 0 ? Math.max(1, (v / raw) * 100) : 0}%`; return h('div', { class: 'bar' }, i); };
      out.push(h('div', { class: 'sgrid' },
        scard('DB ファイル', fmtBytes(d.db_size_bytes)), scard('圧縮率', ratio ? `×${ratio.toFixed(2)}` : '–'), scard('節約量', `${fmtBytes(saved)} (${pct.toFixed(0)}%)`),
        scard('スレッド / Run', `${fmtNum(d.threads_count)} / ${fmtNum(d.runs_count)}`), scard('ターン項目', fmtNum(d.turn_items_count)),
        scard('重複排除ブロブ / 添付', `${fmtNum(d.dedup_blobs_count)} / ${fmtNum(d.attachments_count)}`)));
      out.push(h('div', { class: 'dbrow' }, h('span', { text: '元サイズ' }), bar(raw, ''), h('span', { text: fmtBytes(raw) })));
      out.push(h('div', { class: 'dbrow' }, h('span', { text: '保存サイズ' }), bar(st, 'ok'), h('span', { text: fmtBytes(st) })));
    } else out.push(h('div', { class: 'errtxt', text: `取得に失敗: ${db.reason.message}` }));
    // ── orch
    out.push(h('div', { class: 'sec-h' }, h('span', { text: 'orch-stats（プロバイダ / モデル別）' }), h('button', { class: 'btn xs', type: 'button', text: '更新', onclick: load })));
    if (orch.status === 'fulfilled') {
      const rows = [...orch.value].sort((a, b) => b.total_runs - a.total_runs);
      if (!rows.length) out.push(h('div', { class: 'muted', text: 'まだ実行履歴がありません' }));
      else {
        const tot = rows.reduce((a, r) => ({ n: a.n + r.total_runs, ok: a.ok + r.completed_runs, f: a.f + r.failed_runs, i: a.i + r.total_input_tokens, o: a.o + r.total_output_tokens }), { n: 0, ok: 0, f: 0, i: 0, o: 0 });
        const rate = (r) => (r.total_runs > 0 ? r.completed_runs / r.total_runs : 0);
        const rateCell = (v, n) => { const i = h('i', { class: v >= .9 ? 'ok' : v >= .6 ? 'warn' : 'err' }); i.style.width = `${v * 100}%`; return h('td', { class: 'rate' }, h('div', { class: 'bar' }, i), n ? `${(v * 100).toFixed(0)}%` : '–'); };
        const tb = h('tbody');
        for (const r of rows) {
          tb.append(h('tr', {}, h('td', {}, provDot(r.provider), ` ${provLabel(r.provider)} / ${r.model}`), h('td', { text: `${fmtNum(r.total_runs)}` }), h('td', { text: `${fmtNum(r.completed_runs)} / ${fmtNum(r.failed_runs)}` }),
            rateCell(rate(r), r.total_runs), h('td', { text: fmtDur(r.avg_duration_ms) }), h('td', { text: fmtTok(r.total_input_tokens) }), h('td', { text: fmtTok(r.total_output_tokens) })));
        }
        tb.append(h('tr', { class: 'total' }, h('td', { text: '合計' }), h('td', { text: fmtNum(tot.n) }), h('td', { text: `${fmtNum(tot.ok)} / ${fmtNum(tot.f)}` }),
          rateCell(tot.n ? tot.ok / tot.n : 0, tot.n), h('td'), h('td', { text: fmtTok(tot.i) }), h('td', { text: fmtTok(tot.o) })));
        out.push(h('div', { class: 'twrap' }, h('table', { class: 'tbl' },
          h('thead', {}, h('tr', {}, ['モデル', '実行', '成功 / 失敗', '成功率', '平均所要', '入力tok', '出力tok'].map((x) => h('th', { text: x })))), tb)));
      }
    } else out.push(h('div', { class: 'errtxt', text: `取得に失敗: ${orch.reason.message}` }));
    el.replaceChildren(...out);
    renderStatPill();
  };
  return { el, load, ready: load() };
}

/** Thread title -> safe `.md` download name (falls back to the thread id prefix). */
function safeMdFilename(title, id) {
  const s = cleanTitle(title || '')
    .replace(/[\\/:*?"<>|\u0000-\u001f]/g, '').trim()
    .replace(/\s+/g, '-').replace(/-+/g, '-').slice(0, 80).replace(/^[.-]+|[.-]+$/g, '');
  return `${s || `thread-${String(id).slice(0, 8)}`}.md`;
}

/** GET /api/threads/:id/export (server redacts credentials) and download it as Markdown. */
async function downloadThreadMarkdown(t) {
  if (!t) return;
  try {
    const md = await api(`/api/threads/${t.id}/export`);
    const url = URL.createObjectURL(new Blob([md], { type: 'text/markdown; charset=utf-8' }));
    const a = h('a', { href: url, download: safeMdFilename(t.title, t.id) });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 5000);
    toast('Markdown をダウンロードしました', 'ok', 2000);
  } catch (e) {
    toast(`Markdown 出力に失敗: ${e.message}`, 'err');
  }
}

/** GET /api/threads/:id/export and copy the Markdown to the clipboard. */
async function copyThreadMarkdown(t) {
  if (!t) return;
  try {
    const md = await api(`/api/threads/${t.id}/export`);
    await copyText(md, 'Markdown をコピーしました');
  } catch (e) {
    toast(`Markdown コピーに失敗: ${e.message}`, 'err');
  }
}

// ───────────────────────── diff / context / rail ─────────────────────────
/** The panel actually on screen: the Swarm board only shows for a thread that has one. */
const shownRail = () => (S.rail === 'swarm' && !curBoard() ? null : S.rail);
function renderRail() {
  const shown = shownRail();
  const hasSwarm = !!curBoard();
  $('#context-panel').hidden = shown !== 'context';
  $('#diff-panel').hidden = shown !== 'diff';
  $('#swarm-panel').hidden = shown !== 'swarm';
  const resizer = $('#rail-resizer');
  if (resizer) resizer.hidden = !shown;
  $('#app').dataset.rail = shown || 'none';
  $('#btn-context').setAttribute('aria-pressed', String(shown === 'context'));
  $('#btn-ctx-meter')?.setAttribute('aria-pressed', String(shown === 'context'));
  $('#btn-diff').setAttribute('aria-pressed', String(shown === 'diff'));
  $('#btn-swarm').setAttribute('aria-pressed', String(shown === 'swarm'));
  $$('.rail-tab').forEach((tab) => {
    const target = tab.dataset.railTab;
    if (target === 'swarm') tab.hidden = !hasSwarm;
    const on = shown === target;
    tab.classList.toggle('on', on);
    tab.setAttribute('aria-selected', String(on));
  });
}
function setRail(name) {
  S.rail = name;
  ls.set('t3.rail', name || 'none');
  renderRail();
  if (name === 'diff') loadDiff();
  else if (name === 'context') {
    renderContextPanel();
    if (S.threadId && (!S.diffData || S.diffData.threadId !== S.threadId)) refreshDiffStat();
  }
}
const toggleDiff = () => setRail(shownRail() === 'diff' ? null : 'diff');
const toggleContext = () => setRail(shownRail() === 'context' ? null : 'context');

const diffPanel = createDiffPanel({
  state: S,
  api,
  uiFence,
  ls,
  shownRail,
  setRail,
  curThread,
  projectById,
  threadById,
  closePopover,
  onContextChanged: () => renderContextPanel(),
});
const {
  loadDiff,
  refreshDiffStat,
  refreshDiffSoon,
  renderDiffView,
  renderDiffBadge,
  showParentDiff,
  syncDiffScopeButtons,
  openDiffFile,
  isNonGitProject,
} = diffPanel;

const contextPanel = createContextPanel({
  state: S,
  shownRail,
  setRail,
  curThread,
  projectById,
  threadById,
  findModelSpec,
  modelLabel,
  defaultSelection,
  statusLabel,
  uDot,
  loadUsageLimits,
  usageDialog,
  forkDialog,
  delegateDialog,
  openModelPopover,
  openAttachment,
  openThread,
  showParentDiff,
  mergeConfirmControl,
  refreshDiffStat,
  openDiffFile,
  isNonGitProject,
  downloadThreadMarkdown,
  copyThreadMarkdown,
});
const {
  renderContextPanel,
  renderContextPanelSoon,
  renderContextMeters,
} = contextPanel;

// ───────────────────────── WebSocket ─────────────────────────
function setConn(kind, text) {
  const c = $('#conn');
  c.className = `conn ${kind}`;
  c.title = text;
  $('#conn-text').textContent = text;
}

const wsClient = createWsClient({
  state: S,
  getCoordinatorThreadId: () => curBoard()?.coordinator_thread_id,
  onEvent: (m) => handleWs(m),
  onStatus: setConn,
  onOpen: () => {
    renderStatPill();
    // catch up on anything missed while disconnected
    loadThreadsSoon();
    if (S.threadId) { loadDetailSoon(); loadSwarm(S.threadId); }
  },
  onClose: () => renderStatPill(),
  onResync: () => { loadDetailSoon(); loadThreadsSoon(); },
  onMessageError: (e) => console.error('ws handler', e),
  onDeltaFlush: (chunks) => {
    let touchedCurrent = false;
    for (const c of chunks) {
      let live = S.live.get(c.threadId);
      if (!live) { live = { runId: c.runId, assistant: '', reasoning: '' }; S.live.set(c.threadId, live); }
      const key = c.channel === 'reasoning' ? 'reasoning' : 'assistant';
      live[key] = (live[key] + c.text).slice(-200000);
      if (c.threadId === S.threadId) touchedCurrent = true;
    }
    if (touchedCurrent) { S.stick = nearBottom() || S.stick; renderLive(); }
  },
});
const { connectWs, syncSubscriptions, wireWsListeners, deltaCoalescer } = wsClient;

// ───────────────────────── swarm board ─────────────────────────
// Below this width the right rail covers the thread instead of sitting beside it.
const railOverlay = () => matchMedia('(max-width: 1180px)').matches;
const swarmPanel = createSwarmPanel({
  state: S, api, ui: { $, $$, h, ibtn, fmtAgo, provDot, provLabel, toast }, isMac: IS_MAC, openThread, setRail, shownRail, syncSubscriptions,
  renderRail, closePopover, closeDrawer, openModal, focusComposer: () => ta().focus(),
  overlay: railOverlay,
});
const curBoard = () => swarmPanel.curBoard();
const renderSwarm = () => swarmPanel.render();
const loadSwarm = (...args) => swarmPanel.load(...args);
const pushSwarm = (...args) => swarmPanel.push(...args);
const toggleSwarm = () => swarmPanel.toggle();
const closeSwarm = () => swarmPanel.close();
const wireSwarm = () => swarmPanel.wire();
const tickSwarmTimes = () => swarmPanel.tickTimes();

function setThreadStatus(id, status) {
  const t = S.threads.find((x) => x.id === id);
  if (t) t.status = status;
  if (S.detail?.thread?.id === id) S.detail.thread.status = status;
  const c = S.detail?.children?.find((x) => x.id === id);
  if (c) c.status = status;
}

// Fires unless the user is already looking at that thread, and unless the same
// (threadId, kind) already notified within the dedupe window (see ui-guards.js).
function notifyUser(title, body, threadId, kind = 'notify') {
  if (!notifyGate.shouldNotify({
    visible: !document.hidden, focused: document.hasFocus(),
    activeThreadId: S.threadId, threadId: threadId || null, kind, now: Date.now(),
  })) return;
  if (isDesktop()) { ipc('notify:' + JSON.stringify({ title, body, thread_id: threadId || '' })); return; }
  if (typeof Notification === 'function' && Notification.permission === 'granted') {
    const n = new Notification(title, { body });
    n.onclick = () => { window.focus(); if (threadId) openThread(threadId); };
  }
}

// Run outcomes raise OS notifications for top-level threads and forks; swarm workers and delegated tasks stay in-app.
async function notifyRunOutcome(title, threadId, followup = false) {
  if (followup) return;
  // a just-spawned child may not be in the thread list yet
  const t = threadById(threadId) || (await api(`/api/threads/${threadId}`).catch(() => null))?.thread;
  if (!t?.parent_thread_id || t.relationship === 'fork') notifyUser(title, cleanTitle(t?.title) || threadId, threadId, `run:${title}`);
}

function handleWs(m) {
  const cur = S.threadId;
  switch (m.type) {
    case 'hello':
      if (S.meta) S.meta.version = m.server_version;
      setConn('ok', `接続済み · v${m.server_version} · ${authLabel(m.auth_method)}`);
      break;
    case 'thread_status_changed': {
      const prev = threadById(m.thread_id)?.status;
      setThreadStatus(m.thread_id, m.status);
      syncSubscriptions(); renderSidebarSoon();
      if (m.status === 'rate-limited') { loadUsageLimitsSoon(); notifyRunOutcome('制限中', m.thread_id); }
      if (m.thread_id === cur) {
        renderHeader(); renderComposer(); renderLive();
        if (isBusy(prev) && !isBusy(m.status)) { loadDetailSoon(); refreshDiffSoon(); }
      }
      if (!isBusy(m.status) && S.pending.has(m.thread_id)) { S.pending.delete(m.thread_id); renderApprovals(); }
      refreshMonitorSoon();
      break;
    }
    case 'run_started': {
      deltaCoalescer.clear(); // buffered deltas belong to the previous run
      S.live.set(m.thread_id, { runId: m.run.id, assistant: '', reasoning: '' });
      S.liveUsage.delete(m.thread_id);
      setThreadStatus(m.thread_id, 'running');
      renderSidebarSoon();
      if (m.thread_id === cur && S.detail) {
        if (!S.detail.runs.some((r) => r.id === m.run.id)) S.detail.runs.push(m.run);
        renderHeader(); renderComposer(); renderStatPill();
        renderLive(); scrollBottom();
      }
      refreshMonitorSoon();
      break;
    }
    case 'run_status_changed': {
      const run = (S.detail?.runs || []).find((r) => r.id === m.run_id);
      if (run) run.status = m.status;
      if (TERMINAL_RUN.has(m.status)) {
        const live = S.live.get(m.thread_id);
        if (!live || !live.runId || live.runId === m.run_id) S.live.delete(m.thread_id);
        if (m.thread_id === cur) deltaCoalescer.clear(); // a buffered delta must not resurrect a finished run
        const usage = S.liveUsage.get(m.thread_id);
        if (!usage || !usage.runId || usage.runId === m.run_id) S.liveUsage.delete(m.thread_id);
        if (m.status === 'completed' || m.status === 'failed') notifyRunOutcome(m.status === 'completed' ? '実行完了' : '実行失敗', m.thread_id, m.status === 'completed' && m.followup);
        if (m.status === 'failed' && m.error) toast(`実行失敗: ${m.error}`, 'err', 6000);
        if (m.thread_id === cur) { loadDetailSoon(); refreshDiffSoon(); loadSwarm(cur); }
        loadThreadsSoon(); loadDbStatsSoon(); loadUsageSoon(); loadUsageLimitsSoon();
      } else if (m.thread_id === cur) { renderHeader(); renderLive(); }
      refreshMonitorSoon();
      break;
    }
    case 'delta': {
      deltaCoalescer.push({ threadId: m.thread_id, runId: m.run_id, channel: m.channel, text: m.text });
      break;
    }
    case 'turn_item_added': {
      const it = m.item;
      const live = S.live.get(m.thread_id);
      if (live) {
        if (it.kind === 'assistant_message' || it.kind === 'reasoning') deltaCoalescer.clear(); // a buffered delta must not resurrect cleared text
        if (it.kind === 'assistant_message') live.assistant = '';
        if (it.kind === 'reasoning') live.reasoning = '';
      }
      if (m.thread_id !== cur || !S.detail) break;
      if (S.detail.items.some((x) => x.id === it.id)) break;
      S.detail.items.push(it);
      S.detail.total_items += 1;
      if (it.kind === 'user_message') {
        const k = S.optimistic.findIndex((x) => x.threadId === m.thread_id);
        if (k >= 0) { const [o] = S.optimistic.splice(k, 1); $(`[data-opt="${o.key}"]`)?.remove(); }
      }
      S.stick = nearBottom() || S.stick;
      const host = $('#live');
      if (host) {
        $('#timeline .blank')?.remove();
        // optimistic bubbles stay below the items that were sent before them
        const anchor = $('#timeline > .msg.user.pending') || host;
        let group = anchor.previousElementSibling;
        if (!group?.classList.contains('run-group') || group.dataset.run !== (it.run_id || '')) { group = runGroup(it.run_id); anchor.before(group); }
        appendItem(it, group, $(':scope > .run-foot', group));
      }
      renderLive(); scrollBottom();
      if (it.kind === 'file_change') refreshDiffSoon();
      if (it.kind === 'subagent') loadDetailSoon();
      renderContextPanelSoon();
      break;
    }
    case 'run_usage_updated': {
      S.liveUsage.set(m.thread_id, {
        runId: m.run_id,
        context_tokens: Number(m.context_tokens) || 0,
        input_tokens: Number(m.input_tokens) || 0,
        output_tokens: Number(m.output_tokens) || 0,
        cache_read_tokens: Number(m.cache_read_tokens) || 0,
        cache_write_tokens: Number(m.cache_write_tokens) || 0,
      });
      if (m.thread_id === cur) {
        renderContextMeters();
        renderContextPanelSoon();
      }
      break;
    }
    case 'pending_request': {
      const r = m.request;
      const a = S.pending.get(r.thread_id) || [];
      if (!a.some((x) => x.id === r.id)) a.push(r);
      S.pending.set(r.thread_id, a);
      if (r.thread_id === cur) { renderApprovals(); scrollBottom(); } else toast(`⚠ 承認待ち: ${r.title || r.kind}`, '', 5000);
      notifyUser('承認待ち', r.title || r.kind, r.thread_id, 'approval');
      renderSidebarSoon();
      refreshMonitorSoon();
      break;
    }
    case 'pending_resolved':
      dropPending(m.thread_id, m.request_id);
      refreshMonitorSoon();
      break;
    case 'shell_output':
      shellAppendChunk(m.exec_id, m.stream, m.chunk);
      break;
    case 'shell_finished':
      shellFinish(m);
      refreshMonitorSoon();
      break;
    case 'subagent_updated': {
      const known = threadById(m.child_thread_id);
      if (!known) loadThreadsSoon(); else setThreadStatus(m.child_thread_id, m.status);
      if (m.parent_thread_id === cur) {
        if (!known || !S.detail?.children?.some((c) => c.id === m.child_thread_id)) loadDetailSoon();
        renderHeader();
        $$(`.step.sub[data-child="${CSS.escape(m.child_thread_id)}"] .sub-status`).forEach((el) => {
          el.className = `sbadge sub-status s-${m.status}`;
          el.textContent = statusLabel(m.status);
        });
      }
      syncSubscriptions(); renderSidebarSoon();
      break;
    }
    case 'swarm_updated':
      pushSwarm(m.thread_id, m.board);
      break;
    case 'resync':
      loadThreadsSoon();
      if (S.threadId && (!m.thread_id || m.thread_id === S.threadId)) { loadDetailSoon(); loadSwarm(S.threadId); }
      break;
    case 'error':
      toast(`サーバーエラー: ${m.message}`, 'err', 6000);
      break;
    default: break; // pong
  }
}

// ───────────────────────── wiring ─────────────────────────
function wire() {
  wireDesktop();
  wireOverlayListeners();
  wireWsListeners();
  hydrateIcons();
  applyTheme();
  wireSidebar();
  $$('[data-kbd]').forEach((el) => { el.title = `${el.dataset.title} (${kbd(el.dataset.kbd)})`; });
  $$('[data-kbd-label]').forEach((el) => { el.textContent = kbd(el.dataset.kbdLabel); });
  $('#chk-ws').checked = S.ignoreWs;

  $('#btn-theme').onclick = (e) => themeMenu(e.currentTarget);
  $('#btn-home').onclick = () => goHome();
  $('#btn-new-thread').onclick = () => goHome();
  $('#btn-pause-all').onclick = async (e) => {
    const btn = e.currentTarget;
    btn.disabled = true;
    try {
      const state = await api('/api/pause-all', { method: 'PUT', json: { paused: !S.pauseAll } });
      S.pauseAll = state.paused;
      renderPauseAll();
      toast(S.pauseAll ? '自動実行を一時停止しました。' : '自動実行を再開しました。');
    } catch (error) {
      toast(`Pause all の更新に失敗しました: ${error.message}`, 'err');
    } finally { btn.disabled = false; }
  };
  $('#btn-add-project').onclick = projectDialog;
  $('#btn-search').onclick = searchDialog;
  $('#btn-sb-search').onclick = searchDialog;
  $('#btn-usage').onclick = () => usageDialog();
  $('#btn-settings').onclick = () => settingsDialog();
  $('#btn-top-usage').onclick = () => usageDialog();
  $('#btn-monitor').onclick = () => monitorDialog();
  $('#stat-pill').onclick = (e) => usageDialog(e.target.closest('[data-utab]')?.dataset.utab || 'model');
  renderUsagePill();
  $('#btn-diff').onclick = toggleDiff;
  $('#btn-diff-close').onclick = () => setRail(null);
  $('#btn-context').onclick = toggleContext;
  $('#btn-ctx-meter').onclick = toggleContext;
  $('#btn-ctx-close').onclick = () => setRail(null);
  $('#btn-ctx-refresh').onclick = () => {
    if (S.threadId) { loadDetail(S.threadId); refreshDiffStat(); }
    loadUsageLimits({ refresh: true });
  };
  $$('.rail-tab').forEach((tab) => {
    tab.onclick = () => {
      const target = tab.dataset.railTab;
      if (target === 'swarm' && !curBoard()) return;
      setRail(target);
    };
  });
  $$('.rail-tabs').forEach((bar) => {
    bar.addEventListener('keydown', (e) => {
      if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
      const tabs = $$('.rail-tab', bar).filter((t) => !t.hidden);
      const i = tabs.indexOf(e.target);
      if (i < 0 || tabs.length < 2) return;
      e.preventDefault();
      const next = tabs[(i + (e.key === 'ArrowRight' ? 1 : -1) + tabs.length) % tabs.length];
      setRail(next.dataset.railTab);
      const panelId = next.getAttribute('aria-controls');
      $(`#${panelId} .rail-tab[data-rail-tab="${next.dataset.railTab}"]`)?.focus();
    });
  });
  wireSwarm();
  $('#btn-diff-refresh').onclick = loadDiff;
  $('#btn-diff-expand').onclick = () => {
    const all = $$('#diff-body details.dfile');
    const anyClosed = all.some((d) => !d.open);
    all.forEach((d) => { d.open = anyClosed; });
  };
  $('#chk-ws').onchange = (e) => { S.ignoreWs = e.target.checked; ls.set('t3.ws', S.ignoreWs ? '1' : '0'); loadDiff(); };
  $$('#diff-scope button').forEach((b) => {
    b.onclick = () => {
      S.diffScope = b.dataset.scope === 'latest' ? 'latest' : 'all';
      ls.set('t3.diffScope', S.diffScope);
      if (S.diffData && S.diffData.threadId === S.threadId) renderDiffView(S.diffData.data);
      else loadDiff();
    };
  });
  syncDiffScopeButtons();
  wireRailResizer();
  $('#btn-fork').onclick = forkDialog;
  $('#btn-delegate').onclick = delegateDialog;
  $('#btn-children').onclick = (e) => childrenMenu(e.currentTarget);
  $('#btn-stop').onclick = interrupt;
  $('#btn-jump').onclick = () => scrollBottom(true);
  $('#btn-model').onclick = (e) => openModelPopover(e.currentTarget);
  const permPop = (e) => openPopover(e.currentTarget, composerPerm(), { cls: 'perm-pop', align: 'start' });
  $('#btn-perm').onclick = permPop;
  $('#btn-plan-chip').onclick = permPop;

  // keep pinned to the bottom when layout changes (approval banner, composer growth, late image loads)
  if (typeof ResizeObserver === 'function') {
    const ro = new ResizeObserver(() => { if (S.stick && S.threadId) scrollBottom(); });
    ro.observe(tl()); ro.observe($('#tl-wrap'));
  }
  let lastTop = 0;
  scroller().addEventListener('scroll', () => {
    const top = scroller().scrollTop;
    const up = top < lastTop - 1; lastTop = top;
    if (nearBottom()) S.stick = true; else if (up) S.stick = false; // only a user scroll-up releases the pin
    $('#btn-jump').hidden = S.stick;
  }, { passive: true });

  // composer
  $('#swarm-hint').after(h('div', { id: 'limit-alert', class: 'limit-alert', role: 'status' }));
  wireComposer();

  // Markdown chips and code block copy (delegated; work for every rendered Markdown)
  document.addEventListener('click', async (e) => {
    const chip = e.target.closest?.('.md .thread-chip, .md .path-chip');
    if (chip) {
      if (chip.dataset.thread) { $('dialog[open]')?.close(); openThread(chip.dataset.thread); } else copyText(chip.dataset.path, 'パスをコピーしました');
      return;
    }
    const b = e.target.closest?.('[data-copy]');
    if (!b) return;
    const code = b.closest('.codeblock')?.querySelector('code');
    if (!code) return;
    const text = code.classList.contains('diffc') ? [...code.children].map((s) => s.textContent).join('\n') : code.textContent;
    if (await copyText(text)) {
      const label = b.querySelector('span:last-child');
      label.textContent = 'コピー済み'; setTimeout(() => { label.textContent = 'コピー'; }, 1500);
    }
  });

  // global shortcuts (⌘ on macOS so that Ctrl+K/B/D keep their text-editing meaning there)
  document.addEventListener('keydown', (e) => {
    if (e.isComposing || e.keyCode === 229) return;
    const typing = !!e.target.closest?.('input, textarea, select, [contenteditable="true"]');
    if (e.key === 'Escape') {
      if (e.defaultPrevented) return;
      if (getPopover()) { e.preventDefault(); const a = getPopover().anchor; closePopover(); a.focus(); } else if ($('#app').dataset.drawer === 'open') closeDrawer();
      else if (!$('dialog[open]') && shownRail() === 'swarm' && (railOverlay() || $('#swarm-panel').contains(e.target))) { e.preventDefault(); closeSwarm(); }
      else if (!$('dialog[open]') && shownRail() === 'context' && (railOverlay() || $('#context-panel').contains(e.target))) {
        e.preventDefault();
        const had = $('#context-panel').contains(document.activeElement);
        setRail(null);
        if (had) $('#btn-context')?.focus();
      } else if (!$('dialog[open]') && shownRail() === 'diff' && (railOverlay() || $('#diff-panel').contains(e.target))) {
        e.preventDefault();
        const had = $('#diff-panel').contains(document.activeElement);
        setRail(null);
        if (had) $('#btn-diff')?.focus();
      } else if (!typing && !$('dialog[open]')) { e.preventDefault(); ta().focus(); }
      return;
    }
    if (e.key === '/' && !e.metaKey && !e.ctrlKey && !e.altKey && !typing && !getPopover() && !$('dialog[open]')) {
      e.preventDefault();
      focusSlashPalette();
      return;
    }
    // Alt+S (⌥S types "ß" on macOS, so match the physical key)
    if (e.code === 'KeyS' && e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) { e.preventDefault(); if (!$('dialog[open]')) toggleSwarm(); return; }
    const mod = IS_MAC ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
    if (!mod || e.altKey || e.shiftKey) return;
    const k = e.key.toLowerCase();
    const modal = $$('dialog[open]').at(-1); // the topmost one
    if (k === 'k') { if (modal && !modal.classList.contains('search')) return; e.preventDefault(); searchDialog(); return; }
    if (k === 'u') {
      if (!IS_MAC && typing) return; // ⌘U has no text-editing meaning on macOS, so it also works from the composer
      e.preventDefault(); // Ctrl+U would otherwise open "view source"
      if (modal?.classList.contains('usage')) modal.close(); else if (!modal) usageDialog();
      return;
    }
    if (!['b', 'd', 'i', 'n'].includes(k)) return;
    e.preventDefault();
    if (modal) return;
    if (k === 'b') toggleSidebar();
    else if (k === 'd') toggleDiff();
    else if (k === 'i') toggleContext();
    else goHome();
  });
  addEventListener('hashchange', () => { const id = threadFromHash(); if (id && id !== S.threadId) openThread(id, { push: false }); else if (!id && S.threadId) goHome(); });
  matchMedia('(max-width: 860px)').addEventListener('change', () => { closeDrawer(); closePopover(); renderComposer(); });
}

const threadFromHash = () => (/^#\/t\/([0-9a-f-]{36})$/i.exec(location.hash) || [])[1] || null;

// ───────────────────────── boot ─────────────────────────
async function boot() {
  wire();
  S.compose.sel = defaultSelection(S.projectId);
  const hashId = threadFromHash();
  if (hashId) $('#main').dataset.view = 'thread';
  renderHeader(); renderHero(); renderComposer(); renderStatPill();
  setRail(S.rail);
  connectWs();
  try {
    const [meta, providers, pauseState] = await Promise.all([
      api('/api/meta').catch(() => null),
      api('/api/providers').catch(() => []),
      api('/api/pause-all').catch(() => null),
    ]);
    S.meta = meta; S.providers = Array.isArray(providers) ? providers : [];
    S.pauseAll = pauseState?.paused === true;
    renderPauseAll();
    if (S.wsOk && meta) setConn('ok', `接続済み · v${meta.version}`);
    if (meta?.follow_up_behavior && !ls.get('t3.behavior', '')) S.behavior = meta.follow_up_behavior === 'queue' ? 'queue' : 'steer';
    await loadProjects();
    S.compose.sel = defaultSelection(S.projectId);
    renderComposer(); renderStatPill(); renderContextPanel(); loadDbStats(); loadUsage(7);
    await loadThreads();
    if (!S.threadId && !hashId) {
      preferActiveProject();
      S.compose.sel = defaultSelection(S.projectId);
      renderSidebar(); renderHeader(); renderHero(); renderComposer(); renderContextPanel();
    }
  } catch (e) {
    setConn('bad', `サーバーに接続できません: ${e.message}`);
    toast(`初期化に失敗: ${e.message}`, 'err', 6000);
  }
  if (hashId) await openThread(hashId, { push: false });
  else if (!isCoarse() && !$('dialog[open]')) ta().focus();
  $('#app').classList.add('ready');
  setTimeout(loadUsageLimits, 600); // background only: the CLIs behind it can be slow
  setInterval(() => { if (!document.hidden) { loadThreads().catch(() => {}); refreshPauseAll(); } }, 15000);
  setInterval(() => { if (!document.hidden) loadUsage(7); }, 5 * 60000);
  setInterval(tickSwarmTimes, 30000);
  setInterval(() => { if (!document.hidden) renderLimitSurfaces(); }, 30000);
}

boot();
