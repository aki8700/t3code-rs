// Central UI state container for t3code-rs web UI (vanilla ES module).

const DEFAULT_STORAGE = {
  get: (_key, fallback = '') => fallback,
  json: (_key, fallback = null) => fallback,
};

/**
 * Builds the initial application state from storage and viewport dimensions.
 * Pure with respect to DOM globals when storage / viewportWidth are injected.
 */
export function createInitialState({
  storage = DEFAULT_STORAGE,
  viewportWidth = typeof globalThis.innerWidth === 'number' ? globalThis.innerWidth : 1280,
  loadShellHistory = () => [],
} = {}) {
  const savedRail = storage.get('t3.rail', null);
  let rail;
  if (savedRail === 'none' || savedRail === '') {
    rail = null;
  } else if (['context', 'diff', 'swarm'].includes(savedRail)) {
    rail = savedRail;
  } else {
    rail = viewportWidth > 1180 ? 'context' : null;
  }

  return {
    meta: null,
    pauseAll: false,
    providers: [],
    projects: [],
    projectId: storage.get('t3.project', ''),
    threads: [],
    showArchived: storage.get('t3.archived', '0') === '1',
    threadId: null,
    boardView: false,
    detail: null,           // { thread, runs, items, children, handoffs, attachments }
    live: new Map(),        // threadId -> { runId, assistant, reasoning }
    pending: new Map(),     // threadId -> PendingRequest[]
    showKids: storage.get('t3.kids', '0') === '1',
    kidsOpen: new Map(),
    collapsedProjects: new Set(storage.json('t3.pcollapsed', []) || []),
    expandedProjects: new Set(),
    showEmpty: storage.get('t3.pempty', '0') === '1',
    expandedMsgs: new Set(),
    loadingOlder: null,
    behavior: storage.get('t3.behavior', '') === 'queue' ? 'queue' : 'steer',
    atts: [],
    drafts: new Map(),
    compose: { sel: null, mode: 'approval-required', plan: false, isolation: 'shared', baseRef: '' },
    heroSel: storage.json('t3.sel', null),
    optimistic: [],
    stick: true,
    rail,
    swarms: new Map(),
    liveUsage: new Map(),
    diffStat: null,
    diffData: null,
    diffError: null,
    parentDiff: null,
    diffScope: storage.get('t3.diffScope', 'all') === 'latest' ? 'latest' : 'all',
    ignoreWs: storage.get('t3.ws', '1') !== '0',
    dbStats: null,
    usage: {
      days: 7, metric: 'cost', tab: 'model', hidden: new Set(),
      cache: new Map(), errors: new Map(), pending: new Map(), refreshing: new Set(), onchange: null,
    },
    limits: { data: null, error: '', pending: null, refreshing: false, redeeming: false, fetchedAt: 0, onchange: null },
    subscribed: new Set(),
    ws: null,
    wsOk: false,
    token: storage.get('t3.token', ''),
    theme: storage.get('t3.theme', 'system'),
    shellHistory: loadShellHistory(storage),
    workspaceMeta: new Map(),
  };
}

/**
 * Minimal Redux-style store.
 * Keeps `state` object identity stable via Object.assign so existing view modules
 * holding a reference to `S` stay synchronized while reducers remain pure.
 */
export function createStore(reducer, initialState) {
  if (typeof reducer !== 'function') {
    throw new TypeError('reducer must be a function');
  }
  let snapshot = initialState;
  const state = initialState;
  const listeners = new Set();

  function getState() {
    return state;
  }

  function dispatch(action) {
    if (!action || typeof action.type !== 'string') {
      throw new TypeError('action must be an object with a string type');
    }
    const prev = { ...snapshot };
    const next = reducer(prev, action);
    if (next && next !== prev) {
      snapshot = next;
      Object.assign(state, next);
      for (const listener of [...listeners]) {
        listener(state, action, prev);
      }
    }
    return state;
  }

  function subscribe(listener) {
    if (typeof listener !== 'function') {
      throw new TypeError('listener must be a function');
    }
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  }

  return { state, getState, dispatch, subscribe };
}
