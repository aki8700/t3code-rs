import test from 'node:test';
import assert from 'node:assert/strict';
import { createApiClient } from './api-client.js';
import { createTaskBoard } from './task-board.js';

function element(tag = 'div', attrs = {}, ...kids) {
  const a = attrs || {};
  const el = {
    nodeType: 1,
    tagName: tag.toLowerCase(),
    value: a.value || '',
    href: a.href || '',
    disabled: !!a.disabled,
    hidden: !!a.hidden,
    textContent: a.text || '',
    children: [],
    listeners: new Map(),
    attributes: new Map(),
    dataset: { ...(a.dataset || {}) },
    addEventListener(name, callback) { this.listeners.set(name, callback); },
    append(...children) { this.children.push(...children.flat().filter(Boolean)); },
    replaceChildren(...children) { this.children = children.flat().filter(Boolean); },
    setAttribute(name, value) { this.attributes.set(name, String(value)); },
    removeAttribute(name) { this.attributes.delete(name); },
  };
  el.append(...kids);
  return el;
}

test('manual and visible refresh recover after ApiError envelope errors while hidden timer ticks do not fetch', async () => {
  const selectors = new Map([
    ['#filter-board', element('input')],
    ['#filter-owner', element('select')],
    ['#task-columns', element('div')],
    ['#board-status', element('p')],
    ['#refresh-board', element('button')],
    ['#github-board', element('a')],
    ['#btn-board-back', element('button')],
  ]);
  const doc = {
    hidden: false,
    listeners: new Map(),
    addEventListener(name, callback) { this.listeners.set(name, callback); },
  };
  let timer;
  let calls = 0;
  let active = true;
  const snapshot = {
    url: 'https://github.com/org/project/projects/1',
    cards: [
      { id: 'T3-18', state: 'active', owner: 'Codex', title: '更新確認', url: 'https://github.com/org/project/issues/18' },
      { id: 'T3-19', state: 'active', owner: 'Codex', title: '不正 URL', url: 'https://evil.example/issues/19' },
      { id: 'T3-20', state: 'active', owner: 'Codex', title: '認証情報付き URL', url: 'https://user:pass@github.com/org/project/issues/20' },
      { id: 'T3-21', state: 'active', owner: 'Codex', title: 'HTTP URL', url: 'http://github.com/org/project/issues/21' },
      { id: 'T3-22', state: 'active', owner: 'Codex', title: 'GitHub サブドメイン', url: 'https://docs.github.com/org/project/issues/22' },
    ],
  };

  const { api } = createApiClient({
    getToken: () => 'tok',
    fetchImpl: async () => {
      calls++;
      if (calls === 1 || calls === 3) {
        return {
          ok: false,
          status: 503,
          statusText: 'Service Unavailable',
          headers: new Map([['content-type', 'application/json']]),
          async text() { return JSON.stringify({ error: { code: 'unavailable', message: '一時エラー' } }); },
        };
      }
      return {
        ok: true,
        status: 200,
        headers: { get: () => 'application/json' },
        async json() { return snapshot; },
      };
    },
  });

  const board = createTaskBoard({
    api,
    ui: { $: (sel) => selectors.get(sel) || null, h: element },
    doc,
    isActiveView: () => active,
    setIntervalFn: (callback, delay) => { timer = { callback, delay }; return 1; },
  });
  board.wire();
  await board.load();

  const status = selectors.get('#board-status');
  assert.match(status.textContent, /一時エラー/);
  const github = selectors.get('#github-board');
  await selectors.get('#refresh-board').listeners.get('click')();
  assert.equal(github.href, 'https://github.com/org/project/projects/1');

  const cardLinks = [];
  const visit = (node) => {
    if (node.tagName === 'a' && node.href) cardLinks.push(node.href);
    for (const child of node.children || []) visit(child);
  };
  visit(selectors.get('#task-columns'));
  assert.ok(cardLinks.includes('https://github.com/org/project/issues/18'));
  assert.equal(cardLinks.length, 1, 'only the HTTPS github.com URL is rendered as a link');
  assert.equal(cardLinks.some((href) => href.includes('evil.example') || href.includes('user:pass') || href.startsWith('http:') || href.includes('docs.github.com')), false);
  assert.equal(timer.delay, 30_000);

  doc.hidden = true;
  timer.callback();
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(calls, 2, 'hidden timer tick does not fetch');

  doc.hidden = false;
  active = false;
  timer.callback();
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(calls, 2, 'inactive view timer tick does not fetch');

  active = true;
  timer.callback();
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(calls, 3);
  assert.match(status.textContent, /一時エラー/);
  timer.callback();
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(calls, 4, 'visible timer retries after a failure');
  assert.equal(status.textContent, '5 / 5 件', 'successful retry clears the prior error');
});
