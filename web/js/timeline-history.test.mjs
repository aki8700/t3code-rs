import test from 'node:test';
import assert from 'node:assert/strict';
import { createFinishedHistory } from './timeline-history.js';

const item = (id, kind, payload = {}) => ({ id, kind, payload });

test('completed run keeps user/final messages outside the work fold and checkpoint/error notices at the tail', () => {
  const rendered = [];
  let folded = null;
  const appendItem = (it) => rendered.push(it.id);
  const appendFinished = createFinishedHistory({
    appendItem,
    workFold: (items, duration) => { folded = { items: items.map((it) => it.id), duration, build() {}, open: false }; return folded; },
    noticeType: (it) => it.payload.type || '',
    searchNotices: new Set(['web_search']),
    fileEntries: (payload) => payload.files || [],
    isStep: (it) => it.kind === 'tool_call' || it.payload.type === 'web_search',
    isErrorNotice: (payload) => payload.level === 'error',
    isKeptOpen: (id) => id === 'step',
  });
  const group = { children: [], append(node) { this.children.push(node); } };
  const items = [
    item('user', 'user_message'),
    item('step', 'tool_call'),
    item('search', 'system_notice', { type: 'web_search' }),
    item('answer', 'assistant_message'),
    item('checkpoint', 'system_notice', { type: 'checkpoint', files: [{ path: 'a' }] }),
    item('error', 'system_notice', { type: 'error', level: 'error' }),
  ];

  appendFinished(items, group, 900);

  assert.deepEqual(rendered, ['user', 'answer', 'checkpoint', 'error']);
  assert.deepEqual(folded.items, ['step', 'search']);
  assert.equal(folded.duration, 900);
  assert.equal(folded.open, true);
  assert.deepEqual(group.children, [folded]);
});

test('a run without work steps renders its messages directly', () => {
  const rendered = [];
  const appendFinished = createFinishedHistory({
    appendItem: (it) => rendered.push(it.id),
    workFold: () => assert.fail('unexpected fold'),
    noticeType: () => '', searchNotices: new Set(), fileEntries: () => [],
    isStep: () => false, isErrorNotice: () => false, isKeptOpen: () => false,
  });
  appendFinished([item('one', 'assistant_message'), item('two', 'assistant_message')], { append() {} }, 0);
  assert.deepEqual(rendered, ['one', 'two']);
});
