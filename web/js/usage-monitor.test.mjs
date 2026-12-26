import test from 'node:test';
import assert from 'node:assert/strict';
import { createUsageMonitor } from './usage-monitor.js';

function makeEl(tag = 'div', props = {}, ...children) {
  const el = {
    nodeType: 1,
    tagName: tag.toUpperCase(),
    id: props.id || '',
    className: props.class || '',
    textContent: props.text || '',
    value: props.value || '',
    checked: !!props.checked,
    hidden: !!props.hidden,
    disabled: !!props.disabled,
    style: { setProperty() {} },
    dataset: { ...(props.dataset || {}) },
    attributes: {},
    children: [],
    classList: {
      set: new Set((props.class || '').split(/\s+/).filter(Boolean)),
      add(...cs) { cs.forEach((c) => this.set.add(c)); el.className = [...this.set].join(' '); },
      remove(...cs) { cs.forEach((c) => this.set.delete(c)); el.className = [...this.set].join(' '); },
      toggle(c, force) {
        const on = force === undefined ? !this.set.has(c) : !!force;
        if (on) this.set.add(c); else this.set.delete(c);
        el.className = [...this.set].join(' ');
        return on;
      },
      contains(c) { return this.set.has(c); },
    },
    addEventListener(type, handler) { this[`on${type}`] = handler; },
    setAttribute(k, v) { this.attributes[k] = String(v); },
    getAttribute(k) { return this.attributes[k] ?? null; },
    append(...nodes) {
      for (const n of nodes.flat()) {
        if (n == null || n === false) continue;
        const child = typeof n === 'string' ? { textContent: n } : n;
        this.children.push(child);
      }
    },
    replaceChildren(...nodes) { this.children = []; this.append(...nodes); },
    contains() { return false; },
    focus() {},
    querySelector() { return null; },
  };
  for (const [k, v] of Object.entries(props)) {
    if (k.startsWith('on') && typeof v === 'function') el[k] = v;
  }
  el.append(...children);
  return el;
}

function setupDom() {
  const els = new Map([
    ['#usage-pill', makeEl('small', { id: 'usage-pill' })],
    ['#btn-usage', makeEl('button', { id: 'btn-usage' })],
    ['#limit-alert', makeEl('div', { id: 'limit-alert' })],
    ['#btn-model', makeEl('button', { id: 'btn-model' })],
    ['#toasts', makeEl()],
    ['#stat-pill', makeEl('button', { id: 'stat-pill' })],
  ]);
  globalThis.document = {
    activeElement: null,
    createElement: (tag) => makeEl(tag),
    createElementNS: (_namespace, tag) => makeEl(tag),
    createTextNode: (text) => ({ nodeType: 3, textContent: text }),
    querySelector: (s) => els.get(s) || null,
    querySelectorAll: () => [],
  };
  return els;
}

function makeMonitor(apiFn, openModalFn) {
  const state = {
    projectId: 'p1',
    providers: [{ provider: 'codex', available: true, models: [{ id: 'gpt-5', label: 'GPT-5' }] }],
    threads: [{ id: 't1', title: 'Thread 1', status: 'running' }],
    detail: null,
    behavior: 'steer',
    compose: { sel: { provider: 'codex', model: 'gpt-5' } },
    meta: null,
    dbCounts: null,
    usage: { days: 7, metric: 'cost', tab: 'model', hidden: new Set(), cache: new Map(), errors: new Map(), pending: new Map(), refreshing: new Set(), onchange: null },
    limits: { data: null, error: '', pending: null, refreshing: false, redeeming: false, fetchedAt: 0, onchange: null },
  };
  const fenceSeq = new Map();
  const uiFence = {
    next(k) { const v = (fenceSeq.get(k) || 0) + 1; fenceSeq.set(k, v); return v; },
    isCurrent(k, v) { return fenceSeq.get(k) === v; },
    invalidate(k) { fenceSeq.set(k, (fenceSeq.get(k) || 0) + 1); },
  };
  const monitor = createUsageMonitor({
    state,
    api: apiFn,
    uiFence,
    storage: { get: () => '', set: () => {} },
    curThread: () => null,
    threadById: (id) => state.threads.find((t) => t.id === id) || null,
    statusLabel: (s) => s,
    defaultSelection: () => ({ provider: 'codex', model: 'gpt-5' }),
    modelPanel: () => ({ el: makeEl('div'), search: makeEl('input'), get: () => ({ provider: 'codex', model: 'gpt-5' }) }),
    segmented: (_opts, _val, _cb) => makeEl('div'),
    field: (_l, c) => makeEl('div', {}, c),
    openModal: openModalFn || (() => {}),
    openPopover: () => null,
    closePopover: () => {},
    getPopover: () => null,
    closeDrawer: () => {},
    shownRail: () => null,
    openThread: async () => {},
    openModelPopover: () => {},
    forkDialog: () => {},
    dropPending: () => {},
    renderComposer: () => {},
    renderContextPanel: () => {},
  });
  return { state, monitor };
}

test('loadUsage updates cache and renders usage pill', async () => {
  const els = setupDom();
  const { state, monitor } = makeMonitor(async () => ({
    window: { hourly: false },
    totals: { cost_usd: 1.25, total_tokens: 5000, sessions: 3, requests: 10 },
    providers: [],
    models: [],
    buckets: [],
  }));
  await monitor.loadUsage(7);
  assert.equal(state.usage.cache.has(7), true);
  assert.match(els.get('#usage-pill').textContent, /1\.25/);
  assert.match(els.get('#usage-pill').textContent, /7日/);
});

test('the status pill reads the thread and run counts without the full DB statistics', async () => {
  const els = setupDom();
  const calls = [];
  const { state, monitor } = makeMonitor(async (path) => {
    calls.push(path);
    return { threads_count: 12, runs_count: 34 };
  });
  state.wsOk = true;
  await monitor.loadThreadRunCounts();
  assert.deepEqual(calls, ['/api/stats/counts']);
  assert.deepEqual(els.get('#stat-pill').children.map((part) => part.textContent), ['12 スレッド', '34 runs']);
});

test('usage view separates Gemini T3 run counts from unavailable costs and tokens', async () => {
  setupDom();
  globalThis.matchMedia = () => ({ matches: false });
  const calls = [];
  let modalBody;
  const payload = {
    window: { days: 7, resolution: 'day' },
    totals: { cost_usd: 0.1, total_tokens: 12, sessions: 3, requests: 9 },
    providers: [
      { provider: 'gemini-web', label: 'Gemini Web', cost_usd: 0, total_tokens: 0, sessions: 1, requests: 2 },
      { provider: 'gemini-app', label: 'Gemini for Mac', cost_usd: 0, total_tokens: 0, sessions: 1, requests: 3 },
      { provider: 'codex', label: 'Codex', cost_usd: 0.1, total_tokens: 12, sessions: 1, requests: 4 },
    ],
    models: [], buckets: [],
  };
  const { monitor, state } = makeMonitor(async (path) => { calls.push(path); return payload; }, (_title, render, options) => {
    options.head(() => {});
    modalBody = makeEl();
    render(modalBody, () => {}, makeEl('dialog'));
  });
  const findAll = (node, predicate) => [ ...(predicate(node) ? [node] : []), ...(node.children || []).flatMap((child) => findAll(child, predicate)) ];
  const allText = (node) => [node.textContent || '', ...(node.children || []).map(allText)].join(' ');

  state.usage.days = 30;
  monitor.usageDialog();
  await new Promise(setImmediate);
  assert.match(calls[0], /\/api\/usage\?days=30&/);
  let rendered = allText(modalBody);
  const geminiRows = findAll(modalBody, (node) => node.className?.includes('u-prov') && node.dataset?.provider?.startsWith('gemini-'));
  assert.equal(geminiRows.length, 2);
  assert.match(rendered, /Gemini Web/);
  assert.match(rendered, /Gemini for Mac/);
  assert.match(rendered, /T3実行記録 2 回/);
  assert.match(rendered, /T3実行記録 3 回/);
  assert.match(rendered, /Googleの利用上限ではありません/);
  assert.match(rendered, /料金未取得/);
  assert.deepEqual(geminiRows.map((row) => row.children[0].children[2].textContent), ['—', '—']);
  assert.match(rendered, /Codex/);
  assert.match(rendered, /1 セッション/);

  state.usage.metric = 'tokens';
  monitor.usageDialog();
  await new Promise(setImmediate);
  rendered = allText(modalBody);
  assert.match(rendered, /トークン数未取得/);
  assert.deepEqual(calls.length, 2);
});

test('loadUsageLimits renders limit alert when selected provider is exhausted', async () => {
  const els = setupDom();
  const { monitor } = makeMonitor(async () => ({
    providers: [{
      provider: 'codex',
      windows: [{ id: 'w1', kind: 'session', label: '5時間枠', remaining_percent: 0, resets_at: new Date(Date.now() + 3600000).toISOString() }],
    }],
  }));
  await monitor.loadUsageLimits();
  const alertBox = els.get('#limit-alert');
  assert.ok(alertBox.children.length >= 2);
  assert.match(alertBox.dataset.key, /^out:home:/);
});

test('usage limits view renders Antigravity model groups and refreshes to an unavailable result', async () => {
  const els = setupDom();
  let modalBody;
  let modalHead;
  const calls = [];
  const { monitor, state } = makeMonitor(async (path) => {
    calls.push(path);
    if (path.endsWith('?refresh=1')) {
      return { providers: [{
        provider: 'antigravity', label: 'Antigravity', status: 'unavailable', source: 'none',
        message: 'Antigravity CLI（agy）が見つかりません', windows: [],
      }] };
    }
    return { providers: [{
      provider: 'antigravity', label: 'Antigravity', status: 'ok', source: 'antigravity-cli',
      windows: [
        { id: 'gemini:session', kind: 'session', label: 'Gemini · 5時間', remaining_percent: 35, resets_at: new Date(Date.now() + 3600000).toISOString() },
        { id: 'gemini:weekly', kind: 'weekly', label: 'Gemini · 週', remaining_percent: 72, resets_at: new Date(Date.now() + 86400000).toISOString() },
        { id: 'claude-gpt:weekly', kind: 'weekly', label: 'Claude / GPT · 週', remaining_percent: 0, resets_at: new Date(Date.now() + 86400000).toISOString() },
      ],
    }] };
  }, (title, render, options) => {
    assert.equal(title, '使用量');
    modalHead = options.head(() => {});
    modalBody = makeEl();
    const dlg = makeEl('dialog');
    render(modalBody, () => {}, dlg);
  });

  state.compose.sel = { provider: 'antigravity', model: 'gemini-4-neon' };
  monitor.usageDialog({ metric: 'limits' });
  await new Promise((resolve) => setImmediate(resolve));
  const allText = (node) => [node.textContent || '', ...(node.children || []).map(allText)].join(' ');
  const rendered = allText(modalBody);
  assert.match(rendered, /Gemini · 5時間/);
  assert.match(rendered, /Gemini · 週/);
  assert.match(rendered, /Antigravity CLI/);
  assert.match(rendered, /35%/);
  assert.match(rendered, /72%/);
  assert.match(rendered, /取得元はプロバイダごとに表示します/);
  assert.deepEqual(els.get('#limit-alert').children, []);
  const refresh = (function find(node) {
    if (node.title === '上限を再取得' || node.attributes?.['aria-label'] === '上限を再取得') return node;
    for (const child of node.children || []) { const found = find(child); if (found) return found; }
    return null;
  }(modalHead) || function find(node) {
    if (node.attributes?.['aria-label'] === '上限を再取得') return node;
    for (const child of node.children || []) { const found = find(child); if (found) return found; }
    return null;
  }(modalBody));
  assert.ok(refresh);
  refresh.onclick();
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(calls, ['/api/usage/limits', '/api/usage/limits?refresh=1']);
  assert.match(allText(modalBody), /上限を表示できないプロバイダ/);
  assert.match(allText(modalBody), /Antigravity CLI（agy）が見つかりません/);
});

test('monitorDialog fetches /api/monitor and renders sections', async () => {
  setupDom();
  let capturedBody = null;
  const { monitor } = makeMonitor(
    async (path) => {
      if (path === '/api/monitor') {
        return {
          pending_requests: [{ id: 'req1', thread_id: 't1', kind: 'exec', title: 'approval fixture' }],
          active_runs: [{ thread_id: 't1', status: 'running', model_selection: { provider: 'codex', model: 'gpt-5' } }],
          queued_thread_ids: ['t2'],
          active_shells: 1,
        };
      }
      return {};
    },
    (_title, build) => {
      capturedBody = makeEl('div');
      build(capturedBody, () => {});
    },
  );
  monitor.monitorDialog();
  await new Promise(setImmediate);
  assert.equal(capturedBody.children.length, 4);
  assert.match(capturedBody.children[0].children[0].textContent, /実行中シェル 1 件/);
});

test('settingsDialog loads settings and patches only modified fields', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  setupDom();
  const calls = [];
  let modalBody = null;
  const { state, monitor } = makeMonitor(
    async (path, opts) => {
      calls.push({ path, opts });
      if (path === '/api/settings' && !opts) {
        return {
          settings: {
            follow_up_behavior: 'steer',
            verify_max_auto_fixes: 2,
            auto_resume_limited_threads: true,
            auto_compact_enabled: false,
            rate_limit_max_retries: 2,
            fallback_models: [],
            antigravity_mcp_enabled: false,
          },
          enabled_providers: ['codex'],
        };
      }
      return {};
    },
    (_title, build) => {
      modalBody = makeEl('div');
      build(modalBody, () => {});
    },
  );
  await monitor.settingsDialog();
  const form = modalBody.children[0];
  const submitBtn = form.children.at(-1).children[0];
  const find = (el, label) => el.getAttribute?.('aria-label') === label
    ? el : el.children?.map((child) => find(child, label)).find(Boolean);
  const retriesInput = find(form, '容量エラー時の最大リトライ回数');
  const autoCompactChk = find(form, 'ターン前の自動圧縮');
  assert.equal(autoCompactChk.checked, false);
  retriesInput.value = '1';
  autoCompactChk.checked = true;
  find(form, 'Antigravity CLI で T3 MCP を有効にする').checked = true;
  await form.onsubmit({ preventDefault() {}, submitter: submitBtn });
  assert.equal(calls.length, 2);
  assert.equal(calls[1].opts.method, 'PATCH');
  assert.deepEqual(calls[1].opts.json, { rate_limit_max_retries: 1, auto_compact_enabled: true, antigravity_mcp_enabled: true });
  assert.equal(state.behavior, 'steer');
});
