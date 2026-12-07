import { button, element } from './panel-dom.js';

const dayMs = 86400000;
const kindLabels = new Map([
  ['core', '永続(Core)'],
  ['daily', '日次(Daily)'],
  ['note', 'メモ(Note)'],
]);

function updatedMs(entry) {
  const timestamp = entry.updated_at ?? entry.created_at;
  const value = typeof timestamp === 'number' ? timestamp : Date.parse(timestamp);
  return Number.isFinite(value) ? value : -Infinity;
}

export function computeDecayBadge(entry, nowMs, halfLifeDays = 7) {
  if (entry.kind === 'core') return { percent: 100, label: '永続' };
  const elapsedMs = Math.max(0, nowMs - updatedMs(entry));
  const percent = Math.round(100 * 2 ** (-elapsedMs / (dayMs * halfLifeDays)));
  const label = percent >= 75 ? '新鮮' : percent >= 25 ? '減衰中' : '古い';
  return { percent, label };
}

export function filterAndSortMemories(entries, { query = '', kind, includeSuperseded = false } = {}) {
  const term = query.trim().toLowerCase();
  return entries.filter((entry) => {
    if (!includeSuperseded && entry.superseded_by != null) return false;
    if (kind && kind !== 'all' && entry.kind !== kind) return false;
    return [entry.title, entry.content, entry.scope].some((value) =>
      String(value ?? '').toLowerCase().includes(term));
  }).sort((a, b) => updatedMs(b) - updatedMs(a));
}

export function groupMemoriesByScope(entries) {
  const groups = new Map();
  for (const entry of entries) {
    const scope = entry.scope ?? 'global';
    if (!groups.has(scope)) groups.set(scope, []);
    groups.get(scope).push(entry);
  }
  return groups;
}

export function renderMemoryPanel(container, { entries, query, kind, onSearch, onSave, onForget }) {
  container.replaceChildren();
  element(container, 'h2', '長期記憶');
  const search = element(container, 'input');
  search.type = 'search';
  search.value = query ?? '';
  search.setAttribute('aria-label', '記憶を検索');
  const select = element(container, 'select');
  select.setAttribute('aria-label', '記憶の種類');
  for (const [value, label] of [['all', 'すべて'], ...kindLabels]) {
    element(select, 'option', label).value = value;
  }
  select.value = kind || 'all';
  search.addEventListener('input', () => onSearch(search.value, select.value));
  select.addEventListener('change', () => onSearch(search.value, select.value));

  const draft = element(container, 'textarea');
  draft.setAttribute('aria-label', '記憶の内容');
  button(container, '保存', () => {
    const content = draft.value.trim();
    if (content) onSave({ kind: select.value === 'all' ? 'note' : select.value, content });
  });

  const now = Date.now();
  for (const [scope, group] of groupMemoriesByScope(filterAndSortMemories(entries, { query, kind }))) {
    element(container, 'h3', scope);
    const list = element(container, 'ul');
    for (const entry of group) {
      const row = element(list, 'li');
      element(row, 'span', kindLabels.get(entry.kind) ?? entry.kind);
      element(row, 'p', entry.content);
      const badge = computeDecayBadge(entry, now);
      element(row, 'span', entry.kind === 'core' ? badge.label : `${badge.label} ${badge.percent}%`);
      button(row, '忘れる', () => onForget(entry.id));
    }
  }
}
