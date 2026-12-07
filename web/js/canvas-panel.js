import { button, element } from './panel-dom.js';

const mimeTypes = new Map([
  ['text/html', 'html'], ['application/xhtml+xml', 'html'], ['image/svg+xml', 'svg'],
  ['text/markdown', 'markdown'], ['text/x-markdown', 'markdown'],
  ['text/typst', 'typst'], ['text/x-typst', 'typst'], ['application/x-typst', 'typst'],
  ['application/json', 'code'], ['application/javascript', 'code'],
  ['text/javascript', 'code'], ['text/css', 'code'], ['application/xml', 'code'],
]);
const extensions = new Map([
  ['html', 'html'], ['htm', 'html'], ['svg', 'svg'], ['md', 'markdown'],
  ['markdown', 'markdown'], ['typ', 'typst'], ['typst', 'typst'],
]);
const codeExtensions = new Set([
  'c', 'cc', 'cpp', 'cs', 'css', 'go', 'h', 'hpp', 'java', 'js', 'json', 'jsx',
  'mjs', 'php', 'py', 'rb', 'rs', 'sh', 'sql', 'swift', 'toml', 'ts', 'tsx', 'xml', 'yaml', 'yml',
]);

export function getArtifactType(filenameOrMime = '') {
  const value = filenameOrMime.trim().toLowerCase().split(';', 1)[0].trim();
  if (mimeTypes.has(value)) return mimeTypes.get(value);
  if (/^text\/x-[\w.+-]+$/.test(value)) return 'code';
  const extension = value.split('.').pop();
  return extensions.get(extension) ?? (codeExtensions.has(extension) ? 'code' : 'text');
}

export function previewCapabilities(tab, { isDesktop }) {
  const path = tab?.absolute_path;
  const hasPath = typeof path === 'string' && /^(?:\/|[A-Za-z]:[\\/]|\\\\)/.test(path);
  return {
    canCopyAbsolutePath: hasPath,
    canRevealInFolder: Boolean(isDesktop && hasPath),
    canOpenExternal: false,
  };
}

const previewHead = "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src data:;\">"
  + '<meta http-equiv="x-dns-prefetch-control" content="off">';

export function buildSandboxedSrcdoc(content, mimeType) {
  const type = getArtifactType(mimeType);
  const source = String(content ?? '');
  if (type === 'html' || type === 'svg') {
    const withoutScripts = source.replace(/<script\b[^>]*(?:>[\s\S]*?<\/script\s*>|>)/gi, '')
      .replace(/<script/gi, '&lt;script');
    if (type === 'svg') {
      return previewHead + `<img alt="" src="data:image/svg+xml,${encodeURIComponent(withoutScripts)}">`;
    }
    return previewHead + withoutScripts;
  }
  const escaped = source.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;');
  return previewHead + `<pre>${escaped}</pre>`;
}

export function renderCanvasPanel(container, { frames, selectedFrameId, onSelectFrame, onDeleteFrame }) {
  container.replaceChildren();
  const tabs = element(container, 'div');
  for (const frame of frames) {
    const label = frame.title ?? frame.filename ?? frame.id;
    const select = button(tabs, label, () => onSelectFrame(frame.id));
    select.setAttribute('aria-pressed', String(frame.id === selectedFrameId));
    element(tabs, 'span', `r${frame.revision}`);
    const remove = button(tabs, '削除', () => onDeleteFrame(frame.id));
    remove.setAttribute('aria-label', `${label}を削除`);
  }
  const selected = frames.find((frame) => frame.id === selectedFrameId);
  if (!selected) return;

  const iframe = container.ownerDocument.createElement('iframe');
  iframe.title = selected.title ?? selected.filename ?? 'Canvas';
  iframe.setAttribute('sandbox', '');
  iframe.setAttribute('inert', '');
  iframe.srcdoc = buildSandboxedSrcdoc(selected.content, selected.mime_type ?? selected.filename);
  container.append(iframe);
}
