const SOURCE_LIMIT = 16 * 1024;
const CACHE_LIMIT = 400;
const QUEUE_LIMIT = 400;
const RENDER_DELAY = 180;
const REQUEST_TIMEOUT = 8000;
const ERROR_TTL = 15000;
const KINDS = new Set(['inline', 'display', 'document']);

export function installTypstRendering(api) {
  const cache = new Map();
  const queue = new Map();
  const encoder = new TextEncoder();
  let running;

  function show(node, url) {
    if (!url) return;
    const image = node.ownerDocument.createElement('img');
    image.alt = node.dataset.kind === 'document' ? 'Typst プレビュー' : node.textContent || node.dataset.source;
    image.decoding = 'async';
    image.addEventListener('load', () => {
      if (node.isConnected) node.replaceChildren(image);
    }, { once: true });
    image.src = url;
  }

  async function renderNext() {
    if (running || !queue.size) return;
    const job = queue.values().next().value;
    queue.delete(job.key);
    running = job;
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), REQUEST_TIMEOUT);
    let url;
    try {
      const result = await api('/api/render/typst', {
        method: 'POST', json: { kind: job.kind, source: job.source }, signal: controller.signal,
      });
      if (typeof result?.svg === 'string' && result.svg.trimStart().startsWith('<svg')) {
        url = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(result.svg);
      }
    } catch {
      // The Markdown renderer leaves the original source in place.
    } finally {
      clearTimeout(timeout);
    }
    cache.set(job.key, { url, expires: url ? Infinity : Date.now() + ERROR_TTL });
    if (cache.size > CACHE_LIMIT) cache.delete(cache.keys().next().value);
    for (const node of job.nodes) {
      node.job = undefined;
      if (node.isConnected) show(node, url);
    }
    running = undefined;
    void renderNext();
  }

  customElements.define('t3-typst', class extends HTMLElement {
    connectedCallback() {
      const { kind, source } = this.dataset;
      if (!KINDS.has(kind) || !source || source.length > SOURCE_LIMIT || encoder.encode(source).length > SOURCE_LIMIT) return;
      const key = kind + '\0' + source;
      const cached = cache.get(key);
      if (cached && cached.expires > Date.now()) {
        show(this, cached.url);
        return;
      }
      this.timer = setTimeout(() => {
        if (!this.isConnected) return;
        const cached = cache.get(key);
        if (cached && cached.expires > Date.now()) {
          show(this, cached.url);
          return;
        }
        let job = running?.key === key ? running : queue.get(key);
        if (!job) {
          if (queue.size >= QUEUE_LIMIT) return;
          job = { key, kind, source, nodes: new Set() };
          queue.set(key, job);
        }
        this.job = job;
        job.nodes.add(this);
        void renderNext();
      }, RENDER_DELAY);
    }

    disconnectedCallback() {
      clearTimeout(this.timer);
      if (!this.job) return;
      this.job.nodes.delete(this);
      if (!this.job.nodes.size) queue.delete(this.job.key);
      this.job = undefined;
    }
  });
}
