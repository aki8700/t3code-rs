#!/usr/bin/env node
// Zero-dependency static checker for t3code-rs web ES modules (Node.js 22+).
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const rootDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const webDir = path.join(rootDir, 'web');

const errors = [];
const warnings = [];

function listFiles(dir, predicate) {
  if (!fs.existsSync(dir)) return [];
  const results = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...listFiles(full, predicate));
    } else if (entry.isFile() && predicate(entry.name)) {
      results.push(full);
    }
  }
  return results.sort();
}

const allJsFiles = listFiles(webDir, (n) => n.endsWith('.js') || n.endsWith('.mjs'));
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

function canStartRegex(prevToken) {
  if (!prevToken) return true;
  if ('=([,:;!&|?{}~^+-*%<>'.includes(prevToken)) return true;
  return /^(?:return|case|throw|typeof|void|delete|in|of|instanceof|await|yield|else|do)$/.test(prevToken);
}

function stripComments(src) {
  // Strip line and block comments while preserving string, template, and regex literals.
  let out = '';
  let i = 0;
  let prevToken = '';
  const n = src.length;

  while (i < n) {
    const ch = src[i];
    if (ch === "'" || ch === '"' || ch === '`') {
      const quote = ch;
      let j = i + 1;
      while (j < n) {
        if (src[j] === '\\') {
          j += 2;
        } else if (src[j] === quote) {
          j += 1;
          break;
        } else {
          j += 1;
        }
      }
      out += src.slice(i, j);
      prevToken = quote;
      i = j;
      continue;
    }

    if (ch === '/' && src[i + 1] === '/') {
      let j = i + 2;
      while (j < n && src[j] !== '\n') j += 1;
      out += ' ';
      i = j;
      continue;
    }

    if (ch === '/' && src[i + 1] === '*') {
      const end = src.indexOf('*/', i + 2);
      const j = end === -1 ? n : end + 2;
      out += ' ';
      i = j;
      continue;
    }

    if (ch === '/' && canStartRegex(prevToken)) {
      let j = i + 1;
      let inClass = false;
      while (j < n) {
        const rc = src[j];
        if (rc === '\\') {
          j += 2;
        } else if (rc === '[' && !inClass) {
          inClass = true;
          j += 1;
        } else if (rc === ']' && inClass) {
          inClass = false;
          j += 1;
        } else if (rc === '/' && !inClass) {
          j += 1;
          while (j < n && /[a-z]/i.test(src[j])) j += 1;
          break;
        } else if (rc === '\n') {
          break;
        } else {
          j += 1;
        }
      }
      out += src.slice(i, j);
      prevToken = '/';
      i = j;
      continue;
    }

    out += ch;
    if (!/\s/.test(ch)) {
      if (/[A-Za-z0-9_$]/.test(ch)) {
        let j = i + 1;
        while (j < n && /[A-Za-z0-9_$]/.test(src[j])) j += 1;
        out += src.slice(i + 1, j);
        prevToken = src.slice(i, j);
        i = j;
        continue;
      }
      prevToken = ch;
    }
    i += 1;
  }
  return out;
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

  const importRe = /\b(import|export)\s+([^;'"]*?)\s+from\s+['"](\.[^'"]+)['"]/g;
  for (const m of src.matchAll(importRe)) {
    const kind = m[1];
    const clause = m[2].trim();
    const spec = m[3];
    const target = path.resolve(dir, spec);
    if (!fs.existsSync(target) || !fs.statSync(target).isFile()) {
      errors.push(`[import] ${rel(file)}: unresolved relative import '${spec}'`);
      continue;
    }
    const targetExports = getExports(target);

    if (kind === 'import') {
      const withoutNamed = clause.replace(/\{[^}]*\}/g, '').replace(/\*\s+as\s+[A-Za-z_$][\w$]*/g, '');
      const defaultPart = withoutNamed.replace(/,/g, '').trim();
      if (defaultPart && !targetExports.has('default')) {
        errors.push(`[export] ${rel(file)}: 'default' is not exported by '${spec}'`);
      }
    }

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
    if (/\beval\s*\(/.test(line) || /\(\s*0\s*,\s*eval\s*\)/.test(line)) {
      errors.push(`[security] ${rel(file)}:${ln}: forbidden 'eval('`);
    }
    if (/(?:^|[^\w$.])Function\s*\(/.test(line)) {
      errors.push(`[security] ${rel(file)}:${ln}: forbidden 'Function('`);
    }
    if (
      (/\.innerHTML\s*=\s*(?!['"`]\s*;)/.test(line) || /\[['"`]innerHTML['"`]\]\s*=/.test(line)) &&
      !line.includes('check-web-allow: innerHTML')
    ) {
      errors.push(`[security] ${rel(file)}:${ln}: forbidden dynamic innerHTML assignment`);
    }
    if (/\.insertAdjacentHTML\s*\(/.test(line) && !line.includes('check-web-allow: insertAdjacentHTML')) {
      errors.push(`[security] ${rel(file)}:${ln}: forbidden insertAdjacentHTML() call`);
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
