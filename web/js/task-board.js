import { $, h } from './util.js';

const LANES = [
  ['todo', '未着手'],
  ['active', '対処中'],
  ['review', 'レビュー待ち'],
  ['done', '完了'],
];

export function githubLink(raw) {
  try {
    const url = new URL(raw);
    return url.protocol === 'https:' && url.hostname === 'github.com' && !url.username && !url.password ? url.href : null;
  } catch {
    return null;
  }
}

export function createTaskBoard({
  api,
  ui = {},
  doc = typeof document !== 'undefined' ? document : null,
  isActiveView = () => true,
  onBack = null,
  setIntervalFn = setInterval,
  now = () => Date.now(),
} = {}) {
  const $q = ui.$ || $;
  const hFn = ui.h || h;

  let cards = [];
  let lastRefresh = 0;
  let error = '';
  let wired = false;

  const filter = () => $q('#filter-board');
  const ownerFilter = () => $q('#filter-owner');
  const columns = () => $q('#task-columns');
  const status = () => $q('#board-status');
  const refresh = () => $q('#refresh-board');
  const github = () => $q('#github-board');

  function renderCard(card) {
    const url = githubLink(card.url);
    const title = url
      ? hFn('a', { href: url, target: '_blank', rel: 'noopener noreferrer', text: card.title })
      : hFn('span', { text: card.title });
    return hFn('li', { class: 'task-card' },
      hFn('div', { class: 'card-meta' }, hFn('span', { text: card.id }), hFn('span', { class: 'card-owner', text: card.owner })),
      hFn('h3', null, title));
  }

  function render() {
    const f = filter();
    const of = ownerFilter();
    const cols = columns();
    const st = status();
    if (!f || !of || !cols || !st) return;
    const search = f.value.trim().toLocaleLowerCase('ja');
    const shown = cards.filter((card) =>
      (!of.value || card.owner === of.value) &&
      `${card.id} ${card.title}`.toLocaleLowerCase('ja').includes(search));
    cols.replaceChildren(...LANES.map(([state, label]) => {
      const items = shown.filter((card) => card.state === state);
      const id = `task-lane-${state}`;
      return hFn('section', { class: 'task-lane', dataset: { state }, 'aria-labelledby': id },
        hFn('header', null, hFn('h2', { id, text: label }), hFn('span', { class: 'lane-count', text: String(items.length) })),
        items.length
          ? hFn('ul', { class: 'task-cards' }, items.map(renderCard))
          : hFn('p', { class: 'lane-empty', text: 'タスクはありません' }));
    }));
    st.textContent = error || `${shown.length} / ${cards.length} 件`;
  }

  async function load() {
    const btn = refresh();
    const st = status();
    const of = ownerFilter();
    const gh = github();
    if (!btn || !st || !of || !gh || btn.disabled) return;
    btn.disabled = true;
    st.textContent = '読み込み中…';
    try {
      const data = await api('/api/task-board');
      if (data?.configured === false) throw new Error('この T3 サーバーでタスクボードは設定されていません。');
      const selected = of.value;
      const owners = [...new Set((data.cards || []).map((card) => card.owner))].sort();
      of.replaceChildren(hFn('option', { value: '', text: 'すべて' }),
        ...owners.map((owner) => hFn('option', { value: owner, text: owner })));
      of.value = owners.includes(selected) ? selected : '';
      cards = data.cards || [];
      const link = githubLink(data.url);
      if (link) gh.href = link;
      else gh.removeAttribute('href');
      gh.hidden = !link;
      lastRefresh = now();
      error = '';
    } catch (failure) {
      const msg = failure?.status === 401
        ? 'T3 にログインしてから、もう一度開いてください。'
        : (failure?.message || 'タスクボードを取得できませんでした。');
      error = lastRefresh ? `${msg} 前回の取得結果を表示しています。` : msg;
    } finally {
      btn.disabled = false;
      render();
    }
  }

  function wire() {
    if (wired) return;
    wired = true;
    refresh()?.addEventListener('click', load);
    filter()?.addEventListener('input', render);
    ownerFilter()?.addEventListener('change', render);
    $q('#btn-board-back')?.addEventListener('click', () => onBack?.());
    doc?.addEventListener('visibilitychange', () => {
      if (!doc.hidden && isActiveView() && now() - lastRefresh >= 30_000) load();
    });
    setIntervalFn(() => {
      if (!doc?.hidden && isActiveView()) load();
    }, 30_000);
  }

  return { load, render, wire };
}
