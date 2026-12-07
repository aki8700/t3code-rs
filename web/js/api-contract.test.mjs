import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { ApiError, createApiClient } from './api-client.js';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');

test('ApiError extracts unified error.code and error.message from REST error responses', async () => {
  const client = createApiClient({
    getToken: () => '',
    fetchImpl: async () => ({
      ok: false,
      status: 413,
      statusText: 'Payload Too Large',
      text: async () => JSON.stringify({
        error: { code: 'payload_too_large', message: 'attachment exceeds maximum size' },
      }),
    }),
  });

  await assert.rejects(
    () => client.api('/api/attachments', { method: 'POST' }),
    (err) => err instanceof ApiError
      && err.status === 413
      && err.code === 'payload_too_large'
      && err.message === 'attachment exceeds maximum size',
  );
});

test('frontend API paths match server route definitions', () => {
  const webFiles = [
    path.join(ROOT, 'web/app.js'),
    ...fs.readdirSync(path.join(ROOT, 'web/js'))
      .filter((f) => f.endsWith('.js') && !f.endsWith('.test.mjs'))
      .map((f) => path.join(ROOT, 'web/js', f)),
  ];
  const webSource = webFiles.map((f) => fs.readFileSync(f, 'utf8')).join('\n');

  const routeFiles = fs.readdirSync(path.join(ROOT, 'crates/server/src/routes'))
    .filter((f) => f.endsWith('.rs'))
    .map((f) => path.join(ROOT, 'crates/server/src/routes', f));
  const serverSource = routeFiles.map((f) => fs.readFileSync(f, 'utf8')).join('\n');

  const coreEndpoints = [
    '/api/meta',
    '/api/projects',
    '/api/threads',
    '/api/settings',
    '/api/pause-all',
    '/api/monitor',
    '/api/providers',
    '/api/search',
    '/api/usage',
    '/api/task-board',
    '/api/attachments',
    '/api/notifications',
    '/api/memory',
    '/ws',
  ];

  for (const endpoint of coreEndpoints) {
    assert.ok(serverSource.includes(`"${endpoint}"`), `server route missing: ${endpoint}`);
    assert.ok(webSource.includes(endpoint), `web client missing reference: ${endpoint}`);
  }
});

test('WsServerMessage variants in protocol.rs are handled by web client', () => {
  const protocolSrc = fs.readFileSync(path.join(ROOT, 'crates/core/src/protocol.rs'), 'utf8');
  const wsEnumMatch = protocolSrc.match(/pub enum WsServerMessage \{([\s\S]*?)\n\}/);
  assert.ok(wsEnumMatch, 'WsServerMessage enum not found in protocol.rs');

  const variants = [...wsEnumMatch[1].matchAll(/^\s+([A-Z][A-Za-z0-9]+)\s*[\{,]/gm)]
    .map((m) => m[1].replace(/([a-z0-9])([A-Z])/g, '$1_$2').toLowerCase());
  assert.ok(variants.length >= 10, `expected >= 10 WsServerMessage variants, got ${variants.length}`);

  const webFiles = [
    path.join(ROOT, 'web/app.js'),
    ...fs.readdirSync(path.join(ROOT, 'web/js'))
      .filter((f) => f.endsWith('.js') && !f.endsWith('.test.mjs'))
      .map((f) => path.join(ROOT, 'web/js', f)),
  ];
  const webSource = webFiles.map((f) => fs.readFileSync(f, 'utf8')).join('\n');

  for (const typeName of variants) {
    assert.ok(
      webSource.includes(`'${typeName}'`) || webSource.includes(`"${typeName}"`),
      `WsServerMessage variant '${typeName}' is not referenced in web/ source`,
    );
  }
});
