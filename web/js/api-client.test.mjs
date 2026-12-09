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

test('failed stale attachmentBlobUrl does not evict a newer cached Blob URL', async () => {
  let rejectFirst;
  let calls = 0;
  const revoked = [];
  const client = createApiClient({
    getToken: () => '',
    fetchImpl: () => {
      calls++;
      if (calls === 1) {
        return new Promise((_, reject) => { rejectFirst = reject; });
      }
      return Promise.resolve({ ok: true, blob: async () => ({ size: 1 }) });
    },
    createObjectURL: () => `blob:${calls}`,
    revokeObjectURL: (u) => revoked.push(u),
  });

  const p1 = client.attachmentBlobUrl('a');
  client.releaseBlob('a');
  const p2 = client.attachmentBlobUrl('a');
  const url2 = await p2;
  assert.equal(url2, 'blob:2');

  rejectFirst(new Error('network error'));
  await assert.rejects(() => p1, /network error/);
  await new Promise((r) => setTimeout(r, 0));

  // Newer cached promise must remain in cache and be revocable without leaking
  const url2Again = await client.attachmentBlobUrl('a');
  assert.equal(url2Again, 'blob:2');
  assert.equal(calls, 2);

  client.releaseBlob('a');
  await new Promise((r) => setTimeout(r, 0));
  assert.deepEqual(revoked, ['blob:2']);
});
