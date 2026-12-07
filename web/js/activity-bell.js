import { button, element } from './panel-dom.js';

export function mergeNotifications(existing, incoming, maxItems = 100) {
  const byKey = new Map();
  for (const item of [...existing, ...incoming]) {
    const key = item.dedupe_key ?? item.seq;
    if (!byKey.has(key) || item.seq >= byKey.get(key).seq) byKey.set(key, item);
  }
  return [...byKey.values()].sort((a, b) => b.seq - a.seq).slice(0, Math.max(0, maxItems));
}

export function unreadNotifications(items, watermarkSeq, nowMs, catchUpMs = 86400000) {
  return items.filter((item) => {
    const createdMs = typeof item.created_at === 'number' ? item.created_at : Date.parse(item.created_at);
    return item.seq > watermarkSeq && createdMs >= nowMs - catchUpMs;
  });
}

export function nextWatermark(items, currentWatermark) {
  return items.reduce((seq, item) => Math.max(seq, item.seq), currentWatermark);
}

export function shouldShowDesktopAlert({ isFocused, activeThreadId, itemThreadId, muted }) {
  return !muted && (!isFocused || !itemThreadId || activeThreadId !== itemThreadId);
}

export function renderActivityBell(container, { items, watermarkSeq, open, onToggle, onMarkRead, onSelectThread }) {
  container.replaceChildren();
  const count = unreadNotifications(items, watermarkSeq, Date.now()).length;
  const toggle = button(container, count ? `通知 (${count})` : '通知', () => onToggle(!open));
  toggle.className = 'tbtn';
  toggle.setAttribute('aria-expanded', String(open));
  if (!open) return;

  const menu = element(container, 'div');
  menu.className = 'activity-bell-menu';
  if (count) button(menu, 'すべて既読', () => onMarkRead(nextWatermark(items, watermarkSeq)));
  const list = element(menu, 'ul');
  for (const item of items) {
    const row = element(list, 'li');
    const label = item.title ?? item.message ?? '通知';
    if (item.thread_id) button(row, label, () => onSelectThread(item.thread_id));
    else element(row, 'span', label);
    if (item.body) element(row, 'p', item.body);
  }
}
