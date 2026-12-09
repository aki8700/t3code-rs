import { pretty } from './util.js';

export class ApiError extends Error {
  constructor(status, msg, code = null) {
    super(msg);
    this.status = status;
    this.code = code;
  }
}

export function createApiClient({
  getToken,
  onUnauthorized,
  fetchImpl = fetch,
  createObjectURL = (blob) => URL.createObjectURL(blob),
  revokeObjectURL = (url) => URL.revokeObjectURL(url),
  blobCacheMax = 120,
} = {}) {
  const blobCache = new Map(); // attachment id -> Promise<object URL>, oldest first

  async function api(path, { method = 'GET', json, form, signal } = {}) {
    const headers = {};
    const token = getToken?.();
    if (token) headers.Authorization = `Bearer ${token}`;
    let body;
    if (json !== undefined) {
      headers['Content-Type'] = 'application/json';
      body = JSON.stringify(json);
    } else if (form) {
      body = form;
    }
    const res = await fetchImpl(path, {
      method,
      headers,
      body,
      credentials: 'same-origin',
      signal,
      referrerPolicy: 'no-referrer',
    });
    if (!res.ok) {
      let msg = res.statusText || `HTTP ${res.status}`;
      let code = null;
      try {
        const t = await res.text();
        try {
          const j = JSON.parse(t);
          code = typeof j.error?.code === 'string' ? j.error.code : null;
          msg = j.error?.message || j.error || j.message || t;
        } catch {
          msg = t || msg;
        }
      } catch { /* ignore */ }
      if (res.status === 401) onUnauthorized?.();
      throw new ApiError(res.status, typeof msg === 'string' ? msg : pretty(msg), code);
    }
    if (res.status === 204) return null;
    const ct = res.headers.get('content-type') || '';
    return ct.includes('json') ? res.json() : res.text();
  }

  function releaseBlob(id) {
    const p = blobCache.get(id);
    if (!p) return;
    blobCache.delete(id);
    p.then((u) => revokeObjectURL(u)).catch(() => {});
  }

  const clearBlobCache = () => [...blobCache.keys()].forEach(releaseBlob);

  function attachmentBlobUrl(id) {
    if (blobCache.has(id)) return blobCache.get(id);
    const token = getToken?.();
    const headers = token ? { Authorization: `Bearer ${token}` } : {};
    const p = fetchImpl(`/api/attachments/${encodeURIComponent(id)}`, {
      headers,
      credentials: 'same-origin',
      referrerPolicy: 'no-referrer',
    })
      .then((r) => {
        if (!r.ok) throw new Error(r.statusText);
        return r.blob();
      })
      .then((b) => createObjectURL(b));
    blobCache.set(id, p);
    while (blobCache.size > blobCacheMax) releaseBlob(blobCache.keys().next().value);
    p.catch(() => {
      if (blobCache.get(id) === p) blobCache.delete(id);
    });
    return p;
  }

  return { api, attachmentBlobUrl, releaseBlob, clearBlobCache };
}
