import test from 'node:test';
import assert from 'node:assert/strict';
import { md, mdInline, typstText } from './markdown.js';

test('inline Typst keeps its expression and readable source fallback', () => {
  const html = md('比率は $frac(a, b)$ です。');
  assert.match(html, /<t3-typst data-kind="inline" data-source="frac\(a, b\)">\$frac\(a, b\)\$<\/t3-typst>/);
  assert.match(mdInline('式は $x < y$'), /data-source="x &lt; y">\$x &lt; y\$/);
});

test('display Typst renders one-line and multiline equations', () => {
  const html = md('前の段落\n$ x^2 $\n$\nsum_(k=1)^n k\n$\n後の段落');
  assert.match(html, /<\/p><t3-typst data-kind="display" data-source="x\^2">\$ x\^2 \$/);
  assert.match(html, /<t3-typst data-kind="display" data-source="sum_\(k=1\)\^n k">\$\nsum_\(k=1\)\^n k\n\$<\/t3-typst><p>後の段落<\/p>/);
});

test('Typst source blocks show a preview alongside the original copyable code', () => {
  const html = md('```typst\n= 見出し\n$frac(a, b)$\n```');
  assert.match(html, /<t3-typst data-kind="document" data-source="= 見出し\n\$frac\(a, b\)\$"><\/t3-typst>/);
  assert.match(html, /data-copy/);
  assert.match(html, /<code>= 見出し\n\$frac\(a, b\)\$<\/code>/);
});

test('literal dollar signs in code, prices, escapes and links stay uncompiled', () => {
  const html = md('Prices are $5 and $10. Escaped \\$frac(a,b)$.\n\n'
    + '`$x^2$` [link](https://example.com/$path$) https://example.com/$other$\n\n'
    + '```sh\necho "$HOME $x^2$"\n```\n\nIncomplete $x^2');
  assert.doesNotMatch(html, /<t3-typst/);
  assert.match(html, /Prices are \$5 and \$10/);
  assert.match(html, /<code>\$x\^2\$<\/code>/);
  assert.match(html, /href="https:\/\/example.com\/\$path\$"/);
  assert.match(html, /href="https:\/\/example.com\/\$other\$"/);
  assert.ok(html.includes('$HOME $x^2$'));
});

test('unfinished code and display blocks stay uncompiled', () => {
  assert.doesNotMatch(md('```typst\n$x^2$'), /<t3-typst/);
  assert.doesNotMatch(md('$\nx^2'), /<t3-typst/);
});

test('other Markdown keeps formatting on subsequent paragraph lines', () => {
  const html = md('式は $x$ です。\n**太字** *斜体* `code`');
  assert.match(html, /<br><strong>太字<\/strong> <em>斜体<\/em> <code>code<\/code>/);
});

test('user messages keep plain text while showing Typst and escaping HTML', () => {
  const html = typstText('**文字** <script>alert(1)</script>\n`$a$` と $x < y$');
  assert.match(html, /^\*\*文字\*\* &lt;script&gt;alert\(1\)&lt;\/script&gt;\n`\$a\$` と /);
  assert.match(html, /data-source="x &lt; y">\$x &lt; y\$/);
  assert.doesNotMatch(html, /<(?:strong|script|code)\b/);
});

test('double-dollar display math renders on one line, as a block and within text', () => {
  assert.match(md('$$E = m c^2$$'), /^<t3-typst data-kind="display" data-source="E = m c\^2">\$\$E = m c\^2\$\$<\/t3-typst>$/);
  assert.match(md('前\n$$\nfrac(a, b)\n$$\n後'), /<t3-typst data-kind="display" data-source="frac\(a, b\)">/);
  assert.match(md('つまり $$x < y$$ です。'), /data-kind="display" data-source="x &lt; y">\$\$x &lt; y\$\$/);
  assert.doesNotMatch(md('$$\nx\n$'), /<t3-typst/);
  assert.doesNotMatch(md('PID は $$ です'), /<t3-typst/);
});

test('Japanese prices and shell text keep their dollars', () => {
  assert.doesNotMatch(md('$5 と $10、$5と$10、US$3'), /<t3-typst/);
});
