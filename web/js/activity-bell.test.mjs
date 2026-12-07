import assert from 'node:assert/strict';
import { test } from 'node:test';
import { makeContainer, nodes } from './panel-dom-test-fixture.mjs';
import {
  mergeNotifications, unreadNotifications, nextWatermark, shouldShowDesktopAlert, renderActivityBell,
} from './activity-bell.js';

test('notifications deduplicate by newest sequence and cap the result', () => {
  const existing = [{ dedupe_key: 'a', seq: 4 }, { dedupe_key: 'b', seq: 3 }];
  const incoming = [{ dedupe_key: 'a', seq: 2 }, { dedupe_key: 'c', seq: 6 }];
  assert.deepEqual(mergeNotifications(existing, incoming, 2).map((item) => item.seq), [6, 4]);
  assert.deepEqual(existing.map((item) => item.seq), [4, 3]);
});

test('unread items respect both the watermark and catch-up age', () => {
  const now = Date.parse('2026-12-07T00:00:00Z');
  const items = [
    { seq: 6, created_at: '2026-12-06T00:00:00Z' },
    { seq: 5, created_at: '2026-12-05T23:59:59Z' },
    { seq: 4, created_at: now },
  ];
  assert.deepEqual(unreadNotifications(items, 4, now), [items[0]]);
  assert.equal(nextWatermark(items, 4), 6);
  assert.equal(nextWatermark(items, 7), 7);
});

test('desktop alerts respect focus, thread identity and mute', () => {
  const same = { isFocused: true, activeThreadId: 'a', itemThreadId: 'a' };
  assert.equal(shouldShowDesktopAlert(same), false);
  assert.equal(shouldShowDesktopAlert({ ...same, isFocused: false }), true);
  assert.equal(shouldShowDesktopAlert({ ...same, itemThreadId: 'b' }), true);
  assert.equal(shouldShowDesktopAlert({ ...same, isFocused: false, muted: true }), false);
});

test('bell renders literal notification text and forwards thread and watermark', () => {
  const root = makeContainer();
  const calls = [];
  const title = '<img src="invalid">';
  renderActivityBell(root, {
    items: [{ title, seq: 2, thread_id: 'a', created_at: Date.now() }],
    watermarkSeq: 1, open: true,
    onToggle: (open) => calls.push(open),
    onMarkRead: (seq) => calls.push(seq),
    onSelectThread: (id) => calls.push(id),
  });
  assert.equal(root.children[0].attributes.get('aria-expanded'), 'true');
  root.children[0].dispatch('click');
  nodes(root).find((node) => node.textContent === title).dispatch('click');
  nodes(root).find((node) => node.textContent === 'すべて既読').dispatch('click');
  assert.deepEqual(calls, [false, 'a', 2]);
});
