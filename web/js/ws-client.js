import { isBusy } from './util.js';
import { createDeltaCoalescer, createSeqTracker } from './ui-guards.js';

export function createWsClient({
  state,
  getCoordinatorThreadId,
  onEvent,
  onStatus,
  onOpen,
  onClose,
  onResync,
  onDeltaFlush,
  onMessageError = (e) => console.error('ws handler', e),
  scheduleFrame = (cb) => requestAnimationFrame(cb),
  getWsUrl = () => {
    const proto = location.protocol === 'https:' ? 'wss' : 'ws';
    return `${proto}://${location.host}/ws${state.token ? `?token=${encodeURIComponent(state.token)}` : ''}`;
  },
  createWebSocket = (url) => new WebSocket(url),
  wsOpenState = 1,
  wsConnectingState = 0,
  doc = typeof document !== 'undefined' ? document : null,
  win = typeof window !== 'undefined' ? window : null,
  setTimeoutFn = setTimeout,
  clearTimeoutFn = clearTimeout,
  setIntervalFn = setInterval,
  clearIntervalFn = clearInterval,
  random = Math.random,
} = {}) {
  let backoff = 500;
  let reconnectTimer = null;
  let pingTimer = null;

  const seqTracker = createSeqTracker();
  const deltaCoalescer = createDeltaCoalescer(scheduleFrame, (chunks) => onDeltaFlush?.(chunks));

  function wsSend(obj) {
    if (state.ws && state.ws.readyState === wsOpenState) {
      state.ws.send(JSON.stringify(obj));
    }
  }

  function syncSubscriptions() {
    const want = new Set();
    if (state.threadId) want.add(state.threadId);
    const coordinator = getCoordinatorThreadId?.();
    if (coordinator) want.add(coordinator);
    for (const t of state.threads) if (isBusy(t.status)) want.add(t.id);
    if (!state.wsOk) return;
    for (const id of want) {
      if (!state.subscribed.has(id)) {
        wsSend({ type: 'subscribe', thread_id: id });
        state.subscribed.add(id);
      }
    }
    for (const id of [...state.subscribed]) {
      if (!want.has(id)) {
        wsSend({ type: 'unsubscribe', thread_id: id });
        state.subscribed.delete(id);
      }
    }
  }

  function scheduleReconnect() {
    clearTimeoutFn(reconnectTimer);
    reconnectTimer = setTimeoutFn(connectWs, backoff + random() * 250);
    backoff = Math.min(backoff * 1.7, 10000);
  }

  function connectWs() {
    clearTimeoutFn(reconnectTimer);
    if (state.ws && (state.ws.readyState === wsOpenState || state.ws.readyState === wsConnectingState)) return;
    let ws;
    try {
      ws = createWebSocket(getWsUrl());
    } catch {
      scheduleReconnect();
      return;
    }
    state.ws = ws;
    onStatus?.('retry', '接続中…');
    ws.onopen = () => {
      if (state.ws !== ws) return;
      state.wsOk = true;
      backoff = 500;
      state.subscribed.clear();
      onStatus?.('ok', state.meta ? `接続済み · v${state.meta.version}` : '接続済み');
      onOpen?.();
      syncSubscriptions();
      clearIntervalFn(pingTimer);
      pingTimer = setIntervalFn(() => wsSend({ type: 'ping' }), 25000);
    };
    ws.onmessage = (ev) => {
      if (state.ws !== ws) return;
      let m;
      try {
        m = JSON.parse(ev.data);
      } catch {
        return;
      }
      try {
        if (m.type === 'hello') seqTracker.reset();
        else if (m.type === 'events_lost') onResync?.(m);
        else {
          const obs = seqTracker.observe(m.seq);
          if (obs.duplicate) return;
          if (obs.gap) onResync?.(m);
        }
        onEvent?.(m);
      } catch (e) {
        onMessageError?.(e);
      }
    };
    ws.onclose = () => {
      if (state.ws !== ws) return;
      state.wsOk = false;
      state.subscribed.clear();
      clearIntervalFn(pingTimer);
      onStatus?.('retry', `再接続中… (${(backoff / 1000).toFixed(1)}s)`);
      onClose?.();
      scheduleReconnect();
    };
    ws.onerror = () => {
      if (state.ws !== ws) return;
      try {
        ws.close();
      } catch { /* noop */ }
    };
  }

  function wireWsListeners() {
    doc?.addEventListener('visibilitychange', () => {
      if (!doc.hidden && !state.wsOk) {
        backoff = 500;
        connectWs();
      }
    });
    win?.addEventListener('online', () => {
      backoff = 500;
      connectWs();
    });
  }

  return {
    connectWs,
    wsSend,
    syncSubscriptions,
    scheduleReconnect,
    wireWsListeners,
    seqTracker,
    deltaCoalescer,
  };
}
