import {
  $, $$, h, iconEl, ibtn,
  fmtDur, fmtBytes, fmtNum, fmtTok, fmtUsd, rafThrottle, clip, oneLine, pretty,
  isNarrow, compactPath, cleanTitle, resolveThreadId, pstr, textOf, toast,
  copyText, isDesktop, ipc, provLabel, provDot, TERMINAL_RUN, isBusy,
} from './util.js';
import { md, mdEl, typstText } from './markdown.js';
import { fileEntries, changedFiles, patchLines } from './patch.js';
import { createFinishedHistory } from './timeline-history.js';
import { createLiveTail } from './live-tail.js';

const STEP_KINDS = new Set(['tool_call', 'tool_result', 'command_execution', 'file_change', 'subagent', 'handoff']);
const SEARCH_NOTICES = new Set(['file_search', 'web_search']);
const noticeType = (it) => (it.kind === 'system_notice' ? it.payload?.type || '' : '');
const isStep = (it) => STEP_KINDS.has(it.kind) || SEARCH_NOTICES.has(noticeType(it));
const isErrorNotice = (p) => p?.status === 'failed' || p?.level === 'error' || p?.is_error === true;
const TOOL_VERBS = [
  [/^(bash|shell|exec|exec_command|run_command|run_shell_command|command|local_shell)$/i, 'コマンド実行', 'terminal'],
  [/^(read|read_file|view|view_file|cat)$/i, 'ファイル読込', 'file'],
  [/^(edit|write|multiedit|multi_edit|notebookedit|write_file|edit_file|replace|patch|apply_patch|str_replace_based_edit_tool)$/i, 'ファイル編集', 'filePen'],
  [/^(grep|glob|search|ls|list|list_dir|list_directory|find|search_files|grep_search|toolsearch)$/i, '検索', 'search'],
  [/^(web_?search|web_?fetch|google_web_search|fetch|read_url)$/i, 'Web 参照', 'globe'],
  [/^(task|agent|subagent|delegate_task|mcp__.*delegate_task)$/i, 'サブエージェント', 'bot'],
];
const callIdOf = (p) => p?.tool_use_id || p?.callID || p?.call_id || p?.id || null;
const resultText = (p) => textOf(p?.output ?? p?.content ?? p?.result ?? p?.state?.output ?? p?.state?.error ?? p?.error ?? p?.text ?? p);
const isErrorResult = (p) => !!(p?.is_error || p?.error || p?.state?.status === 'error' || p?.status === 'failed');
const STEPS_VISIBLE = 8;
const FOLD_COUNTS = [
  ['コマンド', (it) => it.kind === 'command_execution'],
  ['ツール', (it) => it.kind === 'tool_call'],
  ['編集', (it) => it.kind === 'file_change'],
  ['検索', (it) => SEARCH_NOTICES.has(noticeType(it))],
  ['サブエージェント', (it) => it.kind === 'subagent'],
  ['思考', (it) => it.kind === 'reasoning'],
  ['途中経過', (it) => it.kind === 'assistant_message'],
  ['通知', (it) => noticeType(it) === 'notification'],
];
const isRunDone = (run, fallback) => (run ? !['queued', 'running', 'waiting-for-children', 'rate-limited'].includes(run.status) : fallback);

export function createTimelineView({
  state,
  api,
  attachmentBlobUrl,
  curThread,
  threadById,
  latestRun,
  statusLabel,
  openThread,
  openModal,
  setRail,
  loadDetailSoon,
  refreshDiffSoon,
  renderSidebarSoon,
  onPendingChange = () => {},
  loadOlder,
  ui = {},
  doc = typeof document !== 'undefined' ? document : null,
  loc = typeof location !== 'undefined' ? location : { origin: '' },
  now = () => Date.now(),
  raf = typeof requestAnimationFrame === 'function' ? requestAnimationFrame : (fn) => fn(),
  cssEscape = (v) => (typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : String(v).replace(/["\\]/g, '\\$&')),
} = {}) {
  const S = state;
  const $q = ui.$ || $;
  const $$q = ui.$$ || $$;
  const hFn = ui.h || h;
  const iconFn = ui.iconEl || iconEl;
  const ibtnFn = ui.ibtn || ibtn;
  const fmtDurFn = ui.fmtDur || fmtDur;
  const fmtBytesFn = ui.fmtBytes || fmtBytes;
  const fmtNumFn = ui.fmtNum || fmtNum;
  const fmtTokFn = ui.fmtTok || fmtTok;
  const fmtUsdFn = ui.fmtUsd || fmtUsd;
  const rafFn = ui.rafThrottle || rafThrottle;
  const clipFn = ui.clip || clip;
  const oneLineFn = ui.oneLine || oneLine;
  const prettyFn = ui.pretty || pretty;
  const isNarrowFn = ui.isNarrow || isNarrow;
  const compactPathFn = ui.compactPath || compactPath;
  const cleanTitleFn = ui.cleanTitle || cleanTitle;
  const resolveThreadIdFn = ui.resolveThreadId || resolveThreadId;
  const pstrFn = ui.pstr || pstr;
  const textOfFn = ui.textOf || textOf;
  const toastFn = ui.toast || toast;
  const copyTextFn = ui.copyText || copyText;
  const isDesktopFn = ui.isDesktop || isDesktop;
  const ipcFn = ui.ipc || ipc;
  const provLabelFn = ui.provLabel || provLabel;
  const provDotFn = ui.provDot || provDot;
  const isBusyFn = ui.isBusy || isBusy;
  const mdFn = ui.md || md;
  const mdElFn = ui.mdEl || mdEl;
  const fileEntriesFn = ui.fileEntries || fileEntries;
  const changedFilesFn = ui.changedFiles || changedFiles;
  const patchLinesFn = ui.patchLines || patchLines;
  const createFinishedHistoryFn = ui.createFinishedHistory || createFinishedHistory;
  const createLiveTailFn = ui.createLiveTail || createLiveTail;

  const tl = () => $q('#timeline');
  const scroller = () => $q('#tl-scroll');

  function nearBottom() {
    const s = scroller();
    return s.scrollHeight - s.scrollTop - s.clientHeight < 140;
  }
  function scrollBottom(force) {
    const s = scroller();
    if (force || S.stick) { s.scrollTop = s.scrollHeight; S.stick = true; }
    $q('#btn-jump').hidden = S.stick;
  }

  async function openAttachment(id, name, isImage) {
    // The desktop shell has no download handler; hand files to the system browser instead.
    if (!isImage && isDesktopFn()) { ipcFn(`open-external:${loc.origin}/api/attachments/${encodeURIComponent(id)}`); return; }
    try {
      const url = await attachmentBlobUrl(id);
      if (isImage) {
        openModal(name, (body) => body.append(hFn('img', { class: 'lightbox', src: url, alt: name })), { cls: 'wide' });
      } else {
        const a = hFn('a', { href: url, download: name });
        doc?.body?.append(a);
        a.click();
        a.remove();
      }
    } catch { toastFn('添付を開けません', 'err'); }
  }
  function attThumb(id) {
    const a = (S.detail?.attachments || []).find((x) => x.id === id);
    const name = a?.filename || '添付';
    if (a && !/^image\//.test(a.mime_type || '')) {
      return hFn('button', { class: 'att-file', type: 'button', title: `${name} をダウンロード`, onclick: () => openAttachment(id, name, false) },
        iconFn('file'), hFn('span', { text: name }), hFn('small', { text: fmtBytesFn(a.size_bytes) }));
    }
    const img = hFn('img', { alt: name });
    const btn = hFn('button', { class: 'att-thumb', type: 'button', title: name, onclick: () => openAttachment(id, name, true) }, img);
    attachmentBlobUrl(id).then((u) => { img.src = u; }).catch(() => { img.alt = `${name}（読み込み失敗）`; });
    return btn;
  }

  // ── compact task step cards ──
  const badge = (text, kind = '', title) => hFn('span', { class: `sbadge ${kind}`, text, title });

  function pre(text, max = 40000) {
    const s = String(text ?? '');
    const el = hFn('div', { class: 'outbox' }, hFn('pre', { text: s.length > max ? `${s.slice(0, max)}\n… （表示は先頭 ${fmtNumFn(max)} 文字。コピーで全文）` : s }));
    el.append(ibtnFn('copy', 'コピー', () => copyTextFn(s), 'xs ocopy'));
    return el;
  }
  /** Output block that starts as a preview when the text is huge. */
  function outputBlock(text) {
    const s = String(text ?? '');
    const lines = s.split('\n');
    if (s.length <= 3000 && lines.length <= 40) return pre(s);
    const preview = lines.slice(0, 40).join('\n').slice(0, 3000);
    const box = hFn('div', { class: 'out-trunc' }, pre(`${preview}\n…`));
    box.append(hFn('button', { type: 'button', class: 'btn xs out-more', text: `すべて表示（${fmtNumFn(s.length)} 文字・${fmtNumFn(lines.length)} 行）`, onclick: () => box.replaceChildren(pre(s, 200000)) }));
    return box;
  }
  const section = (label, node) => hFn('div', { class: 's-sec' }, hFn('div', { class: 's-lab', text: label }), node);

  /** One single-line expandable row. The body is built lazily on first expand (outputs can be huge). */
  function stepRow({ item, icon, verb, target, targetTitle, badges = [], sections = [], cls = '', trailing, open = false }) {
    const body = hFn('div', { class: 's-body' });
    const bytes = hFn('span', { class: 'sbytes' });
    const badgeBox = hFn('span', { class: 's-badges' }, badges, bytes);
    const el = hFn('details', { class: `step ${cls}`, dataset: { item: item.id }, open },
      hFn('summary', {}, iconFn(icon, 's-ic'), hFn('span', { class: 's-verb', text: verb }), hFn('span', { class: 's-target', text: target, title: targetTitle || target }), badgeBox, trailing, iconFn('chevron', 's-chev')),
      body);
    const queue = [...sections];
    const flush = () => { if (el.open) while (queue.length) body.append(queue.shift()()); };
    el.addEventListener('toggle', flush);
    if (open) flush();
    let raw = 0; let stored = 0;
    el.addBytes = (it) => {
      raw += Number(it.raw_bytes) || 0;
      stored += Number(it.compressed_bytes ?? it.raw_bytes) || 0;
      if (raw < 1024) return;
      const squeezed = stored > 0 && stored < raw;
      bytes.className = `sbytes sbadge${squeezed ? ' zip' : ''}`;
      bytes.textContent = squeezed ? `${fmtBytesFn(raw)} → ${fmtBytesFn(stored)}` : fmtBytesFn(raw);
      bytes.title = squeezed ? `zstd 圧縮で ${((1 - stored / raw) * 100).toFixed(0)}% 削減` : 'ペイロードサイズ';
    };
    el.addSection = (fn) => { queue.push(fn); flush(); };
    el.addBadge = (b) => badgeBox.prepend(b);
    el.addBytes(item);
    return el;
  }

  // ── file changes ──
  const lineBadges = (add, del) => [add ? badge(`+${add}`, 'plus') : null, del ? badge(`−${del}`, 'minus') : null].filter(Boolean);
  function fileBlock(f, open) {
    if (!f.patch) {
      return hFn('button', { class: 'fchip', type: 'button', title: `${f.path}\nGit 差分を開く`, onclick: () => setRail('diff') },
        hFn('span', { class: `fk ${f.letter}`, text: f.letter }), hFn('span', { class: 'p', text: compactPathFn(f.path) }), lineBadges(f.add, f.del));
    }
    const d = hFn('details', { class: 'finline', open },
      hFn('summary', {}, iconFn('chevron', 's-chev'), hFn('span', { class: `fk ${f.letter}`, text: f.letter }), hFn('span', { class: 'p', title: f.path, text: compactPathFn(f.path) }),
        lineBadges(f.add, f.del), ibtnFn('copy', 'パスをコピー', (e) => { e.preventDefault(); e.stopPropagation(); copyTextFn(f.path, 'パスをコピーしました'); }, 'xs')));
    let drawn = false;
    const draw = () => { if (d.open && !drawn) { drawn = true; d.append(patchLinesFn(f.patch, 400, f.path)); } };
    d.addEventListener('toggle', draw);
    draw();
    return d;
  }

  function buildStep(item) {
    const p = item.payload;
    const sum = item.summary || '';
    switch (SEARCH_NOTICES.has(noticeType(item)) ? 'search' : item.kind) {
      case 'search': {
        const patterns = [...new Set([p.pattern, ...(Array.isArray(p.patterns) ? p.patterns : []), p.query].filter((x) => typeof x === 'string' && x))];
        const web = p.type === 'web_search';
        const target = patterns.join(' · ') || p.title || sum || '検索';
        return stepRow({
          item, icon: web ? 'globe' : 'search', verb: web ? 'Web 検索' : 'ファイル検索', target: oneLineFn(target, 220),
          badges: isErrorNotice(p) ? [badge('エラー', 'bad')] : [], cls: isErrorNotice(p) ? 'search bad' : 'search',
          sections: [() => section('検索語', pre(patterns.join('\n') || target))],
        });
      }
      case 'tool_call': {
        const name = pstrFn(p, 'name', 'tool', 'tool_name', 'title') || (p?.type === 'web_search' ? 'web_search' : '') || sum || 'tool';
        const args = p?.input ?? p?.arguments ?? p?.args ?? p?.params ?? p?.state?.input ?? p;
        const found = typeof args === 'string' ? args
          : args?.command ?? args?.file_path ?? args?.filePath ?? args?.path ?? args?.query ?? args?.pattern ?? args?.url ?? args?.description ?? p?.query ?? p?.state?.title ?? '';
        const [, verb, icon] = TOOL_VERBS.find(([re]) => re.test(name)) || [null, 'ツール呼び出し', 'tool'];
        const specific = verb !== 'ツール呼び出し';
        const label = p?.server ? `${p.server} · ${name}` : name;
        const target = oneLineFn(textOfFn(found) || sum, 220);
        const out = textOfFn(p?.output ?? p?.state?.output);
        const bad = isErrorResult(p);
        const row = stepRow({
          item, icon, verb, target: specific ? target || label : [label, target && target !== label ? target : ''].filter(Boolean).join(' '),
          cls: bad ? 'tool bad' : 'tool', badges: bad ? [badge('エラー', 'bad')] : [],
          sections: [() => section(`入力 · ${label}`, pre(prettyFn(args))), ...(out ? [() => section('出力', outputBlock(out))] : [])],
        });
        row.output = out;
        return row;
      }
      case 'tool_result': {
        const out = resultText(p) || sum;
        const bad = isErrorResult(p);
        return stepRow({ item, icon: bad ? 'alert' : 'check', verb: 'ツール結果', target: oneLineFn(out, 220), badges: bad ? [badge('エラー', 'bad')] : [], cls: bad ? 'tool bad' : 'tool', sections: [() => section('出力', outputBlock(out))] });
      }
      case 'command_execution': {
        const cmd = pstrFn(p, 'command', 'cmd', 'title') || (Array.isArray(p?.command) ? p.command.join(' ') : '') || sum || pstrFn(p, 'step_type');
        const userShell = p?.source === 'user_shell';
        if (p?.source === 'gemini_app') return stepRow({
          item, icon: 'bot', verb: 'Gemini', target: oneLineFn(cmd, 260), cls: 'cmd', open: true,
          sections: [() => section('回答', outputBlock(pstrFn(p, 'stdout')))],
        });
        const verifyHook = p?.source === 'verify_hook';
        const out = userShell
          ? pstrFn(p, 'output') || [textOfFn(p?.stdout), textOfFn(p?.stderr)].filter(Boolean).join('\n')
          : [textOfFn(p?.output ?? p?.stdout ?? p?.aggregated_output ?? p?.state?.output), textOfFn(p?.stderr)].filter(Boolean).join('\n');
        const code = p?.exit_code ?? p?.exitCode ?? p?.code;
        const timedOut = p?.timed_out === true;
        const bad = timedOut || (code != null && Number(code) !== 0);
        const dur = Number(p?.duration_ms);
        const badges = [
          timedOut ? badge('timeout', 'bad') : code == null ? null : badge(`exit ${code}`, bad ? 'bad' : 'good'),
          (userShell || verifyHook) && Number.isFinite(dur) ? badge(fmtDurFn(dur)) : null,
        ].filter(Boolean);
        return stepRow({
          item, icon: 'terminal', verb: verifyHook ? '自動検証' : userShell ? 'シェル実行' : 'コマンド実行', target: oneLineFn(cmd, 260),
          cls: `cmd${userShell ? ' user-shell' : ''}${verifyHook ? ' verify-hook' : ''}${bad ? ' bad' : ''}`,
          badges, open: userShell || (verifyHook && bad),
          sections: [
            () => section(p?.cwd ? `コマンド (${compactPathFn(p.cwd)})` : 'コマンド', pre(cmd)),
            () => section('出力', out ? outputBlock(out) : hFn('div', { class: 'muted', text: '出力はありません' })),
          ],
        });
      }
      case 'file_change': {
        const files = changedFilesFn(p);
        const add = files.reduce((a, f) => a + f.add, 0); const del = files.reduce((a, f) => a + f.del, 0);
        const target = files.length ? `${compactPathFn(files[0].path)}${files.length > 1 ? ` 他 ${files.length - 1} 件` : ''}` : oneLineFn(sum || pstrFn(p, 'step_type') || 'ファイル', 220);
        return stepRow({
          item, icon: 'filePen', verb: 'ファイル変更', target, targetTitle: files.map((f) => f.path).join('\n'), cls: 'fchg',
          badges: lineBadges(add, del),
          sections: [() => (files.length ? hFn('div', { class: 'files' }, files.slice(0, 80).map((f) => fileBlock(f, files.length <= 3)))
            : hFn('div', { class: 'muted', text: '変更内容の詳細はありません' }))],
        });
      }
      case 'subagent': {
        const cid = resolveThreadIdFn(pstrFn(p, 'child_thread_id', 'childThreadId') || pstrFn(p, 'thread_id'));
        const child = cid ? threadById(cid) : null;
        const st = child?.status || pstrFn(p, 'status') || 'idle';
        const title = cleanTitleFn(child?.title || pstrFn(p, 'title', 'name', 'task') || sum || 'サブエージェント');
        const provider = p?.provider;
        const sel = child?.model_selection || (provider ? { provider, model: p.model } : null);
        const prompt = pstrFn(p, 'prompt', 'task');
        const result = typeof p?.result === 'string' ? p.result : pstrFn(p?.result, 'text', 'summary', 'content', 'message') || (Array.isArray(p?.result) ? textOfFn(p.result) : '');
        const progress = pstrFn(p, 'progress');
        const row = stepRow({
          item, icon: 'bot', verb: 'サブエージェント', target: title, cls: 'sub',
          badges: [sel ? hFn('span', { class: 'sbadge prov' }, provDotFn(sel.provider), provLabelFn(sel.provider)) : null, hFn('span', { class: `sbadge sub-status s-${st}`, text: statusLabel(st) })].filter(Boolean),
          trailing: cid ? hFn('button', { class: 'btn xs open-child', type: 'button', text: 'スレッドを開く →', onclick: (e) => { e.preventDefault(); openThread(cid); } }) : null,
          sections: [
            ...(prompt ? [() => hFn('details', { class: 'sub-prompt' }, hFn('summary', {}, iconFn('chevron', 's-chev'), hFn('span', { text: '指示内容（プロンプト）' }), hFn('small', { text: `${fmtNumFn(prompt.length)}文字` })), pre(prompt))] : []),
            ...(progress && !result ? [() => section('進捗', hFn('div', { class: 'muted', text: progress }))] : []),
            () => section('結果', result ? mdElFn(result, 'md sub-result') : hFn('div', { class: 'muted', text: 'まだ結果はありません' })),
          ],
        });
        row.dataset.child = cid;
        return row;
      }
      case 'handoff': {
        const text = pstrFn(p, 'summary', 'text', 'content') || sum || 'コンテキストを引き継ぎました';
        return stepRow({ item, icon: 'handoff', verb: 'コンテキスト引き継ぎ', target: oneLineFn(text, 160), cls: 'handoff', sections: [() => mdElFn(text)] });
      }
      default:
        return null;
    }
  }

  const callRows = new Map(); // `${run}:${callId}` -> tool_call row, so results fold into their call

  /** Appends an item to `container` (before `before`), grouping consecutive steps into one stack. */
  function appendItem(item, container, before = null) {
    if (!isStep(item)) { const el = renderMessage(item); if (el) container.insertBefore(el, before); return; }
    const cid = callIdOf(item.payload);
    const key = cid ? `${item.run_id}:${cid}` : null;
    if (item.kind === 'tool_result' && key && callRows.has(key)) {
      const row = callRows.get(key);
      callRows.delete(key);
      const out = resultText(item.payload) || item.summary || '';
      row.dataset.also = item.id;
      if (isErrorResult(item.payload)) { row.classList.add('bad'); row.addBadge(badge('エラー', 'bad')); }
      row.addBytes(item);
      if (out !== row.output) row.addSection(() => section('出力', outputBlock(out)));
      return;
    }
    let group = before ? before.previousElementSibling : container.lastElementChild;
    if (!group?.classList.contains('steps') || group.dataset.run !== item.run_id) {
      const g = hFn('div', { class: 'steps', dataset: { run: item.run_id } });
      g.append(hFn('button', {
        class: 'steps-more', type: 'button', hidden: true,
        onclick: () => { g.classList.toggle('expanded'); labelSteps(g); },
      }));
      container.insertBefore(g, before);
      group = g;
    }
    const row = buildStep(item);
    group.append(row);
    if (item.kind === 'tool_call' && key) callRows.set(key, row);
    labelSteps(group);
  }
  function labelSteps(g) {
    const n = g.childElementCount - 1;
    const btn = g.firstElementChild;
    btn.hidden = n <= STEPS_VISIBLE || !!g.closest('.work-fold');
    btn.textContent = g.classList.contains('expanded') ? '以前のステップを隠す' : `以前の ${n - STEPS_VISIBLE} ステップを表示`;
  }

  // ── "worked for X" fold of a finished run ──
  const foldIndex = new Map(); // item id -> work fold that contains it
  let keepOpen = new Set(); // item ids whose <details> the reader had open before a re-render
  function foldLabel(items, durationMs) {
    const counts = FOLD_COUNTS.map(([label, test]) => [label, items.filter(test).length]).filter(([, n]) => n > 0);
    const parts = counts.map(([label, n]) => `${label} ${fmtNumFn(n)}`);
    if (durationMs > 0) parts.unshift(`${fmtDurFn(durationMs).replace(/\.\d秒$/, '秒')}作業`);
    if (!counts.length) parts.push(`作業ステップ ${fmtNumFn(items.length)}`);
    return parts.join(' · ');
  }
  /** Collapsed summary row; the step DOM is only built when the reader opens it. */
  function workFold(items, durationMs) {
    const body = hFn('div', { class: 'wf-body' });
    const bad = items.filter((it) => (it.kind === 'command_execution' && Number(it.payload?.exitCode ?? it.payload?.exit_code ?? 0) !== 0) || (it.kind === 'subagent' && it.payload?.status === 'failed')).length;
    const el = hFn('details', { class: 'work-fold', dataset: { last: items.at(-1).id } },
      hFn('summary', {}, iconFn('chevron', 's-chev'), hFn('span', { class: 'wf-sum', text: foldLabel(items, durationMs) }), bad ? hFn('span', { class: 'wf-bad', title: '失敗したステップ', text: `失敗 ${bad}` }) : null),
      body);
    let built = false;
    el.build = () => {
      if (built) return;
      built = true;
      for (const it of items) appendItem(it, body);
      $$q('.steps', body).forEach((g) => g.classList.add('expanded'));
      $$q('details[data-item]', body).forEach((d) => { if (keepOpen.has(d.dataset.item)) d.open = true; });
    };
    el.addEventListener('toggle', () => { if (el.open) el.build(); });
    for (const it of items) foldIndex.set(it.id, el);
    return el;
  }

  /** Renders one finished stretch: user message(s) → work fold → final answer → trailing notes. */
  const appendFinished = createFinishedHistoryFn({
    appendItem,
    workFold,
    noticeType,
    searchNotices: SEARCH_NOTICES,
    fileEntries: fileEntriesFn,
    isStep,
    isErrorNotice,
    isKeptOpen: (id) => keepOpen.has(id),
  });

  // ── messages ──
  /** Rough visual line count, so that long prompts fold without forcing a layout. */
  function isLongText(text) {
    const perLine = isNarrowFn() ? 40 : 78;
    let lines = 0;
    for (const l of String(text).split('\n')) {
      lines += Math.max(1, Math.ceil((l.length + (l.match(/[^\u0000-\u00ff]/g)?.length || 0)) / perLine));
      if (lines > 14) return true;
    }
    return false;
  }
  function userBubble(text, key) {
    const bubble = hFn('div', { class: 'bubble', text });
    if (text.includes('$') || /\btypst\b/i.test(text)) {
      bubble.innerHTML = typstText(text); // check-web-allow: innerHTML (typstText() escapes all source)
    }
    if (!isLongText(text)) return [bubble];
    const btn = hFn('button', { type: 'button', class: 'bubble-toggle' });
    const set = (open) => {
      bubble.classList.toggle('clamp', !open);
      btn.textContent = open ? '折りたたむ' : '全文を表示';
      btn.setAttribute('aria-expanded', String(open));
    };
    btn.onclick = () => {
      const open = bubble.classList.contains('clamp');
      open ? S.expandedMsgs.add(key) : S.expandedMsgs.delete(key);
      S.stick = false;
      set(open);
      if (!open) bubble.scrollIntoView({ block: 'nearest' });
    };
    set(S.expandedMsgs.has(key));
    return [bubble, btn];
  }

  /** system_notice → one compact line. Payloads are never dumped as JSON; empty checkpoints are hidden. */
  function renderNotice(item) {
    const p = item.payload && typeof item.payload === 'object' ? item.payload : { message: String(item.payload ?? '') };
    const id = { item: item.id };
    if (p.type === 'checkpoint') {
      const files = fileEntriesFn(p);
      if (!files.length) return null;
      return hFn('button', { type: 'button', class: 'ckpt', dataset: id, title: `${files.map((f) => f.path).join('\n')}\nGit 差分を開く`, onclick: () => setRail('diff') },
        iconFn('filePen'), hFn('span', { text: `${fmtNumFn(files.length)} ファイル変更` }));
    }
    const bad = isErrorNotice(p);
    let text; let cid = '';
    if (p.type === 'notification') {
      text = p.summary || p.title || 'システム通知';
      cid = resolveThreadIdFn(p.source?.childThreadId || p.child_thread_id);
    } else {
      text = p.title || p.message || p.type || 'システム通知';
      const detail = p.type === 'error' ? p.failure?.message : '';
      if (detail && detail !== text) text = `${text}: ${detail}`;
    }
    text = String(typeof text === 'string' ? text : 'システム通知');
    return hFn('div', { class: `notice${bad ? ' err' : ''}`, dataset: id }, iconFn(bad ? 'alert' : 'info'),
      hFn('span', { class: 'notice-text', title: clipFn(text, 600), text: oneLineFn(text, 240) }),
      cid ? hFn('button', { type: 'button', class: 'link notice-open', text: 'スレッドを開く →', onclick: () => openThread(cid) }) : null);
  }

  function renderMessage(item) {
    const p = item.payload;
    const kind = item.kind;
    const sum = item.summary || '';
    const id = { dataset: { item: item.id } };
    const time = () => hFn('time', { dateTime: item.created_at, title: new Date(item.created_at).toLocaleString('ja-JP'), text: new Date(item.created_at).toLocaleTimeString('ja-JP', { hour: '2-digit', minute: '2-digit' }) });
    switch (kind) {
      case 'user_message': {
        const text = pstrFn(p, 'text', 'prompt', 'content', 'message') || sum;
        const ids = Array.isArray(p?.attachment_ids) ? p.attachment_ids : [];
        return hFn('div', { class: 'msg user', ...id },
          ids.length ? hFn('div', { class: 'msg-atts' }, ids.map(attThumb)) : null,
          text ? userBubble(text, item.id) : null,
          hFn('div', { class: 'msg-meta' }, time(), ibtnFn('copy', 'メッセージをコピー', () => copyTextFn(text), 'xs')));
      }
      case 'assistant_message': {
        const text = pstrFn(p, 'text', 'content', 'message') || sum;
        return hFn('div', { class: 'msg assistant', ...id }, mdElFn(text),
          hFn('div', { class: 'msg-meta' }, ibtnFn('copy', 'メッセージをコピー', () => copyTextFn(text), 'xs'), time()));
      }
      case 'reasoning': {
        const text = pstrFn(p, 'text', 'content', 'summary') || sum || textOfFn(p);
        const d = hFn('details', { class: 'reasoning', ...id }, hFn('summary', {}, iconFn('brain'), hFn('span', { text: '思考プロセス' }), hFn('small', { text: `${fmtNumFn(text.length)}文字` }), iconFn('chevron', 's-chev')));
        d.addEventListener('toggle', () => { if (d.open && !d.querySelector('pre')) d.append(hFn('pre', { text })); });
        return d;
      }
      case 'system_notice':
        return renderNotice(item);
      default:
        return hFn('details', { class: 'reasoning', ...id }, hFn('summary', {}, iconFn('info'), hFn('span', { text: kind }), hFn('small', { text: oneLineFn(sum, 80) }), iconFn('chevron', 's-chev')), hFn('pre', { text: prettyFn(p) }));
    }
  }

  function runFooter(run) {
    if (!run || !TERMINAL_RUN.has(run.status)) return null;
    const ok = run.status === 'completed';
    const runCost = Number(S.detail?.context?.run_costs?.[run.id]) || 0;
    const canRollback = S.detail?.checkpoints?.includes(run.id) && !isBusyFn(curThread()?.status);
    return hFn('div', { class: `run-foot ${run.status}`, dataset: { run: run.id } },
      hFn('span', { class: 'rf-line' },
        provDotFn(run.provider),
        hFn('span', { text: `${run.model}${run.effort ? ` · ${run.effort}` : ''}` }),
        run.duration_ms != null ? hFn('span', { text: fmtDurFn(run.duration_ms) }) : null,
        run.input_tokens || run.output_tokens ? hFn('span', { title: '入力 / 出力トークン', text: `↑${fmtTokFn(run.input_tokens)} ↓${fmtTokFn(run.output_tokens)}` }) : null,
        runCost > 0 ? hFn('span', { title: 'このターンの推定コスト', text: fmtUsdFn(runCost) }) : null,
        ok ? null : hFn('span', { class: 'rf-status', text: statusLabel(run.status) }),
        canRollback ? hFn('button', {
          class: 'btn xs rf-rollback', type: 'button', text: '元に戻す', title: 'このターン開始前の作業ツリー状態に戻す',
          onclick: async (e) => {
            const b = e.currentTarget;
            // two-step confirm (window.confirm is unavailable in some webviews)
            if (!b.dataset.armed) { b.dataset.armed = '1'; b.textContent = '本当に戻す'; b.classList.add('warn'); setTimeout(() => { if (!b.isConnected) return; delete b.dataset.armed; b.textContent = '元に戻す'; b.classList.remove('warn'); }, 3000); return; }
            b.disabled = true;
            try {
              await api(`/api/threads/${S.threadId}/runs/${run.id}/rollback`, { method: 'POST' });
              toastFn('ターン開始前の状態に戻しました', 'ok');
              loadDetailSoon(); refreshDiffSoon();
            } catch (err) { toastFn(`元に戻せません: ${err.message}`, 'err'); b.disabled = false; }
          },
        }) : null),
      run.status === 'failed' && run.error_message ? hFn('div', { class: 'rf-error', text: run.error_message }) : null);
  }

  const runGroup = (runId) => hFn('div', { class: 'run-group', dataset: { run: runId || '' } });

  let timelineSig = null; // { threadId, firstId, ids, lastRunId, allFolded, count, totalItems, hasMore, handoffs }

  function timelineSignature(d) {
    const items = d.items;
    const runs = new Map((d.runs || []).map((r) => [r.id, r]));
    let allFolded = true;
    for (let i = 0; i < items.length;) {
      const runId = items[i].run_id;
      let j = i + 1;
      while (j < items.length && items[j].run_id === runId) j++;
      if (!isRunDone(runs.get(runId), j < items.length || !isBusyFn(d.thread.status))) allFolded = false;
      i = j;
    }
    return {
      threadId: d.thread.id,
      firstId: items[0]?.id || null,
      ids: items.map((it) => it.id),
      lastRunId: items.at(-1)?.run_id || null,
      allFolded,
      count: items.length,
      totalItems: d.total_items,
      hasMore: d.has_more,
      handoffs: (d.handoffs || []).length,
    };
  }

  function syncLoadOlderButton(root = tl(), d = S.detail) {
    const btn = $q('#load-older', root);
    if (!btn || !d) return;
    const loading = S.loadingOlder === d.thread.id;
    const left = d.total_items - d.items.length;
    btn.disabled = loading;
    btn.textContent = loading ? '読み込み中…' : `以前の履歴を読み込む${left > 0 ? ` (残り ${fmtNumFn(left)} 件)` : ''}`;
  }

  /** Appends only the new tail when the refresh is a plain append; false means "do the full render". */
  function tryIncrementalTimeline(root, d) {
    const sig = timelineSig;
    const items = d.items;
    if (!sig || sig.threadId !== d.thread.id || root.dataset.thread !== d.thread.id) return false;
    if (!sig.count) return false; // the previous render was the blank state (or a footer-only thread): rebuild it fully
    if (items.length < sig.count || !sig.allFolded) return false;
    if (sig.count && items[0]?.id !== sig.firstId) return false;
    for (let i = 0; i < sig.count; i++) if (items[i].id !== sig.ids[i]) return false; // previously rendered items must be an exact prefix
    if (d.has_more !== sig.hasMore || d.total_items !== sig.totalItems) return false;
    if ((d.handoffs || []).length !== sig.handoffs) return false;
    if (S.optimistic.some((o) => o.threadId === d.thread.id)) return false; // optimistic rows sit between groups and #live
    const live = $q('#live', root);
    if (!live) return false;
    const groups = $$q('.run-group', root);
    if (sig.count && (!groups.length || groups.at(-1).dataset.run !== sig.lastRunId)) return false;
    const fresh = items.slice(sig.count);
    if (fresh.length && sig.count && fresh[0].run_id === sig.lastRunId) return false; // new items continue the last run: needs a full re-render
    const strayFoot = root.querySelector(':scope > .run-foot');
    if (strayFoot && fresh.some((it) => it.run_id === strayFoot.dataset.run)) return false; // a run that already has a standalone footer gained items
    const runs = new Map((d.runs || []).map((r) => [r.id, r]));
    const anchor = strayFoot || live;
    for (let i = 0; i < fresh.length;) {
      const runId = fresh[i].run_id;
      let j = i + 1;
      while (j < fresh.length && fresh[j].run_id === runId) j++;
      const seg = fresh.slice(i, j);
      const run = runs.get(runId);
      const group = runGroup(runId);
      if (isRunDone(run, sig.count + j < items.length || !isBusyFn(d.thread.status))) appendFinished(seg, group, run?.duration_ms);
      else seg.forEach((it) => appendItem(it, group));
      const foot = runFooter(run);
      if (foot) group.append(foot);
      if (group.childElementCount) anchor.before(group);
      i = j;
    }
    // a run with no items yet only gets its footer once it is terminal
    const lr = latestRun();
    if (lr && !items.some((it) => it.run_id === lr.id)) {
      const foot = runFooter(lr);
      const old = root.querySelector(':scope > .run-foot[data-run="' + cssEscape(lr.id) + '"]');
      if (foot && !old) live.before(foot);
      else if (foot && old && old.className !== foot.className) old.replaceWith(foot);
    }
    root.dataset.thread = d.thread.id;
    root.dataset.threadId = d.thread.id;
    timelineSig = timelineSignature(d);
    syncLoadOlderButton(root, d);
    renderLive();
    scrollBottom();
    return true;
  }

  function renderTimeline() {
    const root = tl();
    const d = S.detail;
    if (!d) { if (!S.threadId) root.replaceChildren(); callRows.clear(); foldIndex.clear(); timelineSig = null; return; }
    if (tryIncrementalTimeline(root, d)) return;
    // keep what the reader had expanded (and their scroll position) across refreshes
    const same = root.dataset.thread === d.thread.id;
    keepOpen = new Set(same ? $$q('details[open][data-item]', root).map((e) => e.dataset.item) : []);
    if (same) $$q('details.work-fold[open]', root).forEach((e) => keepOpen.add(e.dataset.last));
    const expanded = new Set(same ? $$q('.steps.expanded', root).map((e) => e.dataset.run) : []);
    const top = scroller().scrollTop;
    root.dataset.thread = d.thread.id;
    root.dataset.threadId = d.thread.id;
    callRows.clear(); foldIndex.clear();
    const frag = doc.createDocumentFragment();
    if (d.has_more) {
      const left = d.total_items - d.items.length;
      frag.append(hFn('button', { type: 'button', id: 'load-older', class: 'load-older', disabled: S.loadingOlder === d.thread.id, text: S.loadingOlder === d.thread.id ? '読み込み中…' : `以前の履歴を読み込む${left > 0 ? ` (残り ${fmtNumFn(left)} 件)` : ''}`, onclick: () => loadOlder() }));
    }
    // incoming handoff (this thread was forked from another)
    for (const ho of d.has_more ? [] : (d.handoffs || []).filter((x) => x.target_thread_id === d.thread.id)) {
      const src = threadById(ho.source_thread_id);
      frag.append(hFn('details', { class: 'handoff-in', dataset: { item: ho.id } }, hFn('summary', {},
        iconFn('handoff'),
        hFn('span', { class: 'k', text: '引き継ぎ元' }),
        hFn('span', { class: 'v', text: `${src ? cleanTitleFn(src.title) : ho.source_thread_id.slice(0, 8)}（${provLabelFn(ho.from_model?.provider)} ${ho.from_model?.model} → ${provLabelFn(ho.to_model?.provider)} ${ho.to_model?.model}）` }),
        hFn('button', { class: 'btn xs', type: 'button', text: '元を開く', onclick: (e) => { e.preventDefault(); openThread(ho.source_thread_id); } }),
        iconFn('chevron', 's-chev')),
      mdElFn(ho.summary || '')));
    }
    const items = d.items;
    const runs = new Map((d.runs || []).map((r) => [r.id, r]));
    for (let i = 0; i < items.length;) {
      const runId = items[i].run_id;
      let j = i + 1;
      while (j < items.length && items[j].run_id === runId) j++;
      const seg = items.slice(i, j);
      const run = runs.get(runId);
      const group = runGroup(runId);
      if (isRunDone(run, j < items.length || !isBusyFn(d.thread.status))) appendFinished(seg, group, run?.duration_ms);
      else seg.forEach((it) => appendItem(it, group));
      const foot = runFooter(run);
      if (foot) group.append(foot);
      if (group.childElementCount) frag.append(group);
      i = j;
    }
    const lr = latestRun();
    if (lr && !items.some((it) => it.run_id === lr.id)) { const f = runFooter(lr); if (f) frag.append(f); }
    for (const o of S.optimistic) if (o.threadId === d.thread.id) frag.append(optimisticEl(o));
    frag.append(hFn('div', { id: 'live' }));
    if (!items.length && !isBusyFn(d.thread.status)) frag.prepend(hFn('div', { class: 'blank' }, hFn('p', { text: 'まだメッセージはありません。下の入力欄から始めてください。' })));
    $$q('.steps', frag).forEach((g) => { if (!g.closest('.work-fold') && expanded.has(g.dataset.run)) { g.classList.add('expanded'); labelSteps(g); } });
    $$q('details[data-item]', frag).forEach((e) => { if (keepOpen.has(e.dataset.item)) e.open = true; });
    root.replaceChildren(frag);
    timelineSig = timelineSignature(d);
    if (same && !S.stick) scroller().scrollTop = top;
    renderLive();
    scrollBottom();
  }

  /** Re-renders after older items were prepended, holding the first visible message where it was. */
  function renderKeepingAnchor() {
    const sc = scroller();
    const edge = sc.getBoundingClientRect().top;
    const anchor = $$q('#timeline .msg[data-item]').find((e) => e.getBoundingClientRect().bottom > edge);
    const was = anchor?.getBoundingClientRect().top;
    S.stick = false;
    renderTimeline();
    if (!anchor) return;
    const fix = () => {
      const nowEl = $q(`#timeline .msg[data-item="${cssEscape(anchor.dataset.item)}"]`);
      if (nowEl) sc.scrollTop += nowEl.getBoundingClientRect().top - was;
    };
    fix(); raf(() => { fix(); raf(fix); });
  }

  function optimisticEl(o) { return hFn('div', { class: 'msg user pending', dataset: { opt: o.key } }, userBubble(o.text, `opt:${o.key}`)); }

  let liveHost = null;
  let liveSig = '';

  const liveTail = createLiveTailFn({ $: $q, h: hFn, iconEl: iconFn, fmtNum: fmtNumFn, md: mdFn, tickTimer, renderLive: () => renderLive() });
  const { reasoningEl: liveReasoningEl, assistantEl: liveAssistantEl, workingEl: liveWorkingEl, update: updateLiveTail } = liveTail;

  const renderLive = rafFn(() => {
    const host = $q('#live');
    const t = curThread();
    if (!host || !t) return;
    const live = S.live.get(t.id);
    const stick = S.stick;
    // 'r' = reasoning, 'a' = assistant, 'w' = working indicator.
    const sig = `${live?.reasoning ? 'r' : ''}${live?.assistant ? 'a' : ''}${isBusyFn(t.status) ? 'w' : ''}`;
    if (host !== liveHost || sig !== liveSig) {
      // Structure switch (or a fresh #live host): rebuild the container once.
      liveHost = host; liveSig = sig;
      host.replaceChildren();
      if (live?.reasoning) host.append(liveReasoningEl(live));
      if (live?.assistant) host.append(liveAssistantEl(live));
      if (isBusyFn(t.status)) { host.append(liveWorkingEl(t)); tickTimer(); }
    } else {
      updateLiveTail(host, live, t);
    }
    if (stick) scrollBottom();
  });
  function tickTimer() {
    const el = $q('#live .w-time');
    const run = latestRun();
    if (el) el.textContent = run && !TERMINAL_RUN.has(run.status) ? fmtDurFn(now() - Date.parse(run.started_at)) : '';
  }

  let jumpSeq = 0;
  function cancelJump() { jumpSeq += 1; }

  function markJumpTarget(el) {
    const root = tl();
    $$q('.run-group.jump-target', root).forEach((node) => node.classList.remove('jump-target'));
    const group = el.closest?.('.run-group');
    if (!group) return;
    for (const node of [group.previousElementSibling, group, group.nextElementSibling]) {
      if (node?.classList?.contains('run-group')) node.classList.add('jump-target');
    }
  }

  function isElementInScroller(sc, el) {
    if (typeof sc?.getBoundingClientRect !== 'function' || typeof el?.getBoundingClientRect !== 'function') return true;
    const sr = sc.getBoundingClientRect();
    const er = el.getBoundingClientRect();
    if (!sr || !er || !sr.height) return true;
    if (er.height > sr.height) return er.top < sr.bottom && er.bottom > sr.top;
    return er.top >= sr.top && er.bottom <= sr.bottom;
  }

  function scrollItemIntoView(el, isCancelled) {
    const sc = scroller();
    const align = () => { el.scrollIntoView({ block: 'center' }); };
    align();
    let prevTop = typeof el.getBoundingClientRect === 'function' ? el.getBoundingClientRect()?.top ?? null : null;
    let frames = 0;
    const maxFrames = 8;
    const settle = () => {
      if (isCancelled()) return;
      frames += 1;
      const sr = typeof sc?.getBoundingClientRect === 'function' ? sc.getBoundingClientRect() : null;
      if (!sr?.height) {
        align();
        return;
      }
      const inView = isElementInScroller(sc, el);
      const nowTop = el.getBoundingClientRect().top;
      const moved = prevTop === null || Math.abs(nowTop - prevTop) >= 1;
      if (!inView || moved) {
        align();
        prevTop = el.getBoundingClientRect().top;
        if (frames < maxFrames) raf(settle);
        return;
      }
      if (frames < 2) {
        prevTop = nowTop;
        raf(settle);
      }
    };
    raf(settle);
  }

  async function jumpToItem(itemId) {
    const threadId = S.threadId;
    const myJump = ++jumpSeq;
    const isStale = () => jumpSeq !== myJump || S.threadId !== threadId || S.detail?.thread?.id !== threadId;
    let loadedPages = 0;
    let attemptedOlder = false;
    let prevBefore = null;
    // the hit may be on an older page: batch-load pages and render once
    try {
      while (!isStale() && S.detail?.has_more && !S.detail.items.some((x) => x.id === itemId)) {
        const firstOrd = S.detail.items[0]?.ordinal ?? null;
        if (firstOrd === null || firstOrd === prevBefore) break;
        prevBefore = firstOrd;
        attemptedOlder = true;
        const added = await loadOlder(1000, { render: false, supersede: true, isStale });
        if (isStale()) return;
        if (!added) break;
        loadedPages += 1;
      }
    } finally {
      if (attemptedOlder && jumpSeq === myJump && S.loadingOlder === threadId) {
        S.loadingOlder = null;
      }
    }
    if (isStale()) return;
    if (attemptedOlder) {
      if (loadedPages > 0) {
        S.stick = false;
        if (S.detail.items.some((x) => x.id === itemId)) renderTimeline();
        else renderKeepingAnchor(); // nowhere to jump to: keep the reader's place
      } else {
        syncLoadOlderButton();
      }
    }
    if (isStale()) return;
    const fold = foldIndex.get(itemId);
    if (fold) { fold.build(); fold.open = true; }
    const el = $q(`#timeline [data-item="${cssEscape(itemId)}"], #timeline [data-also="${cssEscape(itemId)}"]`);
    if (!el) return;
    const g = el.closest('.steps');
    if (g) { g.classList.add('expanded'); labelSteps(g); }
    if (el.tagName === 'DETAILS') el.open = true;
    markJumpTarget(el);
    S.stick = false;
    scrollItemIntoView(el, () => isStale() || !el.isConnected);
    el.classList.add('flash');
    setTimeout(() => el.classList.remove('flash'), 1600);
  }

  // ───────────────────────── approvals ─────────────────────────
  function renderApprovals() {
    const box = $q('#approval');
    box.replaceChildren();
    const t = curThread();
    if (!t) return;
    for (const req of S.pending.get(t.id) || []) {
      const p = req.payload;
      const cmd = pstrFn(p, 'command', 'cmd', 'path', 'file_path', 'description');
      const btns = [];
      const act = async (approved) => {
        btns.forEach((b) => { b.disabled = true; });
        try {
          await api(`/api/threads/${t.id}/respond`, { method: 'POST', json: { request_id: req.id, approved, payload: {} } });
          dropPending(t.id, req.id);
          toastFn(approved ? '承認しました' : '拒否しました', approved ? 'ok' : '');
        } catch (e) {
          if (e.status === 404) dropPending(t.id, req.id);
          else { btns.forEach((b) => { b.disabled = false; }); toastFn(`応答に失敗: ${e.message}`, 'err'); }
        }
      };
      const ok = hFn('button', { class: 'btn primary', type: 'button', text: '承認 (Approve)', onclick: () => act(true) });
      const no = hFn('button', { class: 'btn danger-ghost', type: 'button', text: '拒否 (Reject)', onclick: () => act(false) });
      btns.push(ok, no);
      box.append(hFn('div', { class: 'approval', role: 'alert' },
        hFn('div', { class: 'ah' }, iconFn('alert'), hFn('span', { class: 't', text: req.title || '承認が必要です' }), hFn('span', { class: 'sbadge warn', text: req.kind })),
        cmd ? hFn('pre', { text: cmd }) : (p && Object.keys(p || {}).length ? hFn('pre', { text: prettyFn(p) }) : null),
        hFn('div', { class: 'ab' }, no, ok)));
    }
  }
  function dropPending(threadId, reqId) {
    const a = (S.pending.get(threadId) || []).filter((r) => r.id !== reqId);
    if (a.length) S.pending.set(threadId, a); else S.pending.delete(threadId);
    onPendingChange({ type: 'remove', threadId, requestId: reqId });
    renderApprovals(); renderSidebarSoon();
  }

  return {
    badge,
    outputBlock,
    tl,
    scroller,
    nearBottom,
    scrollBottom,
    openAttachment,
    appendItem,
    runGroup,
    renderTimeline,
    tryIncrementalTimeline,
    syncLoadOlderButton,
    renderKeepingAnchor,
    optimisticEl,
    renderLive,
    tickTimer,
    jumpToItem,
    cancelJump,
    renderApprovals,
    dropPending,
  };
}
