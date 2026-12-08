import test from 'node:test';
import assert from 'node:assert/strict';
import {
  normalizeDetail,
  keepOlderPages,
  safeMdFilename,
  threadFromHash,
  boardFromLocation,
  clearBufferedDeltasForWsEvent,
} from './effects.js';
import { createDeltaCoalescer } from './ui-guards.js';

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
