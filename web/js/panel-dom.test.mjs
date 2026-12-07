import assert from 'node:assert/strict';
import { test } from 'node:test';

import { makeContainer } from './panel-dom-test-fixture.mjs';

test('panel helpers create elements in the container document', async () => {
  const { button } = await import('./panel-dom.js');
  const root = makeContainer();
  const calls = [];
  const action = button(root, '<b>action</b>', () => calls.push('clicked'));
  assert.equal(action, root.children[0]);
  assert.equal(action.textContent, '<b>action</b>');
  assert.equal(action.type, 'button');
  action.dispatch('click');
  assert.deepEqual(calls, ['clicked']);
});
