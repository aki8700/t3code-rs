import test from 'node:test';
import assert from 'node:assert/strict';
import { createLiveTail } from './live-tail.js';

function node(className = '') {
  return { className, dataset: {}, children: [], append(...children) { this.children.push(...children); }, get firstChild() { return this.children[0]; } };
}

test('live tail renders status labels and updates assistant text through injected dependencies', () => {
  const selectors = new Map();
  const $ = (selector, host) => host ? (host.matches?.[selector] || null) : (selectors.get(selector) || null);
  const h = (tag, attrs = {}, ...children) => {
    const el = node(attrs.class || ''); Object.assign(el, attrs); el.children.push(...children.flat().filter(Boolean)); return el;
  };
  let at = 200;
  const tail = createLiveTail({ $, h, iconEl: (name) => ({ name }), fmtNum: String, md: (text) => `<p>${text}</p>`, tickTimer() {}, renderLive() {}, now: () => at, schedule: () => 1 });
  const working = tail.workingEl({ status: 'waiting-for-children' });
  assert.equal(working.children[1].text, '子スレッドの完了を待っています');

  const body = node('md');
  const assistant = node('msg assistant'); assistant.matches = { '.msg.assistant': assistant }; assistant.children = [body];
  const host = node(); host.matches = { '.msg.assistant': assistant };
  const live = { assistant: '更新済み' };
  selectors.set('.msg.assistant', assistant);
  tail.update(host, live, { status: 'running' });
  assert.equal(body.innerHTML, '<p>更新済み</p>');
  assert.equal(assistant.dataset.len, '4');
});

test('long live replies defer Markdown parsing while a repaint is still inside the throttle window', () => {
  let at = 40;
  let scheduled;
  let parses = 0;
  let tail;
  let host;
  const live = { assistant: 'x'.repeat(4001) };
  const h = (tag, attrs = {}, ...children) => { const el = node(attrs.class || ''); Object.assign(el, attrs); el.children.push(...children.flat().filter(Boolean)); return el; };
  tail = createLiveTail({
    $: (selector, root) => root?.matches?.[selector] || null, h, iconEl: () => null, fmtNum: String, md: () => { parses++; return ''; },
    tickTimer() {}, renderLive() { tail.update(host, live, { status: 'running' }); }, now: () => at,
    schedule: (fn, delay) => { scheduled = { fn, delay }; return 1; },
  });
  const assistant = tail.assistantEl(live);
  host = { matches: { '.msg.assistant': assistant }, children: [] };
  assert.equal(parses, 0);
  assert.equal(assistant.dataset.len, undefined);
  assert.equal(scheduled.delay, 80);
  at = 120;
  scheduled.fn();
  assert.equal(parses, 1);
  assert.equal(assistant.dataset.len, '4001');
});

test('update continues re-rendering when text changes at the 200,000-character ring limit', () => {
  let at = 1000;
  let parses = 0;
  const h = (tag, attrs = {}, ...children) => {
    const el = node(attrs.class || ''); Object.assign(el, attrs); el.children.push(...children.flat().filter(Boolean)); return el;
  };
  const tail = createLiveTail({
    $: (selector, root) => root?.matches?.[selector] || null,
    h,
    iconEl: () => null,
    fmtNum: String,
    md: (text) => { parses++; return `<p>${text.slice(-5)}</p>`; },
    tickTimer() {},
    renderLive() {},
    now: () => at,
    schedule: () => 1,
  });

  const first = 'a'.repeat(200000);
  const live = { assistant: first };
  const assistant = tail.assistantEl(live);
  const host = { matches: { '.msg.assistant': assistant }, children: [] };
  assert.equal(parses, 1);
  assert.equal(assistant.firstChild.innerHTML, '<p>aaaaa</p>');

  // Same text skips re-rendering
  at += 500;
  tail.update(host, live, { status: 'running' });
  assert.equal(parses, 1);

  // Shifted ring buffer has identical length (200,000) but new content -> must re-render
  at += 500;
  live.assistant = 'a'.repeat(199995) + 'world';
  assert.equal(live.assistant.length, 200000);
  tail.update(host, live, { status: 'running' });
  assert.equal(parses, 2);
  assert.equal(assistant.firstChild.innerHTML, '<p>world</p>');
});
