import test from 'node:test';
import assert from 'node:assert/strict';
import { createReconnectReconciler } from './reconnect-reconcile.js';

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((done, fail) => { resolve = done; reject = fail; });
  return { promise, resolve, reject };
}

function fakeTimers() {
  let nextId = 0;
  const timers = new Map();
  return {
    setTimeout(callback, delay) {
      const id = ++nextId;
      timers.set(id, { callback, delay });
      return id;
    },
    clearTimeout(id) { timers.delete(id); },
    get pending() { return [...timers.values()]; },
    fire() {
      const [id, timer] = timers.entries().next().value ?? [];
      assert.ok(timer, 'expected a scheduled retry');
      timers.delete(id);
      timer.callback();
      return timer.delay;
    },
  };
}

const tick = () => new Promise((resolve) => setImmediate(resolve));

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

test('a failed latest generation retries even when an older request later succeeds', async () => {
  const timers = fakeTimers();
  const first = deferred();
  const second = deferred();
  const third = deferred();
  const requests = [first, second, third];
  const applied = [];
  const reconcile = createReconnectReconciler(
    () => requests.shift().promise,
    (snapshot) => applied.push(snapshot),
    { setTimeout: timers.setTimeout, clearTimeout: timers.clearTimeout },
  );

  const oldSync = reconcile();
  const latestSync = reconcile();
  second.promise.catch(() => {});
  second.reject(new Error('temporary failure'));
  await tick();
  assert.equal(timers.pending.length, 1);
  first.resolve({ pending_requests: [{ id: 'stale' }] });
  await oldSync;
  timers.fire();
  third.resolve({ pending_requests: [{ id: 'current' }] });

  assert.equal(await latestSync, true);
  assert.deepEqual(applied, [{ pending_requests: [{ id: 'current' }] }]);
});

test('retries consecutive failures with capped delays until the current snapshot succeeds', async () => {
  const timers = fakeTimers();
  const first = deferred();
  const second = deferred();
  const third = deferred();
  const requests = [first, second, third];
  const applied = [];
  const reconcile = createReconnectReconciler(
    () => requests.shift().promise,
    (snapshot) => applied.push(snapshot),
    { setTimeout: timers.setTimeout, clearTimeout: timers.clearTimeout, retryDelayMs: 10, maxRetryDelayMs: 20 },
  );

  const sync = reconcile();
  first.reject(new Error('temporary failure'));
  await tick();
  assert.equal(timers.fire(), 10);
  second.reject(new Error('temporary failure'));
  await tick();
  assert.equal(timers.fire(), 20);
  third.resolve({ pending_requests: [{ id: 'ok' }] });
  assert.equal(await sync, true);
  assert.deepEqual(applied, [{ pending_requests: [{ id: 'ok' }] }]);
});

test('a reconnect cancels a scheduled retry from the previous generation', async () => {
  const timers = fakeTimers();
  const first = deferred();
  const second = deferred();
  const third = deferred();
  const requests = [first, second, third];
  const applied = [];
  const reconcile = createReconnectReconciler(
    () => requests.shift().promise,
    (snapshot) => applied.push(snapshot),
    { setTimeout: timers.setTimeout, clearTimeout: timers.clearTimeout },
  );

  const oldSync = reconcile();
  first.reject(new Error('temporary failure'));
  await tick();
  assert.equal(timers.pending.length, 1);
  const latestSync = reconcile();
  assert.equal(timers.pending.length, 0);
  second.resolve({ pending_requests: [{ id: 'latest' }] });
  assert.equal(await latestSync, true);
  timers.fire = () => assert.fail('superseded generation must not retry');
  third.resolve({ pending_requests: [{ id: 'old-retry' }] });
  assert.equal(await oldSync, false);
  assert.deepEqual(applied, [{ pending_requests: [{ id: 'latest' }] }]);
});
