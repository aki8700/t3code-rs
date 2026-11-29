import { $, h, ls, resolveTheme } from './util.js';

// Use the theme chosen in the main app; 'system' follows the OS.
const darkQuery = matchMedia('(prefers-color-scheme: dark)');
const applyTheme = () => { document.documentElement.dataset.theme = resolveTheme(ls.get('t3.theme', 'system'), darkQuery.matches); };
applyTheme();
darkQuery.addEventListener('change', applyTheme);
addEventListener('storage', (e) => { if (e.key === 't3.theme') applyTheme(); });

const lanes = [
  ['todo', '未着手'],
  ['active', '対処中'],
  ['review', 'レビュー待ち'],
  ['done', '完了'],
];

const filter = $('#filter-board');
const ownerFilter = $('#filter-owner');
const columns = $('#task-columns');
const status = $('#board-status');
const refresh = $('#refresh-board');
const drive = $('#drive-board');
let cards = [];
let lastRefresh = 0;
let error = '';

function driveLink(raw, host) {
  try {
    const url = new URL(raw);
    return url.protocol === 'https:' && url.hostname === host && !url.username && !url.password ? url.href : null;
  } catch {
    return null;
  }
}

function renderCard(card) {
  const url = driveLink(card.url, 'docs.google.com');
  const title = url
    ? h('a', { href: url, target: '_blank', rel: 'noopener noreferrer', text: card.title })
    : h('span', { text: card.title });
  return h('li', { class: 'task-card' },
    h('div', { class: 'card-meta' }, h('span', { text: card.id }), h('span', { class: 'card-owner', text: card.owner })),
    h('h3', null, title));
}

function render() {
  const search = filter.value.trim().toLocaleLowerCase('ja');
  const shown = cards.filter((card) =>
    (!ownerFilter.value || card.owner === ownerFilter.value) &&
    `${card.id} ${card.title}`.toLocaleLowerCase('ja').includes(search));
  columns.replaceChildren(...lanes.map(([state, label]) => {
    const items = shown.filter((card) => card.state === state);
    const id = `task-lane-${state}`;
    return h('section', { class: 'task-lane', dataset: { state }, 'aria-labelledby': id },
      h('header', null, h('h2', { id, text: label }), h('span', { class: 'lane-count', text: String(items.length) })),
      items.length
        ? h('ul', { class: 'task-cards' }, items.map(renderCard))
        : h('p', { class: 'lane-empty', text: 'タスクはありません' }));
  }));
  status.textContent = error || `${shown.length} / ${cards.length} 件`;
}

async function load() {
  if (refresh.disabled) return;
  refresh.disabled = true;
  status.textContent = '読み込み中…';
  try {
    const headers = {};
    const token = ls.get('t3.token', '');
    if (token) headers.Authorization = `Bearer ${token}`;
    const response = await fetch('/api/task-board', { headers, credentials: 'same-origin', cache: 'no-store' });
    if (response.status === 401) throw new Error('T3 にログインしてから、もう一度開いてください。');
    if (!response.ok) {
      const data = await response.json().catch(() => null);
      throw new Error(data?.error || 'タスクボードを取得できませんでした。');
    }
    const data = await response.json();
    if (data.configured === false) throw new Error('この T3 サーバーでタスクボードは設定されていません。');
    const selected = ownerFilter.value;
    const owners = [...new Set(data.cards.map((card) => card.owner))].sort();
    ownerFilter.replaceChildren(h('option', { value: '', text: 'すべて' }),
      ...owners.map((owner) => h('option', { value: owner, text: owner })));
    ownerFilter.value = owners.includes(selected) ? selected : '';
    cards = data.cards;
    const link = driveLink(data.url, 'drive.google.com');
    if (link) drive.href = link;
    else drive.removeAttribute('href');
    drive.hidden = !link;
    lastRefresh = Date.now();
    error = '';
  } catch (failure) {
    error = lastRefresh ? `${failure.message} 前回の取得結果を表示しています。` : failure.message;
  } finally {
    refresh.disabled = false;
    render();
  }
}

refresh.addEventListener('click', load);
filter.addEventListener('input', render);
ownerFilter.addEventListener('change', render);
document.addEventListener('visibilitychange', () => {
  if (!document.hidden && Date.now() - lastRefresh >= 30_000) load();
});
setInterval(() => {
  if (!document.hidden) load();
}, 30_000);
load();
