import test from 'node:test';
import assert from 'node:assert/strict';
import {
  normalizeDetail,
  keepOlderPages,
  safeMdFilename,
  threadFromHash,
  boardFromLocation,
  clearBufferedDeltasForWsEvent,
  createEffects,
} from './effects.js';
import { createDeltaCoalescer } from './ui-guards.js';
import { createInitialState } from './store.js';

test('normalizeDetail validates payload shape, sorts items by ordinal, and normalizes counts', () => {
  assert.throws(() => normalizeDetail(null), /スレッド詳細の形式が不正です/);
  assert.throws(() => normalizeDetail({ items: 'bad' }), /スレッド詳細の形式が不正です/);

  const normalized = normalizeDetail({
    thread: { id: 't-1' },
    items: [{ id: 'b', ordinal: 2 }, { id: 'a', ordinal: 1 }],
    has_more: 1,
  });
  assert.deepEqual(normalized.items.map((x) => x.id), ['a', 'b']);
  assert.equal(normalized.has_more, true);
  assert.equal(normalized.total_items, 2);
  assert.deepEqual(normalized.attachments, []);
});

test('keepOlderPages preserves already loaded earlier items and attachments when windows overlap', () => {
  const prev = {
    thread: { id: 't-1' },
    items: [
      { id: 'i1', ordinal: 1 },
      { id: 'i2', ordinal: 2 },
      { id: 'i3', ordinal: 3 },
    ],
    has_more: false,
    attachments: [{ id: 'a1' }],
  };
  const fresh = {
    thread: { id: 't-1' },
    items: [
      { id: 'i3', ordinal: 3 },
      { id: 'i4', ordinal: 4 },
    ],
    has_more: true,
    attachments: [{ id: 'a1' }, { id: 'a2' }],
  };
  const merged = keepOlderPages(fresh, prev);
  assert.deepEqual(merged.items.map((x) => x.id), ['i1', 'i2', 'i3', 'i4']);
  assert.equal(merged.has_more, false);
  assert.deepEqual(merged.attachments.map((x) => x.id), ['a1', 'a2']);
});

test('safeMdFilename sanitizes unsafe characters and falls back to thread id prefix', () => {
  assert.equal(safeMdFilename('Fix: auth/token *bug*', '12345678-abcd'), 'Fix-authtoken-bug.md');
  assert.equal(safeMdFilename('   ///   ', '12345678-abcd'), 'thread-12345678.md');
});

test('threadFromHash and boardFromLocation parse SPA routes', () => {
  const uuid = '123e4567-e89b-12d3-a456-426614174000';
  assert.equal(threadFromHash(`#/t/${uuid}`), uuid);
  assert.equal(threadFromHash('#/board'), null);
  assert.equal(threadFromHash(''), null);

  assert.equal(boardFromLocation({ hash: '#/board', pathname: '/' }), true);
  assert.equal(boardFromLocation({ hash: '', pathname: '/board' }), true);
  assert.equal(boardFromLocation({ hash: `#/t/${uuid}`, pathname: '/' }), false);
});

test('clearBufferedDeltasForWsEvent isolates per-thread and per-channel deltas and clears non-active finished runs', () => {
  let scheduled = null;
  const live = new Map();
  const coalescer = createDeltaCoalescer(
    (cb) => { scheduled = cb; },
    (chunks) => {
      for (const c of chunks) {
        let entry = live.get(c.threadId);
        if (!entry) { entry = { assistant: '', reasoning: '' }; live.set(c.threadId, entry); }
        const key = c.channel === 'reasoning' ? 'reasoning' : 'assistant';
        entry[key] += c.text;
      }
    },
  );

  // run_started on t-other must not wipe t-active deltas
  coalescer.push({ threadId: 't-active', channel: 'assistant', text: 'hello' });
  coalescer.push({ threadId: 't-other', channel: 'assistant', text: 'stale' });
  clearBufferedDeltasForWsEvent(coalescer, { type: 'run_started', thread_id: 't-other' });
  scheduled();
  assert.deepEqual(live.get('t-active'), { assistant: 'hello', reasoning: '' });
  assert.equal(live.has('t-other'), false);

  // turn_item_added clears only matching (thread, channel)
  coalescer.push({ threadId: 't-active', channel: 'assistant', text: ' world' });
  coalescer.push({ threadId: 't-other', channel: 'assistant', text: 'drop-me' });
  coalescer.push({ threadId: 't-other', channel: 'reasoning', text: 'keep-reasoning' });
  clearBufferedDeltasForWsEvent(coalescer, { type: 'turn_item_added', thread_id: 't-other', item: { kind: 'assistant_message' } });
  scheduled();
  assert.deepEqual(live.get('t-active'), { assistant: 'hello world', reasoning: '' });
  assert.deepEqual(live.get('t-other'), { assistant: '', reasoning: 'keep-reasoning' });

  // Terminal run_status_changed on a non-active thread clears its buffered deltas so S.live is not resurrected
  live.delete('t-other');
  coalescer.push({ threadId: 't-other', channel: 'assistant', text: 'zombie' });
  coalescer.push({ threadId: 't-active', channel: 'assistant', text: '!' });
  clearBufferedDeltasForWsEvent(coalescer, { type: 'run_status_changed', thread_id: 't-other', status: 'completed' });
  scheduled();
  assert.equal(live.has('t-other'), false);
  assert.equal(live.get('t-active').assistant, 'hello world!');
});

function makeDomNode(tag = 'div', props = {}, ...children) {
  const listeners = new Map();
  const el = {
    nodeType: 1,
    tagName: tag.toUpperCase(),
    id: props.id || '',
    className: props.class || '',
    textContent: props.text || '',
    value: props.value || '',
    hidden: !!props.hidden,
    disabled: !!props.disabled,
    dataset: { ...(props.dataset || {}) },
    attrs: {},
    style: { setProperty() {} },
    children: [],
    isConnected: true,
    classList: {
      set: new Set((props.class || '').split(/\s+/).filter(Boolean)),
      add(...cs) { cs.forEach((c) => this.set.add(c)); el.className = [...this.set].join(' '); },
      remove(...cs) { cs.forEach((c) => this.set.delete(c)); el.className = [...this.set].join(' '); },
      toggle(c, on) { if (on) this.set.add(c); else this.set.delete(c); el.className = [...this.set].join(' '); },
      contains(c) { return this.set.has(c); },
    },
    setAttribute(k, v) { this.attrs[k] = String(v); },
    getAttribute(k) { return this.attrs[k] ?? null; },
    addEventListener(ev, fn) {
      if (!listeners.has(ev)) listeners.set(ev, []);
      listeners.get(ev).push(fn);
    },
    dispatch(ev, obj = {}) {
      return Promise.all((listeners.get(ev) || []).map((fn) => fn(obj)));
    },
    append(...nodes) {
      for (const n of nodes.flat()) {
        if (n == null || n === false) continue;
        const child = typeof n === 'string' ? { nodeType: 3, textContent: n } : n;
        child.parentElement = this;
        this.children.push(child);
      }
    },
    replaceChildren(...nodes) { this.children = []; this.append(...nodes); },
    querySelector(sel) {
      const q = [...this.children];
      while (q.length) {
        const cur = q.shift();
        if (sel === 'button' && cur.tagName === 'BUTTON') return cur;
        if (sel.startsWith('.') && cur.classList?.contains(sel.slice(1))) return cur;
        if (cur.children) q.push(...cur.children);
      }
      return null;
    },
    querySelectorAll() { return []; },
    contains() { return false; },
    focus() {},
    showModal() { this.open = true; },
    close() { this.open = false; this.onclose?.(); },
    remove() { this.isConnected = false; },
  };
  for (const [k, v] of Object.entries(props)) {
    if (k.startsWith('on') && typeof v === 'function') el[k] = v;
  }
  el.append(...children);
  return el;
}

function withEffectsHarness(fetchImpl, fn) {
  const prevDoc = globalThis.document;
  const prevWin = globalThis.window;
  const prevFetch = globalThis.fetch;
  const prevSetInterval = globalThis.setInterval;
  const prevMatchMedia = globalThis.matchMedia;
  const prevLocalStorage = globalThis.localStorage;
  const prevCustomElements = globalThis.customElements;
  const prevHTMLElement = globalThis.HTMLElement;
  const modals = [];
  const bodyEl = makeDomNode('body');
  const toastsEl = makeDomNode('div', { id: 'toasts' });
  const baseEls = new Map([
    ['#app', makeDomNode('div', { id: 'app' })],
    ['#scrim', makeDomNode('div', { id: 'scrim', hidden: true })],
    ['#sidebar', makeDomNode('aside', { id: 'sidebar' })],
    ['#toasts', toastsEl],
    ['#main', makeDomNode('main', { id: 'main' })],
    ['#prompt', makeDomNode('textarea', { id: 'prompt' })],
    ['#composer', makeDomNode('form', { id: 'composer' })],
    ['#btn-send', makeDomNode('button', { id: 'btn-send' })],
    ['#btn-stop', makeDomNode('button', { id: 'btn-stop' })],
    ['#btn-perm', makeDomNode('button', { id: 'btn-perm' })],
    ['#btn-plan-chip', makeDomNode('button', { id: 'btn-plan-chip' })],
    ['#btn-model', makeDomNode('button', { id: 'btn-model' })],
    ['#att-chips', makeDomNode('div', { id: 'att-chips' })],
    ['#swarm-hint', makeDomNode('div', { id: 'swarm-hint' })],
    ['#cmd-palette', makeDomNode('div', { id: 'cmd-palette' })],
    ['#project-groups', makeDomNode('div', { id: 'project-groups' })],
    ['#shelf', makeDomNode('div', { id: 'shelf' })],
    ['#shelf-count', makeDomNode('span', { id: 'shelf-count' })],
    ['#shelf-list', makeDomNode('div', { id: 'shelf-list' })],
    ['#crumb', makeDomNode('div', { id: 'crumb' })],
    ['#h-actions', makeDomNode('div', { id: 'h-actions' })],
    ['#hero-h1', makeDomNode('h1', { id: 'hero-h1' })],
    ['#hero-sub', makeDomNode('p', { id: 'hero-sub' })],
    ['#hero-picks', makeDomNode('div', { id: 'hero-picks' })],
    ['#limit-alert', makeDomNode('div', { id: 'limit-alert' })],
    ['#stat-pill', makeDomNode('div', { id: 'stat-pill' })],
    ['#usage-pill', makeDomNode('small', { id: 'usage-pill' })],
    ['#btn-usage', makeDomNode('button', { id: 'btn-usage' })],
  ]);
  const origAppend = bodyEl.append.bind(bodyEl);
  bodyEl.append = (...nodes) => {
    for (const n of nodes.flat()) if (n?.tagName === 'DIALOG') modals.push(n);
    origAppend(...nodes);
  };
  globalThis.document = {
    body: bodyEl,
    activeElement: null,
    createElement: (tag) => makeDomNode(tag),
    createElementNS: (_ns, tag) => makeDomNode(tag),
    createTextNode: (text) => ({ nodeType: 3, textContent: text }),
    querySelector: (s) => baseEls.get(s) || null,
    querySelectorAll: () => [],
    addEventListener() {},
  };
  globalThis.window = {
    innerHeight: 900,
    innerWidth: 1200,
    location: { origin: 'http://localhost', hash: '', pathname: '/', search: '' },
    history: { replaceState() {}, pushState() {} },
    addEventListener() {},
  };
  globalThis.localStorage = { getItem: () => null, setItem() {} };
  globalThis.matchMedia = () => ({ matches: false, addEventListener() {} });
  globalThis.setInterval = () => 0;
  globalThis.customElements = { get: () => ({}), define() {} };
  globalThis.HTMLElement = class {};
  globalThis.fetch = fetchImpl;

  const state = createInitialState({});
  const store = { getState: () => state, dispatch: () => {} };
  const fx = createEffects({ store });
  return Promise.resolve().then(() => fn({ fx, modals, state })).finally(() => {
    globalThis.document = prevDoc;
    globalThis.window = prevWin;
    globalThis.fetch = prevFetch;
    globalThis.setInterval = prevSetInterval;
    globalThis.matchMedia = prevMatchMedia;
    globalThis.localStorage = prevLocalStorage;
    globalThis.customElements = prevCustomElements;
    globalThis.HTMLElement = prevHTMLElement;
  });
}

test('searchDialog ignores stale search error after newer query succeeds', async () => {
  let rejectFirst;
  let callCount = 0;
  await withEffectsHarness(
    (url) => {
      callCount++;
      if (url.includes('q=first')) {
        return new Promise((_res, rej) => { rejectFirst = rej; });
      }
      return Promise.resolve({
        ok: true,
        status: 200,
        headers: new Map([['content-type', 'application/json']]),
        json: async () => [{ thread_id: 't1', thread_title: 'Second', item_id: 'i1', snippet: 'second hit' }],
        text: async () => JSON.stringify([{ thread_id: 't1', thread_title: 'Second', item_id: 'i1', snippet: 'second hit' }]),
      });
    },
    async ({ fx, modals }) => {
      fx.searchDialog();
      const dlg = modals.at(-1);
      const body = dlg.children[1];
      const inp = body.children[0].children[1];
      const note = body.children[1];

      inp.value = 'first';
      inp.dispatch('input');
      await new Promise((r) => setTimeout(r, 150));

      inp.value = 'second';
      inp.dispatch('input');
      await new Promise((r) => setTimeout(r, 150));
      assert.equal(note.textContent, '1スレッド');

      rejectFirst(new Error('stale network failure'));
      await new Promise((r) => setImmediate(r));
      assert.equal(callCount, 2);
      assert.equal(note.textContent, '1スレッド');
    },
  );
});

test('projectDialog prevents duplicate POST while submission is in flight and re-enables on error', async () => {
  let rejectPost;
  let postCalls = 0;
  await withEffectsHarness(
    (url, opts) => {
      if (url === '/api/projects' && opts?.method === 'POST') {
        postCalls++;
        return new Promise((_res, rej) => { rejectPost = rej; });
      }
      return Promise.resolve({ ok: true, status: 200, headers: new Map(), text: async () => '[]' });
    },
    async ({ fx, modals }) => {
      fx.projectDialog();
      const dlg = modals.at(-1);
      const body = dlg.children[1];
      const form = body.children[0];
      const submitBtn = form.querySelector('button');

      const p1 = form.dispatch('submit', { preventDefault() {} });
      assert.equal(submitBtn.disabled, true);
      const p2 = form.dispatch('submit', { preventDefault() {} });
      assert.equal(postCalls, 1);

      rejectPost(new Error('boom'));
      await Promise.all([p1, p2]);
      assert.equal(submitBtn.disabled, false);
    },
  );
});
