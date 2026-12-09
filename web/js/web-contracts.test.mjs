import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createApiClient, ApiError } from './api-client.js';
import { createOverlays } from './ui-overlays.js';
import { createSidebarView } from './sidebar-view.js';
import { focusReturnTarget } from './focus-return.js';
import { kindLetter } from './util.js';

const webDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

test('PR-01 ApiError envelope extracts error.message across status codes', async () => {
  const { api } = createApiClient({
    fetchImpl: async () => ({
      ok: false,
      status: 422,
      statusText: 'Unprocessable Entity',
      headers: new Map([['content-type', 'application/json']]),
      async text() {
        return JSON.stringify({ error: { code: 'validation_error', message: 'limit は 1 以上にしてください' } });
      },
    }),
  });
  await assert.rejects(
    () => api('/api/threads'),
    (err) => err instanceof ApiError && err.status === 422 && err.message === 'limit は 1 以上にしてください',
  );
});

test('ARIA contract: index.html has no nested interactive buttons/links and uses SPA #/board links', () => {
  const html = fs.readFileSync(path.join(webDir, 'index.html'), 'utf8');
  assert.equal(html.includes('href="/board"'), false, 'no full-page /board links remain');
  assert.ok(html.includes('href="#/board"'), 'SPA #/board links are present');
  assert.ok(html.includes('id="board-view"'), 'SPA #board-view section is present');

  const tagRe = /<\/?([a-z0-9-]+)\b([^>]*)>/gi;
  const stack = [];
  for (const m of html.matchAll(tagRe)) {
    const raw = m[0];
    const tag = m[1].toLowerCase();
    const attrs = m[2] || '';
    const isClose = raw.startsWith('</');
    const selfClose = raw.endsWith('/>') || ['meta', 'link', 'input', 'br', 'hr', 'img'].includes(tag);
    if (isClose) {
      while (stack.length) {
        const top = stack.pop();
        if (top.tag === tag) break;
      }
      continue;
    }
    const isInteractive = tag === 'button' || tag === 'a' || /\brole\s*=\s*["']button["']/i.test(attrs);
    if (isInteractive) {
      const parentInteractive = stack.find((s) => s.interactive);
      assert.equal(parentInteractive, undefined, `nested interactive element <${tag}> inside <${parentInteractive?.tag}>`);
    }
    if (!selfClose) stack.push({ tag, interactive: isInteractive });
  }
});

test('focus return contract: focusReturnTarget restores focus to connected visible opener and falls back otherwise', () => {
  const opener = { isConnected: true, hidden: false, focused: false, focus() { this.focused = true; }, getClientRects: () => [1] };
  const hiddenOpener = { isConnected: true, hidden: true, focused: false, focus() { this.focused = true; }, getClientRects: () => [] };
  const disconnectedOpener = { isConnected: false, hidden: false, focused: false, focus() { this.focused = true; }, getClientRects: () => [1] };
  const fallback = { isConnected: true, hidden: false, focused: false, focus() { this.focused = true; }, getClientRects: () => [1] };

  focusReturnTarget(opener, fallback);
  assert.equal(opener.focused, true);

  fallback.focused = false;
  focusReturnTarget(hiddenOpener, fallback);
  assert.equal(hiddenOpener.focused, false);
  assert.equal(fallback.focused, true);

  fallback.focused = false;
  focusReturnTarget(disconnectedOpener, fallback);
  assert.equal(disconnectedOpener.focused, false);
  assert.equal(fallback.focused, true);
});

test('mobile nav state contract: narrow viewport toggles drawer and scrim without altering desktop sidebar state', () => {
  const store = new Map([['t3.sb', 'open']]);
  const makeNode = (hidden = false) => ({
    hidden,
    dataset: {},
    attrs: {},
    children: [],
    classList: { contains: () => false, toggle() {} },
    setAttribute(k, v) { this.attrs[k] = String(v); },
    addEventListener() {},
    replaceChildren(...n) { this.children = n; },
  });
  const els = new Map([
    ['#app', makeNode()],
    ['#scrim', makeNode(true)],
    ['#shelf', makeNode(true)],
    ['#shelf-count', makeNode()],
    ['#shelf-list', makeNode()],
    ['#project-groups', makeNode()],
    ['#sidebar', makeNode()],
    ['#sidebar .sb-scroll', makeNode()],
    ['#btn-sb-open', makeNode()],
    ['#btn-sb-collapse', makeNode()],
    ['#btn-kids', makeNode()],
    ['#btn-archived', makeNode()],
  ]);
  const view = createSidebarView({
    state: {
      projects: [], projectId: '', threads: [], threadId: null, detail: null,
      showArchived: false, showKids: false, kidsOpen: new Map(),
      collapsedProjects: new Set(), expandedProjects: new Set(),
      showEmpty: false, pending: new Map(), workspaceMeta: new Map(),
    },
    api: async () => [],
    ui: {
      $: (s) => els.get(s) || null,
      $$: () => [],
      h: () => makeNode(),
      ls: { get: (k, d) => (store.has(k) ? store.get(k) : d), set: (k, v) => store.set(k, String(v)) },
      iconEl: () => makeNode(),
      ibtn: () => makeNode(),
      provDot: () => makeNode(),
      provLabel: (p) => p,
      fmtAgo: () => '1m',
      cleanTitle: (t) => t,
      isNarrow: () => true,
      isBusy: () => false,
      toast: () => {},
      rafThrottle: (fn) => fn,
      debounce: (fn) => fn,
    },
    curThread: () => null,
    projectById: () => null,
    threadById: () => null,
    statusLabel: (s) => s,
    openThread: () => {},
    goHome: () => {},
    doc: { title: '', activeElement: null },
  });

  view.wireSidebar();
  assert.equal(els.get('#app').dataset.sb, 'open');
  view.toggleSidebar();
  assert.equal(els.get('#app').dataset.drawer, 'open');
  assert.equal(els.get('#scrim').hidden, false);
  assert.equal(els.get('#app').dataset.sb, 'open');

  els.get('#scrim').onclick();
  assert.equal(els.get('#app').dataset.drawer, 'closed');
  assert.equal(els.get('#scrim').hidden, true);
});

test('kindLetter classifies git porcelain two-char codes, leading spaces, and words accurately', () => {
  assert.equal(kindLetter(' D'), 'D');
  assert.equal(kindLetter('MD'), 'D');
  assert.equal(kindLetter('AD'), 'D');
  assert.equal(kindLetter('D '), 'D');
  assert.equal(kindLetter(' A'), 'A');
  assert.equal(kindLetter('AM'), 'A');
  assert.equal(kindLetter('??'), 'A');
  assert.equal(kindLetter(' C'), 'A');
  assert.equal(kindLetter('CM'), 'A');
  assert.equal(kindLetter(' R'), 'R');
  assert.equal(kindLetter('RM'), 'R');
  assert.equal(kindLetter(' M'), 'M');
  assert.equal(kindLetter('MM'), 'M');
  assert.equal(kindLetter('deleted'), 'D');
  assert.equal(kindLetter('added'), 'A');
  assert.equal(kindLetter('renamed'), 'R');
  assert.equal(kindLetter('copied'), 'A');
  assert.equal(kindLetter('modified'), 'M');
});
