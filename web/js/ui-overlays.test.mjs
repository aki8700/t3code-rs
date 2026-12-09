import test from 'node:test';
import assert from 'node:assert/strict';
import { createOverlays } from './ui-overlays.js';

function makeEl(tag, attrs = {}, children = []) {
  const listeners = new Map();
  const el = {
    tag,
    className: attrs.class || '',
    attributes: new Map(),
    style: {},
    children: [...children],
    removed: false,
    offsetWidth: 200,
    offsetHeight: 120,
    classList: {
      set: new Set((attrs.class || '').split(/\s+/).filter(Boolean)),
      add(c) { this.set.add(c); },
      remove(c) { this.set.delete(c); },
    },
    setAttribute(k, v) { this.attributes.set(k, v); },
    append(...nodes) { this.children.push(...nodes.flat().filter(Boolean)); },
    remove() { this.removed = true; },
    contains(target) { return target === this || this.children.some((c) => c?.contains?.(target)); },
    closest() { return null; },
    addEventListener(ev, fn) { listeners.set(ev, fn); },
    showModal() { this.modalOpen = true; },
    close() { this.modalOpen = false; listeners.get('close')?.(); },
  };
  return el;
}

test('openPopover toggles same anchor and updates aria-expanded', () => {
  const body = makeEl('body');
  const doc = { body, addEventListener() {} };
  const win = { innerWidth: 1024, innerHeight: 768, addEventListener() {} };
  const overlays = createOverlays({
    h: (tag, attrs, ...children) => makeEl(tag, attrs, children),
    ibtn: () => makeEl('button'),
    doc,
    win,
    isSheet: () => false,
  });

  const anchor = makeEl('button');
  anchor.getBoundingClientRect = () => ({ left: 100, right: 200, top: 300, bottom: 330, width: 100 });

  const pop = overlays.openPopover(anchor, makeEl('div'));
  assert.ok(pop);
  assert.equal(anchor.attributes.get('aria-expanded'), 'true');
  assert.equal(overlays.getPopover().anchor, anchor);

  // Clicking same anchor again closes it
  const second = overlays.openPopover(anchor, makeEl('div'));
  assert.equal(second, null);
  assert.equal(anchor.attributes.get('aria-expanded'), 'false');
  assert.equal(overlays.getPopover(), null);
});

test('closePopover returns focus to connected visible anchor when focus was inside the popover', () => {
  const body = makeEl('body');
  const inner = makeEl('button');
  let anchorFocused = false;
  const anchor = makeEl('button');
  anchor.isConnected = true;
  anchor.hidden = false;
  anchor.getClientRects = () => [{ width: 10, height: 10 }];
  anchor.getBoundingClientRect = () => ({ left: 100, right: 200, top: 300, bottom: 330, width: 100 });
  anchor.focus = () => { anchorFocused = true; };

  const doc = { body, activeElement: inner, addEventListener() {} };
  const win = { innerWidth: 1024, innerHeight: 768, addEventListener() {} };
  const overlays = createOverlays({
    h: (tag, attrs, ...children) => makeEl(tag, attrs, children),
    ibtn: () => makeEl('button'),
    doc,
    win,
    isSheet: () => false,
  });

  overlays.openPopover(anchor, inner);
  overlays.closePopover();
  assert.equal(anchorFocused, true);
});
