#!/usr/bin/env node
// Zero-dependency static checker for t3code-rs web ES modules (Node.js 22+).
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const rootDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const webDir = path.join(rootDir, 'web');
const jsDir = path.join(webDir, 'js');

const errors = [];
const warnings = [];

function listFiles(dir, predicate) {
  if (!fs.existsSync(dir)) return [];
  return fs.readdirSync(dir, { withFileTypes: true })
    .filter((d) => d.isFile() && predicate(d.name))
    .map((d) => path.join(dir, d.name))
    .sort();
}

const rootJsFiles = listFiles(webDir, (n) => n.endsWith('.js') || n.endsWith('.mjs'));
const moduleJsFiles = listFiles(jsDir, (n) => n.endsWith('.js') || n.endsWith('.mjs'));
const allJsFiles = [...rootJsFiles, ...moduleJsFiles];
const nonTestJsFiles = allJsFiles.filter((f) => !f.endsWith('.test.mjs') && !f.endsWith('.test.js'));

const rel = (p) => path.relative(rootDir, p).split(path.sep).join('/');

// 1. Syntax & ESM parse check via `node --check`
for (const file of allJsFiles) {
  try {
    execFileSync(process.execPath, ['--check', file], { stdio: 'pipe' });
  } catch (err) {
    const msg = err.stderr?.toString('utf8').trim() || err.message;
    errors.push(`[syntax] ${rel(file)}: ${msg}`);
  }
}

// 2. Relative import / export resolution
const exportCache = new Map();

function stripComments(src) {
  // Strip line and block comments while preserving string literals (including URLs like 'https://...').
  return src.replace(
    /('(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"|`(?:\\.|[^`\\])*`)|\/\*[\s\S]*?\*\/|\/\/[^\n]*/g,
    (match, str) => (str || ' '),
  );
}

function getExports(filePath) {
  if (exportCache.has(filePath)) return exportCache.get(filePath);
  const exportsSet = new Set();
  if (!fs.existsSync(filePath)) {
    exportCache.set(filePath, exportsSet);
    return exportsSet;
  }
  const src = stripComments(fs.readFileSync(filePath, 'utf8'));

  for (const m of src.matchAll(/\bexport\s+(?:async\s+)?(?:function|class)\s+([A-Za-z_$][\w$]*)/g)) {
    exportsSet.add(m[1]);
  }
  for (const m of src.matchAll(/\bexport\s+(?:const|let|var)\s+([A-Za-z_$][\w$]*)/g)) {
    exportsSet.add(m[1]);
  }
  for (const m of src.matchAll(/\bexport\s+(?:const|let|var)\s*\{([^}]+)\}/g)) {
    for (const part of m[1].split(',')) {
      const cleaned = part.trim();
      if (!cleaned) continue;
      const asMatch = /:\s*([A-Za-z_$][\w$]*)/.exec(cleaned);
      exportsSet.add(asMatch ? asMatch[1] : cleaned.split(/\s+/)[0]);
    }
  }
  for (const m of src.matchAll(/\bexport\s*\{([^}]+)\}/g)) {
    for (const part of m[1].split(',')) {
      const cleaned = part.trim();
      if (!cleaned) continue;
      const asMatch = /\bas\s+([A-Za-z_$][\w$]*)/.exec(cleaned);
      exportsSet.add(asMatch ? asMatch[1] : cleaned.split(/\s+/)[0]);
    }
  }
  if (/\bexport\s+default\b/.test(src)) {
    exportsSet.add('default');
  }

  exportCache.set(filePath, exportsSet);
  return exportsSet;
}

for (const file of allJsFiles) {
  const src = stripComments(fs.readFileSync(file, 'utf8'));
  const dir = path.dirname(file);

  const importRe = /\b(?:import|export)\s+([^;'"]*?)\s+from\s+['"](\.[^'"]+)['"]/g;
  for (const m of src.matchAll(importRe)) {
    const clause = m[1].trim();
    const spec = m[2];
    const target = path.resolve(dir, spec);
    if (!fs.existsSync(target) || !fs.statSync(target).isFile()) {
      errors.push(`[import] ${rel(file)}: unresolved relative import '${spec}'`);
      continue;
    }
    const targetExports = getExports(target);
    if (targetExports.size === 0) continue;

    const namedMatch = /\{([^}]+)\}/.exec(clause);
    if (namedMatch) {
      for (const item of namedMatch[1].split(',')) {
        const cleaned = item.trim();
        if (!cleaned) continue;
        const origName = cleaned.split(/\s+as\s+/)[0].trim();
        if (origName && !targetExports.has(origName)) {
          errors.push(`[export] ${rel(file)}: '${origName}' is not exported by '${spec}'`);
        }
      }
    }
  }

  for (const m of src.matchAll(/\bimport\s+['"](\.[^'"]+)['"]/g)) {
    const spec = m[1];
    const target = path.resolve(dir, spec);
    if (!fs.existsSync(target) || !fs.statSync(target).isFile()) {
      errors.push(`[import] ${rel(file)}: unresolved relative import '${spec}'`);
    }
  }
}

// 3. Security & quality guards (on non-test frontend JS)
for (const file of nonTestJsFiles) {
  const raw = fs.readFileSync(file, 'utf8');
  const lines = raw.split('\n');
  lines.forEach((line, idx) => {
    const ln = idx + 1;
    if (/\beval\s*\(/.test(line)) {
      errors.push(`[security] ${rel(file)}:${ln}: forbidden 'eval('`);
    }
    if (/\bnew\s+Function\s*\(/.test(line)) {
      errors.push(`[security] ${rel(file)}:${ln}: forbidden 'new Function('`);
    }
    if (/\.innerHTML\s*=\s*(?!['"`]\s*;)/.test(line) && !line.includes('check-web-allow: innerHTML')) {
      errors.push(`[security] ${rel(file)}:${ln}: forbidden dynamic innerHTML assignment`);
    }
    if (/\bconsole\.log\s*\(/.test(line)) {
      warnings.push(`[quality] ${rel(file)}:${ln}: console.log() left in frontend code`);
    }
  });
}

// 4. HTML <script src="..."> coverage check
const checkedSet = new Set(allJsFiles.map((f) => path.resolve(f)));
const htmlFiles = listFiles(webDir, (n) => n.endsWith('.html'));
for (const htmlFile of htmlFiles) {
  const html = fs.readFileSync(htmlFile, 'utf8');
  for (const m of html.matchAll(/<script\b[^>]*\bsrc=['"]([^'"]+)['"][^>]*>/gi)) {
    const srcAttr = m[1].trim();
    if (/^(?:https?:)?\/\//i.test(srcAttr)) continue;
    const normalized = srcAttr.startsWith('/') ? srcAttr.slice(1) : srcAttr;
    const resolved = path.resolve(webDir, normalized);
    if (!fs.existsSync(resolved)) {
      errors.push(`[html] ${rel(htmlFile)}: missing script '${srcAttr}'`);
    } else if (!checkedSet.has(resolved)) {
      errors.push(`[coverage] ${rel(htmlFile)}: script '${srcAttr}' is not included in check-web.mjs targets`);
    }
  }
}

for (const w of warnings) {
  console.warn(`WARN ${w}`);
}
if (errors.length > 0) {
  for (const e of errors) {
    console.error(`ERR  ${e}`);
  }
  process.exit(1);
}

console.log(`check-web: OK (${allJsFiles.length} JS files, ${htmlFiles.length} HTML files checked, ${warnings.length} warning(s))`);
