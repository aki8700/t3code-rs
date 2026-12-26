// DOM wiring, API/WebSocket side effects, dialogs, and rendering for t3code-rs web UI.
import { installTypstRendering } from './typst-preview.js';
import {
  $, $$, h, ls, iconEl, hydrateIcons, ibtn,
  IS_MAC, kbd, fmtAgo,
  debounce, clip, oneLine, isCoarse,
  cleanTitle, pstr, toast, copyText, isDesktop, ipc, wireDesktop,
  PROVIDER_FALLBACK, provLabel, provDot, TIERS, EFFORT_FALLBACK, STATUS_LABEL,
  MODES, MODE_LABEL, MODE_HINT, TERMINAL_RUN, isBusy, authLabel, THEMES, resolveTheme,
} from './util.js';
import { createTimelineView } from './timeline-view.js';
import { wireRailResizer } from './rail.js';
import {
  createGenerationFence, createNotificationGate,
} from './ui-guards.js';
import {
  threadCmp, searchTerms, groupHits,
  isWorktreeChild,
} from './thread-helpers.js';
import { createSwarmPanel } from './swarm-panel.js';
import { createApiClient } from './api-client.js';
import { createOverlays } from './ui-overlays.js';
import { createWsClient } from './ws-client.js';
import { createDiffPanel } from './diff-panel.js';
import { createContextPanel } from './context-panel.js';
import { createUltPanels } from './ult-panels.js';
import { createSidebarView } from './sidebar-view.js';
import { createComposerShell } from './composer-shell.js';
import { createUsageMonitor } from './usage-monitor.js';
import { createRoutines } from './routines.js';
import { reconcilePending } from './pending-requests.js';
import { createReconnectReconciler } from './reconnect-reconcile.js';
import { focusReturnTarget } from './focus-return.js';
import { createTaskBoard } from './task-board.js';
import { createMobileNav } from './mobile-nav.js';
import { buildWorkModePresets, syncWorkModePresetButtons } from './work-mode-presets.js';

const PAGE_SIZE = 150;

/** Normalizes a paginated thread detail reply ({ items, has_more, total_items }). */
export function normalizeDetail(d) {
  if (!d || !Array.isArray(d.items)) throw new Error('スレッド詳細の形式が不正です');
  d.items = [...d.items].sort((a, b) => a.ordinal - b.ordinal);
  d.has_more = Boolean(d.has_more);
  d.total_items = Number(d.total_items ?? d.items.length);
  d.attachments ||= [];
  return d;
}

const mergeById = (a, b) => [...new Map([...a, ...b].map((x) => [x.id, x])).values()];
/** Union of two run lists (later list wins on a shared id), kept in ordinal order. */
const mergeRuns = (a, b) => mergeById(a || [], b || []).sort((x, y) => (x.ordinal ?? 0) - (y.ordinal ?? 0));

/** Keeps already loaded older pages across a refresh, provided the new window still touches them. */
export function keepOlderPages(d, prev) {
  if (!d.has_more || prev?.thread?.id !== d.thread.id || !prev.items.length || !d.items.length) return d;
  const fresh = new Set(d.items.map((x) => x.id));
  if (!prev.items.some((x) => fresh.has(x.id))) return d;
  const first = d.items[0].ordinal;
  const older = prev.items.filter((x) => x.ordinal < first && !fresh.has(x.id));
  if (!older.length) return d;
  d.items = [...older, ...d.items];
  d.has_more = prev.has_more;
  d.attachments = mergeById(prev.attachments, d.attachments);
  // A compact reply only carries the runs (and run costs) of its own page: keep the older ones.
  d.runs = mergeRuns(prev.runs, d.runs);
  if (d.context && prev.context?.run_costs) d.context.run_costs = { ...prev.context.run_costs, ...(d.context.run_costs || {}) };
  return d;
}

/** Thread title -> safe `.md` download name (falls back to the thread id prefix). */
export function safeMdFilename(title, id) {
  const s = cleanTitle(title || '')
    .replace(/[\\/:*?"<>|\u0000-\u001f]/g, '').trim()
    .replace(/\s+/g, '-').replace(/-+/g, '-').slice(0, 80).replace(/^[.-]+|[.-]+$/g, '');
  return `${s || `thread-${String(id).slice(0, 8)}`}.md`;
}

export function threadFromHash(hash = typeof location !== 'undefined' ? location.hash : '') {
  return (/^#\/t\/([0-9a-f-]{36})$/i.exec(hash || '') || [])[1] || null;
}

export function boardFromLocation(loc = typeof location !== 'undefined' ? location : { hash: '', pathname: '' }) {
  return loc.hash === '#/board' || loc.pathname === '/board';
}

export function createEffects({ store }) {
  const S = store.getState();
  const dispatch = store.dispatch;

  // Wave 1 (P0-2 / P1-2 / P1-3): pure guards from web/js/ui-guards.js; effects.js wires them in.
  const uiFence = createGenerationFence();
  const notifyGate = createNotificationGate();
  let pendingSyncChanges = null;
  let pickedModel = false; // the user chose the composer's model, not just the automatic default
  let pickedEffort = null;
  let retryProvidersOnReconnect = false;
  const waitingModelPanels = new Set(); // open pickers and lists that still lack the catalog
  const refreshWithModels = (panel) => { if (S.providersPending) waitingModelPanels.add(panel); };
  const markPendingChanged = (change) => { if (pendingSyncChanges && change) pendingSyncChanges.push(change); };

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

  /** Settles the composer's model once more is known: a user's choice stays, an automatic default may change. */
  function settleComposeSelection() {
    if (S.boardView || (S.threadId && !pickedModel && !pickedEffort)) return;
    const cur = S.compose.sel;
    const keep = S.threadId || (pickedModel && (!S.providers.length || providerInfo(cur.provider)));
    const sel = keep ? cur : defaultSelection(S.projectId);
    dispatch({ type: 'SET_COMPOSE', compose: { sel: withEffort(sel, pickedEffort || sel.effort) } });
  }

  function forgetPickedModel() { pickedModel = false; pickedEffort = null; }

  // ───────────────────────── API & Overlays ─────────────────────────
  let tokenPromptShown = false;
  const { api, attachmentBlobUrl, clearBlobCache } = createApiClient({
    getToken: () => S.token,
    onUnauthorized: promptToken,
  });
  installTypstRendering(api);
  const overlays = createOverlays({ $, $$, h, ibtn });
  const { openModal, openPopover, closePopover, getPopover, placePopover, wireOverlayListeners } = overlays;

  function promptToken() {
    if (tokenPromptShown) return;
    tokenPromptShown = true;
    openModal('認証が必要です', (body, close) => {
      const inp = h('input', { class: 'inp', type: 'password', placeholder: 'Bearer トークン', autocomplete: 'off' });
      body.append(h('form', {
        class: 'form',
        onsubmit: (e) => {
          e.preventDefault();
          const token = inp.value.trim();
          dispatch({ type: 'SET_TOKEN', token });
          ls.set('t3.token', token);
          close();
          location.reload();
        },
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
    if (!THEMES.some(([id]) => id === S.theme)) dispatch({ type: 'SET_THEME', theme: 'system' });
    const root = document.documentElement;
    root.dataset.theme = resolvedTheme();
    $('meta[name="theme-color"]').content = getComputedStyle(root).getPropertyValue('--canvas').trim();
    $('#theme-name').textContent = S.theme === 'system' ? '自動' : THEMES.find(([id]) => id === S.theme)[1].replace(/^T3 Code \((.+)\)$/, '$1');
  }
  darkQuery.addEventListener('change', () => { if (S.theme === 'system') applyTheme(); });
  function setTheme(id) { dispatch({ type: 'SET_THEME', theme: id }); ls.set('t3.theme', id); applyTheme(); }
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
  function modelPanel({ value, onChange, current = null }) {
    let sel = withEffort(value || defaultSelection(S.projectId), value?.effort);
    let filter = 'all'; let cursor = 0; let rows = [];
    let ids = providerIds();

    function providerIds() {
      const ids = S.providers.length ? S.providers.map((p) => p.provider) : [...PROVIDER_FALLBACK];
      if (sel.provider && !ids.includes(sel.provider)) ids.push(sel.provider);
      return ids;
    }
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
    function drawList(scroll = true, cursorRow = null) {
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
      const index = cursorRow ? rows.findIndex((r) => r.provider === cursorRow.provider && r.spec.id === cursorRow.spec.id) : -1;
      cursor = index >= 0 ? index : Math.min(cursor, Math.max(0, rows.length - 1));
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
    function refresh() {
      const focused = document.activeElement;
      const button = focused?.tagName === 'BUTTON' && el.contains(focused) ? focused : null;
      const cursorRow = rows[cursor];
      if (current) sel = current();
      else sel = sel.model ? withEffort(sel, sel.effort) : defaultSelection(S.projectId);
      ids = providerIds();
      if (!ids.includes(filter)) filter = 'all';
      drawPills(); drawList(false, cursorRow); drawEffort();
      if (button) {
        const { prov, provider, model, v } = button.dataset;
        const next = $$('button', el).find((b) =>
          (prov != null && b.dataset.prov === prov)
          || (model != null && b.dataset.model === model && b.dataset.provider === provider)
          || (v != null && b.dataset.v === v));
        (next || search).focus({ preventScroll: true });
      }
    }
    refreshWithModels({ el, refresh });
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
      dispatch({ type: 'UPSERT_THREAD', thread: r });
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
        onMode: (v) => { dispatch({ type: 'SET_COMPOSE', compose: { mode: v } }); renderComposer(); },
        onPlan: (v) => { dispatch({ type: 'SET_COMPOSE', compose: { plan: v } }); renderComposer(); },
      });
    }
    return permPanel({
      mode: t.runtime_mode, plan: t.interaction_mode === 'plan', confirmFull: true, note: '変更は次の実行から適用されます',
      onMode: (v) => patchPerm(t.id, { runtime_mode: v }),
      onPlan: (v) => patchPerm(t.id, { interaction_mode: v ? 'plan' : 'default' }),
    });
  }

  function setComposeSel(sel) {
    const cur = S.compose.sel;
    if (sel.provider !== cur?.provider || sel.model !== cur?.model) pickedModel = true;
    pickedEffort = sel.effort || null;
    const updateHeroSel = !curThread();
    dispatch({ type: 'SET_COMPOSE_SEL', sel, updateHeroSel });
    if (updateHeroSel) ls.set('t3.sel', JSON.stringify(sel));
    renderComposer();
    if (shownRail() === 'context') renderContextPanel();
  }
  function openModelPopover(anchor, initialQuery = '') {
    const panel = modelPanel({ value: S.compose.sel, onChange: setComposeSel, current: () => S.compose.sel });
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
    const base = location.pathname === '/board' && !hash ? `/${location.search}` : (hash || location.pathname + location.search);
    try { history.replaceState(null, '', base); } catch { location.hash = hash; }
  }

  const taskBoard = createTaskBoard({
    api,
    isActiveView: () => S.boardView,
    onBack: () => goHome(),
  });

  function openBoard({ push = true } = {}) {
    uiFence.invalidate('navigation');
    closePopover(); closeDrawer(); hideCommandPalette();
    stashDraft();
    if (S.threadId) clearBlobCache();
    dispatch({ type: 'NAV_BOARD' });
    cancelJump(); uiFence.invalidate('searchJump');
    diffPanel.clearOpenFiles();
    if (push) setHash('#/board');
    syncSubscriptions();
    renderAll();
    loadThreadRunCountsSoon();
    taskBoard.load();
  }

  /** Draft state for a new thread: hero + composer. The thread is created on first send. */
  function goHome(projectId) {
    uiFence.invalidate('navigation');
    forgetPickedModel();
    closePopover(); closeDrawer(); hideCommandPalette();
    stashDraft();
    if (S.threadId) clearBlobCache();
    dispatch({ type: 'NAV_HOME' });
    cancelJump(); uiFence.invalidate('searchJump');
    diffPanel.clearOpenFiles();
    if (projectId && projectById(projectId)) {
      dispatch({ type: 'SET_PROJECT', projectId });
      ls.set('t3.project', projectId);
    } else preferActiveProject();
    loadWorkspaceMeta(S.projectId);
    dispatch({
      type: 'SET_COMPOSE',
      compose: { sel: defaultSelection(S.projectId), mode: 'approval-required', plan: false, isolation: 'shared', baseRef: '' },
    });
    setHash('');
    restoreDraft();
    syncSubscriptions();
    renderAll();
    loadThreadRunCountsSoon();
    if (S.rail === 'diff') loadDiff();
    if (!isCoarse()) ta().focus();
  }

  async function openThread(id, { push = true, prefetched = null, fromSearch = false } = {}) {
    if (!id) return;
    uiFence.invalidate('navigation');
    closePopover(); closeDrawer(); hideCommandPalette();
    if (push) setHash(`#/t/${id}`);
    cancelJump();
    if (!fromSearch) uiFence.invalidate('searchJump');
    const switched = id !== S.threadId;
    if (switched) {
      // A newer thread retires every in-flight response for the old one.
      uiFence.invalidate('detail'); uiFence.invalidate('diff');
      forgetPickedModel();
      stashDraft();
      dispatch({ type: 'NAV_THREAD', threadId: id });
      swarmPanel.activate(id);
      diffPanel.clearOpenFiles();
      clearBlobCache();
      restoreDraft();
      $('#main').dataset.view = 'thread';
      tl().replaceChildren(h('div', { class: 'loading', text: '読み込み中…' }));
      renderHeader(); renderApprovals(); renderSwarm(); renderContextPanel();
    } else {
      dispatch({ type: 'NAV_THREAD', threadId: id });
    }
    syncSubscriptions();
    loadSwarm(id);
    await loadDetail(id, { reset: true, prefetched });
    loadWorkspaceMeta(S.projectId);
    if (id === S.threadId) revealActiveRow();
  }

  async function loadDetail(id, { reset = false, prefetched = null } = {}) {
    const token = uiFence.next('detail');
    let d;
    try { d = normalizeDetail(await (prefetched ?? api(`/api/threads/${id}?limit=${PAGE_SIZE}&compact=1`))); } catch (e) {
      if (!uiFence.isCurrent('detail', token)) return;
      if (id === S.threadId) {
        toast(`スレッドを読み込めません: ${e.message}`, 'err');
        if (e.status === 404) goHome();
        else if (!S.detail) tl().replaceChildren(h('div', { class: 'loading', text: '読み込みに失敗しました' }));
      }
      return;
    }
    if (!uiFence.isCurrent('detail', token) || id !== S.threadId) return;
    const merged = keepOlderPages(d, S.detail);
    dispatch({
      type: 'SET_DETAIL',
      detail: merged,
      composeSel: reset ? { ...merged.thread.model_selection } : null,
    });
    // Restore an in-flight turn's streamed text after a reload. A longer
    // client-side live text is never overwritten by a shorter server one.
    if (merged.live?.run_id && isBusy(merged.thread.status)) {
      const cur = S.live.get(id);
      const next = { runId: merged.live.run_id, assistant: merged.live.assistant || '', reasoning: merged.live.reasoning || '' };
      if (cur?.runId === next.runId) {
        if ((cur.assistant || '').length > next.assistant.length) next.assistant = cur.assistant;
        if ((cur.reasoning || '').length > next.reasoning.length) next.reasoning = cur.reasoning;
      }
      dispatch({ type: 'SET_LIVE', threadId: id, entry: next });
    }
    pruneOptimistic(merged);
    ls.set('t3.project', S.projectId);
    renderAll();
    if (reset) {
      scrollBottom(true);
      if (S.rail === 'diff') loadDiff(); else refreshDiffStat();
    }
  }

  let olderLoadSeq = 0;

  function mergeOlderPage(cur, r) {
    const first = cur.items[0].ordinal;
    const seen = new Set(cur.items.map((x) => x.id));
    const older = (r.items || []).filter((x) => x.ordinal < first && !seen.has(x.id)).sort((a, b) => a.ordinal - b.ordinal);
    cur.items = [...older, ...cur.items];
    cur.has_more = r.has_more === true && older.length > 0;
    cur.attachments = mergeById(cur.attachments, r.attachments || []);
    cur.runs = mergeRuns(cur.runs, r.runs);
    if (cur.context && r.run_costs) cur.context.run_costs = { ...r.run_costs, ...(cur.context.run_costs || {}) };
    return older.length > 0;
  }

  /** Prepends the previous page and keeps the reader's place. When `render` is false, caller renders once. */
  async function loadOlder(limit = PAGE_SIZE, { render = true, supersede = false, isStale = null } = {}) {
    const d = S.detail;
    if (!d?.has_more || !d.items.length) return false;
    const id = d.thread.id;
    if (!supersede && S.loadingOlder === id) return false;
    const mySeq = ++olderLoadSeq;
    S.loadingOlder = id;
    syncLoadOlderButton();
    try {
      const r = await api(`/api/threads/${id}?before_ordinal=${d.items[0].ordinal}&limit=${limit}&compact=1`);
      if (mySeq !== olderLoadSeq || isStale?.() || S.detail?.thread?.id !== id) return false;
      const added = mergeOlderPage(S.detail, r);
      if (render) {
        S.loadingOlder = null;
        renderKeepingAnchor();
      }
      return added;
    } catch (e) {
      if (mySeq !== olderLoadSeq || isStale?.()) return false;
      toast(`以前の履歴を読み込めません: ${e.message}`, 'err');
      if (render) {
        S.loadingOlder = null;
        if (S.detail?.thread?.id === id) renderKeepingAnchor();
      }
      return false;
    } finally {
      if (mySeq === olderLoadSeq && S.loadingOlder === id && (render || isStale?.())) {
        S.loadingOlder = null;
        if (S.detail?.thread?.id === id) syncLoadOlderButton();
      }
    }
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
    const view = S.boardView ? 'board' : (S.threadId ? 'thread' : 'hero');
    $('#main').dataset.view = view;
    const bv = $('#board-view');
    if (bv) bv.hidden = view !== 'board';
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
    mobileNav.sync();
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
        dispatch({ type: 'SET_PAUSE_ALL', paused: state.paused });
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
    const projectCrumb = h('span', { class: 'crumb crumb-project', title: project?.workspace_root || 'プロジェクトなし' },
      iconEl('folder'), h('span', { text: project?.title || 'プロジェクトなし' }), h('span', { class: 'sep', text: '/' }));
    if (!t) {
      const title = h('span', { class: 'tb-draft', text: S.boardView ? 'タスクボード' : (S.threadId ? '' : '新規スレッド') });
      box.replaceChildren(...(S.boardView || S.threadId ? [title] : [projectCrumb, title]));
      return;
    }
    const parent = t.parent_thread_id ? threadById(t.parent_thread_id) : null;
    box.replaceChildren(...[
      projectCrumb,
      t.parent_thread_id ? h('button', { class: 'crumb crumb-parent', type: 'button', title: '親スレッドを開く', onclick: () => openThread(t.parent_thread_id) },
        h('span', { text: clip(parent ? cleanTitle(parent.title) : t.parent_thread_id.slice(0, 8), 20) }), h('span', { class: 'sep', text: '/' })) : null,
      h('button', { type: 'button', id: 'thread-title', class: 'title-btn', title: 'クリックして名前を変更', text: cleanTitle(t.title), onclick: renameInline }),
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
    const projects = Object.values(orderedProjects()).flat();
    const projectPicker = h('button', {
      type: 'button', class: 'hero-project-select', 'aria-haspopup': 'menu', 'aria-expanded': 'false',
      'aria-label': project ? `プロジェクト: ${project.title}` : 'プロジェクトを選択',
      onclick: (event) => {
        const picker = h('div', { class: 'menu hero-project-menu', role: 'menu', 'aria-label': 'プロジェクトを選択' },
          projects.map((p) => h('button', {
            type: 'button', role: 'menuitemradio', class: `menu-item${p.id === S.projectId ? ' on' : ''}`,
            'aria-checked': String(p.id === S.projectId), title: p.workspace_root,
            onclick: () => {
              closePopover();
              if (p.id === S.projectId) return;
              uiFence.invalidate('navigation');
              forgetPickedModel();
              dispatch({ type: 'SET_PROJECT', projectId: p.id });
              ls.set('t3.project', p.id);
              loadWorkspaceMeta(p.id);
              dispatch({ type: 'SET_COMPOSE', compose: { sel: defaultSelection(p.id) } });
              renderSidebar(); renderHeader(); renderHero(); renderComposer(); ta().focus();
            },
          }, monogram(p, 'sm'), h('span', { text: p.title }), p.id === S.projectId ? iconEl('check', 'tick') : null)),
          h('button', { type: 'button', role: 'menuitem', class: 'menu-item', onclick: () => { closePopover(); projectDialog(); } },
            iconEl('plus'), h('span', { text: 'プロジェクトを追加' })));
        openPopover(event.currentTarget, picker, { cls: 'menu-pop hero-project-pop', align: 'center' });
      },
    }, project ? monogram(project, 'sm') : iconEl('folder'),
    h('span', { class: 'hero-project-name', text: project?.title || (projects.length ? 'プロジェクトを選択' : 'プロジェクトを追加') }),
    iconEl('chevron', 'hero-project-chevron'));
    hero.replaceChildren(
      h('h1', { text: '何に取り組みますか？' }),
      h('p', { class: 'hero-project-row' }, projectPicker));
    const { presetsEl, baseRowEl } = buildWorkModePresets({
      h,
      iconEl,
      getCompose: () => S.compose,
      getPromptValue: () => ta()?.value || '',
      setPromptValue: (val) => {
        const input = ta();
        if (!input) return;
        input.value = val;
        autosize();
        syncSendEnabled();
      },
      dispatch,
      insertSwarmCommand,
    });
    const optionsOpen = extra.querySelector('.hero-options')?.open;
    extra.replaceChildren(h('details', { class: 'hero-options', open: optionsOpen || undefined },
      h('summary', {}, 'オプション', iconEl('chevron', 'hero-options-chevron')),
      h('div', { class: 'hero-options-body' }, presetsEl, baseRowEl, h('div', { id: 'hero-recent' }))));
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
    onPendingChange: markPendingChanged,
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
    syncLoadOlderButton,
    renderKeepingAnchor,
    optimisticEl,
    renderLive,
    tickTimer,
    jumpToItem,
    cancelJump,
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
    retryProviders: () => { if (retryProvidersOnReconnect) void loadProviders(); },
    composerPerm,
    patchPerm,
    patchThread,
    openPopover,
    openModal,
    openModelPopover,
    projectDialog,
    settingsDialog: () => settingsDialog(),
    forkDialog,
    delegateDialog,
    searchDialog,
    usageDialog: (...args) => usageDialog(...args),
    monitorDialog: () => monitorDialog(),
    routineDialog: () => routines.routineDialog(),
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
    syncLimitAlert: () => syncLimitAlert(),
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
    refreshComposerModels,
    syncSendEnabled,
    renderQueueStrip,
    insertSwarmCommand,
    hideCommandPalette,
    shellAppendChunk,
    shellFinish,
    focusSlashPalette,
    wireComposer,
    dismissCommandPalette,
  } = composerShell;
  const routines = createRoutines({ api, openModal, goHome, ta, autosize, syncSendEnabled, dismissCommandPalette });

  async function interrupt() {
    const t = curThread(); if (!t) return;
    try { await api(`/api/threads/${t.id}/interrupt`, { method: 'POST' }); toast('停止を要求しました'); } catch (e) { toast(`停止に失敗: ${e.message}`, 'err'); }
  }

  // ───────────────────────── usage & monitor ─────────────────────────
  const usageMonitor = createUsageMonitor({
    state: S,
    api,
    uiFence,
    curThread,
    threadById,
    statusLabel,
    defaultSelection,
    modelPanel,
    refreshWithModels,
    segmented,
    field,
    openModal,
    openPopover,
    closePopover,
    getPopover,
    closeDrawer,
    shownRail: () => shownRail(),
    openThread: (...args) => openThread(...args),
    openModelPopover: (...args) => openModelPopover(...args),
    forkDialog: () => forkDialog(),
    dropPending,
    renderComposer,
    renderContextPanel: () => renderContextPanel(),
  });
  const {
    uDot,
    monitorDialog,
    refreshMonitorSoon,
    loadUsage,
    loadUsageSoon,
    renderUsagePill,
    loadUsageLimits,
    loadUsageLimitsSoon,
    renderLimitSurfaces,
    syncLimitAlert,
    usageDialog,
    settingsDialog,
    loadThreadRunCounts,
    loadThreadRunCountsSoon,
    renderStatPill,
  } = usageMonitor;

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
            dispatch({ type: 'SET_SHOW_EMPTY', showEmpty: true });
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

  /** Text nodes with <mark> around every query term (works for trigram and 1–2 character LIKE searches alike). */
  function highlight(text, terms) {
    if (!terms.length) return [text];
    const re = new RegExp(`(${terms.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`, 'giu');
    return text.split(re).map((part, i) => (i % 2 ? h('mark', { text: part }) : part)).filter((x) => x !== '');
  }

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
      const go = async (x) => {
        const myJump = uiFence.next('searchJump');
        close();
        await openThread(x.thread_id, { fromSearch: true });
        if (!uiFence.isCurrent('searchJump', myJump) || S.threadId !== x.thread_id) return;
        if (x.item_id) await jumpToItem(x.item_id);
      };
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
  const railReturnFocus = new Map();
  function renderRail() {
    const shown = shownRail();
    const hasSwarm = !!curBoard();
    $('#context-panel').hidden = shown !== 'context';
    $('#diff-panel').hidden = shown !== 'diff';
    $('#swarm-panel').hidden = shown !== 'swarm';
    $('#canvas-panel').hidden = shown !== 'canvas';
    $('#memory-panel').hidden = shown !== 'memory';
    $('#btn-memory').setAttribute('aria-pressed', String(shown === 'memory'));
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
    if (name && name !== 'swarm') {
      if (shownRail() !== name) {
        const active = document.activeElement;
        const fromPanel = active?.closest?.('.rail-panel');
        railReturnFocus.set(name, active && active !== document.body && !fromPanel
          ? active : $(`#btn-${name}`));
      }
    } else if (name === 'swarm') railReturnFocus.clear();
    dispatch({ type: 'SET_RAIL', rail: name });
    ls.set('t3.rail', name || 'none');
    renderRail();
    if (name === 'diff') loadDiff();
    else if (name === 'context') {
      renderContextPanel();
      if (S.threadId && (!S.diffData || S.diffData.threadId !== S.threadId)) refreshDiffStat();
    }
  }
  function closeRail() {
    const name = shownRail();
    const target = railReturnFocus.get(name);
    railReturnFocus.delete(name);
    setRail(null);
    focusReturnTarget(target, ta());
  }
  const toggleDiff = () => shownRail() === 'diff' ? closeRail() : setRail('diff');
  const toggleContext = () => shownRail() === 'context' ? closeRail() : setRail('context');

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
    refreshContextModels,
  } = contextPanel;

  // ───────────────────────── WebSocket ─────────────────────────
  function setConn(kind, text) {
    const c = $('#conn');
    c.className = `conn ${kind}`;
    c.title = text;
    $('#conn-text').textContent = text;
  }

  const reconcilePendingSnapshot = createReconnectReconciler(
    () => api('/api/monitor'),
    (snapshot) => {
      reconcilePending(S.pending, snapshot.pending_requests, pendingSyncChanges);
      renderApprovals();
      renderSidebarSoon();
    },
  );
  async function reconcilePendingAfterReconnect() {
    const changes = [];
    pendingSyncChanges = changes;
    try {
      await reconcilePendingSnapshot();
    } catch { /* Keep the last known approvals until a later reconnect succeeds. */ }
    finally { if (pendingSyncChanges === changes) pendingSyncChanges = []; }
  }

  const wsClient = createWsClient({
    state: S,
    getCoordinatorThreadId: () => curBoard()?.coordinator_thread_id,
    onEvent: (m) => handleWs(m),
    onStatus: setConn,
    onOpen: () => {
      if (retryProvidersOnReconnect) void loadProviders();
      renderStatPill();
      loadThreadsSoon();
      if (S.threadId) { loadDetailSoon(); loadSwarm(S.threadId); }
      reconcilePendingAfterReconnect();
      void ultPanels.refreshNotifications();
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
      if (touchedCurrent) { dispatch({ type: 'SET_STICK', stick: nearBottom() || S.stick }); renderLive(); }
    },
  });
  const { connectWs, syncSubscriptions, wireWsListeners, deltaCoalescer } = wsClient;

  // ───────────────────────── swarm board ─────────────────────────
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

  const mobileNav = createMobileNav({
    state: S,
    isDrawerOpen: () => $('#app')?.dataset.drawer === 'open',
    closeDrawer,
    toggleSidebar,
    shownRail,
    curBoard,
    toggleSwarm,
    toggleContext,
    closeRail,
    openBoard,
    goHome,
  });

  function setThreadStatus(id, status) {
    dispatch({ type: 'SET_THREAD_STATUS', threadId: id, status });
  }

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

  async function notifyRunOutcome(title, threadId, followup = false) {
    if (followup) return;
    const t = threadById(threadId) || (await api(`/api/threads/${threadId}`).catch(() => null))?.thread;
    if (!t?.parent_thread_id || t.relationship === 'fork') notifyUser(title, cleanTitle(t?.title) || threadId, threadId, `run:${title}`);
  }

  const ultPanels = createUltPanels({
    api, storage: ls, openThread, reportError: (message) => toast(message, 'err'),
    els: { bell: $('#activity-bell-slot'), queue: $('#queue-tray'), canvas: $('#canvas-body'), memory: $('#memory-body') },
  });

  function handleWs(m) {
    ultPanels.onEvent(m);
    const cur = S.threadId;
    switch (m.type) {
      case 'hello':
        dispatch({ type: 'WS_EVENT', event: m });
        setConn('ok', `接続済み · v${m.server_version} · ${authLabel(m.auth_method)}`);
        break;
      case 'thread_status_changed': {
        const prev = threadById(m.thread_id)?.status;
        dispatch({ type: 'WS_EVENT', event: m });
        syncSubscriptions(); renderSidebarSoon();
        if (m.status === 'rate-limited') { loadUsageLimitsSoon(); notifyRunOutcome('制限中', m.thread_id); }
        if (m.thread_id === cur) {
          renderHeader(); renderComposer(); renderLive();
          if (isBusy(prev) && !isBusy(m.status)) { loadDetailSoon(); refreshDiffSoon(); }
        }
        if (!isBusy(m.status) && S.pending.has(m.thread_id)) {
          dispatch({ type: 'CLEAR_PENDING_THREAD', threadId: m.thread_id });
          markPendingChanged({ type: 'clear', threadId: m.thread_id });
          renderApprovals();
        }
        refreshMonitorSoon();
        break;
      }
      case 'run_started': {
        deltaCoalescer.clear();
        dispatch({ type: 'WS_EVENT', event: m });
        renderSidebarSoon();
        if (m.thread_id === cur && S.detail) {
          renderHeader(); renderComposer(); renderStatPill();
          renderLive(); scrollBottom();
        }
        refreshMonitorSoon();
        break;
      }
      case 'run_status_changed': {
        dispatch({ type: 'WS_EVENT', event: m });
        if (TERMINAL_RUN.has(m.status)) {
          if (m.thread_id === cur) deltaCoalescer.clear();
          if (m.status === 'completed' || m.status === 'failed') notifyRunOutcome(m.status === 'completed' ? '実行完了' : '実行失敗', m.thread_id, m.status === 'completed' && m.followup);
          if (m.status === 'failed' && m.error) toast(`実行失敗: ${m.error}`, 'err', 6000);
          if (m.thread_id === cur) { loadDetailSoon(); refreshDiffSoon(); loadSwarm(cur); }
          if (!cur) loadThreadRunCountsSoon(); // An open thread shows its own runs instead.
          loadThreadsSoon(); loadUsageSoon(); loadUsageLimitsSoon();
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
          if (it.kind === 'assistant_message' || it.kind === 'reasoning') deltaCoalescer.clear();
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
        dispatch({ type: 'SET_STICK', stick: nearBottom() || S.stick });
        const host = $('#live');
        if (host) {
          $('#timeline .blank')?.remove();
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
        dispatch({ type: 'WS_EVENT', event: m });
        if (m.thread_id === cur) {
          renderContextMeters();
          renderContextPanelSoon();
        }
        break;
      }
      case 'pending_request': {
        const r = m.request;
        dispatch({ type: 'WS_EVENT', event: m });
        markPendingChanged({ type: 'put', request: r });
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
      default: break;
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
        dispatch({ type: 'SET_PAUSE_ALL', paused: state.paused });
        renderPauseAll();
        toast(S.pauseAll ? '自動実行を一時停止しました。' : '自動実行を再開しました。');
      } catch (error) {
        toast(`Pause all の更新に失敗しました: ${error.message}`, 'err');
      } finally { btn.disabled = false; }
    };
    $('#btn-add-project').onclick = projectDialog;
    $('#btn-sb-search').onclick = searchDialog;
    $('#btn-usage').onclick = () => usageDialog();
    $('#btn-routine').onclick = () => routines.routineDialog();
    $('#btn-settings').onclick = () => settingsDialog();
    $('#btn-monitor').onclick = () => monitorDialog();
    $('#stat-pill').onclick = (e) => usageDialog(e.target.closest('[data-utab]')?.dataset.utab || 'model');
    renderUsagePill();
    $('#btn-memory').onclick = () => {
      closeDrawer();
      if (shownRail() === 'memory') closeRail();
      else setRail('memory');
    };
    $('#btn-canvas-close').onclick = closeRail;
    $('#btn-memory-close').onclick = closeRail;
    document.addEventListener('click', (e) => {
      if (!e.composedPath().includes($('#activity-bell-slot'))) ultPanels.closeBell();
    });
    $('#btn-diff').onclick = toggleDiff;
    $('#btn-diff-close').onclick = closeRail;
    $('#btn-context').onclick = toggleContext;
    $('#btn-ctx-meter').onclick = toggleContext;
    $('#btn-ctx-close').onclick = closeRail;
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
    $('#chk-ws').onchange = (e) => {
      dispatch({ type: 'SET_IGNORE_WS', ignoreWs: e.target.checked });
      ls.set('t3.ws', S.ignoreWs ? '1' : '0');
      loadDiff();
    };
    $$('#diff-scope button').forEach((b) => {
      b.onclick = () => {
        dispatch({ type: 'SET_DIFF_SCOPE', diffScope: b.dataset.scope === 'latest' ? 'latest' : 'all' });
        ls.set('t3.diffScope', S.diffScope);
        if (S.diffData && S.diffData.threadId === S.threadId) renderDiffView(S.diffData.data);
        else loadDiff();
      };
    });
    syncDiffScopeButtons();
    wireRailResizer();
    $('#btn-fork').onclick = forkDialog;
    $('#btn-delegate').onclick = delegateDialog;
    const headerMore = $('#header-more');
    const headerMoreButton = headerMore.querySelector('summary');
    $('#btn-children').onclick = () => childrenMenu(headerMoreButton);
    headerMore.addEventListener('click', (e) => {
      if (!e.target.closest('button, a')) return;
      headerMore.open = false;
      if (headerMore.contains(document.activeElement) && document.activeElement !== headerMoreButton) {
        headerMoreButton.focus();
      }
    });
    headerMore.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape' || !headerMore.open) return;
      headerMore.open = false;
      headerMoreButton.focus();
      e.preventDefault();
      e.stopPropagation();
    });
    document.addEventListener('click', (e) => {
      if (!headerMore.contains(e.target)) headerMore.open = false;
    });
    $('#btn-stop').onclick = interrupt;
    $('#btn-jump').onclick = () => scrollBottom(true);
    $('#btn-model').onclick = (e) => openModelPopover(e.currentTarget);
    const permPop = (e) => openPopover(e.currentTarget, composerPerm(), { cls: 'perm-pop', align: 'start' });
    $('#btn-perm').onclick = permPop;
    $('#btn-plan-chip').onclick = permPop;

    if (typeof ResizeObserver === 'function') {
      const ro = new ResizeObserver(() => { if (S.stick && S.threadId) scrollBottom(); });
      ro.observe(tl()); ro.observe($('#tl-wrap'));
    }
    let lastTop = 0;
    scroller().addEventListener('scroll', () => {
      const top = scroller().scrollTop;
      const up = top < lastTop - 1; lastTop = top;
      if (nearBottom()) dispatch({ type: 'SET_STICK', stick: true });
      else if (up) dispatch({ type: 'SET_STICK', stick: false });
      $('#btn-jump').hidden = S.stick;
    }, { passive: true });

    $('#swarm-hint').after(h('div', { id: 'limit-alert', class: 'limit-alert', role: 'status' }));
    wireComposer();
    ta()?.addEventListener('input', () => {
      if (!S.threadId) syncWorkModePresetButtons($('#hero-extra'), S.compose, ta()?.value || '');
    });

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

    document.addEventListener('keydown', (e) => {
      if (e.isComposing || e.keyCode === 229) return;
      const typing = !!e.target.closest?.('input, textarea, select, [contenteditable="true"]');
      if (e.key === 'Escape') {
        if (e.defaultPrevented) return;
        if (getPopover()) { e.preventDefault(); const a = getPopover().anchor; closePopover(); a.focus(); } else if ($('#app').dataset.drawer === 'open') closeDrawer();
        else if (!$('dialog[open]') && shownRail() === 'swarm' && (railOverlay() || $('#swarm-panel').contains(e.target))) { e.preventDefault(); closeSwarm(); }
        else if (!$('dialog[open]') && ultPanels.closeBell()) e.preventDefault();
        else if (!$('dialog[open]') && shownRail() && (railOverlay() || $(`#${shownRail()}-panel`).contains(e.target))) {
          e.preventDefault();
          closeRail();
        } else if (!typing && !$('dialog[open]')) { e.preventDefault(); ta().focus(); }
        return;
      }
      if (e.key === '/' && !e.metaKey && !e.ctrlKey && !e.altKey && !typing && !getPopover() && !$('dialog[open]')) {
        e.preventDefault();
        focusSlashPalette();
        return;
      }
      if (e.code === 'KeyS' && e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) { e.preventDefault(); if (!$('dialog[open]')) toggleSwarm(); return; }
      const mod = IS_MAC ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
      if (!mod || e.altKey || e.shiftKey) return;
      const k = e.key.toLowerCase();
      const modal = $$('dialog[open]').at(-1);
      if (k === 'k') { if (modal && !modal.classList.contains('search')) return; e.preventDefault(); searchDialog(); return; }
      if (k === 'u') {
        if (!IS_MAC && typing) return;
        e.preventDefault();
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
    taskBoard.wire();
    mobileNav.wire();
    addEventListener('hashchange', () => {
      if (boardFromLocation()) {
        if (!S.boardView) openBoard({ push: false });
        return;
      }
      const id = threadFromHash();
      if (id && (id !== S.threadId || S.boardView)) openThread(id, { push: false });
      else if (!id && (S.threadId || S.boardView)) goHome();
    });
    matchMedia('(max-width: 860px)').addEventListener('change', () => { closeDrawer(); closePopover(); renderComposer(); });
  }

  // ───────────────────────── boot ─────────────────────────
  async function loadProviders() {
    retryProvidersOnReconnect = false;
    dispatch({ type: 'INIT_META', providersPending: true });
    const ws = S.ws;
    let providers = [];
    try {
      providers = await api('/api/providers');
    } catch (error) {
      retryProvidersOnReconnect = error instanceof TypeError && !error.status;
    }
    // Without a connection the lookup runs again, so the models are still unknown.
    dispatch({ type: 'INIT_META', providers, providersPending: retryProvidersOnReconnect && !S.wsOk });
    settleComposeSelection();
    refreshComposerModels();
    refreshContextModels();
    for (const panel of waitingModelPanels) if (panel.el.isConnected) panel.refresh();
    if (!S.providersPending) waitingModelPanels.clear();
    if (getPopover()) placePopover();
    // The replacement socket may already have opened by the time fetch reports the disconnect.
    if (retryProvidersOnReconnect && S.wsOk && S.ws !== ws) void loadProviders();
  }

  async function boot() {
    wire();
    store.subscribe((state, action, prev) => {
      if (state.threadId !== prev.threadId || state.rail !== prev.rail) ultPanels.sync(state.threadId, state.rail);
      if (action.type === 'SET_DETAIL') void ultPanels.refreshQueue();
    });
    ultPanels.sync(S.threadId, S.rail);
    void ultPanels.refreshNotifications();
    settleComposeSelection();
    const navigation = uiFence.next('navigation');
    const hashId = threadFromHash();
    const onBoard = boardFromLocation();
    if (onBoard) $('#main').dataset.view = 'board';
    else if (hashId) $('#main').dataset.view = 'thread';
    renderHeader(); renderHero(); renderComposer(); renderStatPill();
    setRail(S.rail);
    connectWs();
    // Apply providers independently of the meta, projects, list and initial route.
    void loadProviders();
    const metaReq = Promise.all([
      api('/api/meta').catch(() => null),
      api('/api/pause-all').catch(() => null),
    ]);
    const projectsReq = api('/api/projects');
    const threadsReq = api('/api/threads?include_archived=true&limit=500', { revalidate: true });
    const detailReq = hashId && !onBoard ? api(`/api/threads/${hashId}?limit=${PAGE_SIZE}&compact=1`) : null;
    for (const req of [projectsReq, threadsReq, detailReq]) req?.catch(() => {}); // awaited (and reported) below
    try {
      const [meta, pauseState] = await metaReq;
      const behavior = meta?.follow_up_behavior && !ls.get('t3.behavior', '')
        ? (meta.follow_up_behavior === 'queue' ? 'queue' : 'steer')
        : undefined;
      dispatch({
        type: 'INIT_META',
        meta,
        pauseAll: pauseState?.paused === true,
        behavior,
      });
      renderPauseAll();
      if (S.wsOk && meta) setConn('ok', `接続済み · v${meta.version}`);
      await loadProjects(projectsReq);
      settleComposeSelection();
      renderComposer(); renderStatPill(); renderContextPanel(); loadThreadRunCounts(); loadUsage(7);
      await loadThreads(threadsReq);
      if (uiFence.isCurrent('navigation', navigation) && !hashId && !onBoard) {
        preferActiveProject();
        settleComposeSelection();
        renderSidebar(); renderHeader(); renderHero(); renderComposer(); renderContextPanel();
      }
    } catch (e) {
      setConn('bad', `サーバーに接続できません: ${e.message}`);
      toast(`初期化に失敗: ${e.message}`, 'err', 6000);
    }
    if (uiFence.isCurrent('navigation', navigation)) {
      if (onBoard) openBoard({ push: false });
      else if (hashId) await openThread(hashId, { push: false, prefetched: detailReq });
      else if (!isCoarse() && !$('dialog[open]') && document.activeElement === document.body) ta().focus();
    }
    $('#app').classList.add('ready');
    setTimeout(loadUsageLimits, 600);
    setTimeout(routines.refreshRoutinePill, 900);
    // The WebSocket pushes changes, so while it is up this is only a slow safety net (a 304 when nothing changed).
    let polls = 0;
    setInterval(() => {
      if (document.hidden) return;
      polls += 1;
      if (S.wsOk && polls % 4 !== 0) return;
      loadThreads().catch(() => {});
      refreshPauseAll();
    }, 15000);
    const syncHidden = () => document.documentElement.classList.toggle('tab-hidden', document.hidden);
    document.addEventListener('visibilitychange', syncHidden);
    syncHidden();
    setInterval(() => { if (!document.hidden) loadUsage(7); }, 5 * 60000);
    setInterval(() => { if (!document.hidden) routines.refreshRoutinePill(); }, 5 * 60000);
    setInterval(tickSwarmTimes, 30000);
    setInterval(() => { if (!document.hidden) renderLimitSurfaces(); }, 30000);
  }

  return { boot, wire, openBoard, goHome, openThread, renderAll };
}
