// ui-guards.js — pure, DOM-free guards for the t3code-rs web UI.
//
// Browser + Node compatible ES module: no DOM, no fetch, no timers of its
// own. app.js only wires these in; all decisions live here so they can be
// unit-tested with `node --test web/js/ui-guards.test.mjs`.

/**
 * Monotonic generation fence: guards async responses against a newer
 * request for the same scope (thread switch, reload, refresh).
 * `next(scope)` issues a strictly increasing token, `isCurrent(scope, token)`
 * is true only for the latest token, `invalidate(scope)` retires every token
 * issued so far for that scope.
 */
export function createGenerationFence() {
  const current = new Map(); // scope -> latest token (0 = none issued)
  return {
    next(scope) {
      const token = (current.get(scope) || 0) + 1;
      current.set(scope, token);
      return token;
    },
    isCurrent(scope, token) {
      // Token 0 means "none issued": it is never current.
      return Number.isInteger(token) && token > 0 && (current.get(scope) || 0) === token;
    },
    invalidate(scope) {
      current.set(scope, (current.get(scope) || 0) + 1);
    },
  };
}

/**
 * Coalesces many small chunks into one flush per animation frame.
 * `scheduleFrame(cb)` schedules `cb` (e.g. requestAnimationFrame in the
 * browser); `flush(chunks)` receives the buffered chunks in push order.
 * `clear()` drops all buffered chunks, `clearThread(threadId)` drops only
 * chunks for one thread, `clearChannel(threadId, channel)` drops only chunks
 * for one thread and channel, `flushNow()` flushes synchronously.
 */
export function createDeltaCoalescer(scheduleFrame, flush) {
  let buffer = [];
  let scheduled = false;
  const normalizeChannel = (channel) => (channel === 'reasoning' ? 'reasoning' : 'assistant');
  const drain = () => {
    scheduled = false;
    if (!buffer.length) return;
    const chunks = buffer;
    buffer = [];
    flush(chunks);
  };
  return {
    push(chunk) {
      buffer.push(chunk);
      if (scheduled) return;
      scheduled = true;
      scheduleFrame(drain);
    },
    clear() {
      buffer = [];
    },
    clearThread(threadId) {
      buffer = buffer.filter((c) => c?.threadId !== threadId);
    },
    clearChannel(threadId, channel) {
      const target = normalizeChannel(channel);
      buffer = buffer.filter((c) => !(c?.threadId === threadId && normalizeChannel(c.channel) === target));
    },
    flushNow() {
      if (!buffer.length) return;
      // A frame is already queued; drain() will find an empty buffer then.
      const chunks = buffer;
      buffer = [];
      flush(chunks);
    },
  };
}

/**
 * Decides whether an out-of-band notification may fire.
 * Suppresses a notification when the user is already looking at that thread
 * (visible + focused + activeThreadId matches), and suppresses a repeat of
 * the same (threadId, kind) within `dedupeWindowMs` (default 5000 ms).
 * Pure: all inputs come from the argument; `now` defaults to Date.now().
 */
export function createNotificationGate({ dedupeWindowMs = 5000 } = {}) {
  const lastShown = new Map(); // `${threadId}\0${kind}` -> ms timestamp
  return {
    shouldNotify({ visible, focused, activeThreadId, threadId, kind, now = Date.now() }) {
      if (visible && focused && activeThreadId != null && threadId != null && activeThreadId === threadId) return false;
      const key = `${threadId ?? ''}\0${kind ?? ''}`;
      const prev = lastShown.get(key);
      if (prev !== undefined && now - prev < dedupeWindowMs) return false;
      lastShown.set(key, now);
      return true;
    },
  };
}

/**
 * Tracks the server's monotonic per-message `seq` (Wave 2 / P0-1) so a
 * dropped WebSocket message is noticed and the client can resync.
 * `observe(seq)` returns `{ gap, duplicate }` (plus `missed` when a gap is
 * found); `reset()` clears the baseline, e.g. on `hello` after a reconnect.
 * Messages without a usable `seq` (legacy events) are ignored, so old
 * servers stay fully compatible.
 */
export function createSeqTracker() {
  let lastSeq = null; // null = no baseline yet
  return {
    observe(seq) {
      if (!Number.isInteger(seq) || seq <= 0) return { gap: false, duplicate: false };
      if (lastSeq === null) { lastSeq = seq; return { gap: false, duplicate: false }; }
      if (seq <= lastSeq) return { gap: false, duplicate: true };
      const prev = lastSeq;
      lastSeq = seq;
      if (seq > prev + 1) return { gap: true, duplicate: false, missed: seq - prev - 1 };
      return { gap: false, duplicate: false };
    },
    reset() {
      lastSeq = null;
    },
  };
}
