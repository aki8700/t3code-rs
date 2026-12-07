import test from 'node:test';
import assert from 'node:assert/strict';
import { ApiError, createApiClient } from './api-client.js';

test('api attaches Bearer token, parses JSON, and triggers onUnauthorized on 401', async () => {
  const calls = [];
  let unauth = 0;
  const client = createApiClient({
    getToken: () => 'secret-tok',
    onUnauthorized: () => { unauth++; },
    fetchImpl: async (path, opts) => {
      calls.push({ path, opts });
      if (path === '/ok') {
        return { ok: true, status: 200, headers: new Headers({ 'content-type': 'application/json' }), json: async () => ({ ok: true }) };
      }
      return { ok: false, status: 401, statusText: 'Unauthorized', text: async () => JSON.stringify({ error: { message: 'bad token' } }) };
    },
  });

  const res = await client.api('/ok', { method: 'POST', json: { a: 1 } });
  assert.deepEqual(res, { ok: true });
  assert.equal(calls[0].opts.headers.Authorization, 'Bearer secret-tok');
  assert.equal(calls[0].opts.headers['Content-Type'], 'application/json');

  await assert.rejects(() => client.api('/auth'), (err) => err instanceof ApiError && err.status === 401 && err.message === 'bad token');
  assert.equal(unauth, 1);
});

test('attachmentBlobUrl caches and evicts oldest entries past blobCacheMax', async () => {
  const revoked = [];
  let seq = 0;
  const client = createApiClient({
    getToken: () => '',
    fetchImpl: async () => ({ ok: true, blob: async () => ({ size: 1 }) }),
    createObjectURL: () => `blob:${++seq}`,
    revokeObjectURL: (u) => revoked.push(u),
    blobCacheMax: 2,
  });

  const u1 = await client.attachmentBlobUrl('a');
  const u1b = await client.attachmentBlobUrl('a');
  assert.equal(u1, u1b);
  await client.attachmentBlobUrl('b');
  await client.attachmentBlobUrl('c');
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(revoked, ['blob:1']);
});

test('revalidate sends If-None-Match and serves a fresh parse of the cached body on 304', async () => {
  const seen = [];
  const client = createApiClient({
    getToken: () => '',
    fetchImpl: async (path, opts) => {
      seen.push(opts.headers['If-None-Match'] || null);
      if (opts.headers['If-None-Match'] === 'W/"v1"') return { ok: false, status: 304, headers: new Headers() };
      return {
        ok: true,
        status: 200,
        headers: new Headers({ 'content-type': 'application/json', etag: 'W/"v1"' }),
        text: async () => JSON.stringify([{ id: 'a' }]),
        json: async () => [{ id: 'a' }],
      };
    },
  });
  const first = await client.api('/api/threads', { revalidate: true });
  first[0].id = 'mutated';
  const second = await client.api('/api/threads', { revalidate: true });
  assert.deepEqual(seen, [null, 'W/"v1"']);
  assert.deepEqual(second, [{ id: 'a' }]);
  // Without the option nothing is cached or conditional.
  await client.api('/api/threads');
  assert.equal(seen[2], null);
});
