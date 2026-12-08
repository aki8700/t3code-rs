import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { createSwarmPanel } from './swarm-panel.js';

const deferred = () => {
  let resolve;
  const promise = new Promise((yes) => { resolve = yes; });
  return { promise, resolve };
};
const board = (id, seq) => ({ board_id: id, head_seq: seq, members: [], messages: [] });
function panelFor(state, api) {
  const noop = () => {};
  return createSwarmPanel({
    state, api, ui: {}, renderUi: noop, isMac: false,
    openThread: noop, setRail: noop, shownRail: () => null, syncSubscriptions: noop,
    renderRail: noop, closePopover: noop, closeDrawer: noop, openModal: noop,
    focusComposer: noop, overlay: () => false,
  });
}

describe('SwarmPanel request freshness', () => {
  it('drops a GET response after switching to another thread', async () => {
    const pending = deferred();
    const state = { threadId: 'thread-a', swarms: new Map() };
    const panel = panelFor(state, () => pending.promise);
    const request = panel.load('thread-a');

    state.threadId = 'thread-b';
    panel.activate('thread-b');
    pending.resolve(board('board-a', 1));
    await request;

    assert.equal(state.swarms.has('thread-a'), false);
  });

  it('keeps the newest GET when two refreshes resolve out of order', async () => {
    const first = deferred();
    const second = deferred();
    const replies = [first, second];
    const state = { threadId: 'thread-a', swarms: new Map() };
    const panel = panelFor(state, () => replies.shift().promise);
    const oldRequest = panel.load('thread-a');
    const newRequest = panel.load('thread-a');

    second.resolve(board('board-a', 9));
    await newRequest;
    first.resolve(board('board-a', 4));
    await oldRequest;

    assert.equal(state.swarms.get('thread-a').head_seq, 9);
  });

  it('ignores a GET superseded by a WebSocket snapshot', async () => {
    const pending = deferred();
    const state = { threadId: 'thread-a', swarms: new Map() };
    const panel = panelFor(state, () => pending.promise);
    const request = panel.load('thread-a');

    panel.push('thread-a', board('board-a', 12));
    pending.resolve(board('board-a', 8));
    await request;

    assert.equal(state.swarms.get('thread-a').head_seq, 12);
  });

  it('keeps a pushed worker status while first opening the worker thread', async () => {
    const pending = deferred();
    const state = { threadId: 'worker', swarms: new Map() };
    const panel = panelFor(state, () => pending.promise);
    const snapshot = (workerState) => ({
      ...board('board-a', 12),
      coordinator_thread_id: 'coordinator',
      members: [
        { thread_id: 'coordinator', role: 'coordinator' },
        { thread_id: 'worker', role: 'worker', state: workerState },
      ],
    });
    const request = panel.load('worker');

    panel.push('coordinator', snapshot('working'));
    pending.resolve(snapshot('waiting'));
    await request;

    assert.equal(panel.curBoard().members[1].state, 'working');
    assert.equal(state.swarms.get('coordinator'), panel.curBoard());
  });

  it('close does not focus hidden #btn-swarm when returnFocus is unavailable', () => {
    let focusedHidden = false;
    const panelEl = { contains: () => true };
    const btnSwarm = {
      isConnected: true,
      hidden: true,
      getClientRects: () => [],
      focus: () => { focusedHidden = true; },
    };
    const origDoc = globalThis.document;
    globalThis.document = { activeElement: { isConnected: false } };
    try {
      const panel = createSwarmPanel({
        state: { threadId: null, swarms: new Map() },
        api: async () => ({}),
        ui: { $: (s) => (s === '#swarm-panel' ? panelEl : s === '#btn-swarm' ? btnSwarm : null) },
        isMac: false,
        openThread: () => {},
        setRail: () => {},
        shownRail: () => 'swarm',
        syncSubscriptions: () => {},
        renderRail: () => {},
        closePopover: () => {},
        closeDrawer: () => {},
        openModal: () => {},
        focusComposer: () => {},
        overlay: () => false,
      });
      panel.close();
      assert.equal(focusedHidden, false);
    } finally {
      globalThis.document = origDoc;
    }
  });
});
