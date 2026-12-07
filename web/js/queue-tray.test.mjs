import assert from 'node:assert/strict';
import { test } from 'node:test';
import { makeContainer, nodes } from './panel-dom-test-fixture.mjs';
import { applyQueueSnapshot, applyOptimisticQueueAction, reconcileQueueWithServer, renderQueueTray } from './queue-tray.js';

test('optimistic queue actions update order and hold state without changing the snapshot', () => {
  const items = [{ run_id: 'a', held: false }, { run_id: 'b', held: true }];
  const initial = applyQueueSnapshot({ epoch: 0 }, items);
  const promoted = applyOptimisticQueueAction(initial, { runId: 'b', action: 'promote' });
  assert.deepEqual(promoted.items, [{ run_id: 'b', held: false }, items[0]]);
  const held = applyOptimisticQueueAction(promoted, { runId: 'b', action: 'hold' });
  assert.equal(held.items[0].held, true);
  const resumed = applyOptimisticQueueAction(held, { runId: 'b', action: 'unhold' });
  assert.equal(resumed.items[0].held, false);
  const withdrawn = applyOptimisticQueueAction(resumed, { runId: 'a', action: 'withdraw' });
  assert.deepEqual(withdrawn.items.map((item) => item.run_id), ['b']);
  assert.equal(withdrawn.epoch, 4);
  assert.deepEqual(initial.items, [{ run_id: 'a', held: false }, { run_id: 'b', held: true }]);
  assert.equal(applyOptimisticQueueAction(initial, { runId: 'missing', action: 'hold' }), initial);
});

test('server reconciliation skips responses older than the optimistic epoch', () => {
  const state = { items: [{ run_id: 'a' }], epoch: 2 };
  assert.equal(reconcileQueueWithServer(state, [], 1), state);
  assert.deepEqual(reconcileQueueWithServer(state, [], 2), { items: [], epoch: 2 });
  assert.deepEqual(reconcileQueueWithServer(state, [], 3), { items: [], epoch: 3 });
});

test('queue tray renders literal titles and sends the selected run and next hold state', () => {
  const root = makeContainer();
  const calls = [];
  renderQueueTray(root, {
    items: [{ run_id: 'a', title: '<b>run</b>', held: true }],
    onPromote: (id) => calls.push(['promote', id]),
    onToggleHold: (id, held) => calls.push(['hold', id, held]),
    onWithdraw: (id) => calls.push(['withdraw', id]),
  });
  assert.ok(nodes(root).some((node) => node.textContent === '<b>run</b>'));
  for (const label of ['先頭へ', '再開', '取消']) {
    nodes(root).find((node) => node.textContent === label).dispatch('click');
  }
  assert.deepEqual(calls, [['promote', 'a'], ['hold', 'a', false], ['withdraw', 'a']]);
});
