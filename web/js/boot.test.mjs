import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { setImmediate } from 'node:timers/promises';
import { createEffects } from './effects.js';
import { reduce } from './reducer.js';
import { createInitialState, createStore } from './store.js';

const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
const firstId = '123e4567-e89b-12d3-a456-426614174000';
const secondId = '123e4567-e89b-12d3-a456-426614174001';
const createdId = '123e4567-e89b-12d3-a456-426614174002';
const model = { provider: 'claude', model: 'thread-model' };
const savedDefault = { provider: 'open-code', model: 'saved-default' };
const secondDefault = { provider: 'codex', model: 'second-default' };
const catalog = [{
  provider: 'codex', available: true,
  models: [
    { id: 'catalog-default', label: 'Catalog default', effort_levels: ['low'] },
    { id: secondDefault.model, label: 'Second default', effort_levels: ['low'] },
  ],
}];
const firstThread = {
  id: firstId, project_id: 'p1', title: 'First thread', status: 'idle',
  model_selection: model, updated_at: '2026-01-01T00:00:00Z',
};

const secondThread = { ...firstThread, id: secondId, project_id: 'p2', title: 'Second thread' };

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
    attrs = new Map();
    scrollHeight = 40;
    scrollTop = 0;
    clientHeight = 40;
    offsetTop = 0;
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
    get parentElement() { return this.parentNode ?? null; }
    get textContent() { return this.#text + this.children.map((child) => child.textContent).join(''); }
    set textContent(value) {
      if (doc.activeElement !== this && this.contains(doc.activeElement)) doc.activeElement = doc.body;
      this.#text = String(value);
      this.children.length = 0;
    }
    get childElementCount() { return this.children.length; }
    get firstChild() { return this.children[0] ?? null; }
    get lastElementChild() { return this.children.at(-1) ?? null; }
    get isConnected() { return doc.body.contains(this); }
    setAttribute(name, value) { this.attrs.set(name, String(value)); }
    getAttribute(name) { return this.attrs.get(name) ?? null; }
    removeAttribute(name) { this.attrs.delete(name); }
    append(...nodes) { for (const node of nodes) { this.children.push(node); node.parentNode = this; } }
    insertBefore(node, anchor) {
      if (!anchor) { this.append(node); return; }
      node.parentNode = this;
      this.children.splice(this.children.indexOf(anchor), 0, node);
    }
    prepend(node) { node.parentNode = this; this.children.unshift(node); }
    replaceChildren(...nodes) { this.textContent = ''; this.append(...nodes); }
    after(node) { this.parentNode?.append(node); }
    before(node) { this.parentNode?.append(node); }
    remove() { const siblings = this.parentNode?.children; if (siblings?.includes(this)) siblings.splice(siblings.indexOf(this), 1); }
    contains(node) { return this === node || this.children.some((child) => child.contains(node)); }
    focus() { doc.activeElement = this; }
    showModal() {}
    close() {}
    setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; }
    getBoundingClientRect() { return { top: 100, bottom: 130, left: 0, right: 150, width: 150 }; }
    scrollIntoView() {}
    scrollTo() {}
    matches(selector) {
      const [, tag, id, cls] = /^(\w+)?(?:#([\w-]+))?(?:\.([\w-]+))?$/.exec(selector) || [];
      return !!(tag || id || cls) && (!tag || this.tagName === tag.toUpperCase())
        && (!id || this.id === id) && (!cls || this.classList.contains(cls));
    }
    closest(selector) { return this.matches(selector) ? this : this.parentNode?.closest(selector) ?? null; }
    querySelectorAll(selector) {
      return this.children.flatMap((child) => [
        ...(child.matches(selector) ? [child] : []), ...child.querySelectorAll(selector),
      ]);
    }
    querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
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

function harness(t, { hash = '#/t/' + firstId, metaStatus = 200, providers = [] } = {}) {
  const doc = makeDocument();
  const win = Object.assign(new EventTarget(), { innerWidth: 1100, innerHeight: 900, matchMedia: () => ({ matches: false, addEventListener() {} }) });
  const loc = { hash, host: 'example.test', pathname: '/', protocol: 'http:' };
  const provider = Promise.withResolvers();
  const requests = [];
  const sockets = [];
  let created;
  let providerCalls = 0;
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
    document: doc, window: win, location: loc, matchMedia: win.matchMedia,
    customElements: { define() {} }, HTMLElement: class {},
    localStorage: { getItem: () => null, setItem() {} },
    addEventListener: win.addEventListener.bind(win),
    getComputedStyle: () => ({ getPropertyValue: () => '' }),
    WebSocket: class {
      readyState = 0;
      constructor() { sockets.push(this); }
      open() { this.readyState = 1; this.onopen(); }
      close() { this.readyState = 3; this.onclose(); }
      send() {}
    },
    requestAnimationFrame: () => {},
    setInterval: () => {},
    setTimeout: () => {},
    fetch: async (path, options) => {
      requests.push([path, options]);
      if (path === '/api/providers') return providerCalls++ === 0 ? provider.promise : json(providers);
      if (path === '/api/meta') return json({ version: 'test' }, metaStatus);
      if (path === '/api/projects') return json([
        { id: 'p1', title: 'First project', workspace_root: '/workspace/first', default_model: savedDefault },
        { id: 'p2', title: 'Second project', workspace_root: '/workspace/second', default_model: secondDefault },
      ]);
      if (path === '/api/stats/orch') return json([]);
      if (path === '/api/threads' && options.method === 'POST') {
        const { project_id, title, model_selection } = JSON.parse(options.body);
        created = { ...firstThread, id: createdId, project_id, title, model_selection };
        return json(created);
      }
      if (path.startsWith('/api/threads?')) return json([firstThread, secondThread]);
      const thread = [firstThread, secondThread, created].find((candidate) => candidate && path.startsWith('/api/threads/' + candidate.id + '?'));
      if (thread) return json({
        thread, items: [{
          id: 'item1', ordinal: 1, kind: 'user_message',
          payload: { text: thread.id === firstId ? 'First message' : 'Second message' },
        }],
        runs: [], children: [], attachments: [],
      });
      return json({});
    },
  };
  for (const [key, value] of Object.entries(mocks)) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
    t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : delete globalThis[key]);
  }
  const effects = createEffects({ store: createStore(reduce, createInitialState({ viewportWidth: win.innerWidth })) });
  return { doc, effects, loc, provider, requests, json, sockets, win };
}

test('a direct link renders the thread list and body while providers are pending', async (t) => {
  const { doc, effects, provider, json } = harness(t);
  const boot = effects.boot();
  void boot.catch(() => {});
  try {
    await setImmediate();
    assert.match(doc.querySelector('#project-groups').textContent, /First thread/);
    assert.match(doc.querySelector('#timeline').textContent, /First message/);
  } finally {
    provider.resolve(json([]));
    await boot;
  }
});

test('late models update an open picker and preserve the user model, draft and thread', async (t) => {
  const { doc, effects, loc, provider, requests, json } = harness(t);
  await effects.boot();
  await effects.openThread(secondId);
  const modelButton = doc.querySelector('#btn-model');
  const prompt = doc.querySelector('#prompt');
  modelButton.onclick({ currentTarget: modelButton });
  const picker = doc.querySelector('.model-pop');
  picker.querySelectorAll('button').find((button) => button.dataset.prov === 'claude').dispatchEvent(new Event('click'));
  const search = picker.querySelector('.mp-search');
  search.value = 'custom-model';
  search.dispatchEvent(new Event('input'));
  picker.querySelector('.mp-row').dispatchEvent(new Event('click'));
  picker.querySelectorAll('button').find((button) => button.dataset.prov === 'all').dispatchEvent(new Event('click'));
  search.value = 'default';
  search.dispatchEvent(new Event('input'));
  search.focus();
  search.setSelectionRange(1, 4);
  prompt.value = 'Draft in second thread';
  prompt.setSelectionRange(2, 7);
  assert.equal(picker.querySelectorAll('.mp-row').length, 0);

  provider.resolve(json(catalog));
  await setImmediate();

  assert.equal(loc.hash, '#/t/' + secondId);
  assert.match(doc.querySelector('#timeline').textContent, /Second message/);
  assert.equal(requests.filter(([path]) => path.startsWith('/api/threads/' + firstId + '?')).length, 1);
  assert.match(modelButton.textContent, /custom-model/);
  assert.equal(prompt.value, 'Draft in second thread');
  assert.deepEqual([prompt.selectionStart, prompt.selectionEnd], [2, 7]);
  assert.equal(doc.activeElement, search);
  assert.equal(search.value, 'default');
  assert.deepEqual([search.selectionStart, search.selectionEnd], [1, 4]);
  assert.deepEqual(picker.querySelectorAll('.mp-name').map((node) => node.textContent), ['Catalog default', 'Second default']);
});

function typePrompt(doc, text) {
  const prompt = doc.querySelector('#prompt');
  prompt.value = text;
  prompt.dispatchEvent(new Event('input'));
  return prompt;
}

function pressEnter(prompt) {
  prompt.dispatchEvent(Object.assign(new Event('keydown', { cancelable: true }), { key: 'Enter' }));
}

function submit(doc) {
  assert.equal(doc.querySelector('#btn-send').disabled, false);
  doc.querySelector('#composer').dispatchEvent(new Event('submit', { cancelable: true }));
}

function posts(requests) {
  return requests.filter(([, options]) => options.method === 'POST')
    .map(([path, options]) => [path, JSON.parse(options.body)]);
}

test('Enter and the send button keep a new draft until the current project model is available', async (t) => {
  const { doc, effects, provider, requests, json } = harness(t, { hash: '' });
  await effects.boot();
  effects.goHome('p2');
  const prompt = typePrompt(doc, 'New draft');
  prompt.focus();
  prompt.setSelectionRange(2, 5);

  pressEnter(prompt);
  submit(doc);
  assert.deepEqual(posts(requests), []);
  assert.match(doc.querySelector('#toasts').textContent, /モデル一覧を読み込み中/);
  assert.equal(prompt.value, 'New draft');

  provider.resolve(json(catalog));
  await setImmediate();
  assert.equal(doc.activeElement, prompt);
  assert.deepEqual([prompt.selectionStart, prompt.selectionEnd], [2, 5]);
  submit(doc);
  await setImmediate();

  const [[createPath, created], [messagePath, message]] = posts(requests);
  assert.equal(createPath, '/api/threads');
  assert.equal(created.project_id, 'p2');
  assert.deepEqual(created.model_selection, { ...secondDefault, effort: 'low' });
  assert.equal(messagePath, '/api/threads/' + createdId + '/messages');
  assert.equal(message.prompt, 'New draft');
});

test('a model picked before the catalog arrives keeps its identity and gets a supported effort', async (t) => {
  const { doc, effects, provider, requests, json } = harness(t, { hash: '' });
  await effects.boot();
  pickEarly(doc, 'codex', 'catalog-default');
  provider.resolve(json(catalog));
  await setImmediate();
  typePrompt(doc, 'Picked early');
  submit(doc);
  await setImmediate();

  const [[, created]] = posts(requests);
  assert.deepEqual(created.model_selection, { provider: 'codex', model: 'catalog-default', effort: 'low' });
});

function pickEarly(doc, provider, id) {
  const button = doc.querySelector('#btn-model');
  button.onclick({ currentTarget: button });
  const picker = doc.querySelector('.model-pop');
  picker.querySelectorAll('button').find((b) => b.dataset.prov === provider).dispatchEvent(new Event('click'));
  const search = picker.querySelector('.mp-search');
  search.value = id;
  search.dispatchEvent(new Event('input'));
  picker.querySelector('.mp-row').dispatchEvent(new Event('click'));
}

test('a model picked early in an existing thread is sent with a supported effort', async (t) => {
  const { doc, effects, provider, requests, json } = harness(t);
  await effects.boot();
  pickEarly(doc, 'codex', 'catalog-default');
  provider.resolve(json(catalog));
  await setImmediate();
  typePrompt(doc, 'Switch model');
  submit(doc);
  await setImmediate();
  const [[, message]] = posts(requests);
  assert.deepEqual(message.model_selection, { provider: 'codex', model: 'catalog-default', effort: 'low' });
});

test('changing only the effort early does not pin a model that is not installed', async (t) => {
  const { doc, effects, provider, requests, json } = harness(t, { hash: '' });
  await effects.boot();
  pressEnter(typePrompt(doc, '/effort low'));
  await setImmediate();
  provider.resolve(json(catalog));
  await setImmediate();
  typePrompt(doc, 'After the effort change');
  submit(doc);
  await setImmediate();
  const [[, created]] = posts(requests);
  assert.deepEqual(created.model_selection, { provider: 'codex', model: 'catalog-default', effort: 'low' });
});

test('a new thread stays unsent while an interrupted provider lookup waits for the connection', async (t) => {
  const { doc, effects, provider, requests, sockets, win } = harness(t, { hash: '', providers: catalog });
  sockets.length = 0;
  const boot = effects.boot();
  sockets[0].open();
  await boot;
  sockets[0].close();
  provider.reject(new TypeError('network disconnected'));
  await setImmediate();
  const lookups = () => requests.filter(([path]) => path === '/api/providers').length;

  typePrompt(doc, 'Sent while offline');
  submit(doc);
  assert.deepEqual(posts(requests), []);
  assert.equal(lookups(), 2, 'sending retries the lookup, so a socket that never returns cannot block it');
  await setImmediate();
  win.dispatchEvent(new Event('online'));
  submit(doc);
  await setImmediate();
  const [[, created]] = posts(requests);
  assert.deepEqual(created.model_selection, { provider: 'codex', model: 'catalog-default', effort: 'low' });
});

test('late models reach an open dialog and the /model suggestions', async (t) => {
  const { doc, effects, provider, json } = harness(t);
  await effects.boot();
  const prompt = doc.querySelector('#prompt');
  prompt.focus();
  typePrompt(doc, '/model ');
  doc.querySelector('#btn-fork').onclick();
  prompt.focus();
  provider.resolve(json(catalog));
  await setImmediate();
  assert.ok(doc.querySelector('dialog').querySelectorAll('.mp-name').some((node) => node.textContent === 'Catalog default'));
  assert.equal(doc.querySelector('#cmd-palette').hidden, false);
});

test('late models reach a database tab opened while they were loading', async (t) => {
  const { doc, effects, provider, json } = harness(t);
  await effects.boot();
  doc.querySelector('#stat-pill').onclick({ target: { closest: () => ({ dataset: { utab: 'system' } }) } });
  await setImmediate();
  assert.equal(doc.querySelector('dialog').querySelectorAll('.prov-card').length, 0);
  provider.resolve(json(catalog));
  await setImmediate();
  assert.deepEqual(doc.querySelector('dialog').querySelectorAll('.prov-card').map((node) => node.querySelector('b').textContent), ['Codex']);
});

test('existing threads can send while providers are pending', async (t) => {
  const { doc, effects, provider, requests, json } = harness(t);
  await effects.boot();
  const prompt = typePrompt(doc, 'Existing thread draft');
  pressEnter(prompt);
  await setImmediate();
  assert.deepEqual(posts(requests), [['/api/threads/' + firstId + '/messages', { prompt: 'Existing thread draft' }]]);
  provider.resolve(json(catalog));
  await setImmediate();
});

test('a failed provider lookup still allows sending when meta is also unavailable', async (t) => {
  const { doc, effects, provider, requests, json } = harness(t, { hash: '', metaStatus: 503 });
  await effects.boot();
  assert.match(doc.querySelector('#project-groups').textContent, /First thread/);
  provider.resolve(json({ error: 'unavailable' }, 503));
  await setImmediate();
  const prompt = typePrompt(doc, 'Draft after failure');
  pressEnter(prompt);
  await setImmediate();
  const [[path, created]] = posts(requests);
  assert.equal(path, '/api/threads');
  assert.equal(created.model_selection.model, savedDefault.model);
});

test('a WebSocket reconnect retries an interrupted provider lookup', async (t) => {
  const { doc, effects, provider, requests, sockets, win } = harness(t, { providers: catalog });
  sockets.length = 0;
  const boot = effects.boot();
  sockets[0].open();
  await boot;
  sockets[0].close();
  provider.reject(new TypeError('network disconnected'));
  await setImmediate();

  win.dispatchEvent(new Event('online'));
  sockets[1].open();
  await setImmediate();
  assert.equal(requests.filter(([path]) => path === '/api/providers').length, 2);
  assert.match(doc.querySelector('#project-groups').textContent, /First thread/);
  assert.match(doc.querySelector('#timeline').textContent, /First message/);
  const button = doc.querySelector('#btn-model');
  button.onclick({ currentTarget: button });
  assert.ok(doc.querySelector('.model-pop').querySelectorAll('.mp-name').some((node) => node.textContent === 'Catalog default'));
});
