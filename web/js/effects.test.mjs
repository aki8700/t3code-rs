import test from 'node:test';
import assert from 'node:assert/strict';
import {
  normalizeDetail,
  keepOlderPages,
  safeMdFilename,
  threadFromHash,
  boardFromLocation,
} from './effects.js';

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

test('keepOlderPages keeps the runs and run costs of already loaded older pages', () => {
  const prev = {
    thread: { id: 't-1' },
    items: [{ id: 'i1', ordinal: 1, run_id: 'r1' }, { id: 'i3', ordinal: 3, run_id: 'r2' }],
    has_more: false,
    attachments: [],
    runs: [{ id: 'r1', ordinal: 1 }, { id: 'r2', ordinal: 2 }],
    context: { run_costs: { r1: 0.5, r2: 1 } },
  };
  const fresh = {
    thread: { id: 't-1' },
    items: [{ id: 'i3', ordinal: 3, run_id: 'r2' }, { id: 'i4', ordinal: 4, run_id: 'r3' }],
    has_more: true,
    attachments: [],
    runs: [{ id: 'r3', ordinal: 3 }, { id: 'r2', ordinal: 2, status: 'completed' }],
    context: { run_costs: { r3: 2 } },
  };
  const merged = keepOlderPages(fresh, prev);
  assert.deepEqual(merged.runs.map((r) => r.id), ['r1', 'r2', 'r3']);
  assert.equal(merged.runs[1].status, 'completed');
  assert.deepEqual(merged.context.run_costs, { r1: 0.5, r2: 1, r3: 2 });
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
