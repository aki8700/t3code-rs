import test from 'node:test';
import assert from 'node:assert/strict';
import { createReconnectReconciler } from './reconnect-reconcile.js';

function deferred() {
  let resolve;
  const promise = new Promise((done) => { resolve = done; });
  return { promise, resolve };
}

test('a newer reconnect snapshot supersedes an older in-flight snapshot', async () => {
  const oldRequest = deferred();
  const newRequest = deferred();
  const requests = [oldRequest, newRequest];
  const applied = [];
  const reconcile = createReconnectReconciler(
    () => requests.shift().promise,
    (snapshot) => applied.push(snapshot),
  );

  const oldSync = reconcile();
  const newSync = reconcile();
  newRequest.resolve({ pending_requests: [{ id: 'new' }] });
  assert.equal(await newSync, true);
  oldRequest.resolve({ pending_requests: [{ id: 'stale' }] });
  assert.equal(await oldSync, false);

  assert.deepEqual(applied, [{ pending_requests: [{ id: 'new' }] }]);
});
