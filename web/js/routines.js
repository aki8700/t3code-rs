import { $, h, toast } from './util.js';
import { ctxSection } from './context-ui.js';

export function createRoutines({
  api,
  openModal,
  goHome,
  ta,
  autosize,
  syncSendEnabled,
  dismissCommandPalette = () => {},
  ui = { $, h, toast, ctxSection },
} = {}) {
  const q = ui.$;
  const elH = ui.h;
  const showToast = ui.toast;
  const section = ui.ctxSection;
  let routineOpen = false;
  let routineSeq = 0;
  let routineBody = null;
  let routineClose = null;

  function renderRoutinePill(report) {
    const pill = q('#routine-pill');
    if (!pill) return;
    const count = Number(report?.due_count) || 0;
    pill.hidden = count <= 0;
    pill.textContent = count > 0 ? `要対応 ${count}` : '';
  }

  async function refreshRoutinePill() {
    try { renderRoutinePill(await api('/api/routines')); } catch { /* keep the sidebar quiet */ }
  }

  function routineDialog() {
    if (routineOpen) return;
    openModal('整備ルーティン', (body, close) => {
      routineOpen = true;
      routineBody = body;
      routineClose = close;
      body.replaceChildren(elH('div', { class: 'dp-empty', text: '読み込み中…' }));
      loadRoutines();
    }, {
      cls: 'wide',
      onclose: () => { routineOpen = false; routineSeq++; routineBody = null; routineClose = null; },
    });
  }

  async function loadRoutines() {
    const body = routineBody;
    if (!body || !routineOpen) return;
    const request = ++routineSeq;
    try {
      const report = await api('/api/routines');
      if (request !== routineSeq || !routineOpen) return;
      renderRoutinePill(report);
      renderRoutines(body, report);
    } catch (error) {
      if (request !== routineSeq || !routineOpen) return;
      body.replaceChildren(
        elH('div', { class: 'dp-empty errtxt', text: `ルーティン状態を取得できません: ${error.message}` }),
        elH('button', { type: 'button', class: 'btn xs', text: '再試行', onclick: () => loadRoutines() }),
      );
    }
  }

  function renderRoutines(body, report) {
    const items = Array.isArray(report?.items) ? report.items : [];
    const dueCount = Number(report?.due_count) || 0;
    const makeRow = (item) => {
      const badgeClass = item.status === 'due' ? 'sbadge warn' : 'sbadge';
      const badgeText = item.status === 'due' ? '要対応' : item.status === 'none' ? '対象なし' : 'OK';
      const actions = [];
      if (item.status !== 'none') {
        actions.push(elH('button', {
          type: 'button', class: item.due ? 'btn xs primary' : 'btn xs', text: '実行',
          onclick: () => {
            routineClose?.();
            if (item.kind !== 'reflect') goHome(item.project_id || undefined);
            dismissCommandPalette();
            const input = ta();
            if (input) {
              input.value = item.command;
              autosize();
              syncSendEnabled();
              input.focus();
              input.setSelectionRange(input.value.length, input.value.length);
            }
            showToast(`${item.command} を入力欄にセットしました（送信で開始）`, 'ok', 2800);
          },
        }));
        let markButton;
        markButton = elH('button', {
          type: 'button', class: 'btn xs', text: '完了にする',
          onclick: async () => {
            markButton.disabled = true;
            const seq = routineSeq;
            try {
              const payload = { kind: item.kind };
              if (item.target) payload.target = item.target;
              if (item.report_id) payload.report = item.report_id;
              const next = await api('/api/routines/mark', { method: 'POST', json: payload });
              renderRoutinePill(next);
              if (seq === routineSeq && routineOpen && routineBody) renderRoutines(routineBody, next);
              showToast(`${item.command} を完了として記録しました`, 'ok', 2200);
            } catch (error) {
              markButton.disabled = false;
              showToast(`記録に失敗: ${error.message}`, 'err');
            }
          },
        });
        actions.push(markButton);
      }
      return elH('div', { class: 'mon-row' },
        elH('div', { class: 'mon-main' },
          elH('span', { class: 'mon-title', text: `${item.command} — ${item.label}` }),
          elH('span', { class: 'mon-sub', text: item.summary || '' }),
          elH('span', { class: badgeClass, text: badgeText })),
        elH('div', { class: 'mon-acts' }, ...actions));
    };

    const rows = items.map(makeRow);
    body.replaceChildren(
      elH('div', { class: 'mon-head' },
        elH('span', { class: dueCount > 0 ? 'sbadge warn' : 'sbadge', text: dueCount > 0 ? `要対応 ${dueCount} 件` : 'すべて最新' }),
        elH('span', { class: 'grow' }),
        elH('button', { type: 'button', class: 'btn xs', text: '更新', onclick: () => loadRoutines() })),
      section('pstack 4 スキル（/reflect・/correct・/maintain-*）', null,
        rows.length
          ? elH('div', { class: 'ctx-card mon-card' }, rows)
          : elH('div', { class: 'ctx-card ctx-muted-card', text: '項目がありません' })),
    );
  }

  return { routineDialog, refreshRoutinePill };
}
