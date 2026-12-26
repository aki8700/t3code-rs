import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { setImmediate } from 'node:timers/promises';
import { createEffects } from './effects.js';
import { reduce } from './reducer.js';
import { createInitialState, createStore } from './store.js';

const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
const thread1Id = '123e4567-e89b-12d3-a456-426614174010';
const thread2Id = '123e4567-e89b-12d3-a456-426614174011';
const model = { provider: 'claude', model: 'claude-sonnet' };
const thread1 = {
  id: thread1Id, project_id: 'p1', title: 'Giant thread', status: 'idle',
  model_selection: model, updated_at: '2026-01-01T00:00:00Z',
};
const thread2 = {
  id: thread2Id, project_id: 'p1', title: 'Other thread', status: 'idle',
  model_selection: model, updated_at: '2026-01-01T00:01:00Z',
};

function makeDocument() {
  let doc;
  class Element extends EventTarget {
    nodeType = 1;
    children = [];
    className = '';
    dataset = {};
    style = { setProperty() {} };
    value = '';
    id = '';
    disabled = false;
    hidden = false;
    open = false;
    attrs = new Map();
    scrollHeight = 400;
    scrollTop = 0;
    clientHeight = 400;
    offsetTop = 0;
    scrollIntoViewCalls = [];
    #text = '';

    classList = {
      contains: (name) => this.className.split(/\s+/).includes(name),
      toggle: (name, on = !this.classList.contains(name)) => {
        const names = new Set(this.className.split(/\s+/).filter(Boolean));
        if (on) names.add(name);
        else names.delete(name);
        this.className = [...names].join(' ');
      },
      add: (name) => this.classList.toggle(name, true),
      remove: (name) => this.classList.toggle(name, false),
    };

    constructor(tag) { super(); this.tagName = tag.toUpperCase(); }
    get ownerDocument() { return doc; }
    get textContent() { return this.#text + this.children.map((child) => child.textContent).join(''); }
    set textContent(value) {
      if (doc.activeElement !== this && this.contains(doc.activeElement)) doc.activeElement = doc.body;
      this.#text = String(value);
      this.children.length = 0;
    }
    get childElementCount() { return this.children.length; }
    get firstChild() { return this.children[0] ?? null; }
    get firstElementChild() { return this.children[0] ?? null; }
    get lastElementChild() { return this.children.at(-1) ?? null; }
    get previousElementSibling() {
      const siblings = this.parentNode?.children;
      if (!siblings) return null;
      const idx = siblings.indexOf(this);
      return idx > 0 ? siblings[idx - 1] : null;
    }
    get nextElementSibling() {
      const siblings = this.parentNode?.children;
      if (!siblings) return null;
      const idx = siblings.indexOf(this);
      return idx >= 0 && idx < siblings.length - 1 ? siblings[idx + 1] : null;
    }
    get isConnected() { return doc.body.contains(this); }
    setAttribute(name, value) { this.attrs.set(name, String(value)); }
    getAttribute(name) { return this.attrs.get(name) ?? null; }
    removeAttribute(name) { this.attrs.delete(name); }
    append(...nodes) {
      for (const node of nodes.flat()) {
        if (!node) continue;
        if (node.tagName === 'FRAGMENT') {
          this.append(...node.children);
          node.children.length = 0;
        } else {
          this.children.push(node);
          node.parentNode = this;
        }
      }
    }
    insertBefore(node, anchor) {
      if (!node) return;
      if (!anchor) { this.append(node); return; }
      node.parentNode = this;
      const idx = this.children.indexOf(anchor);
      if (idx >= 0) this.children.splice(idx, 0, node);
      else this.children.push(node);
    }
    prepend(node) { node.parentNode = this; this.children.unshift(node); }
    replaceChildren(...nodes) { this.textContent = ''; this.append(...nodes); }
    after(node) {
      const siblings = this.parentNode?.children;
      if (!siblings) return;
      node.parentNode = this.parentNode;
      siblings.splice(siblings.indexOf(this) + 1, 0, node);
    }
    before(node) {
      const siblings = this.parentNode?.children;
      if (!siblings) return;
      node.parentNode = this.parentNode;
      siblings.splice(siblings.indexOf(this), 0, node);
    }
    remove() {
      const siblings = this.parentNode?.children;
      if (siblings?.includes(this)) siblings.splice(siblings.indexOf(this), 1);
    }
    contains(node) { return this === node || this.children.some((child) => child.contains(node)); }
    focus() { doc.activeElement = this; }
    showModal() { this.open = true; this.setAttribute('open', ''); }
    close() { this.open = false; this.removeAttribute('open'); this.dispatchEvent(new Event('close')); }
    getBoundingClientRect() { return { top: 100, bottom: 130, left: 0, right: 150, width: 150, height: 30 }; }
    scrollIntoView(opts) { this.scrollIntoViewCalls.push(opts); }
    scrollTo() {}
    matches(selector) {
      return selector.split(',').some((part) => matchSimple(this, part.trim()));
    }
    closest(selector) { return this.matches(selector) ? this : this.parentNode?.closest(selector) ?? null; }
    querySelectorAll(selector) {
      return selector.split(',').flatMap((part) => queryOne(this, part.trim()));
    }
    querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
  }

  function matchSimple(el, sel) {
    if (!sel) return false;
    let rest = sel;
    const tagMatch = /^([a-zA-Z][\w-]*)/.exec(rest);
    if (tagMatch) {
      if (el.tagName !== tagMatch[1].toUpperCase()) return false;
      rest = rest.slice(tagMatch[0].length);
    }
    while (rest) {
      let m;
      if ((m = /^#([\w-]+)/.exec(rest))) {
        if (el.id !== m[1]) return false;
      } else if ((m = /^\.([\w-]+)/.exec(rest))) {
        if (!el.classList.contains(m[1])) return false;
      } else if ((m = /^\[open\]/.exec(rest))) {
        if (!el.open && !el.attrs.has('open')) return false;
      } else if ((m = /^\[data-([\w-]+)="([^"]*)"\]/.exec(rest))) {
        const camel = m[1].replace(/-([a-z])/g, (_, c) => c.toUpperCase());
        if (el.dataset[camel] !== m[2]) return false;
      } else if ((m = /^\[data-([\w-]+)\]/.exec(rest))) {
        const camel = m[1].replace(/-([a-z])/g, (_, c) => c.toUpperCase());
        if (!(camel in el.dataset)) return false;
      } else {
        return false;
      }
      rest = rest.slice(m[0].length);
    }
    return true;
  }

  function queryOne(root, sel) {
    if (sel.startsWith(':scope > ')) {
      const sub = sel.slice(':scope > '.length);
      return root.children.filter((c) => matchSimple(c, sub));
    }
    const parts = sel.split(/\s+/).filter(Boolean);
    if (parts.length > 1) {
      let current = [root];
      for (const p of parts) {
        current = current.flatMap((node) => queryOne(node, p));
      }
      return current;
    }
    const out = [];
    const walk = (node) => {
      for (const child of node.children) {
        if (matchSimple(child, sel)) out.push(child);
        walk(child);
      }
    };
    walk(root);
    return out;
  }

  const body = new Element('body');
  for (const [, tag, id] of html.matchAll(/<(\w+) [^<>]*?\bid="([^"]+)"/g)) {
    const node = new Element(tag);
    node.id = id;
    body.append(node);
  }
  const theme = new Element('meta');
  doc = Object.assign(new EventTarget(), {
    body,
    activeElement: body,
    hidden: false,
    hasFocus: () => true,
    documentElement: new Element('html'),
    createElement: (tag) => new Element(tag),
    createDocumentFragment: () => new Element('fragment'),
    createElementNS: (_ns, tag) => new Element(tag),
    createTextNode: (text) => Object.assign(new Element('text'), { textContent: text }),
    querySelector: (selector) => selector === 'meta[name="theme-color"]' ? theme : body.querySelector(selector),
    querySelectorAll: (selector) => body.querySelectorAll(selector),
  });
  doc.querySelector('#header-more').append(new Element('summary'));
  doc.querySelector('#btn-children').append(Object.assign(new Element('span'), { className: 'n' }));
  return doc;
}

function makeMsgItem(ord, runId, text = `msg ${ord}`) {
  return {
    id: `item-${ord}`,
    ordinal: ord,
    run_id: runId,
    kind: ord % 2 === 1 ? 'user_message' : 'assistant_message',
    created_at: '2026-01-01T00:00:00Z',
    payload: { text },
  };
}

function makeRun(id, ordinal) {
  return { id, ordinal, status: 'completed', provider: 'claude', model: 'claude-sonnet', duration_ms: 100 };
}

function harness(t, { fetchHandler, rafManual = false } = {}) {
  const doc = makeDocument();
  const win = Object.assign(new EventTarget(), {
    innerWidth: 1100,
    innerHeight: 900,
    matchMedia: () => ({ matches: false, addEventListener() {} }),
  });
  const loc = { hash: `#/t/${thread1Id}`, host: 'example.test', pathname: '/', protocol: 'http:' };
  const sockets = [];
  const rafQueue = [];
  // Settles in microtasks, so one setImmediate() drains every request that is still loading.
  const json = (data, status = 200) => {
    const text = JSON.stringify(data);
    return {
      ok: status < 400, status, headers: new Headers({ 'content-type': 'application/json' }),
      json: async () => JSON.parse(text), text: async () => text,
    };
  };
  t.after(() => setImmediate()); // Runs before the globals below are restored.

  const mocks = {
    document: doc,
    window: win,
    location: loc,
    matchMedia: win.matchMedia,
    customElements: { define() {} },
    HTMLElement: class {},
    localStorage: { getItem: () => null, setItem() {} },
    addEventListener: win.addEventListener.bind(win),
    getComputedStyle: () => ({ getPropertyValue: () => '' }),
    CSS: { escape: (s) => String(s) },
    WebSocket: class {
      readyState = 0;
      constructor() { sockets.push(this); }
      open() { this.readyState = 1; this.onopen?.(); }
      close() { this.readyState = 3; this.onclose?.(); }
      send() {}
      emit(msg) { this.onmessage?.({ data: JSON.stringify(msg) }); }
    },
    requestAnimationFrame: (fn) => {
      if (rafManual) rafQueue.push(fn);
      else queueMicrotask(fn);
    },
    setInterval: () => {},
    setTimeout: (fn, ms) => {
      if (ms === 0) queueMicrotask(fn);
      return 1;
    },
    clearTimeout: () => {},
    fetch: async (path, options) => {
      const custom = await fetchHandler?.(path, options, json);
      if (custom) return custom;
      if (path === '/api/providers') return json([]);
      if (path === '/api/meta') return json({ version: 'test' });
      if (path === '/api/pause-all') return json({ paused: false });
      if (path === '/api/projects') return json([{ id: 'p1', title: 'P1', workspace_root: '/tmp/p1' }]);
      if (path.startsWith('/api/threads?')) return json([thread1, thread2]);
      if (path.startsWith(`/api/threads/${thread2Id}?`)) {
        return json({
          thread: thread2,
          items: [makeMsgItem(1, 'r-other', 'Other thread message')],
          runs: [makeRun('r-other', 1)],
          children: [],
          attachments: [],
          has_more: false,
          total_items: 1,
        });
      }
      return json({});
    },
  };
  for (const [key, value] of Object.entries(mocks)) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
    t.after(() => (previous ? Object.defineProperty(globalThis, key, previous) : delete globalThis[key]));
  }
  const store = createStore(reduce, createInitialState({ viewportWidth: win.innerWidth }));
  const effects = createEffects({ store });
  return { doc, effects, store, sockets, rafQueue, json };
}

async function openSearchAndClick(doc, query, hitIndex = 0) {
  doc.querySelector('#btn-sb-search').onclick();
  const inp = doc.querySelector('.srch-input');
  inp.value = query;
  inp.dispatchEvent(new Event('input'));
  // wait for debounce (setTimeout mocked to microtask for 0ms, wait: search debounce is 120ms)
  await setImmediate();
  const hits = doc.querySelectorAll('.hit');
  assert.ok(hits[hitIndex], `expected search hit at index ${hitIndex}`);
  hits[hitIndex].dispatchEvent(new Event('click'));
}

test('1. multi-page search jump rebuilds timeline once and matches page-by-page state', async (t) => {
  // 5 pages: page 0 (ordinals 41..50), page 1 (31..40), page 2 (21..30), page 3 (11..20), page 4 (1..10)
  const makePage = (start, end, hasMore) => ({
    thread: thread1,
    items: Array.from({ length: end - start + 1 }, (_, i) => makeMsgItem(start + i, `r-${Math.ceil((start + i) / 10)}`)),
    runs: [makeRun(`r-${Math.ceil(start / 10)}`, Math.ceil(start / 10))],
    attachments: [{ id: `att-${start}`, filename: `f-${start}.txt`, mime_type: 'text/plain', size_bytes: 10 }],
    context: { run_costs: { [`r-${Math.ceil(start / 10)}`]: start / 100 } },
    run_costs: { [`r-${Math.ceil(start / 10)}`]: start / 100 },
    handoffs: [{ id: 'ho-1', target_thread_id: thread1Id, source_thread_id: thread2Id, from_model: model, to_model: model, summary: 'handoff' }],
    children: [],
    has_more: hasMore,
    total_items: 50,
  });

  const pages = new Map([
    [null, makePage(41, 50, true)],
    [41, makePage(31, 40, true)],
    [31, makePage(21, 30, true)],
    [21, makePage(11, 20, true)],
    [11, makePage(1, 10, false)],
  ]);

  let olderFetches = 0;
  const fetchHandler = async (path, _opts, json) => {
    if (path.startsWith('/api/search?')) {
      return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'item-2', snippet: 'msg 2' }]);
    }
    if (path.startsWith(`/api/threads/${thread1Id}?`)) {
      const m = /before_ordinal=(\d+)/.exec(path);
      if (m) olderFetches += 1;
      const key = m ? Number(m[1]) : null;
      return json(pages.get(key));
    }
    return null;
  };

  // Patch setTimeout so 120ms search debounce fires immediately in test
  const { doc, effects, store } = harness(t, { fetchHandler });
  const origSetTimeout = globalThis.setTimeout;
  globalThis.setTimeout = (fn, ms) => { if (ms <= 200) queueMicrotask(fn); return 1; };
  t.after(() => { globalThis.setTimeout = origSetTimeout; });

  await effects.boot();
  await setImmediate();

  const tl = doc.querySelector('#timeline');
  let rebuilds = 0;
  const origReplace = tl.replaceChildren.bind(tl);
  tl.replaceChildren = (...args) => { rebuilds += 1; return origReplace(...args); };

  await openSearchAndClick(doc, 'msg 2', 0);
  await setImmediate();
  await setImmediate();

  assert.equal(olderFetches, 4, 'should fetch all 4 older pages');
  assert.equal(rebuilds, 1, 'should rebuild #timeline only once across 4 older pages');
  const d = store.getState().detail;
  assert.equal(d.items.length, 50);
  assert.deepEqual(d.items.map((x) => x.ordinal), Array.from({ length: 50 }, (_, i) => i + 1));
  assert.equal(d.has_more, false);
  assert.equal(d.runs.length, 5);
  assert.equal(d.attachments.length, 5);
  assert.equal(Object.keys(d.context.run_costs).length, 5);
  const target = doc.querySelector('[data-item="item-2"]');
  assert.ok(target, 'target item should be in DOM');
  assert.ok(target.classList.contains('flash'), 'target item should be highlighted');
  assert.ok(target.closest('.run-group').classList.contains('jump-target'), 'target run-group should be marked jump-target');
  assert.ok(target.scrollIntoViewCalls.length >= 1, 'target should be scrolled into view');
});

test('2. mid-jump page failure renders loaded pages, restores #load-older button, and toasts error', async (t) => {
  // Case 2a: first older page returns 503
  {
    const fetchHandler = async (path, _opts, json) => {
      if (path.startsWith('/api/search?')) {
        return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'item-1', snippet: 'msg 1' }]);
      }
      if (path.startsWith(`/api/threads/${thread1Id}?`)) {
        if (path.includes('before_ordinal=')) return json({ error: { message: 'service unavailable' } }, 503);
        return json({
          thread: thread1,
          items: Array.from({ length: 10 }, (_, i) => makeMsgItem(41 + i, 'r-5')),
          runs: [makeRun('r-5', 5)],
          attachments: [],
          children: [],
          has_more: true,
          total_items: 50,
        });
      }
      return null;
    };
    const { doc, effects, store } = harness(t, { fetchHandler });
    globalThis.setTimeout = (fn, ms) => { if (ms <= 200) queueMicrotask(fn); return 1; };
    await effects.boot();
    await setImmediate();

    await openSearchAndClick(doc, 'msg 1', 0);
    await setImmediate();
    await setImmediate();

    assert.equal(store.getState().loadingOlder, null, 'loadingOlder flag must be cleared on 503');
    const btn = doc.querySelector('#load-older');
    assert.ok(btn, '#load-older button must still exist');
    assert.equal(btn.disabled, false, '#load-older button must be re-enabled after 503');
    assert.match(btn.textContent, /以前の履歴を読み込む/, '#load-older text must be restored');
    assert.match(doc.querySelector('#toasts').textContent, /以前の履歴を読み込めません/);
  }

  // Case 2b: page 1 succeeds, page 2 fails with 503 -> page 1 is rendered, button restored
  {
    const fetchHandler = async (path, _opts, json) => {
      if (path.startsWith('/api/search?')) {
        return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'item-1', snippet: 'msg 1' }]);
      }
      if (path.startsWith(`/api/threads/${thread1Id}?`)) {
        if (path.includes('before_ordinal=41')) {
          return json({
            thread: thread1,
            items: Array.from({ length: 10 }, (_, i) => makeMsgItem(31 + i, 'r-4')),
            runs: [makeRun('r-4', 4)],
            attachments: [],
            children: [],
            has_more: true,
            total_items: 50,
          });
        }
        if (path.includes('before_ordinal=31')) return json({ error: { message: 'boom' } }, 503);
        return json({
          thread: thread1,
          items: Array.from({ length: 10 }, (_, i) => makeMsgItem(41 + i, 'r-5')),
          runs: [makeRun('r-5', 5)],
          attachments: [],
          children: [],
          has_more: true,
          total_items: 50,
        });
      }
      return null;
    };
    const { doc, effects, store } = harness(t, { fetchHandler });
    globalThis.setTimeout = (fn, ms) => { if (ms <= 200) queueMicrotask(fn); return 1; };
    await effects.boot();
    await setImmediate();

    await openSearchAndClick(doc, 'msg 1', 0);
    await setImmediate();
    await setImmediate();

    assert.equal(store.getState().loadingOlder, null);
    assert.ok(doc.querySelector('[data-item="item-35"]'), 'items from page 1 must be rendered');
    const btn = doc.querySelector('#load-older');
    assert.equal(btn.disabled, false);
    assert.match(btn.textContent, /残り 30 件/);
    assert.match(doc.querySelector('#toasts').textContent, /以前の履歴を読み込めません/);
  }
});

test('3. switching thread or clicking a second search result cancels the older jump', async (t) => {
  // Case 3a: switch to thread2 while jump in thread1 is in-flight
  {
    const gate = Promise.withResolvers();
    const fetchHandler = async (path, _opts, json) => {
      if (path.startsWith('/api/search?')) {
        return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'item-5', snippet: 'msg 5' }]);
      }
      if (path.startsWith(`/api/threads/${thread1Id}?`)) {
        if (path.includes('before_ordinal=')) return gate.promise;
        return json({
          thread: thread1,
          items: Array.from({ length: 10 }, (_, i) => makeMsgItem(21 + i, 'r-3')),
          runs: [makeRun('r-3', 3)],
          attachments: [],
          children: [],
          has_more: true,
          total_items: 30,
        });
      }
      return null;
    };
    const { doc, effects, store, json } = harness(t, { fetchHandler });
    globalThis.setTimeout = (fn, ms) => { if (ms <= 200) queueMicrotask(fn); return 1; };
    await effects.boot();
    await setImmediate();

    await openSearchAndClick(doc, 'msg 5', 0);
    await setImmediate();

    // Navigate away to thread2 while older page is still pending
    await effects.openThread(thread2Id);
    gate.resolve(json({
      thread: thread1,
      items: Array.from({ length: 10 }, (_, i) => makeMsgItem(1 + i, 'r-1')),
      runs: [makeRun('r-1', 1)],
      attachments: [],
      has_more: false,
      total_items: 30,
    }));
    await setImmediate();
    await setImmediate();

    assert.equal(store.getState().threadId, thread2Id);
    assert.equal(doc.querySelector('[data-item="item-5"]'), null, 'stale jump must not render thread1 items');
    assert.match(doc.querySelector('#timeline').textContent, /Other thread message/);
    assert.equal(store.getState().loadingOlder, null, 'loadingOlder must be cleared when cancelled');
  }

  // Case 3b: click second search result in same thread while first jump is in-flight
  {
    const firstGate = Promise.withResolvers();
    let olderCalls = 0;
    const fetchHandler = async (path, _opts, json) => {
      if (path.startsWith('/api/search?q=first')) {
        return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'item-5', snippet: 'first' }]);
      }
      if (path.startsWith('/api/search?q=second')) {
        return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'item-15', snippet: 'second' }]);
      }
      if (path.startsWith(`/api/threads/${thread1Id}?`)) {
        if (path.includes('before_ordinal=21')) {
          olderCalls += 1;
          if (olderCalls === 1) return firstGate.promise;
          return json({
            thread: thread1,
            items: Array.from({ length: 10 }, (_, i) => makeMsgItem(11 + i, 'r-2')),
            runs: [makeRun('r-2', 2)],
            attachments: [],
            has_more: true,
            total_items: 30,
          });
        }
        return json({
          thread: thread1,
          items: Array.from({ length: 10 }, (_, i) => makeMsgItem(21 + i, 'r-3')),
          runs: [makeRun('r-3', 3)],
          attachments: [],
          children: [],
          has_more: true,
          total_items: 30,
        });
      }
      return null;
    };
    const { doc, effects, json } = harness(t, { fetchHandler });
    globalThis.setTimeout = (fn, ms) => { if (ms <= 200) queueMicrotask(fn); return 1; };
    await effects.boot();
    await setImmediate();

    await openSearchAndClick(doc, 'first', 0);
    await setImmediate();

    // Now click a second search result for the same thread while first is still pending
    await openSearchAndClick(doc, 'second', 0);
    await setImmediate();
    await setImmediate();

    const item15 = doc.querySelector('[data-item="item-15"]');
    assert.ok(item15, 'second jump target must be rendered');
    assert.ok(item15.classList.contains('flash'), 'second jump target must be highlighted');
    assert.ok(item15.scrollIntoViewCalls.length >= 1, 'second jump target must be scrolled');

    // Now resolve the stale first jump's page
    firstGate.resolve(json({
      thread: thread1,
      items: Array.from({ length: 10 }, (_, i) => makeMsgItem(1 + i, 'r-1')),
      runs: [makeRun('r-1', 1)],
      attachments: [],
      has_more: false,
      total_items: 30,
    }));
    await setImmediate();
    await setImmediate();

    assert.equal(doc.querySelector('[data-item="item-5"]'), null, 'stale first jump must not render');
  }
});

test('4. WebSocket updates during jump do not lose or duplicate items', async (t) => {
  const gate = Promise.withResolvers();
  let detailCalls = 0;
  const fetchHandler = async (path, _opts, json) => {
    if (path.startsWith('/api/search?')) {
      return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'item-5', snippet: 'msg 5' }]);
    }
    if (path.startsWith(`/api/threads/${thread1Id}?`)) {
      if (path.includes('before_ordinal=11')) return gate.promise;
      detailCalls += 1;
      const items = Array.from({ length: 10 }, (_, i) => makeMsgItem(11 + i, 'r-2'));
      if (detailCalls >= 2) items.push(makeMsgItem(21, 'r-3', 'live ws message'));
      return json({
        thread: thread1,
        items,
        runs: detailCalls >= 2 ? [makeRun('r-2', 2), makeRun('r-3', 3)] : [makeRun('r-2', 2)],
        attachments: [],
        children: [],
        has_more: true,
        total_items: detailCalls >= 2 ? 21 : 20,
      });
    }
    return null;
  };
  const { doc, effects, store, sockets, json } = harness(t, { fetchHandler });
  globalThis.setTimeout = (fn, ms) => { if (ms <= 200) queueMicrotask(fn); return 1; };
  await effects.boot();
  sockets[0].open();
  await setImmediate();

  await openSearchAndClick(doc, 'msg 5', 0);
  await setImmediate();

  // While older page is in-flight, WS delivers a new item and run completion (triggering loadDetail)
  sockets[0].emit({ type: 'turn_item_added', thread_id: thread1Id, item: makeMsgItem(21, 'r-3', 'live ws message') });
  sockets[0].emit({ type: 'run_status_changed', thread_id: thread1Id, run_id: 'r-3', status: 'completed' });
  await setImmediate();

  gate.resolve(json({
    thread: thread1,
    items: Array.from({ length: 10 }, (_, i) => makeMsgItem(1 + i, 'r-1')),
    runs: [makeRun('r-1', 1)],
    attachments: [],
    has_more: false,
    total_items: 21,
  }));
  await setImmediate();
  await setImmediate();

  const ids = store.getState().detail.items.map((x) => x.id);
  assert.equal(new Set(ids).size, ids.length, 'no duplicate item IDs');
  assert.equal(ids.length, 21, 'all older + existing + WS items must be preserved');
  assert.ok(doc.querySelector('[data-item="item-5"]'), 'old target item present');
  assert.ok(doc.querySelector('[data-item="item-21"]'), 'WS item present');
});

test('5. missing target item stops at end of history without infinite fetching', async (t) => {
  let olderCalls = 0;
  const fetchHandler = async (path, _opts, json) => {
    if (path.startsWith('/api/search?')) {
      return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'item-deleted', snippet: 'gone' }]);
    }
    if (path.startsWith(`/api/threads/${thread1Id}?`)) {
      if (path.includes('before_ordinal=')) {
        olderCalls += 1;
        return json({
          thread: thread1,
          items: olderCalls === 1 ? [makeMsgItem(1, 'r-1')] : [],
          runs: [makeRun('r-1', 1)],
          attachments: [],
          has_more: true, // even if server erroneously says has_more: true on empty page
          total_items: 11,
        });
      }
      return json({
        thread: thread1,
        items: Array.from({ length: 10 }, (_, i) => makeMsgItem(11 + i, 'r-2')),
        runs: [makeRun('r-2', 2)],
        attachments: [],
        children: [],
        has_more: true,
        total_items: 11,
      });
    }
    return null;
  };
  const { doc, effects, store } = harness(t, { fetchHandler });
  globalThis.setTimeout = (fn, ms) => { if (ms <= 200) queueMicrotask(fn); return 1; };
  await effects.boot();
  await setImmediate();

  await openSearchAndClick(doc, 'gone', 0);
  await setImmediate();
  await setImmediate();

  assert.equal(olderCalls, 2, 'stops as soon as an empty page is returned');
  assert.equal(store.getState().detail.has_more, false);
  assert.equal(doc.querySelector('#load-older'), null, '#load-older removed once history ends');
  assert.ok(doc.querySelector('[data-item="item-1"]'), 'loaded older item is rendered');
});

test('6. folded target item opens work-fold/steps/details and re-scrolls when layout shifts', async (t) => {
  const foldedItems = [
    makeMsgItem(1, 'r-1', 'run 1 prompt'),
    ...Array.from({ length: 9 }, (_, i) => ({
      id: `call-${i}`, ordinal: 2 + i * 2, run_id: 'r-1', kind: 'tool_call',
      created_at: '2026-01-01T00:00:00Z', payload: { name: 'bash', call_id: `c${i}`, input: { command: `echo ${i}` } },
    })),
    ...Array.from({ length: 9 }, (_, i) => ({
      id: `res-${i}`, ordinal: 3 + i * 2, run_id: 'r-1', kind: 'tool_result',
      created_at: '2026-01-01T00:00:00Z', payload: { call_id: `c${i}`, output: `out ${i}` },
    })),
    makeMsgItem(20, 'r-1', 'run 1 final answer'),
  ];

  const fetchHandler = async (path, _opts, json) => {
    if (path.startsWith('/api/search?')) {
      return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'res-0', snippet: 'out 0' }]);
    }
    if (path.startsWith(`/api/threads/${thread1Id}?`)) {
      if (path.includes('before_ordinal=')) {
        return json({
          thread: thread1,
          items: foldedItems,
          runs: [makeRun('r-1', 1)],
          attachments: [],
          has_more: false,
          total_items: 22,
        });
      }
      return json({
        thread: thread1,
        items: [makeMsgItem(21, 'r-2', 'latest user'), makeMsgItem(22, 'r-2', 'latest assistant')],
        runs: [makeRun('r-2', 2)],
        attachments: [],
        children: [],
        has_more: true,
        total_items: 22,
      });
    }
    return null;
  };

  const { doc, effects, rafQueue } = harness(t, { fetchHandler, rafManual: true });
  globalThis.setTimeout = (fn, ms) => { if (ms <= 200) queueMicrotask(fn); return 1; };
  await effects.boot();
  while (rafQueue.length) rafQueue.shift()();
  await setImmediate();

  // Give #tl-scroll a real viewport rect (0..400)
  doc.querySelector('#tl-scroll').getBoundingClientRect = () => ({ top: 0, bottom: 400, left: 0, right: 800, width: 800, height: 400 });

  await openSearchAndClick(doc, 'out 0', 0);
  await setImmediate();
  await setImmediate();

  const fold = doc.querySelector('.work-fold');
  assert.ok(fold?.open, 'work-fold must be opened');
  const target = doc.querySelector('[data-also="res-0"]');
  assert.ok(target, 'folded tool_result target must be found via data-also');
  assert.equal(target.open, true, 'target <details> step must be opened');
  assert.ok(target.closest('.steps').classList.contains('expanded'), 'parent .steps must be expanded');

  // Simulate content-visibility layout shift: on frame 1 target drifts off-screen (top=900),
  // then after re-scroll it lands centered (top=180) and stays at 180.
  let top = 900;
  target.getBoundingClientRect = () => ({ top, bottom: top + 40, left: 0, right: 600, width: 600, height: 40 });
  const origScroll = target.scrollIntoView.bind(target);
  target.scrollIntoView = (opts) => {
    origScroll(opts);
    top = 180;
  };

  const beforeRafCalls = target.scrollIntoViewCalls.length;
  let guard = 0;
  while (rafQueue.length && guard++ < 20) rafQueue.shift()();
  assert.ok(target.scrollIntoViewCalls.length > beforeRafCalls, 'settle loop must re-scroll when target drifts out of viewport');
  assert.equal(top, 180, 'target must end up inside viewport');
});

test('7. single-page search jump does not fetch older pages or rebuild timeline', async (t) => {
  let olderFetches = 0;
  const fetchHandler = async (path, _opts, json) => {
    if (path.startsWith('/api/search?')) {
      return json([{ thread_id: thread1Id, title: 'Giant thread', updated_at: thread1.updated_at, item_id: 'item-45', snippet: 'msg 45' }]);
    }
    if (path.startsWith(`/api/threads/${thread1Id}?`)) {
      if (path.includes('before_ordinal=')) olderFetches += 1;
      return json({
        thread: thread1,
        items: Array.from({ length: 10 }, (_, i) => makeMsgItem(41 + i, 'r-5')),
        runs: [makeRun('r-5', 5)],
        attachments: [],
        children: [],
        has_more: true,
        total_items: 50,
      });
    }
    return null;
  };
  const { doc, effects } = harness(t, { fetchHandler });
  globalThis.setTimeout = (fn, ms) => { if (ms <= 200) queueMicrotask(fn); return 1; };
  await effects.boot();
  await setImmediate();

  const tl = doc.querySelector('#timeline');
  let rebuilds = 0;
  const origReplace = tl.replaceChildren.bind(tl);
  tl.replaceChildren = (...args) => { rebuilds += 1; return origReplace(...args); };

  await openSearchAndClick(doc, 'msg 45', 0);
  await setImmediate();
  await setImmediate();

  assert.equal(olderFetches, 0, 'no older page fetch needed for item on current page');
  assert.equal(rebuilds, 0, 'no timeline rebuild needed for item already rendered');
  const target = doc.querySelector('[data-item="item-45"]');
  assert.ok(target?.classList.contains('flash'));
  assert.ok(target.scrollIntoViewCalls.length >= 1);
});
