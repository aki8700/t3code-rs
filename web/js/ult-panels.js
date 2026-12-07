import { mergeNotifications, nextWatermark, renderActivityBell } from './activity-bell.js';
import { applyOptimisticQueueAction, reconcileQueueWithServer, renderQueueTray } from './queue-tray.js';
import { renderCanvasPanel } from './canvas-panel.js';
import { renderMemoryPanel } from './memory-panel.js';
import { element } from './panel-dom.js';
import { TERMINAL_RUN } from './util.js';

const watermarkKey = 't3.notifWatermark';
const notificationEvents = new Set([
  'run_finished', 'pending_request', 'swarm_message', 'rate_limited', 'notice', 'swarm_updated',
]);
const normalizeQueue = (items) => items.map((item) => ({
  ...item, run_id: item.run_id ?? item.id, title: item.title ?? item.prompt_preview ?? item.id,
}));
const normalizeFrame = (frame) => ({ ...frame, id: frame.frame_id ?? frame.id });
const normalizeMemory = ({ entry, score }) => ({
  ...entry, title: entry.mem_key, updated_at: entry.last_accessed_at ?? entry.created_at, score,
});

export function createUltPanels({ api, storage, els, openThread, reportError }) {
  let session = null;
  let rail = null;
  let notifications = [];
  let bellOpen = false;
  let notificationRefresh;
  let notificationQueued = false;
  let notificationCursor = 0;
  const savedWatermark = Number(storage.get(watermarkKey, '0'));
  let watermark = Number.isSafeInteger(savedWatermark) && savedWatermark >= 0 ? savedWatermark : 0;

  function drawBell(focus = false) {
    const hadFocus = els.bell.contains?.(els.bell.ownerDocument.activeElement);
    renderActivityBell(els.bell, {
      items: notifications, watermarkSeq: watermark, open: bellOpen,
      onToggle: (open) => { bellOpen = open; drawBell(true); },
      onMarkRead: markRead,
      onSelectThread: (id) => {
        bellOpen = false;
        markRead(nextWatermark(notifications.filter((item) => item.thread_id === id), watermark));
        openThread(id);
      },
    });
    if (focus || hadFocus) els.bell.firstElementChild?.focus();
  }

  function markRead(seq) {
    watermark = seq;
    storage.set(watermarkKey, String(seq));
    drawBell();
  }

  function refreshNotifications() {
    if (notificationRefresh) {
      notificationQueued = true;
      return notificationRefresh;
    }
    notificationRefresh = (async () => {
      do {
        notificationQueued = false;
        const since = notificationCursor;
        try {
          const items = await api(`/api/notifications?since_seq=${since}&limit=100`);
          notifications = mergeNotifications(notifications, items);
          notificationCursor = nextWatermark(items, since);
          if (items.length) drawBell();
          if (items.length === 100 && notificationCursor > since) notificationQueued = true;
        } catch { /* Keep the last available notifications. */ }
      } while (notificationQueued);
    })().finally(() => { notificationRefresh = null; });
    return notificationRefresh;
  }

  function drawQueue(active) {
    els.queue.hidden = !active?.queue.items.length;
    if (els.queue.hidden) {
      els.queue.replaceChildren();
      return;
    }
    renderQueueTray(els.queue, {
      items: active.queue.items, disabled: active.queuePending,
      onPromote: (id) => actOnQueue(active, id, 'promote'),
      onToggleHold: (id, held) => actOnQueue(active, id, held ? 'hold' : 'unhold'),
      onWithdraw: (id) => actOnQueue(active, id, 'withdraw'),
    });
  }

  async function refreshQueue(active = session) {
    if (!active || active.queuePending) return;
    const request = ++active.queueRequest;
    const { epoch } = active.queue;
    try {
      const items = normalizeQueue(await api(`${active.path}/queue`));
      if (session !== active || request !== active.queueRequest) return;
      active.queue = reconcileQueueWithServer(active.queue, items, epoch);
      drawQueue(active);
    } catch { /* Keep the last available queue. */ }
  }

  async function actOnQueue(active, runId, action) {
    if (session !== active || active.queuePending) return;
    const previous = active.queue;
    const optimistic = applyOptimisticQueueAction(previous, { runId, action });
    if (optimistic === previous) return;
    active.queueRequest++;
    active.queuePending = true;
    active.queue = optimistic;
    drawQueue(active);
    try {
      const items = await api(`${active.path}/queue/${encodeURIComponent(runId)}/action`, {
        method: 'POST', json: { action },
      });
      active.queue = reconcileQueueWithServer(active.queue, normalizeQueue(items), optimistic.epoch);
    } catch {
      active.queue = { ...previous, epoch: optimistic.epoch };
      if (session === active) reportError('待機キューの操作に失敗しました');
    } finally {
      active.queuePending = false;
      if (session === active) drawQueue(active);
      // A snapshot also covers changes made by other clients during the mutation.
      if (session?.path === active.path) void refreshQueue();
    }
  }

  function drawCanvas(active) {
    if (!active?.frames.length) {
      els.canvas.replaceChildren();
      element(els.canvas, 'p', active?.canvasMessage ?? (active ? 'Canvas はありません' : 'スレッドを開くと Canvas を表示できます'));
      return;
    }
    const { frames, selection } = active;
    renderCanvasPanel(els.canvas, {
      frames: selection?.frame ? frames.map((frame) => frame.id === selection.id ? selection.frame : frame) : frames,
      selectedFrameId: selection?.frame?.id,
      onSelectFrame: (id) => selectCanvas(active, id),
      onDeleteFrame: (id) => deleteCanvas(active, id),
    });
  }

  async function refreshCanvas(active = session) {
    if (!active) return;
    const request = ++active.canvasRequest;
    try {
      const frames = (await api(`${active.path}/canvas`)).map(normalizeFrame);
      if (session !== active || request !== active.canvasRequest) return;
      active.canvasMessage = null;
      active.frames = frames;
      if (!frames.some(({ id }) => id === active.selectionRequest?.id)) active.selectionRequest = null;
      const selected = frames.find(({ id }) => id === active.selection?.id);
      if (!selected) active.selection = null;
      else if (active.selection.frame && selected.revision !== active.selection.frame.revision) {
        if (!active.selectionRequest) void selectCanvas(active, selected.id);
      }
      drawCanvas(active);
    } catch {
      if (session !== active || request !== active.canvasRequest || active.frames.length) return;
      active.canvasMessage = 'Canvas を読み込めませんでした';
      drawCanvas(active);
    }
  }

  async function selectCanvas(active, id) {
    if (session !== active) return;
    const selection = { id };
    active.selectionRequest = selection;
    try {
      const { frame, content } = await api(`${active.path}/canvas/${encodeURIComponent(id)}`);
      if (session !== active || active.selectionRequest !== selection) return;
      active.selection = { id, frame: { ...normalizeFrame(frame), content } };
      drawCanvas(active);
    } catch {
      if (session === active && active.selectionRequest === selection) reportError('Canvas の本文を読み込めませんでした');
    } finally {
      if (active.selectionRequest === selection) active.selectionRequest = null;
    }
  }

  async function deleteCanvas(active, id) {
    if (session !== active || active.deletions.has(id)) return;
    active.deletions.add(id);
    try {
      await api(`${active.path}/canvas/${encodeURIComponent(id)}`, { method: 'DELETE' });
      if (session?.path !== active.path) return;
      const current = session;
      current.canvasRequest++;
      current.frames = current.frames.filter((frame) => frame.id !== id);
      if (current.selection?.id === id) current.selection = null;
      if (current.selectionRequest?.id === id) current.selectionRequest = null;
      drawCanvas(current);
      void refreshCanvas(current);
    } catch {
      if (session === active) reportError('Canvas を削除できませんでした');
    } finally {
      active.deletions.delete(id);
    }
  }

  let memoryUpdate;
  let memoryRequest = 0;
  let memoryFilter = { query: '', kind: 'all' };

  async function refreshMemory(query = memoryFilter.query, kind = memoryFilter.kind) {
    memoryFilter = { query, kind };
    const request = ++memoryRequest;
    const params = new URLSearchParams({ limit: '50' });
    if (query.trim()) params.set('query', query.trim());
    if (kind !== 'all') params.set('kind', kind);
    try {
      const items = (await api(`/api/memory?${params}`)).map(normalizeMemory);
      if (request === memoryRequest) memoryUpdate(items);
    } catch {
      if (request === memoryRequest) memoryUpdate(null);
    }
  }

  async function mutateMemory(path, options) {
    try {
      await api(path, options);
      void refreshMemory();
      return true;
    } catch {
      reportError('長期記憶の操作に失敗しました');
      return false;
    }
  }

  function sync(threadId, nextRail) {
    const threadChanged = threadId !== (session?.id ?? null);
    if (threadChanged) {
      session = threadId ? {
        id: threadId, path: `/api/threads/${encodeURIComponent(threadId)}`,
        queue: { items: [], epoch: 0 }, queueRequest: 0, queuePending: false,
        frames: [], canvasRequest: 0, selection: null, selectionRequest: null, deletions: new Set(),
      } : null;
      drawQueue(session);
      void refreshQueue();
    }
    if (nextRail === 'canvas' && (threadChanged || rail !== nextRail)) {
      drawCanvas(session);
      void refreshCanvas();
    } else if (nextRail === 'memory' && rail !== nextRail) {
      memoryUpdate ??= renderMemoryPanel(els.memory, {
        entries: [], ...memoryFilter, onSearch: refreshMemory,
        onSave: (json) => mutateMemory('/api/memory', { method: 'POST', json }),
        onForget: (id) => mutateMemory(`/api/memory/${encodeURIComponent(id)}`, { method: 'DELETE' }),
      });
      void refreshMemory();
    } else if (threadChanged) {
      els.canvas.replaceChildren();
    }
    rail = nextRail;
  }

  function onEvent(event) {
    const finished = event.type === 'run_finished'
      || (event.type === 'run_status_changed' && TERMINAL_RUN.has(event.status));
    if (finished || notificationEvents.has(event.type)
        || (event.type === 'thread_status_changed' && event.status === 'rate-limited')) {
      void refreshNotifications();
    }
    if (session && event.thread_id === session.id) {
      if (finished || ['run_started', 'run_status_changed', 'thread_status_changed'].includes(event.type)) {
        void refreshQueue();
      }
      if (finished && rail === 'canvas') void refreshCanvas();
    }
  }

  drawBell();
  drawQueue(null);
  return { sync, onEvent, refreshNotifications, refreshQueue, closeBell: () => {
    if (!bellOpen) return false;
    bellOpen = false;
    drawBell();
    return true;
  } };
}
