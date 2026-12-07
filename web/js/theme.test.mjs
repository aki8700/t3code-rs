import test from 'node:test';
import assert from 'node:assert/strict';
import { resolveTheme } from './util.js';

test('resolveTheme follows the OS setting for system and unknown ids', () => {
  assert.equal(resolveTheme('system', false), 'light');
  assert.equal(resolveTheme('system', true), 'dark');
  assert.equal(resolveTheme(undefined, false), 'light');
  assert.equal(resolveTheme('no-such-theme', true), 'dark');
});

test('resolveTheme keeps an explicitly chosen theme', () => {
  assert.equal(resolveTheme('light', true), 'light');
  assert.equal(resolveTheme('ocean', false), 'ocean');
});
