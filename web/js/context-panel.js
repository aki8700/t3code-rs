import {
  $, h, iconEl, ibtn, rafThrottle, fmtNum, fmtCompact, fmtBytes, fmtDur, fmtShare,
  fmtUsd, fmtPctCompact, fmtAgo, cleanTitle, compactPath, clip, copyText, kbd,
  isBusy, provDot, provLabel, MODE_LABEL, kindLetter,
} from './util.js';
import { uId, fmtLeft, fmtResetIn, limitState } from './usage-data.js';
import {
  CTX_SOURCE_LABEL, CTX_KIND_META, fallbackContextWindow, contextRingSvg, setContextRing, ctxSection,
} from './context-ui.js';
import { isWorktreeChild } from './thread-helpers.js';

export function createContextPanel({
  state,
  shownRail,
  setRail,
  curThread,
  projectById,
  threadById,
  findModelSpec,
  modelLabel,
  defaultSelection,
  statusLabel,
  uDot,
  loadUsageLimits,
  usageDialog,
  forkDialog,
  delegateDialog,
  openModelPopover,
  openAttachment,
  openThread,
  showParentDiff,
  mergeConfirmControl,
  refreshDiffStat,
  openDiffFile,
  isNonGitProject,
  downloadThreadMarkdown,
  copyThreadMarkdown,
} = {}) {
  function threadContextInfo() {
    const t = curThread();
    if (!t) return null;
    const sel = state.compose.sel || t.model_selection;
    const spec = findModelSpec(sel);
    const ctx = state.detail?.context || null;
    const live = state.liveUsage.get(t.id) || null;
    const sameModel = sel && t.model_selection && sel.provider === t.model_selection.provider && sel.model === t.model_selection.model;
    // The server's window wins for the thread's own model: it carries the size the provider
    // itself reported (Codex `model_context_window`), which can differ from the catalog.
    const windowSize = (sameModel ? Number(ctx?.context_window) : 0)
      || Number(spec?.context_window)
      || fallbackContextWindow(sel?.provider, sel?.model);

    const runs = state.detail?.runs || [];
    const totalInput = ctx ? Number(ctx.total_input_tokens) || 0 : runs.reduce((a, r) => a + (Number(r.input_tokens) || 0), 0);
    const totalOutput = ctx ? Number(ctx.total_output_tokens) || 0 : runs.reduce((a, r) => a + (Number(r.output_tokens) || 0), 0);
    const totalDuration = ctx ? Number(ctx.total_duration_ms) || 0 : runs.reduce((a, r) => a + (Number(r.duration_ms) || 0), 0);
    const totalRawBytes = ctx ? Number(ctx.total_raw_bytes) || 0 : (state.detail?.items || []).reduce((a, it) => a + (Number(it.raw_bytes) || 0), 0);

    let source = ctx?.source || 'empty';
    let used = Number(ctx?.used_tokens) || 0;
    let input = Number(ctx?.input_tokens) || 0;
    let output = Number(ctx?.output_tokens) || 0;
    let cacheRead = Number(ctx?.cache_read_tokens) || 0;
    let cacheWrite = Number(ctx?.cache_write_tokens) || 0;
    if (isBusy(t.status) && live && live.context_tokens > 0) {
      source = 'live';
      used = Number(live.context_tokens) || 0;
      input = Number(live.input_tokens) || 0;
      output = Number(live.output_tokens) || 0;
      cacheRead = Number(live.cache_read_tokens) || 0;
      cacheWrite = Number(live.cache_write_tokens) || 0;
    }

    const pct = windowSize > 0 ? Math.min(100, (used / windowSize) * 100) : 0;
    const level = pct >= 90 ? 'crit' : pct >= 75 ? 'warn' : used > 0 ? 'ok' : 'idle';
    const remaining = Math.max(0, windowSize - used);
    const promptTok = input + cacheRead + cacheWrite;
    const cacheHit = promptTok > 0 && cacheRead > 0 ? cacheRead / promptTok : null;
    const breakdown = Array.isArray(ctx?.items_breakdown) ? ctx.items_breakdown : [];
    return {
      thread: t, sel, windowSize, used, pct, level, remaining, source,
      input, output, cacheRead, cacheWrite, cacheHit,
      totalInput, totalOutput, totalDuration, totalRawBytes, breakdown,
      runsCount: Number(ctx?.runs_count ?? runs.length), compaction: ctx?.compaction || null,
    };
  }

  function renderContextMeters() {
    const info = threadContextInfo();
    const meter = $('#btn-ctx-meter');
    const tbRing = $('#tb-ctx-ring');
    const tbLabel = $('#tb-ctx-label');
    const tbBtn = $('#btn-context');
    if (!info) {
      if (meter) meter.hidden = true;
      setContextRing(tbRing, 0, 'idle', 14, 2);
      if (tbLabel) tbLabel.textContent = 'コンテキスト';
      if (tbBtn) { tbBtn.classList.remove('l-warn', 'l-crit'); tbBtn.title = `コンテキスト・スレッド詳細 (${kbd('I')})`; }
      return;
    }
    const pctText = fmtPctCompact(info.pct);
    const srcTag = info.source === 'estimated' ? '（推定）' : '';
    const tip = `コンテキストウィンドウ: ${pctText}${srcTag}\n${fmtCompact(info.used)} / ${fmtCompact(info.windowSize)} tok（残り ${fmtCompact(info.remaining)}）\nクリックで右側の詳細パネルを開閉 (${kbd('I')})`;
    if (meter) {
      meter.hidden = false;
      meter.className = `ctx-meter thread-only l-${info.level}`;
      meter.title = tip;
      meter.setAttribute('aria-label', `コンテキスト使用率 ${pctText}`);
      meter.setAttribute('aria-pressed', String(shownRail() === 'context'));
      setContextRing(meter, info.pct, info.level, 16, 2.2);
      let pctEl = meter.querySelector('.ctx-meter-pct');
      if (!pctEl) { pctEl = h('span', { class: 'ctx-meter-pct' }); meter.append(pctEl); }
      pctEl.textContent = pctText;
    }
    setContextRing(tbRing, info.pct, info.level, 14, 2);
    if (tbLabel) tbLabel.textContent = info.used > 0 ? pctText : 'コンテキスト';
    if (tbBtn) {
      tbBtn.classList.toggle('l-warn', info.level === 'warn');
      tbBtn.classList.toggle('l-crit', info.level === 'crit');
      tbBtn.title = tip;
    }
  }

  function renderContextLimits(providerId) {
    const d = state.limits.data;
    const now = Date.now();
    const id = uId(providerId);
    const matching = d?.providers.filter((p) => p.id === id && p.windows.length) || [];
    const pools = matching.length ? matching : (d?.providers.filter((p) => p.windows.length) || []);
    const headAction = h('div', { class: 'ctx-sec-acts' },
      ibtn('refresh', '上限を再取得', () => loadUsageLimits({ refresh: true }), 'xs'),
      h('button', { type: 'button', class: 'link ctx-more-link', text: 'すべて →', onclick: () => usageDialog({ metric: 'limits' }) }));
    if (!d) {
      return ctxSection('使用上限', headAction,
        h('div', { class: 'ctx-card ctx-muted-card', text: state.limits.pending ? '上限を取得中…' : '上限データがありません' }));
    }
    if (!pools.length) {
      return ctxSection('使用上限', headAction,
        h('div', { class: 'ctx-card ctx-muted-card', text: '表示できるクォータ枠がありません' }));
    }
    const rows = [];
    for (const p of pools) {
      if (!matching.length) {
        rows.push(h('div', { class: 'ctx-lprov' }, uDot(p.color), h('span', { text: p.label }), p.plan ? h('small', { text: p.plan }) : null));
      }
      for (const w of p.windows) {
        const st = limitState(w, now);
        const reset = st.upcoming ? fmtResetIn(w.resetsAt, now) : st.expired ? 'リセット済' : '';
        const fill = h('i');
        fill.style.width = w.remaining > 0 ? `max(2px, ${w.remaining}%)` : '0';
        fill.style.background = st.level === ' out' ? 'var(--error)' : st.level === ' low' ? 'var(--warning)' : p.color;
        rows.push(h('button', {
          type: 'button', class: 'ctx-lrow', title: `${p.label} ${w.label}: 残り ${fmtLeft(w.remaining)}${reset ? ` · ${reset}` : ''}`,
          onclick: () => usageDialog({ metric: 'limits' }),
        },
        h('div', { class: 'ctx-lrow-top' },
          h('span', { class: 'ctx-lrow-name', text: w.label }),
          h('span', { class: `ctx-lrow-val${st.level}`, text: `残り ${fmtLeft(w.remaining)}` })),
        h('div', { class: 'ctx-mini-bar' }, fill),
        reset ? h('div', { class: 'ctx-lrow-sub' }, h('span', { text: reset }), st.pace ? h('span', { text: st.pace.cls === 'ahead' ? '消費速め' : st.pace.cls === 'under' ? '余裕あり' : '適正ペース' }) : null) : null));
      }
    }
    const providerHead = matching[0] ? h('div', { class: 'ctx-lprov top' }, uDot(matching[0].color), h('span', { text: matching[0].label }), matching[0].plan ? h('span', { class: 'ctx-tag', text: matching[0].plan }) : null) : null;
    return ctxSection('使用上限', headAction, h('div', { class: 'ctx-card ctx-limits-card' }, providerHead, ...rows));
  }

  function renderContextChanges(t) {
    if (isNonGitProject(t.project_id)) {
      return ctxSection('変更ファイル', null,
        h('div', { class: 'ctx-card ctx-muted-card', text: 'Git リポジトリではありません' }));
    }
    const diff = state.diffData && state.diffData.threadId === t.id ? state.diffData.data : null;
    const stat = state.diffStat && state.diffStat.threadId === t.id ? state.diffStat : null;
    const err = state.diffError && state.diffError.threadId === t.id ? state.diffError : null;
    const openDiffAction = h('button', { type: 'button', class: 'link ctx-more-link', text: '差分を開く →', onclick: () => setRail('diff') });
    if (!diff && !stat) {
      if (err) {
        return ctxSection('変更ファイル', openDiffAction,
          h('div', { class: 'ctx-card ctx-muted-card' },
            h('div', { class: 'errtxt', text: `差分を取得できません: ${err.message}` }),
            h('button', { type: 'button', class: 'btn xs', text: '再試行', onclick: () => { state.diffError = null; renderContextPanel(); refreshDiffStat(); } })));
      }
      return ctxSection('変更ファイル', openDiffAction,
        h('div', { class: 'ctx-card ctx-muted-card', text: '作業ツリーを確認中…' }));
    }
    const files = diff?.files || [];
    const add = diff ? diff.total_additions : stat?.add || 0;
    const del = diff ? diff.total_deletions : stat?.del || 0;
    if (!files.length) {
      return ctxSection('変更ファイル', openDiffAction,
        h('div', { class: 'ctx-card ctx-clean' }, iconEl('check'), h('span', { text: '変更はありません（クリーン）' })));
    }
    const shown = files.slice(0, 10);
    return ctxSection('変更ファイル',
      h('div', { class: 'ctx-sec-acts' },
        h('span', { class: 'ctx-diff-nums' }, h('span', { class: 'plus', text: `+${add}` }), h('span', { class: 'minus', text: `−${del}` })),
        openDiffAction),
      h('div', { class: 'ctx-card ctx-files-card' },
        shown.map((f) => {
          const L = kindLetter(f.status);
          const slash = f.path.lastIndexOf('/');
          return h('button', {
            type: 'button', class: 'ctx-frow', title: `${f.path}\nクリックして差分を表示`,
            onclick: () => openDiffFile(f.path),
          },
          h('span', { class: `fk ${L}`, text: L }),
          h('span', { class: 'ctx-fpath' }, h('b', { text: f.path.slice(slash + 1) }), slash > 0 ? h('small', { text: f.path.slice(0, slash) }) : null),
          h('span', { class: 'ctx-fstat' }, f.additions ? h('span', { class: 'plus', text: `+${f.additions}` }) : null, f.deletions ? h('span', { class: 'minus', text: `−${f.deletions}` }) : null));
        }),
        files.length > shown.length ? h('button', { type: 'button', class: 'ctx-more-btn', text: `他 ${files.length - shown.length} 件を差分で表示 →`, onclick: () => setRail('diff') }) : null));
  }

  function renderContextPanel() {
    const body = $('#context-body');
    if (!body) return;
    const info = threadContextInfo();
    if (!info) {
      const proj = projectById(state.projectId);
      const activeCount = state.threads.filter((x) => !x.archived && (!proj || x.project_id === proj.id)).length;
      const sel = state.compose.sel || defaultSelection(state.projectId);
      const win = Number(findModelSpec(sel)?.context_window) || fallbackContextWindow(sel?.provider, sel?.model);
      const parts = [
        ctxSection('新規スレッド', null, h('div', { class: 'ctx-card ctx-home-card' },
          h('div', { class: 'ctx-home-row' }, provDot(sel?.provider), h('b', { text: modelLabel(sel).replace(/^[\w-]+\//, '') }), h('span', { class: 'ctx-tag', text: `上限 ${fmtCompact(win)}` })),
          proj ? h('div', { class: 'ctx-kv-list' },
            h('div', { class: 'ctx-kv' }, h('span', { text: 'プロジェクト' }), h('b', { text: proj.title })),
            h('div', { class: 'ctx-kv' }, h('span', { text: 'スレッド数' }), h('b', { text: `${fmtNum(activeCount)} 件` })),
            h('div', { class: 'ctx-kv' }, h('span', { text: 'パス' }), h('button', { type: 'button', class: 'ctx-copy-val mono', title: 'クリックでコピー', text: compactPath(proj.workspace_root), onclick: () => copyText(proj.workspace_root, 'パスをコピーしました') })))
            : h('p', { class: 'muted', text: 'プロジェクトを選択または追加して開始してください' }))),
        renderContextLimits(sel?.provider),
      ];
      if (state.providers.length) {
        parts.push(ctxSection('プロバイダ', null, h('div', { class: 'ctx-card ctx-provs-card' },
          state.providers.map((p) => h('div', { class: `ctx-prov-row${p.available ? '' : ' off'}`, title: p.error || p.binary_path || '' },
            provDot(p.provider), h('span', { class: 'ctx-prov-n', text: provLabel(p.provider) }),
            h('small', { text: p.available ? (p.version || '利用可能') : '未導入' }))))));
      }
      body.replaceChildren(...parts);
      return;
    }

    const { thread: t, sel, windowSize, used, pct, level, remaining, source, input, output, cacheRead, cacheWrite, cacheHit, totalInput, totalOutput, totalDuration, totalRawBytes, breakdown, runsCount, compaction } = info;
    const estCost = Number(state.detail?.context?.estimated_cost_usd) || 0;
    const project = projectById(t.project_id);
    const parts = [];

    // ── 1. Context Window Card (hero)
    const segs = [];
    if (used > 0 && windowSize > 0) {
      const hasTokenSplit = source !== 'estimated' && (input || output || cacheRead || cacheWrite);
      if (hasTokenSplit) {
        const total = Math.max(used, input + output + cacheRead + cacheWrite);
        const scale = Math.min(100, (used / windowSize) * 100) / total;
        for (const [val, label, color] of [
          [cacheRead, 'キャッシュ読込', 'color-mix(in srgb, var(--accent) 55%, var(--text-muted))'],
          [cacheWrite, 'キャッシュ書込', 'color-mix(in srgb, var(--accent) 78%, var(--text))'],
          [input, '新規入力', 'var(--accent)'],
          [output, '出力', 'var(--success)'],
        ]) {
          if (val > 0) segs.push({ pct: val * scale, title: `${label}: ${fmtCompact(val)} tok`, color });
        }
      } else {
        const col = level === 'crit' ? 'var(--error)' : level === 'warn' ? 'var(--warning)' : 'var(--accent)';
        segs.push({ pct: Math.min(100, pct), title: `推定コンテキスト: ${fmtCompact(used)} tok`, color: col });
      }
    }
    const barTrack = h('div', { class: 'ctx-bar', 'aria-hidden': 'true' }, segs.map((s) => {
      const el = h('i', { title: s.title });
      el.style.width = `${Math.max(0.8, s.pct)}%`;
      el.style.background = s.color;
      return el;
    }));

    const statsGrid = h('div', { class: 'ctx-stats-grid' },
      h('div', { class: 'ctx-stat', title: `直近ステップ入力: ${fmtNum(input)} tok` },
        h('span', { text: source === 'estimated' ? '推定トークン' : '新規入力' }),
        h('b', { text: fmtCompact(input) })),
      h('div', { class: 'ctx-stat', title: `直近ステップ出力: ${fmtNum(output)} tok` },
        h('span', { text: '出力' }),
        h('b', { text: fmtCompact(output) })),
      cacheRead > 0 || cacheWrite > 0
        ? h('div', { class: 'ctx-stat', title: `キャッシュ読込: ${fmtNum(cacheRead)} / 書込: ${fmtNum(cacheWrite)}` },
          h('span', { text: 'キャッシュ' }),
          h('b', { text: cacheHit != null ? `${fmtCompact(cacheRead)} (${Math.round(cacheHit * 100)}%)` : fmtCompact(cacheRead + cacheWrite) }))
        : h('div', { class: 'ctx-stat', title: `スレッド累計入力 ${fmtNum(totalInput)} / 出力 ${fmtNum(totalOutput)}` },
          h('span', { text: 'スレッド累計' }),
          h('b', { text: totalInput || totalOutput ? `↑${fmtCompact(totalInput)} ↓${fmtCompact(totalOutput)}` : '–' })),
      h('div', { class: 'ctx-stat', title: `実行回数 ${runsCount} 回 / 総所要時間 ${fmtDur(totalDuration)}` },
        h('span', { text: 'ターン / 所要' }),
        h('b', { text: `${fmtNum(runsCount)} · ${totalDuration ? fmtDur(totalDuration) : '–'}` })),
      estCost > 0
        ? h('div', { class: 'ctx-stat', title: `スレッド累計の推定コスト: ${fmtUsd(estCost)}` },
          h('span', { text: '推定コスト' }),
          h('b', { text: fmtUsd(estCost) }))
        : null);

    const warnBanner = level === 'crit'
      ? h('div', { class: 'ctx-alert crit' }, iconEl('alert'), h('span', { text: 'コンテキスト上限間近です。分岐 (Fork) して引き継ぐと安定します。' }))
      : level === 'warn'
        ? h('div', { class: 'ctx-alert warn' }, iconEl('alert'), h('span', { text: 'コンテキスト使用率が 75% を超えています。' }))
        : null;

    parts.push(h('section', { class: 'ctx-card ctx-hero-card' },
      h('div', { class: 'ctx-hero-top' },
        h('div', { class: 'ctx-big-ring' },
          contextRingSvg(pct, level, 58, 4.5),
          h('span', { class: `ctx-big-pct l-${level}`, text: fmtPctCompact(pct) })),
        h('div', { class: 'ctx-hero-meta' },
          h('div', { class: 'ctx-hero-label' },
            h('span', { text: 'コンテキストウィンドウ' }),
            h('span', { class: `ctx-src s-${source}`, title: source === 'estimated' ? 'プロバイダからのトークン報告がないため保存データ量から概算しています' : 'プロバイダ報告に基づく値', text: CTX_SOURCE_LABEL[source] || source })),
          h('div', { class: 'ctx-hero-nums', title: `${fmtNum(used)} / ${fmtNum(windowSize)} tok` },
            h('b', { text: fmtCompact(used) }), h('span', { text: ` / ${fmtCompact(windowSize)}` })),
          h('div', { class: 'ctx-hero-rem', text: `残り ${fmtCompact(remaining)} tok` }))),
      barTrack,
      warnBanner,
      statsGrid,
      h('div', { class: 'ctx-quick-acts' },
        h('button', { type: 'button', class: 'btn xs', onclick: forkDialog }, iconEl('fork'), h('span', { text: '文脈を分岐' })),
        h('button', { type: 'button', class: 'btn xs', onclick: () => usageDialog('model') }, iconEl('chart'), h('span', { text: '使用量詳細' }))),
      h('div', { class: 'ctx-quick-acts' },
        h('button', { type: 'button', class: 'btn xs', onclick: () => downloadThreadMarkdown(t) }, iconEl('file'), h('span', { text: 'Markdown 出力' })),
        h('button', { type: 'button', class: 'btn xs', onclick: () => copyThreadMarkdown(t) }, iconEl('copy'), h('span', { text: 'MD コピー' })))));

    // ── 1b. Compaction recommendation (Tier 4 Item 4)
    {
      const util = Number(compaction?.utilization_pct);
      const worth = compaction?.worth_compacting === true;
      if (compaction && (compaction.recommended === true || (util >= 80 && worth))) {
        const be = Number(compaction.break_even_turns);
        parts.push(ctxSection('コンパクション推奨', null,
          h('div', { class: 'ctx-card ctx-compact-card' },
            h('div', { class: 'ctx-alert warn' }, iconEl('alert'), h('span', { text: 'コンテキスト使用率が高くなっています。要約して新しいスレッドへ分岐すると、以降のターンが軽くなります。' })),
            h('div', { class: 'ctx-compact-meta' },
              h('span', { text: Number.isFinite(util) ? `使用率 ${Math.round(util)}%` : '使用率 —' }),
              Number.isFinite(be) ? h('span', { text: `約 ${Math.round(be)} ターンで回収` }) : null),
            h('div', { class: 'ctx-quick-acts' },
              h('button', { type: 'button', class: 'btn xs', onclick: () => forkDialog() }, iconEl('fork'), h('span', { text: '要約して新スレッドへ分岐' }))))));
      }
    }

    // ── 1c. Worktree child: parent diff & merge (Tier 4 Item 2)
    {
      const parent = t.parent_thread_id ? threadById(t.parent_thread_id) : null;
      if (isWorktreeChild(t, parent)) {
        parts.push(ctxSection('親スレッドとの差分・マージ', null,
          h('div', { class: 'ctx-card' },
            h('div', { class: 'ctx-wt-row' },
              h('span', { class: 'muted', text: `親: ${parent ? cleanTitle(parent.title) : t.parent_thread_id.slice(0, 8)} · ⎇ ${t.branch || ''}` })),
            h('div', { class: 'ctx-quick-acts' },
              h('button', { type: 'button', class: 'btn xs', text: '親との差分', onclick: () => showParentDiff(t.parent_thread_id, t.id) }),
              mergeConfirmControl(t.parent_thread_id, t, 'btn xs')))));
      }
    }

    // ── 2. Context Breakdown (items composition)
    if (breakdown.length && totalRawBytes > 0) {
      const byKind = new Map(breakdown.map((b) => [b.kind, b]));
      const rows = CTX_KIND_META
        .map(([kind, label, color]) => {
          const b = byKind.get(kind);
          return b && b.count > 0 ? { kind, label, color, count: Number(b.count), bytes: Number(b.raw_bytes) } : null;
        })
        .filter(Boolean)
        .sort((a, b) => b.bytes - a.bytes);
      if (rows.length) {
        const stackBar = h('div', { class: 'ctx-stackbar', 'aria-hidden': 'true' }, rows.filter((r) => r.bytes > 0).map((r) => {
          const seg = h('i', { title: `${r.label}: ${fmtBytes(r.bytes)} (${fmtShare(r.bytes / totalRawBytes)})` });
          seg.style.flexGrow = String(r.bytes / totalRawBytes);
          seg.style.background = r.color;
          return seg;
        }));
        parts.push(ctxSection('コンテキスト内訳',
          h('span', { class: 'ctx-sec-meta', text: `${fmtNum(state.detail?.total_items || 0)} 項目 · ${fmtBytes(totalRawBytes)}` }),
          h('div', { class: 'ctx-card ctx-break-card' },
            stackBar,
            h('ul', { class: 'ctx-break-list' }, rows.map((r) => h('li', {},
              uDot(r.color),
              h('span', { class: 'ctx-bl-name', text: r.label }),
              h('span', { class: 'ctx-bl-cnt', text: `${fmtNum(r.count)}` }),
              h('span', { class: 'ctx-bl-sz', text: fmtBytes(r.bytes) }),
              h('span', { class: 'ctx-bl-pct', text: fmtShare(r.bytes / totalRawBytes) })))))));
      }
    }

    // ── 3. Provider Quota Limits
    parts.push(renderContextLimits(sel?.provider));

    // ── 4. Git Changes Summary
    parts.push(renderContextChanges(t));

    // ── 5. Thread Details / Environment
    const kv = [];
    kv.push(['モデル', h('button', {
      type: 'button', class: 'ctx-val-btn', title: 'モデルを変更',
      onclick: () => openModelPopover($('#btn-model')),
    }, provDot(sel?.provider), h('span', { text: `${modelLabel(sel).replace(/^[\w-]+\//, '')}${sel?.effort ? ` · ${sel.effort}` : ''}` }))]);
    kv.push(['実行権限', h('span', { class: 'ctx-val-inline' },
      h('span', { class: t.runtime_mode === 'full-access' ? 'ctx-warn-txt' : '', text: MODE_LABEL[t.runtime_mode] || t.runtime_mode }),
      t.interaction_mode === 'plan' ? h('span', { class: 'ctx-tag accent', text: 'Plan' }) : null)]);
    if (project) {
      kv.push(['プロジェクト', h('span', { text: project.title })]);
      kv.push(['ワークスペース', h('button', { type: 'button', class: 'ctx-copy-val mono', title: `${project.workspace_root}（クリックでコピー）`, text: compactPath(project.workspace_root), onclick: () => copyText(project.workspace_root, 'パスをコピーしました') })]);
    }
    if (t.branch) kv.push(['ブランチ', h('span', { class: 'mono', text: `⎇ ${t.branch}` })]);
    if (t.worktree_path) kv.push(['Worktree', h('button', { type: 'button', class: 'ctx-copy-val mono', title: `${t.worktree_path}（クリックでコピー）`, text: compactPath(t.worktree_path), onclick: () => copyText(t.worktree_path, 'Worktree パスをコピーしました') })]);
    if (t.provider_session_id) {
      kv.push(['セッション ID', h('button', { type: 'button', class: 'ctx-copy-val mono', title: `${t.provider_session_id}（クリックでコピー）`, text: clip(t.provider_session_id, 22), onclick: () => copyText(t.provider_session_id, 'セッション ID をコピーしました') })]);
    }
    kv.push(['更新', h('span', { title: new Date(t.updated_at).toLocaleString('ja-JP'), text: fmtAgo(t.updated_at) })]);
    parts.push(ctxSection('スレッド詳細',
      h('span', { class: `status-pill s-${t.status}`, text: statusLabel(t.status) }),
      h('div', { class: 'ctx-card ctx-kv-list' }, kv.map(([k, v]) => h('div', { class: 'ctx-kv' }, h('span', { text: k }), v)))));

    // ── 6. Related threads (parent / children / attachments)
    const parent = t.parent_thread_id ? threadById(t.parent_thread_id) : null;
    const kids = state.detail?.children || [];
    if (t.parent_thread_id || kids.length) {
      const rel = [];
      if (t.parent_thread_id) {
        rel.push(h('button', { type: 'button', class: 'ctx-rel-row', onclick: () => openThread(t.parent_thread_id) },
          iconEl('handoff'), h('span', { class: 'ctx-rel-tag', text: '親' }),
          h('span', { class: 'ctx-rel-title', text: parent ? cleanTitle(parent.title) : t.parent_thread_id.slice(0, 8) })));
      }
      for (const k of kids) {
        rel.push(h('button', { type: 'button', class: 'ctx-rel-row', onclick: () => openThread(k.id) },
          provDot(k.model_selection?.provider, k.status === 'running' ? 'live' : ''),
          h('span', { class: 'ctx-rel-title', text: cleanTitle(k.title) }),
          h('small', { text: statusLabel(k.status) })));
      }
      parts.push(ctxSection(`関連スレッド (${rel.length})`,
        h('button', { type: 'button', class: 'link ctx-more-link', text: '+ 委譲', onclick: delegateDialog }),
        h('div', { class: 'ctx-card ctx-rel-card' }, rel)));
    }

    const atts = state.detail?.attachments || [];
    if (atts.length) {
      parts.push(ctxSection(`添付ファイル (${atts.length})`, null,
        h('div', { class: 'ctx-card ctx-rel-card' }, atts.map((a) => h('button', {
          type: 'button', class: 'ctx-rel-row',
          onclick: () => openAttachment(a.id, a.filename, /^image\//.test(a.mime_type || '')),
        }, iconEl('clip'), h('span', { class: 'ctx-rel-title', text: a.filename }), h('small', { text: fmtBytes(a.size_bytes) }))))));
    }

    const scrollTop = body.scrollTop;
    body.replaceChildren(...parts);
    body.scrollTop = scrollTop;
  }

  function refreshContextModels() {
    renderContextMeters();
    const body = $('#context-body');
    if (!body?.contains(document.activeElement)) {
      renderContextPanel();
      return;
    }
    // Keep the focused context control in the DOM until the user leaves the panel.
    const refreshOnBlur = (event) => {
      if (body.contains(event.relatedTarget)) return;
      body.removeEventListener('focusout', refreshOnBlur);
      renderContextPanel();
    };
    body.addEventListener('focusout', refreshOnBlur);
  }

  const renderContextPanelSoon = rafThrottle(() => { if (shownRail() === 'context') renderContextPanel(); });

  return {
    threadContextInfo,
    renderContextMeters,
    renderContextLimits,
    renderContextChanges,
    renderContextPanel,
    renderContextPanelSoon,
    refreshContextModels,
  };
}
