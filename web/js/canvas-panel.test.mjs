import assert from 'node:assert/strict';
import { test } from 'node:test';
import { makeContainer, nodes } from './panel-dom-test-fixture.mjs';
import { getArtifactType, previewCapabilities, buildSandboxedSrcdoc, renderCanvasPanel } from './canvas-panel.js';

test('canvas identifies supported MIME types and filename extensions', () => {
  for (const [value, type] of [
    ['Text/HTML; charset=utf-8', 'html'], ['diagram.SVG', 'svg'], ['a.md', 'markdown'],
    ['a.typ', 'typst'], ['a.rs', 'code'], ['application/json', 'code'], ['text/plain', 'text'],
  ]) assert.equal(getArtifactType(value), type);
});

test('preview capabilities require an absolute path and gate folder reveal to desktop', () => {
  const tab = { absolute_path: '/artifacts/file.html' };
  assert.deepEqual(previewCapabilities(tab, { isDesktop: false }), {
    canCopyAbsolutePath: true, canRevealInFolder: false, canOpenExternal: false,
  });
  assert.equal(previewCapabilities(tab, { isDesktop: true }).canRevealInFolder, true);
  assert.equal(previewCapabilities({ absolute_path: 'file.html' }, { isDesktop: true }).canCopyAbsolutePath, false);
});

test('preview constrains resources, strips scripts and escapes plain text', () => {
  const html = buildSandboxedSrcdoc('<SCRIPT type="text/javascript">ignored()</SCRIPT><p>preview</p>', 'text/html');
  assert.match(html, /<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:;">/);
  assert.doesNotMatch(html, /<script|ignored\(/i);
  assert.ok(html.endsWith('<p>preview</p>'));
  assert.ok(buildSandboxedSrcdoc('<b>&</b>', 'text/plain').endsWith('<pre>&lt;b&gt;&amp;&lt;/b&gt;</pre>'));
  const svg = buildSandboxedSrcdoc('<svg><script>ignored()</script></svg>', 'image/svg+xml');
  assert.ok(svg.endsWith('<img alt="" src="data:image/svg+xml,%3Csvg%3E%3C%2Fsvg%3E">'));
});

test('canvas renders literal tabs, revision and a sandboxed iframe for the selected frame', () => {
  const root = makeContainer();
  const calls = [];
  renderCanvasPanel(root, {
    frames: [{ id: 'a', title: '<b>frame</b>', revision: 3, content: '<p>preview</p>', mime_type: 'text/html' }],
    selectedFrameId: 'a', onSelectFrame: (id) => calls.push(['select', id]),
    onDeleteFrame: (id) => calls.push(['delete', id]), isDesktop: true,
  });
  const all = nodes(root);
  assert.ok(all.some((node) => node.textContent === 'r3'));
  const iframe = all.find((node) => node.tagName === 'iframe');
  assert.equal(iframe.attributes.get('sandbox'), '');
  assert.equal(iframe.attributes.get('inert'), '');
  assert.ok(iframe.srcdoc.endsWith('<p>preview</p>'));
  all.find((node) => node.textContent === '<b>frame</b>').dispatch('click');
  all.find((node) => node.textContent === '削除').dispatch('click');
  assert.deepEqual(calls, [['select', 'a'], ['delete', 'a']]);
});
