import test from 'node:test';
import assert from 'node:assert/strict';
import { createRoutines } from './routines.js';

function node(tag, props = {}, ...children) {
  return { tag, props, children: children.flat().filter(Boolean), hidden: !!props.hidden, textContent: props.text || '' };
}

function walk(root) {
  return [root, ...(root.children || []).flatMap(walk)];
}

test('routine dialog renders fixed report, offers command, and records completion', async () => {
  const pill = { hidden: true, textContent: '' };
  const body = { children: [], replaceChildren(...children) { this.children = children; } };
  const input = {
    value: '',
    focus() {},
    setSelectionRange(start, end) { this.selection = [start, end]; },
  };
  const initial = {
    due_count: 1,
    items: [
      { kind: 'verify', command: '/maintain-verification-skill', label: '検証スキル', status: 'due', due: true, target: 'demo/verify-demo', project_id: 'project-1', summary: '変更後に未実行' },
    ],
  };
  const completed = { due_count: 0, items: [] };
  const calls = [];
  let dialogOptions;
  let closed = false;
  let dismissed = false;
  let homedProject;
  const routines = createRoutines({
    api: async (path, options) => {
      calls.push({ path, options });
      return options?.method === 'POST' ? completed : initial;
    },
    openModal: (_title, render, options) => { dialogOptions = options; render(body, () => { closed = true; }); },
    goHome: (projectId) => { homedProject = projectId; },
    ta: () => input,
    autosize() {},
    syncSendEnabled() {},
    dismissCommandPalette() { dismissed = true; },
    ui: {
      $: (selector) => selector === '#routine-pill' ? pill : null,
      h: node,
      toast() {},
      ctxSection: (title, action, content) => node('section', { text: title }, action, content),
    },
  });

  routines.routineDialog();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(calls[0].path, '/api/routines');
  assert.equal(pill.hidden, false);
  assert.equal(pill.textContent, '要対応 1');
  assert.ok(walk(body).some((el) => el.props?.text === '/maintain-verification-skill — 検証スキル'));

  const buttons = walk(body).filter((el) => el.tag === 'button');
  await buttons.find((el) => el.props.text === '実行').props.onclick();
  assert.equal(closed, true);
  assert.equal(homedProject, 'project-1');
  assert.equal(dismissed, true);
  assert.equal(input.value, '/maintain-verification-skill');
  assert.deepEqual(input.selection, [input.value.length, input.value.length]);

  routines.routineDialog();
  await new Promise((resolve) => setImmediate(resolve));
  const markButton = walk(body).find((el) => el.tag === 'button' && el.props.text === '完了にする');
  await markButton.props.onclick();
  assert.deepEqual(calls[2], {
    path: '/api/routines/mark',
    options: { method: 'POST', json: { kind: 'verify', target: 'demo/verify-demo' } },
  });
  assert.equal(pill.hidden, true);
  assert.equal(pill.textContent, '');
  dialogOptions.onclose();
});
