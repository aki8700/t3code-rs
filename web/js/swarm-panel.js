import {
  bareName, normalizeBoard, swarmWorkers, swarmCounts, swarmSummaryText, swarmPillLabel,
} from './thread-helpers.js';

const SWARM_STATE = { working: '稼働中', waiting: '待機', killed: '終了' };

/** Owns Swarm snapshots, request freshness, panel rendering, and user actions. */
export function createSwarmPanel({ state, api, ui, isMac, openThread, setRail, shownRail, syncSubscriptions,
  renderRail, closePopover, closeDrawer, openModal, focusComposer, overlay, renderUi = null, }) {
  const { $, $$, h, ibtn, fmtAgo, provDot, provLabel, toast } = ui;
  const pushes = new Map();
  const loads = new Map();
  const drafts = new Map();
  const killing = new Set();
  let activeGeneration = 0;
  let posting = false;
  let shownBoard = null;
  let returnFocus = null;
  let rosterSig = '';
  let stick = true;

  const curBoard = () => (state.threadId && state.swarms.get(state.threadId)) || null;
  const active = (threadId, generation) => state.threadId === threadId && activeGeneration === generation;
  const renderPanel = () => {
    const b = curBoard();
    const hadFocus = $('#swarm-panel').contains(document.activeElement);
    renderPill(b);
    renderRail();
    syncSubscriptions();
    if (!b) { if (hadFocus) focusComposer(); return; }

    const input = $('#swarm-input');
    if (shownBoard !== b.board_id) {
      shownBoard = b.board_id; rosterSig = ''; stick = true;
      $('#swarm-feed').replaceChildren();
      input.value = drafts.get(b.board_id) || '';
    }
    const workers = swarmWorkers(b);
    const counts = swarmCounts(b);
    const title = $('#swarm-title');
    title.textContent = b.title || 'Swarm ボード'; title.title = title.textContent;
    const sum = swarmSummaryText(counts);
    if ($('#swarm-sum').textContent !== sum) $('#swarm-sum').textContent = sum;
    $('#swarm-head-seq').textContent = b.head_seq ? `#${b.head_seq}` : '';
    const sig = JSON.stringify([state.threadId, workers.map((m) => [m.name, m.thread_id, m.provider, m.model, m.effort, m.state, m.role])]);
    if (sig !== rosterSig) {
      rosterSig = sig;
      const list = $('#swarm-roster');
      const focused = list.contains(document.activeElement) ? document.activeElement.dataset.fk : null;
      list.replaceChildren(...(workers.length ? workers.map((m) => swarmCard(b, m)) : [h('li', { class: 'sw-empty', text: 'ワーカーはまだいません' })]));
      if (focused) ($(`[data-fk="${CSS.escape(focused)}"]:not(:disabled)`, list) || $('#btn-swarm-close')).focus();
    }
    renderFeed(b);
    syncSend();
  };
  const render = () => renderPanel();
  const renderAfterStore = () => { if (renderUi) renderUi(); else renderPanel(); };

  function store(threadId, board, { pushed = false } = {}) {
    const updates = new Map();
    if (board) {
      const coordinator = board.coordinator_thread_id || threadId;
      const previous = state.swarms.get(coordinator);
      if (previous?.board_id === board.board_id && board.head_seq < previous.head_seq) return;
      for (const [id, cached] of state.swarms) {
        if (cached.board_id === board.board_id) updates.set(id, null);
      }
      updates.set(coordinator, board);
      for (const member of board.members) {
        if (member.thread_id) updates.set(member.thread_id, board);
      }
    }
    updates.set(threadId, board);
    for (const [id, snapshot] of updates) {
      if (pushed) pushes.set(id, (pushes.get(id) || 0) + 1);
      if (snapshot) state.swarms.set(id, snapshot); else state.swarms.delete(id);
    }
    if (updates.has(state.threadId)) renderAfterStore();
  }
  function push(threadId, raw) {
    store(threadId, normalizeBoard(raw), { pushed: true });
  }
  async function load(threadId, { manual = false } = {}) {
    if (threadId !== state.threadId) return;
    const generation = activeGeneration;
    const loadId = (loads.get(threadId) || 0) + 1;
    loads.set(threadId, loadId);
    const pushId = pushes.get(threadId) || 0;
    try {
      const response = await api(`/api/threads/${threadId}/swarm`);
      if (!active(threadId, generation) || loads.get(threadId) !== loadId || (pushes.get(threadId) || 0) !== pushId) return;
      store(threadId, normalizeBoard(response));
    } catch (e) {
      if (active(threadId, generation) && manual) toast(`Swarm ボードを取得できません: ${e.message}`, 'err');
    }
  }
  async function post(path, json) {
    const threadId = state.threadId;
    const generation = activeGeneration;
    const board = curBoard();
    if (!board) return;
    const pushId = pushes.get(threadId) || 0;
    const next = normalizeBoard(await api(`/api/threads/${board.coordinator_thread_id}/swarm/${path}`, { method: 'POST', json }));
    if (!active(threadId, generation)) return;
    const raced = (pushes.get(threadId) || 0) !== pushId && next?.head_seq <= (state.swarms.get(threadId)?.head_seq ?? -1);
    if (!next || raced) load(threadId); else push(threadId, next);
  }
  function renderPill(b) {
    const btn = $('#btn-swarm');
    btn.hidden = !b;
    if (!b) return;
    const counts = swarmCounts(b);
    $('.swarm-count', btn).textContent = String(counts.alive);
    $('.pulse', btn).hidden = !counts.working;
    const label = swarmPillLabel(counts, isMac);
    btn.title = label; btn.setAttribute('aria-label', label);
  }
  function swarmCard(b, m) {
    const name = bareName(m.name);
    const stateName = Object.hasOwn(SWARM_STATE, m.state) ? m.state : 'waiting';
    const here = m.thread_id === state.threadId;
    const open = ibtn('open', here ? `@${name} のスレッドを表示中` : `@${name} のスレッドを開く`, () => {
      if (overlay()) setRail(null);
      openThread(m.thread_id);
    }, 'sm sw-open');
    open.disabled = !m.thread_id || here;
    open.dataset.fk = `open:${name}`;
    const stop = ibtn('stop', stateName === 'killed' ? `@${name} は終了しています` : `@${name} を停止`, () => confirmKill(name), 'sm sw-stop');
    stop.disabled = stateName === 'killed' || killing.has(`${b.board_id}:${name}`);
    stop.dataset.fk = `stop:${name}`;
    return h('li', { class: `sw-card s-${stateName}`, dataset: { worker: name } },
      h('div', { class: 'sw-row' }, provDot(m.provider, stateName === 'working' ? 'live' : ''),
        h('span', { class: 'sw-name', title: `@${name}`, text: `@${name}` }),
        h('span', { class: `sw-state s-${stateName}` }, stateName === 'working' ? h('span', { class: 'pulse', 'aria-hidden': 'true' }) : null, SWARM_STATE[stateName]),
        h('span', { class: 'grow' }), open, stop),
      h('div', { class: 'sw-meta' },
        h('span', { class: 'sbadge', title: `${provLabel(m.provider)} / ${m.model || ''}`, text: m.model || provLabel(m.provider) }),
        m.effort ? h('span', { class: 'sbadge', title: 'effort', text: m.effort }) : null,
        m.role && m.role !== 'worker' ? h('span', { class: 'sbadge zip', text: m.role }) : null));
  }
  function confirmKill(name) {
    const board = curBoard(); if (!board) return;
    openModal('ワーカーを停止', (body, close) => {
      const cancel = h('button', { type: 'button', class: 'btn', text: 'キャンセル', onclick: close });
      body.append(h('div', { class: 'form' }, h('p', { text: `@${name} を停止しますか？ 実行中の作業は中断されます。` }),
        h('div', { class: 'actions' }, cancel,
          h('button', { type: 'button', class: 'btn danger-ghost', id: 'btn-swarm-kill-ok', text: '停止する', onclick: () => { close(); killWorker(board.board_id, name); } }))));
      setTimeout(() => cancel.focus(), 0);
    }, { cls: 'form-modal confirm-modal' });
  }
  async function killWorker(boardId, name) {
    if (curBoard()?.board_id !== boardId) return;
    const key = `${boardId}:${name}`;
    const redraw = () => { rosterSig = ''; render(); };
    killing.add(key); redraw();
    try { await post(`workers/${encodeURIComponent(name)}/kill`); toast(`@${name} の停止を要求しました`); }
    catch (e) { toast(`停止に失敗 (@${name}): ${e.message}`, 'err'); }
    finally { killing.delete(key); redraw(); }
  }
  function swarmText(text) {
    const parts = String(text ?? '').split(/((?<![A-Za-z0-9_.])@[A-Za-z0-9_][A-Za-z0-9_-]*|\[done\])/i);
    return h('div', { class: 'sw-text' }, parts.map((part, i) => (i % 2
      ? h('span', { class: part.startsWith('@') ? 'sw-mention' : 'sw-done', text: part }) : part)));
  }
  function swarmMessage(b, msg) {
    const sender = bareName(msg.sender);
    const member = b.members.find((m) => bareName(m.name) === sender);
    const kind = sender === 'coordinator' || sender === 'user' ? sender : 'worker';
    const at = new Date(msg.created_at);
    return h('article', { class: 'sw-msg', dataset: { seq: String(msg.seq) } },
      h('div', { class: 'sw-msg-head' }, h('span', { class: 'sw-seq', text: `#${msg.seq}` }),
        h('span', { class: `sw-sender ${kind}` }, member ? provDot(member.provider) : null, h('span', { text: kind === 'worker' ? `@${sender}` : sender })),
        h('time', { dateTime: String(msg.created_at ?? ''), title: Number.isNaN(at.getTime()) ? '' : at.toLocaleString('ja-JP'), text: fmtAgo(msg.created_at) })),
      swarmText(msg.text));
  }
  function renderFeed(b) {
    const feed = $('#swarm-feed');
    if (b.messages.length) $('.sw-empty', feed)?.remove();
    const have = new Map($$('.sw-msg', feed).map((el) => [el.dataset.seq, el]));
    let at = $('.sw-msg', feed);
    for (const msg of b.messages) {
      const old = have.get(String(msg.seq)); have.delete(String(msg.seq));
      if (old && old === at) at = at.nextElementSibling;
      else feed.insertBefore(old || swarmMessage(b, msg), at);
    }
    have.forEach((el) => el.remove());
    if (!b.messages.length && !$('.sw-empty', feed)) feed.append(h('div', { class: 'sw-empty', text: 'まだ投稿がありません' }));
    if (stick) feed.scrollTop = feed.scrollHeight;
  }
  function tickTimes() {
    if ($('#swarm-panel').hidden) return;
    $$('#swarm-feed time').forEach((el) => { el.textContent = fmtAgo(el.dateTime); });
  }
  const syncSend = () => { $('#btn-swarm-send').disabled = posting || !$('#swarm-input').value.trim(); };
  function toggle() {
    if (!curBoard()) { toast('このスレッドには Swarm ボードがありません。/swarm で起動できます'); return; }
    if (shownRail() === 'swarm') { close(); return; }
    const active = document.activeElement;
    returnFocus = active && active !== document.body ? active : $('#btn-swarm');
    closePopover(); closeDrawer(); setRail('swarm');
    if (overlay()) $('#btn-swarm-close').focus();
  }
  function close() {
    const hadFocus = $('#swarm-panel').contains(document.activeElement);
    setRail(null);
    if (hadFocus) {
      const target = returnFocus?.isConnected && !returnFocus.closest('[hidden]') ? returnFocus : $('#btn-swarm');
      target.focus();
    }
    returnFocus = null;
  }
  function insertMention(name) {
    const input = $('#swarm-input');
    const before = input.value.slice(0, input.selectionStart);
    const after = input.value.slice(input.selectionEnd);
    const token = `${before && !/\s$/.test(before) ? ' ' : ''}@${name}${/^\s/.test(after) ? '' : ' '}`;
    input.value = before + token + after; input.focus();
    input.setSelectionRange(before.length + token.length, before.length + token.length);
    input.dispatchEvent(new Event('input'));
  }
  async function sendPost() {
    const input = $('#swarm-input');
    const text = input.value.trim();
    const board = curBoard();
    if (!text || !board || posting) return;
    posting = true; stick = true; syncSend();
    try {
      await post('messages', { text });
      if (drafts.get(board.board_id)?.trim() === text) drafts.delete(board.board_id);
      if (shownBoard === board.board_id && input.value.trim() === text) input.value = '';
    } catch (e) { toast(`投稿に失敗: ${e.message}`, 'err'); }
    finally { posting = false; syncSend(); }
  }
  function wire() {
    $('#btn-swarm').onclick = toggle;
    $('#btn-swarm-close').onclick = close;
    $('#btn-swarm-refresh').onclick = () => { if (state.threadId) load(state.threadId, { manual: true }); };
    $$('.sw-chip').forEach((b) => { b.onclick = () => insertMention(b.dataset.mention); });
    const input = $('#swarm-input');
    input.addEventListener('input', () => { if (shownBoard) drafts.set(shownBoard, input.value); syncSend(); });
    input.addEventListener('keydown', (e) => { if (e.key === 'Enter' && (e.isComposing || e.keyCode === 229)) e.preventDefault(); });
    $('#swarm-post').addEventListener('submit', (e) => { e.preventDefault(); sendPost(); });
    const feed = $('#swarm-feed');
    feed.addEventListener('scroll', () => { if (feed.clientHeight) stick = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 60; }, { passive: true });
    if (typeof ResizeObserver === 'function') new ResizeObserver(() => { if (stick) feed.scrollTop = feed.scrollHeight; }).observe(feed);
  }
  return {
    curBoard, render, load, push, toggle, close, wire, tickTimes,
    activate(threadId) {
      activeGeneration++;
      if (threadId !== state.threadId) return;
      loads.set(threadId, (loads.get(threadId) || 0) + 1);
    },
  };
}
