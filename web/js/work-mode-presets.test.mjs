import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createInitialState, createStore } from './store.js';
import { reduce } from './reducer.js';
import {
  WORK_MODE_PRESETS,
  activeWorkModePreset,
  applyWorkModePreset,
  buildWorkModePresets,
  syncWorkModePresetButtons,
} from './work-mode-presets.js';

const webDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

test('WORK_MODE_PRESETS exposes normal, worktree, and /swarm presets', () => {
  assert.deepEqual(WORK_MODE_PRESETS.map((p) => p.id), ['normal', 'worktree', 'swarm']);
});

test('activeWorkModePreset derives active preset from S.compose and composer prompt', () => {
  assert.equal(activeWorkModePreset({ isolation: 'shared' }, ''), 'normal');
  assert.equal(activeWorkModePreset({ isolation: 'worktree' }, ''), 'worktree');
  assert.equal(activeWorkModePreset({ isolation: 'shared' }, '/swarm '), 'swarm');
  assert.equal(activeWorkModePreset({ isolation: 'worktree' }, '  /SWARM build feature'), 'swarm');
  assert.equal(activeWorkModePreset({ isolation: 'shared' }, '/swarmy'), 'normal');
});

test('applyWorkModePreset updates isolation without relaxing permissions, changing model/project, or auto-sending', () => {
  const initial = createInitialState({ viewportWidth: 1280 });
  const store = createStore(reduce, {
    ...initial,
    projectId: 'proj-alpha',
    compose: {
      sel: { provider: 'claude', model: 'sonnet', effort: 'high' },
      mode: 'approval-required',
      plan: true,
      isolation: 'shared',
      baseRef: '',
    },
  });

  const wt = applyWorkModePreset('worktree', store.getState().compose, '');
  assert.equal(wt.autoSend, false);
  assert.equal(wt.insertSwarm, false);
  assert.deepEqual(wt.composePatch, { isolation: 'worktree' });
  store.dispatch({ type: 'SET_COMPOSE', compose: wt.composePatch });

  assert.equal(store.getState().compose.isolation, 'worktree');
  assert.equal(store.getState().compose.mode, 'approval-required');
  assert.equal(store.getState().compose.plan, true);
  assert.deepEqual(store.getState().compose.sel, { provider: 'claude', model: 'sonnet', effort: 'high' });
  assert.equal(store.getState().projectId, 'proj-alpha');

  const sw = applyWorkModePreset('swarm', store.getState().compose, '');
  assert.equal(sw.autoSend, false);
  assert.equal(sw.insertSwarm, true);
  assert.equal(sw.composePatch, null);
  assert.equal(store.getState().compose.mode, 'approval-required');
  assert.equal(store.getState().compose.plan, true);

  // Switching away from bare "/swarm " clears the empty prefix; authored swarm text is preserved.
  const normalFromBare = applyWorkModePreset('normal', store.getState().compose, '/swarm ');
  assert.deepEqual(normalFromBare.composePatch, { isolation: 'shared' });
  assert.equal(normalFromBare.nextPrompt, '');

  const normalFromAuthored = applyWorkModePreset('normal', store.getState().compose, '/swarm fix tests');
  assert.equal(normalFromAuthored.nextPrompt, null);
  assert.equal(applyWorkModePreset('unknown', store.getState().compose, ''), null);
});

test('buildWorkModePresets wires card clicks, aria-pressed, base-ref visibility, and never auto-sends', () => {
  const makeEl = (tag, attrs = {}, ...kids) => {
    const classes = new Set(String(attrs.class || '').split(/\s+/).filter(Boolean));
    const el = {
      tag,
      id: attrs.id || '',
      hidden: Boolean(attrs.hidden),
      dataset: { ...(attrs.dataset || {}) },
      attrs: {},
      children: kids.flat().filter(Boolean),
      value: attrs.value || '',
      onclick: attrs.onclick || null,
      oninput: attrs.oninput || null,
      classList: {
        contains: (c) => classes.has(c),
        toggle(c, force) {
          if (force === undefined) {
            if (classes.has(c)) classes.delete(c);
            else classes.add(c);
          } else if (force) classes.add(c);
          else classes.delete(c);
        },
      },
      setAttribute(k, v) { this.attrs[k] = String(v); },
      getAttribute(k) { return this.attrs[k]; },
    };
    for (const [k, v] of Object.entries(attrs)) {
      if (k.startsWith('aria-') || k === 'role' || k === 'type') el.attrs[k] = String(v);
    }
    return el;
  };

  const store = createStore(reduce, createInitialState({ viewportWidth: 1280 }));
  let promptValue = '';
  let swarmCalls = 0;

  const { presetsEl, baseRowEl } = buildWorkModePresets({
    h: makeEl,
    iconEl: (name, cls) => makeEl('span', { class: cls, dataset: { icon: name } }),
    getCompose: () => store.getState().compose,
    getPromptValue: () => promptValue,
    setPromptValue: (v) => { promptValue = v; },
    dispatch: store.dispatch,
    insertSwarmCommand: () => {
      swarmCalls += 1;
      if (!/^\s*\/swarm(\s|$)/i.test(promptValue)) promptValue = `/swarm ${promptValue}`;
    },
  });

  const [normalBtn, worktreeBtn, swarmBtn] = presetsEl.children;
  assert.equal(presetsEl.getAttribute('role'), 'group');
  assert.equal(normalBtn.getAttribute('aria-pressed'), 'true');
  assert.equal(worktreeBtn.getAttribute('aria-pressed'), 'false');
  assert.equal(swarmBtn.getAttribute('aria-pressed'), 'false');
  assert.equal(swarmBtn.id, 'btn-swarm-cta');
  assert.equal(baseRowEl.hidden, true);

  // Select worktree preset -> shows base ref input, updates store isolation
  worktreeBtn.onclick();
  assert.equal(store.getState().compose.isolation, 'worktree');
  assert.equal(worktreeBtn.getAttribute('aria-pressed'), 'true');
  assert.equal(normalBtn.getAttribute('aria-pressed'), 'false');
  assert.equal(baseRowEl.hidden, false);

  // Typing base ref updates store.compose.baseRef
  const baseInput = baseRowEl.children[1];
  baseInput.oninput({ target: { value: 'origin/main' } });
  assert.equal(store.getState().compose.baseRef, 'origin/main');

  // Select /swarm preset -> prepares /swarm input without sending or relaxing permissions
  swarmBtn.onclick();
  assert.equal(swarmCalls, 1);
  assert.equal(promptValue, '/swarm ');
  assert.equal(swarmBtn.getAttribute('aria-pressed'), 'true');
  assert.equal(store.getState().compose.mode, 'approval-required');
  assert.equal(store.getState().compose.plan, false);

  // Select normal preset -> clears bare /swarm prefix and hides base ref
  normalBtn.onclick();
  assert.equal(promptValue, '');
  assert.equal(store.getState().compose.isolation, 'shared');
  assert.equal(normalBtn.getAttribute('aria-pressed'), 'true');
  assert.equal(baseRowEl.hidden, true);

  // Sync helper reflects manual prompt edits without rebuilding DOM
  const root = {
    querySelectorAll: () => presetsEl.children,
    querySelector: () => baseRowEl,
  };
  syncWorkModePresetButtons(root, store.getState().compose, '/swarm manual');
  assert.equal(swarmBtn.getAttribute('aria-pressed'), 'true');
  assert.equal(normalBtn.getAttribute('aria-pressed'), 'false');
});

test('web/app.js remains a thin bootstrap within the 250-line budget', () => {
  const lines = fs.readFileSync(path.join(webDir, 'app.js'), 'utf8').trimEnd().split('\n');
  assert.ok(lines.length <= 250, `expected web/app.js <= 250 lines, got ${lines.length}`);
});
