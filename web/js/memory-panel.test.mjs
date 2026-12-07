import assert from 'node:assert/strict';
import { test } from 'node:test';
import { makeContainer, nodes } from './panel-dom-test-fixture.mjs';
import { computeDecayBadge, filterAndSortMemories, groupMemoriesByScope, renderMemoryPanel } from './memory-panel.js';

test('memory badges preserve core and decay by half-life', () => {
  const day = 86400000;
  const entry = { kind: 'daily', updated_at: 0 };
  assert.deepEqual(computeDecayBadge({ kind: 'core' }, 35 * day), { percent: 100, label: '永続' });
  assert.deepEqual(computeDecayBadge(entry, 0), { percent: 100, label: '新鮮' });
  assert.deepEqual(computeDecayBadge(entry, 7 * day), { percent: 50, label: '減衰中' });
  assert.deepEqual(computeDecayBadge(entry, 21 * day), { percent: 13, label: '古い' });
  assert.equal(computeDecayBadge(entry, day, 1).percent, 50);
});

test('memory search filters by kind and supersession, sorts by time and groups by scope', () => {
  const entries = [
    { id: '1', kind: 'note', content: 'A needle', scope: 'project', updated_at: 1 },
    { id: '2', kind: 'note', content: 'Needle again', updated_at: 2 },
    { id: '3', kind: 'note', title: 'needle', updated_at: 3, superseded_by: '2' },
    { id: '4', kind: 'core', title: 'needle', updated_at: 4 },
  ];
  const matching = filterAndSortMemories(entries, { query: ' NEEdle ', kind: 'note' });
  assert.deepEqual(matching.map((entry) => entry.id), ['2', '1']);
  assert.deepEqual([...groupMemoriesByScope(matching)], [['global', [entries[1]]], ['project', [entries[0]]]]);
  assert.deepEqual(filterAndSortMemories(entries, { includeSuperseded: true }).map((entry) => entry.id), ['4', '3', '2', '1']);
});

test('memory panel renders literal content and forwards search, save and forget', () => {
  const root = makeContainer();
  const calls = [];
  renderMemoryPanel(root, {
    entries: [{ id: 'a', kind: 'note', content: '<b>memo</b>' }],
    query: '', kind: 'note',
    onSearch: (query, kind) => calls.push([query, kind]),
    onSave: (entry) => calls.push(entry),
    onForget: (id) => calls.push(id),
  });
  const all = nodes(root);
  assert.ok(all.some((node) => node.textContent === '<b>memo</b>'));
  const search = all.find((node) => node.tagName === 'input');
  search.value = 'memo';
  search.dispatch('input');
  all.find((node) => node.tagName === 'textarea').value = ' next ';
  all.find((node) => node.textContent === '保存').dispatch('click');
  all.find((node) => node.textContent === '忘れる').dispatch('click');
  assert.deepEqual(calls, [['memo', 'note'], { kind: 'note', content: 'next' }, 'a']);
});
