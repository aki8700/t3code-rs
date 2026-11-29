import test from 'node:test';
import assert from 'node:assert/strict';

function element() {
  return {
    value: '', disabled: false, hidden: false, children: [], listeners: new Map(), attributes: new Map(), dataset: {},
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
  const selectors = new Map(['#filter-board', '#filter-owner', '#task-columns', '#board-status', '#refresh-board', '#drive-board']
    .map((selector) => [selector, element()]));
  const documentListeners = new Map();
  globalThis.document = {
    hidden: false,
    querySelector(selector) { return selectors.get(selector); },
    createElement() { return element(); },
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
  const snapshot = { url: 'https://drive.google.com/board', cards: [{ id: 'T3-18', state: 'active', owner: 'Codex', title: '更新確認', url: '' }] };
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
    assert.equal(timer.delay, 30_000);

    selectors.get('#refresh-board').listeners.get('click')();
    await flush();
    assert.equal(calls, 2, 'manual refresh triggers a second request');
    assert.equal(status.textContent, '1 / 1 件', 'successful manual refresh clears the error');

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
    assert.equal(status.textContent, '1 / 1 件', 'successful retry clears the prior error');
  } finally {
    globalThis.setInterval = originalInterval;
    for (const [key, descriptor] of Object.entries(originalGlobals)) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else delete globalThis[key];
    }
  }
});
