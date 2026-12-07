import test from 'node:test';
import assert from 'node:assert/strict';
import { createInitialState, createStore } from './store.js';
import { reduce } from './reducer.js';

function makeStorage(entries = {}) {
  const map = new Map(Object.entries(entries));
  return {
    get(key, fallback = '') { return map.has(key) ? map.get(key) : fallback; },
    json(key, fallback = null) {
      if (!map.has(key)) return fallback;
      try { return JSON.parse(map.get(key)); } catch { return fallback; }
    },
  };
}

test('createInitialState hydrates persisted preferences and viewport rail default', () => {
  const storage = makeStorage({
    't3.project': 'proj-1',
    't3.archived': '1',
    't3.kids': '1',
    't3.pcollapsed': '["p-a"]',
    't3.behavior': 'queue',
    't3.diffScope': 'latest',
    't3.ws': '0',
    't3.theme': 'dark',
  });
  const wide = createInitialState({ storage, viewportWidth: 1440 });
  assert.equal(wide.projectId, 'proj-1');
  assert.equal(wide.showArchived, true);
  assert.equal(wide.showKids, true);
  assert.equal(wide.collapsedProjects.has('p-a'), true);
  assert.equal(wide.behavior, 'queue');
  assert.equal(wide.rail, 'context');
  assert.equal(wide.diffScope, 'latest');
  assert.equal(wide.ignoreWs, false);
  assert.equal(wide.theme, 'dark');
  assert.equal(wide.boardView, false);

  const narrow = createInitialState({ storage, viewportWidth: 900 });
  assert.equal(narrow.rail, null);

  const explicitNone = createInitialState({ storage: makeStorage({ 't3.rail': 'none' }), viewportWidth: 1600 });
  assert.equal(explicitNone.rail, null);
});

test('createStore dispatches through reducer, preserves state object identity, and notifies subscribers', () => {
  const initial = createInitialState({ viewportWidth: 1280 });
  const store = createStore(reduce, initial);
  const ref = store.getState();

  const seen = [];
  const unsub = store.subscribe((state, action) => {
    seen.push({ type: action.type, theme: state.theme, rail: state.rail });
  });

  store.dispatch({ type: 'SET_THEME', theme: 'light' });
  assert.equal(store.getState(), ref, 'state reference remains stable for legacy view modules');
  assert.equal(ref.theme, 'light');
  assert.equal(seen.length, 1);
  assert.deepEqual(seen[0], { type: 'SET_THEME', theme: 'light', rail: 'context' });

  // No-op action does not fire subscribers
  store.dispatch({ type: 'SET_THEME', theme: 'light' });
  store.dispatch({ type: 'UNKNOWN_ACTION' });
  assert.equal(seen.length, 1);

  unsub();
  store.dispatch({ type: 'SET_RAIL', rail: 'diff' });
  assert.equal(ref.rail, 'diff');
  assert.equal(seen.length, 1);
});

test('createStore validates reducer, listener, and action shape', () => {
  assert.throws(() => createStore(null, {}), TypeError);
  const store = createStore(reduce, createInitialState());
  assert.throws(() => store.subscribe(null), TypeError);
  assert.throws(() => store.dispatch(null), TypeError);
  assert.throws(() => store.dispatch({}), TypeError);
});

test('createStore preserves direct state mutations across subsequent dispatches', () => {
  const store = createStore(reduce, createInitialState());
  store.dispatch({ type: 'SET_COMPOSE', compose: { mode: 'approval-required' } });
  const state = store.getState();
  state.projects = [{ id: 'p1', title: 'Demo' }];
  state.threads = [{ id: 't1', title: 'Thread 1' }];

  store.dispatch({ type: 'SET_COMPOSE', compose: { mode: 'full-access' } });
  assert.deepEqual(store.getState().projects, [{ id: 'p1', title: 'Demo' }]);
  assert.deepEqual(store.getState().threads, [{ id: 't1', title: 'Thread 1' }]);
  assert.equal(store.getState().compose.mode, 'full-access');
});
