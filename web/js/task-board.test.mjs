import test from 'node:test';
import assert from 'node:assert/strict';

function element() {
  return {
    nodeType: 1, value: '', href: '', disabled: false, hidden: false, children: [], listeners: new Map(), attributes: new Map(), dataset: {},
    addEventListener(name, callback) { this.listeners.set(name, callback); },
    append(...children) { this.children.push(...children); },
    replaceChildren(...children) { this.children = children; },
    setAttribute(name, value) { this.attributes.set(name, value); },
    removeAttribute(name) { this.attributes.delete(name); },
  };
}

test('manual and visible refresh recover after errors while hidden timer ticks do not fetch', async () => {
  const originalGlobals = Object.fromEntries(['document', 'navigator', 'localStorage', 'fetch', 'matchMedia', 'addEventListener'].map((key) =>
    [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
  const selectors = new Map(['#filter-board', '#filter-owner', '#task-columns', '#board-status', '#refresh-board', '#github-board']
    .map((selector) => [selector, element()]));
  const documentListeners = new Map();
  globalThis.document = {
    hidden: false,
    querySelector(selector) { return selectors.get(selector); },
    createElement(tag) { return Object.assign(element(), { tagName: tag }); },
    createTextNode(text) { return { nodeType: 3, textContent: text }; },
    addEventListener(name, callback) { documentListeners.set(name, callback); },
    documentElement: { dataset: {} },
  };
  globalThis.matchMedia = () => ({ matches: false, addEventListener() {} });
  globalThis.addEventListener = () => {};
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { platform: '', userAgent: '' } });
  globalThis.localStorage = { getItem() { return null; } };

  let timer;
  const originalInterval = globalThis.setInterval;
  globalThis.setInterval = (callback, delay) => { timer = { callback, delay }; return 1; };
  let calls = 0;
  const snapshot = { url: 'https://github.com/org/project/projects/1', cards: [
    { id: 'T3-18', state: 'active', owner: 'Codex', title: '更新確認', url: 'https://github.com/org/project/issues/18' },
    { id: 'T3-19', state: 'active', owner: 'Codex', title: '不正 URL', url: 'https://evil.example/issues/19' },
    { id: 'T3-20', state: 'active', owner: 'Codex', title: '認証情報付き URL', url: 'https://user:pass@github.com/org/project/issues/20' },
    { id: 'T3-21', state: 'active', owner: 'Codex', title: 'HTTP URL', url: 'http://github.com/org/project/issues/21' },
    { id: 'T3-22', state: 'active', owner: 'Codex', title: 'GitHub サブドメイン', url: 'https://docs.github.com/org/project/issues/22' },
  ] };
  globalThis.fetch = async () => {
    calls++;
    if (calls === 1 || calls === 3) return { status: 503, ok: false, async json() { return { error: '一時エラー' }; } };
    return { status: 200, ok: true, async json() { return snapshot; } };
  };

  try {
    await import(`./task-board.js?fixture=${Date.now()}`);
    assert.equal(globalThis.document.documentElement.dataset.theme, 'light');
    const flush = () => new Promise((resolve) => setTimeout(resolve, 0));
    await flush();
    const status = selectors.get('#board-status');
    assert.match(status.textContent, /一時エラー/);
    const github = selectors.get('#github-board');
    selectors.get('#refresh-board').listeners.get('click')();
    await flush();
    assert.equal(github.href, 'https://github.com/org/project/projects/1');
    const cardLinks = [];
    const visit = (node) => { if (node.tagName === 'a' && node.href) cardLinks.push(node.href); for (const child of node.children || []) visit(child); };
    visit(selectors.get('#task-columns'));
    assert.ok(cardLinks.includes('https://github.com/org/project/issues/18'));
    assert.equal(cardLinks.length, 1, 'only the HTTPS github.com URL is rendered as a link');
    assert.equal(cardLinks.some((href) => href.includes('evil.example') || href.includes('user:pass') || href.startsWith('http:') || href.includes('docs.github.com')), false);
    assert.equal(timer.delay, 30_000);

    document.hidden = true;
    timer.callback();
    await flush();
    assert.equal(calls, 2, 'hidden timer tick does not fetch');

    document.hidden = false;
    timer.callback();
    await flush();
    assert.equal(calls, 3);
    assert.match(status.textContent, /一時エラー/);
    timer.callback();
    await flush();
    assert.equal(calls, 4, 'visible timer retries after a failure');
    assert.equal(status.textContent, '5 / 5 件', 'successful retry clears the prior error');
  } finally {
    globalThis.setInterval = originalInterval;
    for (const [key, descriptor] of Object.entries(originalGlobals)) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else delete globalThis[key];
    }
  }
});
