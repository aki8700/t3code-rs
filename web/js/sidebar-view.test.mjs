import test from 'node:test';
import assert from 'node:assert/strict';
import { createSidebarView, monogram } from './sidebar-view.js';

function makeEl(tag = 'div', props = {}, ...children) {
  const listeners = new Map();
  const el = {
    tagName: tag.toUpperCase(),
    className: props.class || '',
    dataset: { ...(props.dataset || {}) },
    attrs: {},
    style: {
      vars: {},
      setProperty(k, v) { this.vars[k] = v; },
    },
    children: [],
    hidden: !!props.hidden,
    textContent: props.text || '',
    title: props.title || '',
    offsetParent: {},
    classList: {
      contains: (c) => el.className.split(/\s+/).includes(c),
      toggle: (c, on) => {
        const set = new Set(el.className.split(/\s+/).filter(Boolean));
        if (on) set.add(c); else set.delete(c);
        el.className = [...set].join(' ');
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
    replaceChildren(...nodes) {
      this.children = nodes.flat().filter(Boolean);
    },
    contains() { return false; },
    focus() { el.focused = true; },
    scrollIntoView(opts) { el.scrolledIntoView = opts; },
    closest() { return null; },
    querySelector() { return null; },
  };
  for (const [k, v] of Object.entries(props)) {
    if (k.startsWith('on') && typeof v === 'function') {
      el[k] = v;
    } else if (k !== 'class' && k !== 'dataset' && k !== 'text' && k !== 'hidden' && k !== 'title') {
      el.attrs[k] = String(v);
    }
  }
  el.children = children.flat().filter(Boolean);
  return el;
}

function makeHarness(overrides = {}) {
  const store = new Map();
  const ls = {
    get: (k, d = null) => (store.has(k) ? store.get(k) : d),
    set: (k, v) => store.set(k, String(v)),
    json: (k, d) => (store.has(k) ? JSON.parse(store.get(k)) : d),
  };
  const els = new Map([
    ['#app', makeEl('div')],
    ['#scrim', makeEl('div')],
    ['#shelf', makeEl('section', { hidden: true })],
    ['#shelf-count', makeEl('span')],
    ['#shelf-list', makeEl('ul')],
    ['#project-groups', makeEl('div')],
    ['#sidebar', makeEl('aside')],
    ['#sidebar .sb-scroll', makeEl('div')],
    ['#btn-sb-open', makeEl('button')],
    ['#btn-sb-collapse', makeEl('button')],
    ['#btn-kids', makeEl('button')],
    ['#btn-archived', makeEl('button')],
  ]);
  const state = {
    projects: [],
    projectId: '',
    threads: [],
    threadId: null,
    detail: null,
    showArchived: false,
    showKids: false,
    kidsOpen: new Map(),
    collapsedProjects: new Set(),
    expandedProjects: new Set(),
    showEmpty: false,
    pending: new Map(),
    workspaceMeta: new Map(),
    ...overrides.state,
  };
  const doc = { title: '', activeElement: null };
  const calls = {
    openThread: [],
    goHome: [],
    syncSubscriptions: 0,
    closePopover: 0,
    renderHeader: 0,
    renderHero: 0,
    renderHeroRecent: 0,
    toasts: [],
  };
  const view = createSidebarView({
    state,
    api: overrides.api || (async () => []),
    ui: {
      $: (sel) => els.get(sel) || null,
      $$: overrides.$$ || (() => []),
      h: makeEl,
      ls,
      iconEl: (name, cls = '') => makeEl('svg', { class: `ic ${cls}`, dataset: { icon: name } }),
      ibtn: (ic, label, onclick, cls = '') => makeEl('button', { class: `ibtn ${cls}`, title: label, onclick }),
      provDot: (p, cls = '') => makeEl('span', { class: `pdot ${p || ''} ${cls}` }),
      provLabel: (p) => p || 'unknown',
      fmtAgo: () => '1m',
      cleanTitle: (t) => t || '無題',
      isNarrow: overrides.isNarrow || (() => false),
      isBusy: (st) => st === 'running' || st === 'queued',
      toast: (msg, kind) => calls.toasts.push({ msg, kind }),
      rafThrottle: (fn) => fn,
      debounce: (fn) => fn,
    },
    curThread: () => state.detail?.thread || state.threads.find((t) => t.id === state.threadId) || null,
    projectById: (id) => state.projects.find((p) => p.id === id) || null,
    threadById: (id) => state.threads.find((t) => t.id === id) || null,
    statusLabel: (st) => st,
    openThread: (id) => calls.openThread.push(id),
    goHome: (id) => calls.goHome.push(id),
    syncSubscriptions: () => { calls.syncSubscriptions++; },
    closePopover: () => { calls.closePopover++; },
    onRenderHeader: () => { calls.renderHeader++; },
    onRenderHero: () => { calls.renderHero++; },
    onRenderHeroRecent: () => { calls.renderHeroRecent++; },
    doc,
    now: overrides.now || (() => 120000),
  });
  return { view, state, els, ls, doc, calls };
}

test('monogram strips leading symbols and assigns deterministic hue', () => {
  const a = monogram({ title: '01_alpha' }, 'sm', { hFn: makeEl });
  const b = monogram({ title: '01_alpha' }, 'sm', { hFn: makeEl });
  assert.equal(a.textContent, 'A');
  assert.equal(a.style.vars['--hue'], b.style.vars['--hue']);
});

test('loadProjects and loadThreads populate state and render sidebar', async () => {
  const apiCalls = [];
  const { view, state, els, calls } = makeHarness({
    api: async (path) => {
      apiCalls.push(path);
      if (path === '/api/projects') {
        return [
          { id: 'p1', title: 'Alpha', workspace_root: '/tmp/a' },
          { id: 'p2', title: 'Beta', workspace_root: '/tmp/b' },
        ];
      }
      if (path === '/api/threads?include_archived=true&limit=500') {
        return [{ id: 't1', project_id: 'p1', title: 'Running', status: 'running', updated_at: '2026-01-01T00:00:00Z' }];
      }
      if (path.endsWith('/workspace-meta')) {
        return { commands: [{ name: 'skill-a' }], files: ['README.md'] };
      }
      return [];
    },
  });

  await view.loadProjects();
  assert.equal(state.projectId, 'p1');
  assert.equal(calls.renderHeader, 1);
  assert.equal(calls.renderHero, 1);

  await view.loadThreads();
  assert.equal(state.threads.length, 1);
  assert.equal(calls.syncSubscriptions, 1);
  assert.equal(calls.renderHeroRecent, 1);
  assert.equal(els.get('#shelf').hidden, false);
  assert.equal(els.get('#shelf-count').textContent, '1');
  assert.deepEqual(view.workspaceMetaFor('p1'), { commands: [{ name: 'skill-a' }], files: ['README.md'] });
  assert.ok(apiCalls.includes('/api/projects/p1/workspace-meta'));
});

test('renderSidebar dedupes identical state and updates document title for pending approvals', () => {
  const { view, state, els, doc } = makeHarness({
    state: {
      projects: [{ id: 'p1', title: 'Alpha', workspace_root: '/tmp/a' }],
      projectId: 'p1',
      threads: [{ id: 't1', project_id: 'p1', title: 'Task', status: 'idle', updated_at: '2026-01-01T00:00:00Z' }],
      pending: new Map([['t1', [{ id: 'req1' }]]]),
    },
  });
  let replacements = 0;
  const origReplace = els.get('#project-groups').replaceChildren;
  els.get('#project-groups').replaceChildren = function (...args) {
    replacements++;
    return origReplace.apply(this, args);
  };

  view.renderSidebar();
  view.renderSidebar();
  assert.equal(replacements, 1);
  assert.match(doc.title, /^⚠ /);
});

test('revealActiveRow unfolds collapsed project and ancestor kidsOpen', () => {
  const activeEl = makeEl('div');
  const { view, state, els } = makeHarness({
    state: {
      projects: [{ id: 'p1', title: 'Alpha', workspace_root: '/tmp/a' }],
      projectId: 'p1',
      threadId: 'child',
      collapsedProjects: new Set(['p1']),
      kidsOpen: new Map([['parent', false]]),
      threads: [
        { id: 'parent', project_id: 'p1', title: 'Parent', status: 'idle', updated_at: '2026-01-01T00:00:00Z' },
        { id: 'child', project_id: 'p1', parent_thread_id: 'parent', title: 'Child', status: 'idle', updated_at: '2026-01-02T00:00:00Z' },
      ],
    },
  });
  els.set('#project-groups .trow.active > .trow-main', activeEl);

  view.revealActiveRow();
  assert.equal(state.collapsedProjects.has('p1'), false);
  assert.equal(state.kidsOpen.has('parent'), false);
  assert.deepEqual(activeEl.scrolledIntoView, { block: 'nearest' });
});

test('wireSidebar handles archived toggle, sidebar collapse, and arrow-key navigation', async () => {
  const rows = [makeEl('div'), makeEl('div')];
  let narrow = false;
  const { view, state, els, ls } = makeHarness({
    $$: () => rows,
    isNarrow: () => narrow,
  });

  view.wireSidebar();
  els.get('#btn-sb-collapse').onclick();
  assert.equal(els.get('#app').dataset.sb, 'collapsed');
  assert.equal(ls.get('t3.sb'), 'collapsed');

  narrow = true;
  view.toggleSidebar();
  assert.equal(els.get('#app').dataset.drawer, 'open');
  assert.equal(els.get('#scrim').hidden, false);

  els.get('#btn-archived').onclick({ currentTarget: els.get('#btn-archived') });
  assert.equal(state.showArchived, true);
  assert.equal(ls.get('t3.archived'), '1');

  let prevented = false;
  els.get('#sidebar').dispatch('keydown', { key: 'ArrowDown', target: rows[0], preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(rows[1].focused, true);
});

test('loadThreads drops stale out-of-order responses and loadProjects handles non-array payloads', async () => {
  let resolveFirst;
  let callsCount = 0;
  const { view, state } = makeHarness({
    api: async (path) => {
      if (path === '/api/projects') return null;
      callsCount++;
      if (callsCount === 1) return new Promise((r) => { resolveFirst = r; });
      return [{ id: 't-new', project_id: 'p1', title: 'Newer', status: 'idle', updated_at: '2026-12-09T00:00:00Z' }];
    },
  });

  const p1 = view.loadThreads();
  await view.loadThreads();
  assert.equal(state.threads[0].id, 't-new');

  resolveFirst([{ id: 't-old', project_id: 'p1', title: 'Stale', status: 'idle', updated_at: '2026-12-08T00:00:00Z' }]);
  await p1;
  assert.equal(state.threads[0].id, 't-new');

  await view.loadProjects();
  assert.deepEqual(state.projects, []);
  assert.equal(state.projectId, '');
});
