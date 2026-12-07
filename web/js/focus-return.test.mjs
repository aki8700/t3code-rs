import test from 'node:test';
import assert from 'node:assert/strict';
import { focusReturnTarget } from './focus-return.js';

function focusable({ connected = true, hidden = false, rects = 1 } = {}) {
  return {
    isConnected: connected,
    hidden,
    getClientRects: () => Array.from({ length: rects }),
    focused: false,
    focus() { this.focused = true; },
  };
}

test('focus restoration falls back when the saved control is hidden or disconnected', () => {
  for (const target of [focusable({ hidden: true }), focusable({ connected: false })]) {
    const composer = focusable();
    focusReturnTarget(target, composer);
    assert.equal(target.focused, false);
    assert.equal(composer.focused, true);
  }
});

test('focus restoration returns to a connected visible saved control', () => {
  const target = focusable();
  const composer = focusable();
  focusReturnTarget(target, composer);
  assert.equal(target.focused, true);
  assert.equal(composer.focused, false);
});
