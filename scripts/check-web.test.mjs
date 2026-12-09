import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const rootDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const checkWebPath = path.join(rootDir, 'scripts', 'check-web.mjs');

function runCheckWebWithFixture(setupFn) {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'check-web-test-'));
  try {
    fs.mkdirSync(path.join(tmpRoot, 'scripts'), { recursive: true });
    fs.mkdirSync(path.join(tmpRoot, 'web', 'js'), { recursive: true });
    fs.copyFileSync(checkWebPath, path.join(tmpRoot, 'scripts', 'check-web.mjs'));
    fs.writeFileSync(path.join(tmpRoot, 'web', 'package.json'), '{"type":"module"}\n');
    setupFn(tmpRoot);
    return spawnSync(process.execPath, [path.join(tmpRoot, 'scripts', 'check-web.mjs')], {
      encoding: 'utf8',
    });
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
}

test('rejects missing default export and named imports from 0-export modules', () => {
  const res = runCheckWebWithFixture((tmp) => {
    fs.writeFileSync(path.join(tmp, 'web', 'js', 'no_default.mjs'), 'export const x = 1;\n');
    fs.writeFileSync(path.join(tmp, 'web', 'js', 'empty.mjs'), 'const hidden = 1;\n');
    fs.writeFileSync(
      path.join(tmp, 'web', 'app.mjs'),
      "import missingDefault from './js/no_default.mjs';\nimport { missingNamed } from './js/empty.mjs';\nconsole.info(missingDefault, missingNamed);\n",
    );
  });
  assert.notEqual(res.status, 0);
  assert.match(res.stderr, /'default' is not exported by '\.\/js\/no_default\.mjs'/);
  assert.match(res.stderr, /'missingNamed' is not exported by '\.\/js\/empty\.mjs'/);
});

test('does not let regex literals hide broken imports via stripComments desync', () => {
  const res = runCheckWebWithFixture((tmp) => {
    fs.writeFileSync(path.join(tmp, 'web', 'js', 'mod.mjs'), 'export const ok = 1;\n');
    fs.writeFileSync(
      path.join(tmp, 'web', 'app.mjs'),
      'export const re = /foo\\/*bar/;\nimport { doesNotExist } from "./js/mod.mjs";\n/* end */\n',
    );
  });
  assert.notEqual(res.status, 0);
  assert.match(res.stderr, /'doesNotExist' is not exported by '\.\/js\/mod\.mjs'/);
});

test('scans nested subdirectories under web/js recursively', () => {
  const res = runCheckWebWithFixture((tmp) => {
    fs.mkdirSync(path.join(tmp, 'web', 'js', 'nested'), { recursive: true });
    fs.writeFileSync(path.join(tmp, 'web', 'js', 'nested', 'bad.mjs'), 'const broken = (((\n');
  });
  assert.notEqual(res.status, 0);
  assert.match(res.stderr, /web\/js\/nested\/bad\.mjs/);
});

test('blocks indirect eval, Function(), bracket innerHTML, and insertAdjacentHTML unless allowlisted', () => {
  const res = runCheckWebWithFixture((tmp) => {
    fs.writeFileSync(
      path.join(tmp, 'web', 'app.mjs'),
      [
        "const a = (0, eval)('1+1');",
        "const b = Function('return 1');",
        "document.body['innerHTML'] = a;",
        "document.body.insertAdjacentHTML('beforeend', b());",
      ].join('\n') + '\n',
    );
  });
  assert.notEqual(res.status, 0);
  assert.match(res.stderr, /forbidden 'eval\('/);
  assert.match(res.stderr, /forbidden 'Function\('/);
  assert.match(res.stderr, /forbidden dynamic innerHTML assignment/);
  assert.match(res.stderr, /forbidden insertAdjacentHTML\(\) call/);

  const allowed = runCheckWebWithFixture((tmp) => {
    fs.writeFileSync(path.join(tmp, 'web', 'js', 'has_default.mjs'), 'export default function helper() {}\n');
    fs.writeFileSync(
      path.join(tmp, 'web', 'app.mjs'),
      [
        "import helper from './js/has_default.mjs';",
        'export function myFunction() { return helper(); }',
        "document.body.insertAdjacentHTML('afterbegin', '<span></span>'); // check-web-allow: insertAdjacentHTML",
      ].join('\n') + '\n',
    );
  });
  assert.equal(allowed.status, 0, allowed.stderr);
  assert.match(allowed.stdout, /check-web: OK/);
});
