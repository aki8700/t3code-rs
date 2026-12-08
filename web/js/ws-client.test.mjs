import test from 'node:test';
import assert from 'node:assert/strict';
import { createWsClient } from './ws-client.js';

function makeEnv(overrides = {}) {
  const state = {
    meta: { version: '0.1.0' },
    token: 'tok 1',
    ws: null,
    wsOk: false,
    subscribed: new Set(),
    threadId: 't-active',
    threads: [
      { id: 't-active', status: 'idle' },
      { id: 't-busy', status: 'running' },
      { id: 't-idle', status: 'idle' },
    ],
  };
  const statuses = [];
  const events = [];
  const resyncs = [];
  const opens = [];
  const closes = [];
  const timeouts = [];
  const intervals = [];
  const sockets = [];
  const docListeners = new Map();
  const winListeners = new Map();

  const client = createWsClient({
    state,
    getCoordinatorThreadId: () => 't-coord',
    onEvent: (m) => events.push(m),
    onStatus: (kind, text) => statuses.push({ kind, text }),
    onOpen: () => opens.push(true),
    onClose: () => closes.push(true),
    onResync: (m) => resyncs.push(m),
    onDeltaFlush: overrides.onDeltaFlush || (() => {}),
    onMessageError: overrides.onMessageError || (() => {}),
    scheduleFrame: overrides.scheduleFrame || ((cb) => cb()),
    getWsUrl: () => `ws://localhost/ws?token=${encodeURIComponent(state.token)}`,
    createWebSocket: (url) => {
      const ws = {
        url,
        readyState: 0,
        sent: [],
        send(data) { this.sent.push(JSON.parse(data)); },
        close() { this.readyState = 3; this.onclose?.(); },
      };
      sockets.push(ws);
      return ws;
    },
    doc: {
      hidden: false,
      addEventListener(type, fn) { docListeners.set(type, fn); },
    },
    win: {
      addEventListener(type, fn) { winListeners.set(type, fn); },
    },
    setTimeoutFn: (fn, ms) => { const id = timeouts.length + 1; timeouts.push({ id, fn, ms }); return id; },
    clearTimeoutFn: () => {},
    setIntervalFn: (fn, ms) => { const id = intervals.length + 1; intervals.push({ id, fn, ms }); return id; },
    clearIntervalFn: () => {},
    random: () => 0,
    ...overrides,
  });

  return {
    state,
    client,
    statuses,
    events,
    resyncs,
    opens,
    closes,
    timeouts,
    intervals,
    sockets,
    docListeners,
    winListeners,
  };
}

test('connectWs sets status, syncs subscriptions on open, and sends periodic pings', () => {
  const env = makeEnv();
  env.client.connectWs();

  assert.equal(env.sockets.length, 1);
  assert.equal(env.sockets[0].url, 'ws://localhost/ws?token=tok%201');
  assert.deepEqual(env.statuses[0], { kind: 'retry', text: '接続中…' });

  const ws = env.sockets[0];
  ws.readyState = 1;
  ws.onopen();

  assert.equal(env.state.wsOk, true);
  assert.equal(env.opens.length, 1);
  assert.deepEqual(env.statuses[1], { kind: 'ok', text: '接続済み · v0.1.0' });
  assert.deepEqual(ws.sent, [
    { type: 'subscribe', thread_id: 't-active' },
    { type: 'subscribe', thread_id: 't-coord' },
    { type: 'subscribe', thread_id: 't-busy' },
  ]);
  assert.deepEqual([...env.state.subscribed], ['t-active', 't-coord', 't-busy']);

  // Unsubscribe removed threads and subscribe newly active threads
  env.state.threadId = 't-next';
  env.state.threads = [{ id: 't-next', status: 'idle' }];
  env.client.syncSubscriptions();
  assert.deepEqual(ws.sent.slice(3), [
    { type: 'subscribe', thread_id: 't-next' },
    { type: 'unsubscribe', thread_id: 't-active' },
    { type: 'unsubscribe', thread_id: 't-busy' },
  ]);

  assert.equal(env.intervals.length, 1);
  assert.equal(env.intervals[0].ms, 25000);
  env.intervals[0].fn();
  assert.deepEqual(ws.sent.at(-1), { type: 'ping' });
});

test('onclose clears subscriptions, updates status, and schedules exponential backoff', () => {
  const env = makeEnv();
  env.client.connectWs();
  const ws = env.sockets[0];
  ws.readyState = 1;
  ws.onopen();

  ws.close();
  assert.equal(env.state.wsOk, false);
  assert.equal(env.state.subscribed.size, 0);
  assert.equal(env.closes.length, 1);
  assert.deepEqual(env.statuses.at(-1), { kind: 'retry', text: '再接続中… (0.5s)' });
  assert.equal(env.timeouts[0].ms, 500);

  // Trigger reconnect attempt and fail again -> backoff grows by 1.7x
  env.timeouts[0].fn();
  assert.equal(env.sockets.length, 2);
  env.sockets[1].close();
  assert.equal(env.timeouts[1].ms, 850);

  // Reopen resets backoff back to 500ms
  env.timeouts[1].fn();
  env.sockets[2].readyState = 1;
  env.sockets[2].onopen();
  env.sockets[2].close();
  assert.equal(env.timeouts[2].ms, 500);
});

test('onmessage detects seq gaps and events_lost for resync, and resets on hello', () => {
  const env = makeEnv();
  env.client.connectWs();
  const ws = env.sockets[0];
  ws.readyState = 1;
  ws.onopen();

  ws.onmessage({ data: 'not-json' });
  assert.equal(env.events.length, 0);

  ws.onmessage({ data: JSON.stringify({ type: 'hello', server_version: '0.1.0' }) });
  ws.onmessage({ data: JSON.stringify({ type: 'delta', seq: 1 }) });
  ws.onmessage({ data: JSON.stringify({ type: 'delta', seq: 2 }) });
  assert.equal(env.resyncs.length, 0);

  // Seq gap (2 -> 4) triggers onResync
  ws.onmessage({ data: JSON.stringify({ type: 'delta', seq: 4 }) });
  assert.equal(env.resyncs.length, 1);
  assert.equal(env.resyncs[0].seq, 4);

  // Explicit events_lost triggers onResync
  ws.onmessage({ data: JSON.stringify({ type: 'events_lost' }) });
  assert.equal(env.resyncs.length, 2);
  assert.equal(env.resyncs[1].type, 'events_lost');

  // Reconnect hello resets seqTracker so seq: 1 is not treated as duplicate/gap
  ws.onmessage({ data: JSON.stringify({ type: 'hello' }) });
  ws.onmessage({ data: JSON.stringify({ type: 'delta', seq: 1 }) });
  assert.equal(env.resyncs.length, 2);
});

test('wireWsListeners reconnects on visibilitychange and online events', () => {
  const env = makeEnv();
  env.client.wireWsListeners();

  env.winListeners.get('online')();
  assert.equal(env.sockets.length, 1);

  env.sockets[0].readyState = 3;
  env.state.wsOk = false;
  env.docListeners.get('visibilitychange')();
  assert.equal(env.sockets.length, 2);
});

test('deltaCoalescer buffers chunks per frame and clears on demand', () => {
  const flushed = [];
  let queued = null;
  const env = makeEnv({
    scheduleFrame: (cb) => { queued = cb; },
    onDeltaFlush: (chunks) => flushed.push(chunks),
  });

  env.client.deltaCoalescer.push({ threadId: 't1', text: 'a' });
  env.client.deltaCoalescer.push({ threadId: 't1', text: 'b' });
  assert.equal(flushed.length, 0);
  queued();
  assert.deepEqual(flushed, [[
    { threadId: 't1', text: 'a' },
    { threadId: 't1', text: 'b' },
  ]]);

  env.client.deltaCoalescer.push({ threadId: 't1', text: 'c' });
  env.client.deltaCoalescer.clear();
  queued();
  assert.equal(flushed.length, 1);
});

test('stale WebSocket handlers are ignored after a newer connection replaces state.ws', () => {
  const env = makeEnv();
  env.client.connectWs();
  const ws1 = env.sockets[0];
  ws1.readyState = 1;
  ws1.onopen();

  // Simulate a new connection taking over before ws1 fires delayed events
  ws1.readyState = 3;
  env.client.connectWs();
  const ws2 = env.sockets[1];
  ws2.readyState = 1;
  ws2.onopen();

  const statusesBefore = env.statuses.length;
  const eventsBefore = env.events.length;
  const closesBefore = env.closes.length;
  const timeoutsBefore = env.timeouts.length;

  ws1.onopen();
  ws1.onmessage({ data: JSON.stringify({ type: 'delta', seq: 1 }) });
  ws1.onerror();
  ws1.onclose();

  assert.equal(env.state.ws, ws2);
  assert.equal(env.state.wsOk, true);
  assert.equal(env.state.subscribed.size, 3);
  assert.equal(env.statuses.length, statusesBefore);
  assert.equal(env.events.length, eventsBefore);
  assert.equal(env.closes.length, closesBefore);
  assert.equal(env.timeouts.length, timeoutsBefore);
});

test('onmessage drops duplicate seq events without dispatching onEvent', () => {
  const env = makeEnv();
  env.client.connectWs();
  const ws = env.sockets[0];
  ws.readyState = 1;
  ws.onopen();

  ws.onmessage({ data: JSON.stringify({ type: 'hello' }) });
  ws.onmessage({ data: JSON.stringify({ type: 'delta', seq: 1, text: 'a' }) });
  ws.onmessage({ data: JSON.stringify({ type: 'delta', seq: 2, text: 'b' }) });
  ws.onmessage({ data: JSON.stringify({ type: 'delta', seq: 2, text: 'dup-same' }) });
  ws.onmessage({ data: JSON.stringify({ type: 'delta', seq: 1, text: 'dup-older' }) });
  ws.onmessage({ data: JSON.stringify({ type: 'delta', seq: 3, text: 'c' }) });

  assert.deepEqual(
    env.events.filter((e) => e.type === 'delta').map((e) => [e.seq, e.text]),
    [[1, 'a'], [2, 'b'], [3, 'c']],
  );
  assert.equal(env.resyncs.length, 0);
});
