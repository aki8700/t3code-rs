import test from 'node:test';
import assert from 'node:assert/strict';
import { createComposerShell, SWARM_COMMAND, isShellModeInput } from './composer-shell.js';

function makeEl(tag = 'div', props = {}, ...children) {
  const listeners = new Map();
  const el = {
    tagName: tag.toUpperCase(),
    id: props.id || '',
    className: props.class || '',
    dataset: { ...(props.dataset || {}) },
    attrs: {},
    style: { height: '' },
    children: [],
    hidden: !!props.hidden,
    disabled: !!props.disabled,
    value: props.value || '',
    scrollHeight: 40,
    textContent: props.text || '',
    title: props.title || '',
    isConnected: true,
    firstChild: null,
    classList: {
      contains: (c) => el.className.split(/\s+/).includes(c),
      toggle: (c, on) => {
        const set = new Set(el.className.split(/\s+/).filter(Boolean));
        if (on) set.add(c); else set.delete(c);
        el.className = [...set].join(' ');
      },
      add: (c) => el.classList.toggle(c, true),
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
      this.firstChild = this.children[0] || null;
    },
    append(...nodes) {
      for (const n of nodes.flat().filter(Boolean)) this.children.push(n);
      this.firstChild = this.children[0] || null;
    },
    before(node) { this.insertedBefore = node; },
    after(node) { this.insertedAfter = node; },
    replaceWith(node) { this.replacedWith = node; },
    remove() { this.removed = true; this.isConnected = false; },
    contains() { return false; },
    focus() { this.focused = true; },
    setSelectionRange(start, end) { this.selection = [start, end]; },
    scrollIntoView(opts) { this.scrolledIntoView = opts; },
  };
  for (const [k, v] of Object.entries(props)) {
    if (k.startsWith('on') && typeof v === 'function') el[k] = v;
    else if (!['id', 'class', 'dataset', 'text', 'hidden', 'disabled', 'value', 'title'].includes(k)) {
      el.attrs[k] = String(v);
    }
  }
  el.children = children.flat().filter(Boolean);
  el.firstChild = el.children[0] || null;
  return el;
}

function makeHarness(overrides = {}) {
  const store = new Map();
  const storage = {
    get: (k, d = null) => (store.has(k) ? store.get(k) : d),
    set: (k, v) => store.set(k, String(v)),
    json: (k, d) => (store.has(k) ? JSON.parse(store.get(k)) : d),
  };
  const els = new Map([
    ['#prompt', makeEl('textarea', { id: 'prompt' })],
    ['#composer', makeEl('form', { id: 'composer' })],
    ['#att-chips', makeEl('div', { id: 'att-chips', hidden: true })],
    ['#swarm-hint', makeEl('div', { id: 'swarm-hint' })],
    ['#cmd-palette', makeEl('div', { id: 'cmd-palette', hidden: true })],
    ['#btn-send', makeEl('button', { id: 'btn-send' })],
    ['#btn-stop', makeEl('button', { id: 'btn-stop' })],
    ['#btn-perm', makeEl('button', { id: 'btn-perm' })],
    ['#btn-plan-chip', makeEl('button', { id: 'btn-plan-chip', hidden: true })],
    ['#btn-model', makeEl('button', { id: 'btn-model' })],
    ['#btn-attach', makeEl('button', { id: 'btn-attach' })],
    ['#file-input', makeEl('input', { id: 'file-input' })],
    ['#live', makeEl('div', { id: 'live' })],
    ['#approval', makeEl('div', { id: 'approval' })],
    ['#main', makeEl('main', { id: 'main' })],
    ['#drop-hint', makeEl('div', { id: 'drop-hint', hidden: true })],
  ]);
  const state = {
    projectId: 'p1',
    projects: [{ id: 'p1', title: 'Alpha', workspace_root: '/tmp/alpha' }],
    providers: [
      { provider: 'claude', available: true, models: [{ id: 'sonnet', label: 'Sonnet' }] },
      { provider: 'codex', available: true, models: [{ id: 'gpt-5', label: 'GPT-5' }] },
    ],
    threads: [],
    threadId: null,
    detail: null,
    behavior: 'steer',
    atts: [],
    drafts: new Map(),
    compose: { sel: { provider: 'claude', model: 'sonnet', effort: 'high' }, mode: 'approval-required', plan: false, isolation: 'shared', baseRef: '' },
    optimistic: [],
    stick: true,
    diffScope: 'all',
    shellHistory: [],
    ...overrides.state,
  };
  const calls = {
    toasts: [],
    patchPerm: [],
    patchThread: [],
    setComposeSel: [],
    goHome: [],
    openThread: [],
    loadDetail: [],
    loadDetailSoon: 0,
    refreshDiffSoon: 0,
    setRail: [],
    loadDiff: 0,
    toggleDiff: 0,
    toggleContext: 0,
    scrollBottom: [],
    downloadMd: [],
    copyMd: [],
    setTheme: [],
    usageDialog: [],
    searchDialog: [],
    monitorDialog: 0,
  };
  const doc = { addEventListener() {} };
  const win = { innerHeight: 900, addEventListener() {} };
  const shell = createComposerShell({
    state,
    api: overrides.api || (async () => ({})),
    ui: {
      $: (sel) => els.get(sel) || null,
      $$: overrides.$$ || (() => []),
      h: makeEl,
      iconEl: (name, cls = '') => makeEl('svg', { class: `ic ${cls}`, dataset: { icon: name } }),
      ibtn: (ic, label, onclick, cls = '') => makeEl('button', { class: `ibtn ${cls}`, title: label, onclick }),
      toast: (msg, kind) => calls.toasts.push({ msg, kind }),
      copyText: async () => true,
      provDot: (p) => makeEl('span', { class: `pdot ${p || ''}` }),
      provLabel: (p) => p || 'unknown',
      isNarrow: () => false,
      isCoarse: () => false,
      isBusy: (st) => st === 'running' || st === 'queued',
    },
    storage,
    doc,
    win,
    curThread: () => state.detail?.thread || state.threads.find((t) => t.id === state.threadId) || null,
    projectById: (id) => state.projects.find((p) => p.id === id) || null,
    workspaceMetaFor: () => ({ commands: [], files: [] }),
    modelLabel: (sel) => sel?.model || 'none',
    effortLevels: () => ['low', 'medium', 'high'],
    withEffort: (sel, e) => ({ ...sel, effort: e || 'high' }),
    sameSel: (a, b) => a?.provider === b?.provider && a?.model === b?.model,
    setComposeSel: (sel) => { state.compose.sel = sel; calls.setComposeSel.push(sel); },
    composerPerm: () => makeEl('div'),
    patchPerm: async (id, change) => { calls.patchPerm.push({ id, change }); return true; },
    patchThread: async (id, change) => { calls.patchThread.push({ id, change }); },
    openPopover: () => {},
    openModal: overrides.openModal || (() => {}),
    openModelPopover: () => {},
    projectDialog: () => {},
    settingsDialog: () => {},
    forkDialog: () => {},
    delegateDialog: () => {},
    searchDialog: (q) => calls.searchDialog.push(q),
    usageDialog: (arg) => calls.usageDialog.push(arg),
    monitorDialog: () => { calls.monitorDialog++; },
    themeMenu: () => {},
    setTheme: (id) => calls.setTheme.push(id),
    goHome: (id) => calls.goHome.push(id),
    openThread: overrides.openThread || (async (id) => { state.threadId = id; calls.openThread.push(id); }),
    loadThreads: async () => {},
    loadDetail: async (id) => { calls.loadDetail.push(id); },
    loadDetailSoon: () => { calls.loadDetailSoon++; },
    refreshDiffSoon: () => { calls.refreshDiffSoon++; },
    renderSidebarSoon: () => {},
    loadSwarm: () => {},
    setRail: (name) => calls.setRail.push(name),
    loadDiff: () => { calls.loadDiff++; },
    toggleDiff: () => { calls.toggleDiff++; },
    toggleContext: () => { calls.toggleContext++; },
    syncLimitAlert: () => {},
    renderContextMeters: () => {},
    scrollBottom: (force) => calls.scrollBottom.push(!!force),
    optimisticEl: (opt) => makeEl('div', { dataset: { opt: opt.key }, text: opt.text }),
    badge: (text, cls = '') => makeEl('span', { class: `badge ${cls}`, text }),
    outputBlock: (out) => makeEl('pre', { text: out }),
    interrupt: async () => {},
    downloadThreadMarkdown: async (t) => calls.downloadMd.push(t.id),
    copyThreadMarkdown: async (t) => calls.copyMd.push(t.id),
  });
  return { shell, state, els, storage, calls };
}

test('SWARM_COMMAND and isShellModeInput detect modes accurately', () => {
  assert.equal(SWARM_COMMAND.test('/swarm build app'), true);
  assert.equal(SWARM_COMMAND.test('hello /swarm'), false);
  assert.equal(isShellModeInput('!git status'), true);
  assert.equal(isShellModeInput('/sh ls -la'), true);
  assert.equal(isShellModeInput('/bash pwd'), true);
  assert.equal(isShellModeInput('/swarm task'), false);
});

test('slash command options follow arrow keys and reset after Escape', () => {
  const { shell, els } = makeHarness({
    $$: (selector) => selector === '#cmd-palette .cmd-opt' ? options() : [],
  });
  const prompt = els.get('#prompt');
  const palette = els.get('#cmd-palette');
  const options = () => palette.children.flatMap((child) => child.children)
    .filter((child) => child.getAttribute('role') === 'option');
  const selected = () => options().flatMap((option, index) =>
    option.getAttribute('aria-selected') === 'true' ? [index] : []);
  const press = (key) => prompt.dispatch('keydown', { key, preventDefault() {} });

  shell.wireComposer();
  prompt.value = '/';
  prompt.dispatch('input');
  assert.equal(palette.hidden, false);
  assert.equal(prompt.getAttribute('aria-expanded'), 'true');
  assert.ok(options().length > 1);
  assert.deepEqual(selected(), [0]);

  press('ArrowDown');
  assert.deepEqual(selected(), [1]);
  press('ArrowUp');
  assert.deepEqual(selected(), [0]);
  press('ArrowUp');
  assert.deepEqual(selected(), [options().length - 1]);
  press('ArrowDown');
  assert.deepEqual(selected(), [0]);
  press('ArrowDown');
  assert.deepEqual(selected(), [1]);

  press('Escape');
  assert.equal(palette.hidden, true);
  assert.equal(prompt.getAttribute('aria-expanded'), 'false');
  assert.equal(prompt.value, '/');

  prompt.dispatch('input');
  assert.equal(palette.hidden, false);
  assert.deepEqual(selected(), [0]);
});

test('stashDraft and restoreDraft preserve per-thread text and attachments', () => {
  const { shell, state, els } = makeHarness();
  els.get('#prompt').value = 'home draft';
  state.atts = [{ name: 'a.txt', size: 10 }];
  shell.stashDraft();

  state.threadId = 't1';
  shell.restoreDraft();
  assert.equal(els.get('#prompt').value, '');
  assert.equal(state.atts.length, 0);

  state.threadId = null;
  shell.restoreDraft();
  assert.equal(els.get('#prompt').value, 'home draft');
  assert.equal(state.atts.length, 1);
  assert.equal(els.get('#btn-send').disabled, false);
});

test('syncComposerHints toggles shell-mode class and hint pills', () => {
  const { shell, els } = makeHarness();
  els.get('#prompt').value = '!cargo check';
  shell.syncComposerHints();
  assert.equal(els.get('#composer').classList.contains('shell-mode'), true);
  assert.match(els.get('#swarm-hint').dataset.key, /^shell:/);

  els.get('#prompt').value = '/swarm implement';
  shell.syncComposerHints();
  assert.equal(els.get('#composer').classList.contains('shell-mode'), false);
  assert.equal(els.get('#swarm-hint').dataset.key, 'swarm');
});

test('executeSlashCommand handles local commands and codex compact', async () => {
  const apiCalls = [];
  const { shell, calls } = makeHarness({
    state: {
      threadId: 't1',
      detail: { thread: { id: 't1', project_id: 'p1', title: 'Test', status: 'idle', pinned: false, archived: false, model_selection: { provider: 'codex', model: 'gpt-5' } } },
    },
    api: async (path, opts) => {
      apiCalls.push({ path, opts });
      return {};
    },
  });

  assert.deepEqual(await shell.executeSlashCommand({ name: 'effort', arg: 'low' }), { handled: true });
  assert.equal(calls.setComposeSel.at(-1).effort, 'low');

  assert.deepEqual(await shell.executeSlashCommand({ name: 'pin', arg: '' }), { handled: true });
  assert.deepEqual(calls.patchThread.at(-1), { id: 't1', change: { pinned: true } });

  assert.deepEqual(await shell.executeSlashCommand({ name: 'export', arg: 'copy' }), { handled: true });
  assert.deepEqual(calls.copyMd, ['t1']);

  assert.deepEqual(await shell.executeSlashCommand({ name: 'limits', arg: '' }), { handled: true });
  assert.deepEqual(calls.usageDialog, [{ metric: 'limits' }]);

  assert.deepEqual(await shell.executeSlashCommand({ name: 'compact', arg: '' }), { handled: true });
  assert.equal(apiCalls[0].path, '/api/threads/t1/compact');
  assert.deepEqual(calls.loadDetail, ['t1']);
});

test('runShellCommand streams live card and removes it on persisted item_id', async () => {
  const apiCalls = [];
  const { shell, els, calls } = makeHarness({
    state: {
      threadId: 't1',
      detail: { thread: { id: 't1', project_id: 'p1', title: 'Test', status: 'idle', model_selection: { provider: 'claude', model: 'sonnet' } } },
    },
    api: async (path, opts) => {
      apiCalls.push({ path, opts });
      return { exec_id: 'ex-1', command: 'git status', cwd: '/tmp/alpha' };
    },
  });

  await shell.runShellCommand('git status');
  assert.equal(apiCalls[0].path, '/api/threads/t1/exec/stream');
  const card = els.get('#live').insertedBefore;
  assert.equal(card.dataset.exec, 'ex-1');

  shell.shellAppendChunk('ex-1', 'stdout', 'clean\n');
  assert.equal(card.children[2].children[0].textContent, 'clean\n');

  shell.shellFinish({ exec_id: 'ex-1', thread_id: 't1', item_id: 'item-1', exit_code: 0, duration_ms: 12 });
  assert.equal(card.removed, true);
  assert.equal(calls.loadDetailSoon, 1);
});

test('send creates thread on home view and rolls back draft on message POST failure', async () => {
  const apiCalls = [];
  const { shell, state, els, calls } = makeHarness({
    api: async (path, opts) => {
      apiCalls.push({ path, opts });
      if (path === '/api/threads') {
        return { id: 't-new', project_id: 'p1', title: 'New', status: 'idle', model_selection: { provider: 'claude', model: 'sonnet' } };
      }
      if (path === '/api/threads/t-new/messages') {
        throw new Error('network down');
      }
      return {};
    },
  });
  els.get('#prompt').value = 'Build feature X';
  await shell.send();

  assert.equal(apiCalls[0].path, '/api/threads');
  assert.equal(apiCalls[1].path, '/api/threads/t-new/messages');
  assert.equal(state.threadId, 't-new');
  assert.equal(els.get('#prompt').value, 'Build feature X');
  assert.equal(state.optimistic.length, 0);
  assert.match(calls.toasts.at(-1).msg, /送信に失敗/);
});

test('send does not overwrite S.compose.sel if user switched threads while openThread was pending', async () => {
  let resolveOpen;
  const { shell, state, els } = makeHarness({
    api: async (path) => {
      if (path === '/api/threads') {
        return { id: 't-new', project_id: 'p1', title: 'New', status: 'idle', model_selection: { provider: 'claude', model: 'sonnet' } };
      }
      return {};
    },
    openThread: () => new Promise((r) => { resolveOpen = r; }),
  });

  els.get('#prompt').value = 'New thread prompt';
  const sendPromise = shell.send();
  await new Promise((r) => setImmediate(r));

  state.threadId = 't-other';
  state.compose.sel = { provider: 'codex', model: 'gpt-5' };
  resolveOpen();
  await sendPromise;

  assert.deepEqual(state.compose.sel, { provider: 'codex', model: 'gpt-5' });
});

test('send guards against duplicate submissions while shell or slash commands are in flight', async () => {
  let resolveShell;
  let resolveSlash;
  const apiCalls = [];
  const { shell, els } = makeHarness({
    state: {
      threadId: 't1',
      detail: { thread: { id: 't1', project_id: 'p1', title: 'Test', status: 'idle', model_selection: { provider: 'codex', model: 'gpt-5' } } },
    },
    api: (path) => {
      apiCalls.push(path);
      if (path === '/api/threads/t1/exec/stream') {
        return new Promise((r) => { resolveShell = () => r({ exec_id: 'ex-2', command: 'pwd', cwd: '/tmp' }); });
      }
      if (path === '/api/threads/t1/compact') {
        return new Promise((r) => { resolveSlash = () => r({}); });
      }
      return Promise.resolve({});
    },
  });

  els.get('#prompt').value = '!pwd';
  const p1 = shell.send();
  const p2 = shell.send();
  assert.equal(apiCalls.filter((x) => x === '/api/threads/t1/exec/stream').length, 1);
  resolveShell();
  await Promise.all([p1, p2]);

  els.get('#prompt').value = '/compact';
  const s1 = shell.send();
  const s2 = shell.send();
  assert.equal(apiCalls.filter((x) => x === '/api/threads/t1/compact').length, 1);
  resolveSlash();
  await Promise.all([s1, s2]);
});

test('shellAppendChunk preserves output and reattaches detached live shell card for active thread', async () => {
  const { shell, els } = makeHarness({
    state: {
      threadId: 't1',
      detail: { thread: { id: 't1', project_id: 'p1', title: 'Test', status: 'idle', model_selection: { provider: 'claude', model: 'sonnet' } } },
    },
    api: async () => ({ exec_id: 'ex-reattach', command: 'echo hi', cwd: '/tmp/alpha' }),
  });

  await shell.runShellCommand('echo hi');
  const live = els.get('#live');
  const card = live.insertedBefore;
  live.insertedBefore = null;
  card.isConnected = false;

  shell.shellAppendChunk('ex-reattach', 'stdout', 'still streaming\n');
  assert.equal(live.insertedBefore, card);
  assert.equal(card.children[2].children[0].textContent, 'still streaming\n');
});
