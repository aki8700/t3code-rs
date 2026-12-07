import { button, element } from './panel-dom.js';

// State contains ordered items and a local epoch for rejecting stale responses.
export function applyQueueSnapshot(state, items) {
  return { ...state, items: [...items] };
}

export function applyOptimisticQueueAction(state, { runId, action }) {
  const index = state.items.findIndex((item) => item.run_id === runId);
  if (index < 0 || !['promote', 'hold', 'unhold', 'withdraw'].includes(action)) return state;

  const items = [...state.items];
  const item = items[index];
  if (action === 'promote') {
    items.splice(index, 1);
    items.unshift({ ...item, held: false });
  } else if (action === 'withdraw') {
    items.splice(index, 1);
  } else {
    items[index] = { ...item, held: action === 'hold' };
  }
  return { ...state, items, epoch: (state.epoch ?? 0) + 1 };
}

export function reconcileQueueWithServer(state, serverItems, epoch) {
  if (epoch < (state.epoch ?? 0)) return state;
  return applyQueueSnapshot({ ...state, epoch }, serverItems);
}

export function renderQueueTray(container, { items, disabled = false, onPromote, onToggleHold, onWithdraw }) {
  container.replaceChildren();
  element(container, 'h2', '待機キュー');
  const list = element(container, 'ul');
  for (const item of items) {
    const row = element(list, 'li');
    element(row, 'span', item.title ?? item.run_id);
    button(row, '先頭へ', () => onPromote(item.run_id)).disabled = disabled;
    button(row, item.held ? '再開' : '保留', () => onToggleHold(item.run_id, !item.held)).disabled = disabled;
    button(row, '取消', () => onWithdraw(item.run_id)).disabled = disabled;
  }
}
