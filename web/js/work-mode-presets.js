// New-thread hero work-mode presets (normal, worktree, /swarm).
// Pure state derivation/transitions + accessible preset card DOM builder.

export const SWARM_PREFIX_RE = /^\s*\/swarm(\s|$)/i;
const BARE_SWARM_RE = /^\s*\/swarm\s*$/i;

export const WORK_MODE_PRESETS = Object.freeze([
  Object.freeze({
    id: 'normal',
    label: '通常スレッド',
    desc: '現在の作業ツリーでそのまま開始',
    icon: 'compose',
    isolation: 'shared',
  }),
  Object.freeze({
    id: 'worktree',
    label: 'Worktree 隔離',
    desc: '別ブランチの git worktree で隔離',
    icon: 'fork',
    isolation: 'worktree',
  }),
  Object.freeze({
    id: 'swarm',
    label: '/swarm 起動',
    desc: '入力欄に /swarm を準備して協調開始',
    icon: 'swarm',
    isolation: null,
  }),
]);

/**
 * Derives the active work-mode preset purely from S.compose and composer prompt text.
 * Keeps S.compose + #prompt as the single source of truth without duplicate state.
 */
export function activeWorkModePreset(compose, promptValue = '') {
  if (SWARM_PREFIX_RE.test(String(promptValue || ''))) return 'swarm';
  if (compose?.isolation === 'worktree') return 'worktree';
  return 'normal';
}

/**
 * Pure transition for selecting a new-thread work-mode preset.
 * Never auto-sends, never relaxes permissions (mode/plan), and never alters project/model.
 */
export function applyWorkModePreset(presetId, compose, promptValue = '') {
  const text = String(promptValue || '');
  switch (presetId) {
    case 'normal':
      return {
        composePatch: { isolation: 'shared' },
        nextPrompt: BARE_SWARM_RE.test(text) ? '' : null,
        insertSwarm: false,
        autoSend: false,
      };
    case 'worktree':
      return {
        composePatch: { isolation: 'worktree' },
        nextPrompt: BARE_SWARM_RE.test(text) ? '' : null,
        insertSwarm: false,
        autoSend: false,
      };
    case 'swarm':
      return {
        composePatch: null,
        nextPrompt: null,
        insertSwarm: true,
        autoSend: false,
      };
    default:
      return null;
  }
}

/**
 * Synchronizes preset card pressed states and the worktree base-ref row in place.
 */
export function syncWorkModePresetButtons(root, compose, promptValue = '') {
  if (!root || typeof root.querySelectorAll !== 'function') return;
  const active = activeWorkModePreset(compose, promptValue);
  for (const btn of root.querySelectorAll('.preset-card')) {
    const on = btn.dataset?.preset === active;
    btn.classList?.toggle('on', on);
    btn.setAttribute?.('aria-pressed', String(on));
  }
  const baseRow = root.querySelector?.('.iso-row');
  if (baseRow) baseRow.hidden = compose?.isolation !== 'worktree';
}

/**
 * Builds the 3 work-mode preset cards and conditional worktree base-ref input row.
 */
export function buildWorkModePresets({
  h,
  iconEl,
  getCompose,
  getPromptValue,
  setPromptValue,
  dispatch,
  insertSwarmCommand,
}) {
  const compose = getCompose();
  const active = activeWorkModePreset(compose, getPromptValue());

  const baseInput = h('input', {
    class: 'inp sm',
    placeholder: 'ベース ref（空欄で現在のブランチ）',
    value: compose.baseRef || '',
    spellcheck: false,
    autocapitalize: 'off',
    'aria-label': 'ベース ref',
    oninput: (e) => { dispatch({ type: 'SET_COMPOSE', compose: { baseRef: e.target.value } }); },
  });

  const baseRowEl = h('div', { class: 'iso-row', hidden: compose.isolation !== 'worktree' },
    h('span', { class: 'muted', text: 'ベース ref' }),
    baseInput);

  const cards = [];
  const sync = () => {
    const cur = getCompose();
    const nextActive = activeWorkModePreset(cur, getPromptValue());
    for (const btn of cards) {
      const on = btn.dataset.preset === nextActive;
      btn.classList.toggle('on', on);
      btn.setAttribute('aria-pressed', String(on));
    }
    baseRowEl.hidden = cur.isolation !== 'worktree';
  };

  for (const preset of WORK_MODE_PRESETS) {
    const on = preset.id === active;
    const btn = h('button', {
      type: 'button',
      id: preset.id === 'swarm' ? 'btn-swarm-cta' : undefined,
      class: `preset-card${on ? ' on' : ''}`,
      'aria-pressed': String(on),
      dataset: { preset: preset.id },
      title: preset.desc,
      onclick: () => {
        const res = applyWorkModePreset(preset.id, getCompose(), getPromptValue());
        if (!res) return;
        if (res.composePatch) dispatch({ type: 'SET_COMPOSE', compose: res.composePatch });
        if (res.nextPrompt !== null) setPromptValue(res.nextPrompt);
        if (res.insertSwarm) insertSwarmCommand();
        sync();
      },
    },
    h('span', { class: 'preset-head' }, iconEl(preset.icon, 'preset-ic'), h('span', { class: 'preset-title', text: preset.label })),
    h('span', { class: 'preset-desc', text: preset.desc }));
    cards.push(btn);
  }

  const presetsEl = h('div', {
    class: 'work-presets',
    role: 'group',
    'aria-label': '作業モードプリセット',
  }, ...cards);

  return { presetsEl, baseRowEl, sync };
}
