// Pure immutable state reducer for t3code-rs web UI (zero DOM / I/O).

const TERMINAL_RUN_STATUSES = new Set(['completed', 'failed', 'cancelled']);

function updateThreadStatus(state, threadId, status) {
  let changed = false;
  const threads = state.threads.map((t) => {
    if (t.id !== threadId || t.status === status) return t;
    changed = true;
    return { ...t, status };
  });

  let detail = state.detail;
  if (detail) {
    let nextThread = detail.thread;
    let nextChildren = detail.children;
    if (detail.thread?.id === threadId && detail.thread.status !== status) {
      nextThread = { ...detail.thread, status };
      changed = true;
    }
    if (Array.isArray(detail.children)) {
      let childChanged = false;
      const mapped = detail.children.map((c) => {
        if (c.id !== threadId || c.status === status) return c;
        childChanged = true;
        changed = true;
        return { ...c, status };
      });
      if (childChanged) nextChildren = mapped;
    }
    if (nextThread !== detail.thread || nextChildren !== detail.children) {
      detail = { ...detail, thread: nextThread, children: nextChildren };
    }
  }

  return changed ? { ...state, threads, detail } : state;
}

function upsertThread(state, thread) {
  if (!thread?.id) return state;
  const idx = state.threads.findIndex((t) => t.id === thread.id);
  const threads = idx >= 0
    ? state.threads.map((t, i) => (i === idx ? thread : t))
    : [...state.threads, thread];
  const detail = state.detail?.thread?.id === thread.id
    ? { ...state.detail, thread }
    : state.detail;
  return { ...state, threads, detail };
}

function setLive(state, threadId, entry) {
  const live = new Map(state.live);
  live.set(threadId, entry);
  return { ...state, live };
}

function clearLive(state, threadId, runId = null) {
  const cur = state.live.get(threadId);
  if (!cur) return state;
  if (runId && cur.runId && cur.runId !== runId) return state;
  const live = new Map(state.live);
  live.delete(threadId);
  return { ...state, live };
}

function setLiveUsage(state, threadId, usage) {
  const liveUsage = new Map(state.liveUsage);
  liveUsage.set(threadId, usage);
  return { ...state, liveUsage };
}

function clearLiveUsage(state, threadId, runId = null) {
  const cur = state.liveUsage.get(threadId);
  if (!cur) return state;
  if (runId && cur.runId && cur.runId !== runId) return state;
  const liveUsage = new Map(state.liveUsage);
  liveUsage.delete(threadId);
  return { ...state, liveUsage };
}

function putPendingRequest(state, request) {
  if (!request?.thread_id) return state;
  const existing = state.pending.get(request.thread_id) || [];
  if (existing.some((x) => x.id === request.id)) return state;
  const pending = new Map(state.pending);
  pending.set(request.thread_id, [...existing, request]);
  return { ...state, pending };
}

function clearPendingThread(state, threadId) {
  if (!state.pending.has(threadId)) return state;
  const pending = new Map(state.pending);
  pending.delete(threadId);
  return { ...state, pending };
}

function reduceWsEvent(state, m) {
  if (!m || typeof m.type !== 'string') return state;
  switch (m.type) {
    case 'hello':
      if (!state.meta) return state;
      return { ...state, meta: { ...state.meta, version: m.server_version } };
    case 'thread_status_changed':
      return updateThreadStatus(state, m.thread_id, m.status);
    case 'run_started': {
      let next = setLive(state, m.thread_id, { runId: m.run.id, assistant: '', reasoning: '' });
      next = clearLiveUsage(next, m.thread_id);
      next = updateThreadStatus(next, m.thread_id, 'running');
      if (m.thread_id === next.threadId && next.detail) {
        const runs = next.detail.runs || [];
        if (!runs.some((r) => r.id === m.run.id)) {
          next = { ...next, detail: { ...next.detail, runs: [...runs, m.run] } };
        }
      }
      return next;
    }
    case 'run_status_changed': {
      let next = state;
      if (next.detail?.runs?.some((r) => r.id === m.run_id)) {
        const runs = next.detail.runs.map((r) => (r.id === m.run_id ? { ...r, status: m.status } : r));
        next = { ...next, detail: { ...next.detail, runs } };
      }
      if (TERMINAL_RUN_STATUSES.has(m.status)) {
        next = clearLive(next, m.thread_id, m.run_id);
        next = clearLiveUsage(next, m.thread_id, m.run_id);
      }
      return next;
    }
    case 'run_usage_updated':
      return setLiveUsage(state, m.thread_id, {
        runId: m.run_id,
        context_tokens: Number(m.context_tokens) || 0,
        input_tokens: Number(m.input_tokens) || 0,
        output_tokens: Number(m.output_tokens) || 0,
        cache_read_tokens: Number(m.cache_read_tokens) || 0,
        cache_write_tokens: Number(m.cache_write_tokens) || 0,
      });
    case 'pending_request':
      return putPendingRequest(state, m.request);
    default:
      return state;
  }
}

/**
 * Pure reducer mapping (state, action) -> nextState.
 * Returns the original `state` reference when an action has no effect.
 */
export function reduce(state, action) {
  if (!action || typeof action.type !== 'string') return state;
  switch (action.type) {
    case 'INIT_META': {
      const next = { ...state };
      if ('meta' in action) next.meta = action.meta;
      if ('providers' in action) next.providers = Array.isArray(action.providers) ? action.providers : [];
      if ('providersPending' in action) next.providersPending = Boolean(action.providersPending);
      if ('pauseAll' in action) next.pauseAll = Boolean(action.pauseAll);
      if ('behavior' in action && action.behavior) next.behavior = action.behavior;
      return next;
    }
    case 'SET_PAUSE_ALL':
      return state.pauseAll === Boolean(action.paused) ? state : { ...state, pauseAll: Boolean(action.paused) };
    case 'SET_THEME':
      return state.theme === action.theme ? state : { ...state, theme: action.theme };
    case 'SET_TOKEN':
      return state.token === action.token ? state : { ...state, token: action.token };
    case 'SET_PROJECT':
      return state.projectId === action.projectId ? state : { ...state, projectId: action.projectId };
    case 'SET_PROJECTS':
      return { ...state, projects: Array.isArray(action.projects) ? action.projects : [] };
    case 'SET_THREADS':
      return { ...state, threads: Array.isArray(action.threads) ? action.threads : [] };
    case 'SET_RAIL':
      return state.rail === action.rail ? state : { ...state, rail: action.rail };
    case 'SET_DIFF_SCOPE': {
      const diffScope = action.diffScope === 'latest' ? 'latest' : 'all';
      return state.diffScope === diffScope ? state : { ...state, diffScope };
    }
    case 'SET_IGNORE_WS': {
      const ignoreWs = Boolean(action.ignoreWs);
      return state.ignoreWs === ignoreWs ? state : { ...state, ignoreWs };
    }
    case 'SET_STICK': {
      const stick = Boolean(action.stick);
      return state.stick === stick ? state : { ...state, stick };
    }
    case 'SET_SHOW_EMPTY': {
      const showEmpty = Boolean(action.showEmpty);
      return state.showEmpty === showEmpty ? state : { ...state, showEmpty };
    }
    case 'SET_COMPOSE':
      return { ...state, compose: { ...state.compose, ...action.compose } };
    case 'SET_COMPOSE_SEL': {
      const next = { ...state, compose: { ...state.compose, sel: action.sel } };
      if (action.updateHeroSel) next.heroSel = action.sel;
      return next;
    }
    case 'NAV_HOME': {
      const next = {
        ...state,
        threadId: null,
        boardView: false,
        detail: null,
        diffStat: null,
        diffData: null,
        diffError: null,
        parentDiff: null,
      };
      if (typeof action.projectId === 'string') next.projectId = action.projectId;
      if (action.compose) next.compose = action.compose;
      return next;
    }
    case 'NAV_BOARD':
      return {
        ...state,
        threadId: null,
        boardView: true,
        detail: null,
        diffStat: null,
        diffData: null,
        diffError: null,
        parentDiff: null,
      };
    case 'NAV_THREAD': {
      const switched = action.threadId !== state.threadId;
      if (!switched) {
        return { ...state, boardView: false, stick: true };
      }
      return {
        ...state,
        threadId: action.threadId,
        boardView: false,
        detail: null,
        diffStat: null,
        diffData: null,
        diffError: null,
        parentDiff: null,
        stick: true,
      };
    }
    case 'SET_DETAIL': {
      const d = action.detail;
      let next = { ...state, detail: d };
      if (d?.thread) {
        next = upsertThread(next, d.thread);
        if (d.thread.project_id) next = { ...next, projectId: d.thread.project_id };
      }
      if (action.composeSel) {
        next = { ...next, compose: { ...next.compose, sel: action.composeSel } };
      }
      return next;
    }
    case 'SET_THREAD_STATUS':
      return updateThreadStatus(state, action.threadId, action.status);
    case 'UPSERT_THREAD':
      return upsertThread(state, action.thread);
    case 'SET_LIVE':
      return setLive(state, action.threadId, action.entry);
    case 'CLEAR_LIVE':
      return clearLive(state, action.threadId, action.runId ?? null);
    case 'SET_LIVE_USAGE':
      return setLiveUsage(state, action.threadId, action.usage);
    case 'CLEAR_LIVE_USAGE':
      return clearLiveUsage(state, action.threadId, action.runId ?? null);
    case 'SET_PENDING_REQUEST':
      return putPendingRequest(state, action.request);
    case 'CLEAR_PENDING_THREAD':
      return clearPendingThread(state, action.threadId);
    case 'WS_EVENT':
      return reduceWsEvent(state, action.event);
    default:
      return state;
  }
}
