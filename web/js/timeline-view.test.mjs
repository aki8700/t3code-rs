import test from 'node:test';
import assert from 'node:assert/strict';
import { createTimelineView } from './timeline-view.js';

function makeEl(tag = 'div', props = {}, ...children) {
  const listeners = new Map();
  const el = {
    tagName: tag.toUpperCase(),
    id: props.id || '',
    className: props.class || '',
    dataset: { ...(props.dataset || {}) },
    attrs: {},
    children: [],
    hidden: !!props.hidden,
    open: !!props.open,
    disabled: !!props.disabled,
    textContent: props.text || '',
    title: props.title || '',
    scrollTop: 0,
    scrollHeight: 200,
    clientHeight: 200,
    classList: {
      contains: (c) => el.className.split(/\s+/).includes(c),
      add: (c) => {
        const set = new Set(el.className.split(/\s+/).filter(Boolean));
        set.add(c);
        el.className = [...set].join(' ');
      },
      remove: (c) => {
        const set = new Set(el.className.split(/\s+/).filter(Boolean));
        set.delete(c);
        el.className = [...set].join(' ');
      },
      toggle: (c, on) => {
        if (on) el.classList.add(c); else el.classList.remove(c);
      },
    },
    setAttribute(k, v) { this.attrs[k] = String(v); },
    getAttribute(k) { return this.attrs[k]; },
    addEventListener(ev, fn) {
      if (!listeners.has(ev)) listeners.set(ev, []);
      listeners.get(ev).push(fn);
    },
    dispatch(ev, eventObj = {}) {
      for (const fn of listeners.get(ev) || []) fn(eventObj);
    },
    append(...nodes) {
      for (const n of nodes.flat()) {
        if (!n) continue;
        if (n.isFragment) {
          for (const c of n.children) el.append(c);
        } else {
          n.parentElement = el;
          el.children.push(n);
        }
      }
    },
    prepend(...nodes) {
      const flat = nodes.flat().filter(Boolean);
      for (const n of flat) n.parentElement = el;
      el.children.unshift(...flat);
    },
    insertBefore(node, before) {
      if (!node) return;
      node.parentElement = el;
      const idx = before ? el.children.indexOf(before) : -1;
      if (idx >= 0) el.children.splice(idx, 0, node);
      else el.children.push(node);
    },
    before(node) {
      if (!el.parentElement) return;
      el.parentElement.insertBefore(node, el);
    },
    replaceChildren(...nodes) {
      el.children = [];
      el.append(...nodes);
    },
    get childElementCount() { return el.children.length; },
    get firstElementChild() { return el.children[0] || null; },
    get lastElementChild() { return el.children.at(-1) || null; },
    get previousElementSibling() {
      if (!el.parentElement) return null;
      const idx = el.parentElement.children.indexOf(el);
      return idx > 0 ? el.parentElement.children[idx - 1] : null;
    },
    closest() { return null; },
    querySelector(sel) {
      const match = (node) => {
        if (sel === '#live') return node.id === 'live';
        if (sel === ':scope > .run-foot') return node.parentElement === el && node.classList.contains('run-foot');
        return false;
      };
      const queue = [...el.children];
      while (queue.length) {
        const cur = queue.shift();
        if (match(cur)) return cur;
        if (cur.children) queue.push(...cur.children);
      }
      return null;
    },
    scrollIntoView(opts) { el.scrolledIntoView = opts; },
  };
  for (const [k, v] of Object.entries(props)) {
    if (k.startsWith('on') && typeof v === 'function') {
      el[k] = v;
    } else if (!['class', 'dataset', 'text', 'hidden', 'title', 'id', 'open', 'disabled'].includes(k)) {
      el.attrs[k] = String(v);
    }
  }
  el.append(...children);
  return el;
}

function makeHarness(overrides = {}) {
  const els = new Map([
    ['#timeline', makeEl('div', { id: 'timeline' })],
    ['#tl-scroll', makeEl('div', { id: 'tl-scroll' })],
    ['#btn-jump', makeEl('button', { id: 'btn-jump', hidden: true })],
    ['#approval', makeEl('div', { id: 'approval' })],
  ]);
  const state = {
    threadId: 't1',
    detail: null,
    live: new Map(),
    pending: new Map(),
    expandedMsgs: new Set(),
    loadingOlder: null,
    optimistic: [],
    stick: true,
    ...overrides.state,
  };
  const calls = {
    api: [],
    toasts: [],
    sidebarSoon: 0,
  };
  const doc = {
    createDocumentFragment() {
      const f = makeEl('fragment');
      f.isFragment = true;
      return f;
    },
  };
  const view = createTimelineView({
    state,
    api: async (path, opts) => {
      calls.api.push({ path, opts });
      return overrides.api ? overrides.api(path, opts) : {};
    },
    attachmentBlobUrl: async (id) => `blob:${id}`,
    curThread: () => state.detail?.thread || null,
    threadById: () => null,
    latestRun: () => state.detail?.runs?.at(-1) || null,
    statusLabel: (st) => st,
    openThread: () => {},
    openModal: () => {},
    setRail: () => {},
    loadDetailSoon: () => {},
    refreshDiffSoon: () => {},
    renderSidebarSoon: () => { calls.sidebarSoon++; },
    loadOlder: async () => false,
    doc,
    ui: {
      $: (sel, root) => (root ? root.querySelector(sel) : els.get(sel) || null),
      $$: (sel, root) => {
        if (!root) return [];
        const out = [];
        const walk = (node) => {
          for (const c of node.children || []) {
            if (sel === '.run-group' && c.classList.contains('run-group')) out.push(c);
            if (sel === '.shell-live' && c.classList.contains('shell-live')) out.push(c);
            walk(c);
          }
        };
        walk(root);
        return out;
      },
      h: makeEl,
      iconEl: (name, cls = '') => makeEl('svg', { class: `ic ${cls}`, dataset: { icon: name } }),
      ibtn: (ic, label, onclick, cls = '') => makeEl('button', { class: `ibtn ${cls}`, title: label, onclick }),
      fmtDur: (ms) => `${ms}ms`,
      fmtBytes: (b) => `${b}B`,
      fmtNum: (n) => String(n),
      fmtTok: (n) => String(n),
      fmtUsd: (n) => `$${n}`,
      rafThrottle: (fn) => fn,
      clip: (s) => s,
      oneLine: (s) => s,
      pretty: (v) => JSON.stringify(v),
      isNarrow: () => false,
      compactPath: (p) => p,
      cleanTitle: (t) => t || '無題',
      resolveThreadId: (id) => id || '',
      pstr: (obj, ...keys) => keys.map((k) => obj?.[k]).find((v) => typeof v === 'string' && v) || '',
      textOf: (v) => (typeof v === 'string' ? v : ''),
      toast: (msg, kind) => calls.toasts.push({ msg, kind }),
      copyText: async () => true,
      isDesktop: () => false,
      ipc: () => {},
      provLabel: (p) => p || '',
      provDot: (p) => makeEl('span', { class: `pdot ${p || ''}` }),
      isBusy: (st) => st === 'running' || st === 'queued',
      md: (s) => s,
      mdEl: (s) => makeEl('div', { class: 'md', text: s }),
      fileEntries: () => [],
      changedFiles: () => [],
      patchLines: () => makeEl('div'),
      createFinishedHistory: ({ appendItem }) => (items, container) => {
        for (const it of items) appendItem(it, container);
      },
      createLiveTail: () => ({
        reasoningEl: () => makeEl('div', { class: 'live-r' }),
        assistantEl: () => makeEl('div', { class: 'live-a' }),
        workingEl: () => makeEl('div', { class: 'live-w' }),
        update: () => {},
      }),
    },
  });
  return { view, state, els, calls };
}

test('renderTimeline performs incremental append when a new finished run arrives', () => {
  const { view, state, els } = makeHarness({
    state: {
      detail: {
        thread: { id: 't1', status: 'completed', title: 'Thread 1' },
        runs: [{ id: 'r1', status: 'completed', provider: 'claude', model: 'sonnet', duration_ms: 100 }],
        items: [{ id: 'i1', run_id: 'r1', kind: 'user_message', created_at: '2026-01-01T00:00:00Z', payload: { text: 'hi' } }],
        has_more: false,
        total_items: 1,
        handoffs: [],
      },
    },
  });

  view.renderTimeline();
  const root = els.get('#timeline');
  const firstGroup = root.children.find((c) => c.classList.contains('run-group'));
  assert.ok(firstGroup);

  state.detail.runs.push({ id: 'r2', status: 'completed', provider: 'claude', model: 'sonnet', duration_ms: 50 });
  state.detail.items.push({ id: 'i2', run_id: 'r2', kind: 'assistant_message', created_at: '2026-01-01T00:00:01Z', payload: { text: 'hello' } });

  assert.equal(view.tryIncrementalTimeline(root, state.detail), true);
  assert.equal(root.children.find((c) => c.classList.contains('run-group')), firstGroup);
  assert.equal(root.children.filter((c) => c.classList.contains('run-group')).length, 2);
});

test('renderApprovals sends approval response and clears pending state', async () => {
  const { view, state, els, calls } = makeHarness({
    state: {
      detail: { thread: { id: 't1', status: 'running' }, runs: [], items: [], has_more: false, total_items: 0 },
      pending: new Map([['t1', [{ id: 'req1', kind: 'exec', title: 'Run test', payload: { command: 'cargo test' } }]]]),
    },
  });

  view.renderApprovals();
  const box = els.get('#approval');
  assert.equal(box.children.length, 1);
  const approveBtn = box.children[0].children[2].children[1];
  await approveBtn.onclick();

  assert.equal(calls.api.length, 1);
  assert.equal(calls.api[0].path, '/api/threads/t1/respond');
  assert.deepEqual(calls.api[0].opts.json, { request_id: 'req1', approved: true, payload: {} });
  assert.equal(state.pending.has('t1'), false);
  assert.equal(calls.sidebarSoon, 1);
});

test('renderApprovals removes a request when the server reports it is already gone', async () => {
  const gone = Object.assign(new Error('not found: pending request'), { status: 404 });
  const { view, state, els, calls } = makeHarness({
    state: {
      detail: { thread: { id: 't1', status: 'running' }, runs: [], items: [], has_more: false, total_items: 0 },
      pending: new Map([['t1', [{ id: 'stale', kind: 'exec', title: 'Old request', payload: {} }]]]),
    },
    api: async () => { throw gone; },
  });
  view.renderApprovals();
  await els.get('#approval').children[0].children[1].children[1].onclick();
  assert.equal(state.pending.has('t1'), false);
  assert.equal(els.get('#approval').children.length, 0);
  assert.equal(calls.sidebarSoon, 1);
});

test('renderTimeline preserves active .shell-live cards before #live on same-thread rerender', () => {
  const { view, state, els } = makeHarness({
    state: {
      detail: {
        thread: { id: 't1', status: 'running', title: 'Thread 1' },
        runs: [{ id: 'r1', status: 'running', provider: 'claude', model: 'sonnet', duration_ms: 0 }],
        items: [{ id: 'i1', run_id: 'r1', kind: 'user_message', created_at: '2026-01-01T00:00:00Z', payload: { text: 'hi' } }],
        has_more: false,
        total_items: 1,
        handoffs: [],
      },
    },
  });

  view.renderTimeline();
  const root = els.get('#timeline');
  const liveBefore = root.querySelector('#live');
  const shellCard = makeEl('div', { class: 'shell-live', dataset: { exec: 'ex-live' } });
  liveBefore.before(shellCard);

  state.detail.items.push({ id: 'i2', run_id: 'r1', kind: 'assistant_message', created_at: '2026-01-01T00:00:01Z', payload: { text: 'working' } });
  view.renderTimeline();

  const liveAfter = root.querySelector('#live');
  const shellIdx = root.children.indexOf(shellCard);
  const liveIdx = root.children.indexOf(liveAfter);
  assert.ok(shellIdx >= 0, 'shell-live card must remain mounted');
  assert.ok(shellIdx < liveIdx, 'shell-live card must appear before #live');
});
