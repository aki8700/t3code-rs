import test from 'node:test';
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import { installTypstRendering } from './typst-preview.js';

function previewHarness(t, api) {
  const oldHTMLElement = globalThis.HTMLElement;
  const oldCustomElements = globalThis.customElements;
  let Preview;
  globalThis.HTMLElement = class {};
  globalThis.customElements = { define(name, Class) { Preview = Class; } };
  t.after(() => {
    if (oldHTMLElement) globalThis.HTMLElement = oldHTMLElement;
    else delete globalThis.HTMLElement;
    if (oldCustomElements) globalThis.customElements = oldCustomElements;
    else delete globalThis.customElements;
  });
  installTypstRendering(api);
  return (source, kind = 'inline') => {
    const node = Object.assign(new Preview(), {
      dataset: { source, kind },
      textContent: `$${source}$`,
      isConnected: true,
      ownerDocument: {
        createElement(tagName) {
          let onLoad;
          return {
            tagName,
            addEventListener(event, callback) { if (event === 'load') onLoad = callback; },
            get src() { return this.url; },
            set src(url) { this.url = url; queueMicrotask(() => onLoad()); },
          };
        },
      },
      replaceChildren(image) { this.image = image; this.textContent = ''; },
    });
    node.connectedCallback();
    return node;
  };
}

test('inline previews debounce detached nodes and share a cached image request', async (t) => {
  const calls = [];
  const connect = previewHarness(t, async (path, options) => {
    calls.push([path, options.method, options.json]);
    return { svg: '<svg xmlns="http://www.w3.org/2000/svg"><text>x</text></svg>' };
  });
  const replaced = connect('partial');
  replaced.isConnected = false;
  replaced.disconnectedCallback();
  const first = connect('x');
  const second = connect('x');
  assert.equal(first.textContent, '$x$');

  await delay(250);
  assert.deepEqual(calls, [['/api/render/typst', 'POST', { kind: 'inline', source: 'x' }]]);
  assert.equal(first.image.tagName, 'img');
  assert.equal(first.image.alt, '$x$');
  assert.match(first.image.src, /^data:image\/svg\+xml;charset=utf-8,%3Csvg/);
  assert.equal(second.image.src, first.image.src);
  assert.equal(replaced.image, undefined);

  const fromCache = connect('x');
  await Promise.resolve();
  assert.equal(fromCache.image.src, first.image.src);
  assert.equal(calls.length, 1);
});

test('failed rendering leaves the original Typst source visible', async (t) => {
  const connect = previewHarness(t, async () => { throw new Error('Typst unavailable'); });
  const node = connect('bad syntax', 'display');
  await delay(250);
  assert.equal(node.textContent, '$bad syntax$');
  assert.equal(node.image, undefined);
});
