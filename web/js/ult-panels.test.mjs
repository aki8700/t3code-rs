import assert from 'node:assert/strict';
import { test } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { makeContainer, nodes } from './panel-dom-test-fixture.mjs';
import { createUltPanels } from './ult-panels.js';

function setup(api, initialWatermark = '0') {
  const els = Object.fromEntries(['bell', 'queue', 'canvas', 'memory'].map((name) => [name, makeContainer()]));
  const settings = new Map([['t3.notifWatermark', initialWatermark]]);
  const calls = [];
  const errors = [];
  const threads = [];
  const panels = createUltPanels({
    api: async (path, options) => {
      calls.push([path, options]);
      return api(path, options);
    },
    storage: settings, els, openThread: (id) => threads.push(id), reportError: (text) => errors.push(text),
  });
  return { panels, els, settings, calls, threads, errors };
}

const find = (root, text) => nodes(root).find((node) => node.textContent === text);
const byTag = (root, tag) => nodes(root).find((node) => node.tagName === tag);
const click = (root, text) => find(root, text).dispatch('click');

test('notifications merge WS-triggered deltas, persist read state and open threads', async () => {
  const item = (seq, title) => ({ seq, title, thread_id: 'thread', dedupe_key: 'same', created_at: Date.now() });
  const { panels, els, settings, calls, threads } = setup((path) => {
    if (path.includes('since_seq=0')) return [item(2, '旧通知')];
    return [item(3, '新通知')];
  }, '2');

  await panels.refreshNotifications();
  click(els.bell, '通知');
  assert.ok(find(els.bell, '旧通知'));
  assert.equal(find(els.bell, 'すべて既読'), undefined);

  panels.onEvent({ type: 'pending_request' });
  await setImmediate();
  assert.deepEqual(calls.map(([path]) => path), [
    '/api/notifications?since_seq=0&limit=100', '/api/notifications?since_seq=2&limit=100',
  ]);
  assert.equal(find(els.bell, '旧通知'), undefined);
  click(els.bell, 'すべて既読');
  assert.equal(settings.get('t3.notifWatermark'), '3');
  click(els.bell, '新通知');
  assert.deepEqual(threads, ['thread']);
  assert.equal(els.bell.children[0].attributes.get('aria-expanded'), 'false');
});

test('notification startup catches up past the first 100 rows', async () => {
  const items = Array.from({ length: 101 }, (_, i) => ({
    seq: i + 1, title: `通知 ${i + 1}`, created_at: Date.now(),
  }));
  const { panels, els, calls } = setup((path) => {
    const since = Number(new URL(path, 'http://localhost').searchParams.get('since_seq'));
    return items.slice(since, since + 100);
  });
  await panels.refreshNotifications();
  assert.deepEqual(calls.map(([path]) => path), [
    '/api/notifications?since_seq=0&limit=100',
    '/api/notifications?since_seq=100&limit=100',
  ]);
  click(els.bell, '通知 (100)');
  assert.ok(find(els.bell, '通知 101'));
  assert.equal(find(els.bell, '通知 1'), undefined);
});

test('every notification event refreshes the feed, and failures keep the last snapshot', async () => {
  let fail = false;
  const { panels, els, calls } = setup(() => {
    if (fail) throw new Error('offline');
    return [{ seq: 1, title: '既存の通知', created_at: Date.now() }];
  });
  await panels.refreshNotifications();
  fail = true;
  for (const event of [
    { type: 'run_finished' }, { type: 'pending_request' }, { type: 'swarm_message' },
    { type: 'rate_limited' }, { type: 'notice' }, { type: 'swarm_updated' },
    { type: 'run_status_changed', status: 'completed' },
    { type: 'thread_status_changed', status: 'rate-limited' },
  ]) {
    panels.onEvent(event);
    await setImmediate();
    assert.equal(calls.at(-1)[0], '/api/notifications?since_seq=1&limit=100');
  }
  assert.equal(calls.length, 9);
  click(els.bell, '通知 (1)');
  assert.ok(find(els.bell, '既存の通知'));
});

test('queue shows normalized runs and reconciles an optimistic action with the server snapshot', async () => {
  const action = Promise.withResolvers();
  const queue = [{ id: 'run/1', prompt_preview: '依頼', held: false, priority: 0 }];
  const { panels, els, calls } = setup((path, options) => options ? action.promise : queue);
  panels.sync('thread/1', null);
  await setImmediate();
  assert.equal(els.queue.hidden, false);
  assert.ok(find(els.queue, '依頼'));
  click(els.queue, '保留');
  assert.deepEqual(calls, [
    ['/api/threads/thread%2F1/queue', undefined],
    ['/api/threads/thread%2F1/queue/run%2F1/action', { method: 'POST', json: { action: 'hold' } }],
  ]);
  assert.equal(find(els.queue, '再開').disabled, true);
  queue.splice(0, 1, { id: 'run/1', title: '更新後', held: true });
  action.resolve(queue);
  await setImmediate();
  assert.ok(find(els.queue, '更新後'));
  assert.equal(find(els.queue, '再開').disabled, false);
});

test('queue action failure restores the previous items, and old thread responses stay hidden', async () => {
  const oldList = Promise.withResolvers();
  const action = Promise.withResolvers();
  let reads = 0;
  const { panels, els, errors } = setup((path, options) => {
    if (options) return action.promise;
    if (path.includes('/new/')) return [];
    if (++reads === 1) return [{ id: 'run', title: '待機中' }];
    return oldList.promise;
  });
  panels.sync('old', null);
  await setImmediate();
  click(els.queue, '取消');
  assert.equal(els.queue.hidden, true);
  action.reject(new Error('offline'));
  await setImmediate();
  assert.ok(find(els.queue, '待機中'));
  assert.equal(errors.length, 1);
  panels.sync('new', null);
  oldList.resolve([{ id: 'run', title: '古い応答' }]);
  await setImmediate();
  assert.equal(els.queue.hidden, true);
  assert.equal(find(els.queue, '古い応答'), undefined);
});

test('Canvas selects normalized frames, fetches sandboxed content and deletes the selected frame', async () => {
  const frame = { frame_id: 'f/1', title: '成果物', revision: 1, mime_type: 'text/plain' };
  const frames = [frame];
  const { panels, els, calls } = setup((path, options) => {
    if (path.endsWith('/queue')) return [];
    if (path.endsWith('/canvas')) return frames;
    if (options?.method === 'DELETE') { frames.length = 0; return null; }
    return { frame, content: '<b>成果物の本文</b>' };
  });
  panels.sync('thread', 'canvas');
  await setImmediate();
  assert.equal(byTag(els.canvas, 'iframe'), undefined);
  click(els.canvas, '成果物');
  await setImmediate();
  const preview = byTag(els.canvas, 'iframe');
  assert.equal(preview.attributes.get('sandbox'), '');
  assert.match(preview.srcdoc, /&lt;b&gt;成果物の本文&lt;\/b&gt;/);
  click(els.canvas, '削除');
  await setImmediate();
  assert.deepEqual(calls.slice(1, 4), [
    ['/api/threads/thread/canvas', undefined],
    ['/api/threads/thread/canvas/f%2F1', undefined],
    ['/api/threads/thread/canvas/f%2F1', { method: 'DELETE' }],
  ]);
  assert.equal(byTag(els.canvas, 'iframe'), undefined);
  assert.ok(find(els.canvas, 'Canvas はありません'));
});

test('Canvas ignores a detail response from an old selection and displays list failures', async () => {
  const oldDetail = Promise.withResolvers();
  const frame = { frame_id: 'f', title: '前の成果物', revision: 1 };
  const { panels, els } = setup((path) => {
    if (path.endsWith('/queue')) return [];
    if (path === '/api/threads/old/canvas') return [frame];
    if (path === '/api/threads/old/canvas/f') return oldDetail.promise;
    throw new Error('offline');
  });
  panels.sync('old', 'canvas');
  await setImmediate();
  click(els.canvas, '前の成果物');
  panels.sync('new', 'canvas');
  oldDetail.resolve({ frame, content: 'old' });
  await setImmediate();
  assert.equal(byTag(els.canvas, 'iframe'), undefined);
  assert.ok(find(els.canvas, 'Canvas を読み込めませんでした'));
});

test('memory search keeps controls mounted, renders server hits and wires save and delete', async () => {
  const entry = { id: 'memo/1', kind: 'core', mem_key: 'alias', content: '<b>記憶</b>', created_at: 0 };
  const { panels, els, calls } = setup((_path, options) => {
    if (options?.method === 'POST') return entry;
    if (options?.method === 'DELETE') return null;
    return [{ entry, score: 0.9 }];
  });
  panels.sync(null, 'memory');
  await setImmediate();
  const search = byTag(els.memory, 'input');
  const kind = byTag(els.memory, 'select');
  search.value = ' aliases & terms ';
  search.dispatch('input');
  kind.value = 'core';
  kind.dispatch('change');
  await setImmediate();
  assert.equal(byTag(els.memory, 'input'), search);
  assert.ok(find(els.memory, '<b>記憶</b>'));
  assert.equal(calls.at(-1)[0], '/api/memory?limit=50&query=aliases+%26+terms&kind=core');
  const draft = byTag(els.memory, 'textarea');
  draft.value = ' 保存する内容 ';
  click(els.memory, '保存');
  await setImmediate();
  assert.equal(draft.value, '');
  click(els.memory, '忘れる');
  await setImmediate();
  assert.deepEqual(calls.filter(([, options]) => options), [
    ['/api/memory', { method: 'POST', json: { kind: 'core', content: '保存する内容' } }],
    ['/api/memory/memo%2F1', { method: 'DELETE' }],
  ]);
});

test('failed memory writes preserve the draft, and failed searches show an error', async () => {
  const { panels, els, errors } = setup(() => { throw new Error('offline'); });
  panels.sync(null, 'memory');
  await setImmediate();
  assert.ok(find(els.memory, '長期記憶を読み込めませんでした'));
  const draft = byTag(els.memory, 'textarea');
  draft.value = '保存待ち';
  click(els.memory, '保存');
  await setImmediate();
  assert.equal(draft.value, '保存待ち');
  assert.equal(errors.length, 1);
});
