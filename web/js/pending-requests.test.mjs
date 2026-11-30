import test from 'node:test';
import assert from 'node:assert/strict';
import { reconcilePending } from './pending-requests.js';

test('reconcilePending replaces stale requests with the authoritative snapshot', () => {
  const pending = new Map([
    ['without-session', [{ id: 'old-a' }]],
    ['with-session', [{ id: 'old-b' }]],
    ['other', [{ id: 'unrelated-old' }]],
  ]);

  reconcilePending(pending, [{ id: 'new', thread_id: 'with-session' }]);

  assert.equal(pending.has('without-session'), false);
  assert.deepEqual(pending.get('with-session'), [{ id: 'new', thread_id: 'with-session' }]);
  assert.equal(pending.has('other'), false);
});

test('reconcilePending accepts an empty authoritative snapshot', () => {
  const pending = new Map([['t1', [{ id: 'old' }]]]);
  reconcilePending(pending, []);
  assert.equal(pending.size, 0);
});

test('reconcilePending overlays WebSocket changes that arrive during the snapshot request', () => {
  const pending = new Map([['t1', [{ id: 'old', thread_id: 't1' }]]]);
  reconcilePending(pending, [], [
    { type: 'put', request: { id: 'new', thread_id: 't1' } },
  ]);
  assert.deepEqual(pending.get('t1'), [{ id: 'new', thread_id: 't1' }]);
});
