import {
  $, h, ls, svgNode, iconEl, ibtn,
  kbd, fmtDur, fmtBytes, fmtNum, fmtTok, fmtCompact, fmtShare, fmtUsd,
  debounce, cleanTitle, pstr, toast,
  PROVIDER_FALLBACK, provLabel, provDot, authLabel,
} from './util.js';
import {
  U_PERIODS, U_METRICS, U_KINDS, uId, uSum, normalizeUsage, uText, normalizeLimits,
  LIMIT_CRITICAL, limitIsReset, limitIsOut, fmtLeft, fmtDurationJa, fmtResetIn, fmtResetAt,
  limitSource, limitState, bucketTick, bucketTitle, rangeText, niceScale, monotonePath, axisMarks,
} from './usage-data.js';
import { ctxSection } from './context-ui.js';
import { normalizeMonitor, limitsSummaryData } from './thread-helpers.js';

export function createUsageMonitor({
  state,
  api,
  uiFence,
  storage = ls,
  curThread,
  threadById,
  statusLabel,
  defaultSelection,
  modelPanel,
  refreshWithModels,
  segmented,
  field,
  openModal,
  openPopover,
  closePopover,
  getPopover,
  closeDrawer,
  shownRail,
  openThread,
  openModelPopover,
  forkDialog,
  dropPending,
  renderComposer,
  renderContextPanel,
} = {}) {
  // ───────────────────────── マルチスレッド稼働モニター（Tier 4 Item 6） ─────────────────────────
  let monitorOpen = false;
  let monitorSeq = 0;
  let monitorBody = null;
  let monitorClose = null;
  /** ダイアログが開いている間だけ WS イベントで ~300ms デバウンス再取得する。 */
  const refreshMonitorSoon = debounce(() => { if (monitorOpen) loadMonitor(); }, 300);

  function monitorDialog() {
    openModal('稼働モニター', (body, close) => {
      monitorOpen = true;
      monitorBody = body;
      monitorClose = close;
      body.replaceChildren(h('div', { class: 'dp-empty', text: '読み込み中…' }));
      loadMonitor();
    }, {
      cls: 'wide',
      onclose: () => { monitorOpen = false; monitorSeq++; monitorBody = null; monitorClose = null; },
    });
  }

  async function loadMonitor() {
    const body = monitorBody;
    if (!body || !monitorOpen) return;
    const my = ++monitorSeq;
    try {
      const d = await api('/api/monitor');
      if (my !== monitorSeq || !monitorOpen) return;
      renderMonitor(body, d);
    } catch (e) {
      if (my !== monitorSeq || !monitorOpen) return;
      body.replaceChildren(h('div', { class: 'dp-empty errtxt', text: `モニターを取得できません: ${e.message}` }),
        h('button', { type: 'button', class: 'btn xs', text: '再試行', onclick: () => loadMonitor() }));
    }
  }

  function renderMonitor(body, d) {
    const { pending, runs, queued, shells } = normalizeMonitor(d);

    const pendingRows = pending.map((r) => {
      const t = threadById(r.thread_id);
      const p = r.payload;
      const summary = r.title || pstr(p, 'command', 'cmd', 'path', 'file_path', 'description') || r.kind || '承認リクエスト';
      const btns = [];
      const act = async (approved) => {
        btns.forEach((b) => { b.disabled = true; });
        try {
          await api(`/api/threads/${r.thread_id}/respond`, { method: 'POST', json: { request_id: r.id, approved, payload: {} } });
          dropPending(r.thread_id, r.id);
          toast(approved ? '承認しました' : '拒否しました', approved ? 'ok' : '');
          loadMonitor();
        } catch (e) { btns.forEach((b) => { b.disabled = false; }); toast(`応答に失敗: ${e.message}`, 'err'); }
      };
      const ok = h('button', { type: 'button', class: 'btn xs primary', text: '許可', onclick: () => act(true) });
      const no = h('button', { type: 'button', class: 'btn xs danger-ghost', text: '拒否', onclick: () => act(false) });
      btns.push(ok, no);
      return h('div', { class: 'mon-row' },
        h('div', { class: 'mon-main' },
          h('span', { class: 'mon-title', text: t ? cleanTitle(t.title) : (r.thread_id || '').slice(0, 8) }),
          h('span', { class: 'mon-sub', text: summary }),
          h('span', { class: 'sbadge warn', text: r.kind || '承認待ち' })),
        h('div', { class: 'mon-acts' }, no, ok));
    });

    const runRows = runs.map((r) => {
      const t = threadById(r.thread_id);
      const ms = r.model_selection || {};
      const model = `${provLabel(ms.provider)} / ${ms.model || ''}${ms.effort ? ` · ${ms.effort}` : ''}`;
      const pend = Number(r.pending_count) || 0;
      const stopBtn = h('button', {
        type: 'button', class: 'btn xs danger-ghost', text: '停止',
        onclick: async () => {
          stopBtn.disabled = true;
          try { await api(`/api/threads/${r.thread_id}/interrupt`, { method: 'POST' }); toast('停止を要求しました'); loadMonitor(); }
          catch (e) { toast(`停止に失敗: ${e.message}`, 'err'); stopBtn.disabled = false; }
        },
      });
      return h('div', { class: 'mon-row' },
        h('div', { class: 'mon-main' },
          h('span', { class: 'mon-title', text: t ? cleanTitle(t.title) : (r.title || (r.thread_id || '').slice(0, 8)) }),
          h('span', { class: 'mon-sub', text: model }),
          r.status === 'rate-limited' ? h('span', { class: 'flag warn', text: '制限中' })
            : r.status ? h('span', { class: 'sbadge', text: statusLabel(r.status) }) : null,
          pend ? h('span', { class: 'flag warn', text: `承認待ち ${pend} 件` }) : null),
        h('div', { class: 'mon-acts' },
          h('button', {
            type: 'button', class: 'btn xs', text: '開く',
            onclick: () => { monitorClose?.(); openThread(r.thread_id); },
          }),
          stopBtn));
    });

    const queuedRows = queued.map((id) => {
      const t = threadById(id);
      return h('div', { class: 'mon-row' },
        h('div', { class: 'mon-main' }, h('span', { class: 'mon-title', text: t ? cleanTitle(t.title) : id.slice(0, 8) })),
        h('div', { class: 'mon-acts' }, h('button', {
          type: 'button', class: 'btn xs', text: '開く',
          onclick: () => { monitorClose?.(); openThread(id); },
        })));
    });

    const section = (title, countBadge, rows, emptyText) => ctxSection(title,
      countBadge != null ? h('span', { class: 'sbadge', text: String(countBadge) }) : null,
      rows.length
        ? h('div', { class: 'ctx-card mon-card' }, rows)
        : h('div', { class: 'ctx-card ctx-muted-card', text: emptyText }));
    body.replaceChildren(
      h('div', { class: 'mon-head' },
        h('span', { class: 'sbadge', text: `実行中シェル ${shells} 件` }),
        h('span', { class: 'grow' }),
        h('button', { type: 'button', class: 'btn xs', text: '更新', onclick: () => loadMonitor() })),
      section('承認待ちリクエスト', pending.length || null, pendingRows, '承認待ちのリクエストはありません'),
      section('実行中スレッド', runs.length || null, runRows, '実行中のスレッドはありません'),
      section('キュー待ちスレッド', queued.length || null, queuedRows, 'キュー待ちのスレッドはありません'),
    );
  }

  // ───────────────────────── settings dialog ─────────────────────────
  /** Runtime settings (GET/PATCH /api/settings). Opened from the sidebar and `/settings`. */
  async function settingsDialog() {
    let data;
    try {
      data = await api('/api/settings');
    } catch (e) {
      toast(`設定を読み込めません: ${e.message}`, 'err');
      return;
    }
    const orig = data?.settings || data || {};
    const enabled = Array.isArray(data?.enabled_providers) && data.enabled_providers.length
      ? data.enabled_providers
      : (state.providers.length ? state.providers.map((p) => p.provider) : PROVIDER_FALLBACK);
    // Normalize once so the "changed?" comparison below is not fooled by null effort/agent.
    const normFallback = (m) => ({ provider: m.provider, model: m.model, ...(m.effort ? { effort: m.effort } : {}), ...(m.agent ? { agent: m.agent } : {}) });
    const origFallbacks = Array.isArray(orig.fallback_models) ? orig.fallback_models.map(normFallback) : [];
    const normNum = (v, fb) => { const n = Math.round(Number(v)); return Number.isFinite(n) ? Math.min(10, Math.max(0, n)) : fb; };
    const origBehavior = orig.follow_up_behavior === 'queue' ? 'queue' : 'steer';
    const origFixes = normNum(orig.verify_max_auto_fixes, 2);
    const origResume = orig.auto_resume_limited_threads !== false;
    const origAutoCompact = orig.auto_compact_enabled === true;
    const origAntigravityMcp = orig.antigravity_mcp_enabled === true;
    const origRetries = Math.min(2, normNum(orig.rate_limit_max_retries, 2));

    let behavior = origBehavior;
    let modelChanged = false;
    const fallbacks = origFallbacks.map((m) => ({ ...m }));
    const picker = modelPanel({ value: orig.default_model || defaultSelection(state.projectId), onChange: () => { modelChanged = true; } });
    const behaviorSeg = segmented([
      ['steer', '割り込み', '実行中のターンに割り込んで指示を送る'],
      ['queue', 'キュー', '現在のターン終了後に送る'],
    ], behavior, (v) => { behavior = v; }, { label: '実行中メッセージの既定動作' });
    const fixesInp = h('input', { class: 'inp num', type: 'number', min: 0, max: 10, step: 1, inputmode: 'numeric', value: String(origFixes), 'aria-label': '検証失敗時の自動修正上限' });
    const retriesInp = h('input', { class: 'inp num', type: 'number', min: 0, max: 2, step: 1, inputmode: 'numeric', value: String(origRetries), 'aria-label': '容量エラー時の最大リトライ回数' });
    const resumeChk = h('input', { type: 'checkbox', checked: origResume, 'aria-label': 'レート制限時の自動再開' });
    const autoCompactChk = h('input', { type: 'checkbox', checked: origAutoCompact, 'aria-label': 'ターン前の自動圧縮' });
    const agyMcpChk = h('input', { type: 'checkbox', checked: origAntigravityMcp, 'aria-label': 'Antigravity CLI で T3 MCP を有効にする' });

    // Ordered fallback models: provider select + model id input to add, ↑ / ↓ / 削除 per row.
    const fbList = h('div', { class: 'fb-list' });
    const renderFallbacks = () => {
      fbList.replaceChildren(
        ...fallbacks.map((m, i) => h('div', { class: 'fb-row' },
          provDot(m.provider),
          h('span', { class: 'fb-model', text: `${provLabel(m.provider)} / ${m.model}` }),
          h('button', { type: 'button', class: 'btn xs', text: '↑', title: '上に移動', 'aria-label': `${m.model} を上に移動`, disabled: i === 0, onclick: () => { [fallbacks[i - 1], fallbacks[i]] = [fallbacks[i], fallbacks[i - 1]]; renderFallbacks(); } }),
          h('button', { type: 'button', class: 'btn xs', text: '↓', title: '下に移動', 'aria-label': `${m.model} を下に移動`, disabled: i === fallbacks.length - 1, onclick: () => { [fallbacks[i], fallbacks[i + 1]] = [fallbacks[i + 1], fallbacks[i]]; renderFallbacks(); } }),
          h('button', { type: 'button', class: 'btn xs danger-ghost', text: '削除', 'aria-label': `${m.model} を削除`, onclick: () => { fallbacks.splice(i, 1); renderFallbacks(); } }))),
        fallbacks.length ? null : h('p', { class: 'muted', text: 'フォールバックモデルはありません' }));
    };
    renderFallbacks();
    const fbProv = h('select', { class: 'inp sm', 'aria-label': 'フォールバックのプロバイダ' }, enabled.map((id) => h('option', { value: id, text: provLabel(id) })));
    const fbModel = h('input', { class: 'inp sm mono', placeholder: 'モデル ID（例: gpt-6-sol）', autocapitalize: 'off', spellcheck: false, 'aria-label': 'フォールバックのモデル' });
    const fbAdd = h('button', {
      type: 'button', class: 'btn sm', text: '追加',
      onclick: () => {
        const model = fbModel.value.trim();
        if (!model) { fbModel.focus(); return; }
        fallbacks.push({ provider: fbProv.value, model });
        fbModel.value = '';
        renderFallbacks();
      },
    });

    openModal('ランタイム設定', (body, close, dlg) => {
      const go = h('button', { class: 'btn primary', type: 'submit', text: '保存' });
      const sections = [
        {
          id: 'settings-general', label: '一般',
          content: [
            field('既定モデル', h('div', { class: 'mp-embed' }, picker.el)),
            field('実行中メッセージの既定動作', behaviorSeg, '実行中に新しいメッセージを送ったときの動作。割り込みは現在のターンを止めて指示を送り、キューはターン終了後に送ります。'),
          ],
        },
        {
          id: 'settings-automation', label: '自動化',
          content: [
            field('検証失敗時の自動修正上限', fixesInp, '検証が失敗したときに自動で修正を試みる回数の上限（0〜10）。'),
            field('レート制限時の自動再開', h('label', { class: 'switch' }, resumeChk, h('i')), 'レート制限で停止したスレッドを自動で再開します。'),
            field('ターン前の自動圧縮', h('label', { class: 'switch' }, autoCompactChk, h('i')), 'コンテキスト使用率が高く採算が合うときにターン開始前で自動圧縮します。既定は無効です。'),
            field('容量エラー時の最大リトライ回数', retriesInp, '一時的な容量制限だけを同じプロバイダで最大 2 回再試行します。アカウントのクォータ上限は再試行しません。'),
          ],
        },
        {
          id: 'settings-providers', label: 'プロバイダ',
          content: [
            field('Antigravity CLI の T3 MCP', h('label', { class: 'switch' }, agyMcpChk, h('i')), '有効にすると実行中の Antigravity CLI に限り、MCP 接続情報を環境変数で渡します。'),
            field('クォータ枯渇時のフォールバックモデル', h('div', { class: 'stack' }, fbList, h('div', { class: 'fb-add' }, fbProv, fbModel, fbAdd)), 'プロバイダのクォータが枯渇したときに上から順に試します。'),
          ],
        },
      ].map(({ id, label, content }) => ({
        id,
        label,
        button: h('button', {
          type: 'button', class: 'settings-nav-item', 'aria-current': id === 'settings-general' ? 'page' : null,
          onclick: (event) => {
            sections.forEach(({ id: sectionId, button }) => button.setAttribute('aria-current', sectionId === id ? 'page' : 'false'));
            document.getElementById(id)?.scrollIntoView({ block: 'start', behavior: 'smooth' });
            event.currentTarget.blur();
          },
        }, iconEl(id === 'settings-general' ? 'tool' : id === 'settings-automation' ? 'refresh' : 'bot'), h('span', { text: label })),
        el: h('section', { id, class: 'settings-group', tabindex: '-1', 'aria-labelledby': `${id}-title` },
          h('h2', { id: `${id}-title`, text: label }), ...content),
      }));
      const search = h('input', { class: 'inp settings-search', type: 'search', placeholder: '設定を検索', 'aria-label': '設定を検索' });
      const navItems = h('nav', { class: 'settings-nav-list', 'aria-label': '設定セクション' }, sections.map(({ button }) => button));
      const noResults = h('p', { class: 'settings-no-results', text: '設定が見つかりません', role: 'status', hidden: true });
      const contentNoResults = h('p', { class: 'settings-no-results', text: '設定が見つかりません', role: 'status', hidden: true });
      search.addEventListener('input', () => {
        const query = search.value.trim().toLocaleLowerCase();
        let visible = false;
        for (const section of sections) {
          const matches = !query || `${section.label} ${section.el.textContent}`.toLocaleLowerCase().includes(query);
          section.el.hidden = !matches;
          section.button.hidden = !matches;
          visible ||= matches;
        }
        noResults.hidden = visible;
        contentNoResults.hidden = visible;
      });
      const sidebar = h('aside', { class: 'settings-sidebar' }, search,
        h('div', { class: 'settings-nav-group' }, h('h3', { text: 'Runtime' }), navItems, noResults));
      const form = h('form', {
        class: 'form settings-form',
        onsubmit: async (e) => {
          e.preventDefault(); if (e.submitter !== go) return;
          go.disabled = true;
          // Partial update: only fields that changed from the loaded values are sent.
          const patch = {};
          if (modelChanged) patch.default_model = picker.get();
          if (behavior !== origBehavior) patch.follow_up_behavior = behavior;
          const fixes = normNum(fixesInp.value, origFixes);
          if (fixes !== origFixes) patch.verify_max_auto_fixes = fixes;
          if (resumeChk.checked !== origResume) patch.auto_resume_limited_threads = resumeChk.checked;
          if (autoCompactChk.checked !== origAutoCompact) patch.auto_compact_enabled = autoCompactChk.checked;
          if (agyMcpChk.checked !== origAntigravityMcp) patch.antigravity_mcp_enabled = agyMcpChk.checked;
          const retries = Math.min(2, normNum(retriesInp.value, origRetries));
          if (retries !== origRetries) patch.rate_limit_max_retries = retries;
          if (JSON.stringify(fallbacks) !== JSON.stringify(origFallbacks)) patch.fallback_models = fallbacks;
          if (!Object.keys(patch).length) { close(); toast('変更はありません', '', 1800); return; }
          try {
            await api('/api/settings', { method: 'PATCH', json: patch });
            if (patch.default_model !== undefined || patch.follow_up_behavior !== undefined) {
              state.meta = {
                ...(state.meta || {}),
                ...(patch.default_model !== undefined ? { default_model: patch.default_model } : {}),
                ...(patch.follow_up_behavior !== undefined ? { follow_up_behavior: patch.follow_up_behavior } : {}),
              };
            }
            if (patch.follow_up_behavior !== undefined && !storage.get('t3.behavior', '')) state.behavior = patch.follow_up_behavior;
            close();
            toast('設定を保存しました（即時反映）', 'ok');
            renderComposer();
          } catch (err) { go.disabled = false; toast(`保存に失敗: ${err.message}`, 'err'); }
        },
      });
      form.append(
        h('main', { class: 'settings-main' },
          h('div', { class: 'settings-page-scroll' }, contentNoResults,
            h('div', { class: 'settings-form-content' }, ...sections.map(({ el }) => el)))),
        h('div', { class: 'settings-save' }, go),
      );
      body.replaceChildren(form);
      const dialog = dlg || body.closest?.('dialog');
      if (dialog) dialog.insertBefore(sidebar, body);
    }, {
      cls: 'settings-modal',
      head: (close) => h('div', { class: 'settings-titlebar' },
        h('div', { class: 'settings-breadcrumb' }, h('span', { text: '設定' }), h('span', { class: 'sep', text: '/' }), h('span', { text: 'Runtime' })),
        ibtn('close', '閉じる', close)),
    });
  }

  // ───────────────────────── usage: data (T3 Code UsagePage) ─────────────────────────
  function loadUsage(days, { refresh = false } = {}) {
    const u = state.usage;
    if (!refresh && u.pending.has(days)) return u.pending.get(days);
    const token = uiFence.next(`usage:${days}`);
    if (refresh) u.refreshing.add(days);
    const latest = () => uiFence.isCurrent(`usage:${days}`, token); // an older response must never overwrite a newer one
    const p = api(`/api/usage?days=${days}&tz_offset_mins=${-new Date().getTimezoneOffset()}${refresh ? '&refresh=1' : ''}`)
      .then(normalizeUsage)
      .then((d) => { if (latest()) { u.cache.set(days, d); u.errors.delete(days); } })
      .catch((e) => { if (latest()) u.errors.set(days, e.message || String(e)); })
      .finally(() => {
        if (!latest()) return;
        u.pending.delete(days); u.refreshing.delete(days);
        renderUsagePill(); u.onchange?.(days);
      });
    u.pending.set(days, p);
    u.onchange?.(days);
    return p;
  }
  const loadUsageSoon = debounce(() => { loadUsage(7); if (state.usage.onchange && state.usage.days !== 7) loadUsage(state.usage.days); }, 5000);

  function renderUsagePill() {
    const d = state.usage.cache.get(7);
    const pill = $('#usage-pill');
    const btn = $('#btn-usage');
    const hint = `使用量を開く (${kbd('U')})`;
    const limits = limitsSummary(Date.now());
    btn.classList.toggle('limit-out', limits.exhausted);
    const tooltip = (head) => [head, limits.text, hint].filter(Boolean).join('\n');
    if (!d) {
      const err = state.usage.errors.get(7);
      pill.textContent = err ? '–' : '…';
      btn.title = tooltip(err ? `使用量を取得できません: ${err}` : '');
      return;
    }
    const t = d.totals;
    pill.textContent = `${t.cost_usd > 0 || !t.total_tokens ? fmtUsd(t.cost_usd) : `${fmtCompact(t.total_tokens)} tok`} · 7日`;
    btn.title = tooltip(`過去7日間: ${fmtUsd(t.cost_usd)}（API 推定）· ${fmtCompact(t.total_tokens)} トークン · ${fmtNum(t.sessions)} セッション`);
  }

  // ───────────────────────── usage: limits (T3 Code UsageLimits) ─────────────────────────
  function loadUsageLimits({ refresh = false } = {}) {
    const l = state.limits;
    if (l.pending && (!refresh || l.refreshing)) return l.pending;
    const token = uiFence.next('limits');
    const latest = () => uiFence.isCurrent('limits', token); // an older response must never overwrite a newer one
    l.refreshing = refresh;
    l.pending = api(`/api/usage/limits${refresh ? '?refresh=1' : ''}`)
      .then(normalizeLimits)
      .then((d) => { if (latest()) { l.data = d; l.error = ''; l.fetchedAt = Date.now(); } })
      .catch((e) => { if (latest()) l.error = e.message || String(e); })
      .finally(() => {
        if (!latest()) return;
        l.pending = null; l.refreshing = false;
        renderLimitSurfaces();
      });
    l.onchange?.();
    return l.pending;
  }
  const loadUsageLimitsSoon = debounce(() => loadUsageLimits(), 5000);
  /** Everything that shows limits; also run on a timer so countdowns and passed resets stay current. */
  function renderLimitSurfaces() { renderUsagePill(); syncLimitAlert(); state.limits.onchange?.(); if (shownRail() === 'context') renderContextPanel(); }

  /** The sidebar tooltip line (tightest live window per provider) and whether anything is used up. */
  function limitsSummary(now) {
    return limitsSummaryData(state.limits.data?.providers || [], now);
  }

  /** Pill above the textarea while the selected provider is out of quota or nearly so. A live region: touched only on change. */
  function syncLimitAlert() {
    const box = $('#limit-alert');
    const id = uId(state.compose.sel?.provider || curThread()?.model_selection?.provider);
    const p = state.limits.data?.providers.find((x) => x.id === id);
    const now = Date.now();
    // Model groups in the CLI response do not identify the selected model.
    const live = p?.source === 'antigravity-cli' ? [] : p?.windows.filter((w) => !limitIsReset(w, now)) || [];
    // among used-up windows the one that blocks longest matters; otherwise the tightest one
    const out = live.filter((w) => w.remaining <= 0).sort((a, b) => b.resetsAt - a.resetsAt)[0];
    const w = out || live.filter((x) => x.remaining <= LIMIT_CRITICAL).sort((a, b) => a.remaining - b.remaining)[0];
    let text = '';
    if (w) {
      // a limit observed at run time has no quota name, only the fact that it was hit
      const pooled = p.windows.filter((x) => x.kind === w.kind).length > 1; // e.g. one 5-hour window per model pool
      const name = pooled ? `${w.label} ` : w.kind === 'session' ? 'セッション' : w.label;
      const what = w.id === 'runtime' ? w.label : `${name}上限${out ? '到達' : 'が残りわずか'}`;
      const left = fmtResetIn(w.resetsAt, now);
      const when = left.startsWith('あと') ? `${left}でリセット` : left;
      text = `${p.label} ${what}（残り ${fmtLeft(w.remaining)}${when ? ` · ${when}` : ''}）`;
    }
    const inThread = !!curThread();
    const key = text && `${out ? 'out' : 'low'}:${inThread ? 'thread' : 'home'}:${text}`;
    if ((box.dataset.key || '') === key) return;
    box.dataset.key = key;
    const focused = box.contains(document.activeElement);
    box.replaceChildren(...(text ? [h('button', {
      type: 'button', class: `limit-pill${out ? ' out' : ''}`, title: '使用量の「上限」を開く', onclick: () => usageDialog({ metric: 'limits' }),
    }, iconEl('alert'), h('span', { class: 'limit-pill-text', text }), h('span', { class: 'limit-pill-more', text: '— 詳細' })),
    h('button', {
      type: 'button', class: 'limit-switch', title: inThread ? '別モデルへ分岐する' : 'モデルを切り替える',
      onclick: () => { if (inThread) forkDialog(); else openModelPopover($('#btn-model')); },
    }, iconEl('split'), h('span', { text: inThread ? '別モデルへ分岐' : 'モデル切替' }))] : []));
    if (focused) $('button', box)?.focus();
  }

  /** The thick bar: remaining fill, hatched refill region, even-pace tick, and the countdown / reset-credit pill. */
  function limitBar(p, w, st, now) {
    const { upcoming, expired, timeLeft } = st;
    const fill = h('span', { class: 'u-lwin-fill' });
    fill.style.width = w.remaining > 0 ? `max(2px, ${w.remaining}%)` : '0';
    let used = null;
    if (st.refill) { used = h('span', { class: 'u-lwin-used' }); used.style.width = `${st.refill}%`; }
    const pill = upcoming || p.credits ? h('span', { class: 'u-lwin-pill', 'aria-hidden': 'true' },
      upcoming ? [iconEl('refresh'), h('span', { class: 'u-lwin-in', text: fmtDurationJa(w.resetsAt - now, ' ') })] : null,
      upcoming && p.credits ? h('span', { text: '·' }) : null,
      p.credits ? [iconEl('ticket'), h('span', { class: 'u-lwin-credits', text: String(p.credits.count) })] : null) : null;
    const label = [
      `${p.label} ${w.label}: 残り ${fmtLeft(w.remaining)}`,
      timeLeft == null ? null : `均等なペースなら残り ${timeLeft}%`,
      upcoming ? `${fmtDurationJa(w.resetsAt - now)}後にリセット` : expired ? 'リセット済' : 'リセット時刻不明',
      p.credits ? `リセットクレジット ${p.credits.count} 件` : null,
      '詳細を表示',
    ].filter(Boolean).join(' · ');
    const bar = h('button', {
      type: 'button', class: `u-lwin-bar${timeLeft == null ? '' : ' paced'}`, 'aria-label': label, 'aria-haspopup': 'dialog', 'aria-expanded': 'false',
      dataset: { win: `${p.id}:${w.id || w.label}` }, onclick: (e) => openLimitPopover(e.currentTarget, p, w),
    },
    h('span', { class: 'u-lwin-track', 'aria-hidden': 'true' }, h('span', { class: 'u-lwin-layers' }, fill, used)),
    timeLeft == null ? null : h('span', { class: 'u-lwin-tick', 'aria-hidden': 'true' }),
    pill);
    if (timeLeft != null) bar.style.setProperty('--tick', `clamp(3px, ${timeLeft}%, calc(100% - 3px))`);
    return bar;
  }

  /** One quota window as its own card: label and big remaining share on the left, the bar on the right. */
  function limitCard(p, w, now) {
    const st = limitState(w, now);
    let note = null;
    if (st.pace) {
      note = iconEl(st.pace.icon, `u-lwin-pace ${st.pace.cls}`);
      for (const [k, v] of Object.entries({ role: 'img', title: st.pace.title, 'aria-label': st.pace.title })) note.setAttribute(k, v);
    } else if (st.expired) note = h('span', { class: 'u-lwin-note', text: 'リセット済' });
    return h('div', { class: 'u-lwin-card', dataset: { window: w.id || w.label } },
      h('div', { class: 'u-lwin-meta' },
        h('span', { class: 'u-lwin-label', text: w.label }),
        h('div', { class: 'u-lwin-stat' }, h('b', { class: `u-lwin-pct${st.level}`, text: fmtLeft(w.remaining) }), h('span', { class: 'u-lwin-unit', text: '残り' }), note)),
      limitBar(p, w, st, now));
  }

  /** A provider section: header, then one card per window. */
  function limitPool(p, now) {
    const source = limitSource(p.source);
    const pool = h('section', { class: 'u-lpool', 'aria-label': `${p.label} の上限`, dataset: { provider: p.id } },
      h('header', { class: 'u-lpool-head' }, uDot(p.color), h('h3', { text: p.label }),
        p.plan ? h('span', { class: 'u-limit-plan', text: p.plan }) : null,
        source ? h('span', { class: 'u-limit-source', title: `取得元: ${p.source}`, text: source }) : null,
        p.windows.some((w) => limitIsOut(w, now)) ? h('span', { class: 'u-limit-status', text: '上限到達' }) : null),
      p.windows.map((w) => limitCard(p, w, now)),
      p.message ? h('p', { class: 'u-limit-msg', text: p.message }) : null);
    pool.style.setProperty('--pc', p.color);
    return pool;
  }

  /** Detail panel of one window (UsageLimitsPooled popover), with the reset-credit action when the provider holds any. */
  function limitDetail(p, w, now) {
    const st = limitState(w, now);
    const rows = (list) => h('dl', { class: 'u-lpop-rows' }, list.filter(Boolean).flatMap(([k, v]) => [h('dt', { text: k }), h('dd', { text: v })]));
    const reset = !w.resetsAt ? null : st.upcoming
      ? `${fmtResetAt(w.resetsAt, now)} · ${fmtDurationJa(w.resetsAt - now)}後` : `${fmtResetAt(w.resetsAt, now)}（リセット済）`;
    const c = p.credits;
    return [
      h('header', { class: 'u-lpop-head' }, uDot(p.color), h('div', {}, h('b', { text: p.label }), h('small', { text: w.label }))),
      p.plan ? rows([['プラン', p.plan]]) : null,
      rows([
        ['残り', fmtLeft(w.remaining)],
        reset && ['リセット', reset],
        st.timeLeft != null && ['均等なペース', `現時点で残り ${st.timeLeft}%`],
        st.refill && ['回復量', `プールの +${Math.round(st.refill)}%`],
      ]),
      c ? h('footer', { class: 'u-lpop-foot' },
        h('span', { text: `${c.count} 件を保有${c.nextExpiresAt > now ? ` · ${fmtDurationJa(c.nextExpiresAt - now)}後に期限切れ` : ''}` }),
        h('button', {
          type: 'button', class: 'btn sm', disabled: state.limits.redeeming, text: state.limits.redeeming ? '適用中…' : 'リセットを使用',
          onclick: () => {
            const anchor = getPopover()?.anchor;
            closePopover();
            anchor?.focus(); // the confirm dialog hands focus back here when it closes
            confirmResetCredit(p);
          },
        })) : null,
    ].filter(Boolean);
  }

  function openLimitPopover(anchor, p, w, { focus = true } = {}) {
    const el = openPopover(anchor, limitDetail(p, w, Date.now()), { cls: 'u-lpop', align: 'center', below: 'auto' });
    if (!el) return;
    el.setAttribute('aria-label', `${p.label} ${w.label} の詳細`);
    el.tabIndex = -1;
    if (focus) el.focus({ preventScroll: true });
  }

  function confirmResetCredit(p) {
    openModal('リセットクレジットを使用しますか？', (body, close) => {
      const cancel = h('button', { type: 'button', class: 'btn', text: 'キャンセル', onclick: close });
      const ok = h('button', {
        type: 'button', class: 'btn primary', text: 'リセットを使用',
        onclick: () => {
          if (state.limits.redeeming) return;
          ok.disabled = true; cancel.disabled = true; ok.textContent = '適用中…';
          redeemResetCredit(p, close);
        },
      });
      body.append(h('div', { class: 'form' },
        h('p', { text: `${p.label} のリセットクレジットを 1 件消費して、使用上限をリセットします。（保有: ${p.credits.count} 件）` }),
        h('div', { class: 'actions' }, cancel, ok)));
      cancel.focus();
    }, { cls: 'limit-confirm' });
  }

  const RESET_OUTCOMES = {
    reset: ['ok', 'リセットを適用しました。'],
    nothingToReset: ['info', 'リセットする上限がありません。'],
    noCredit: ['warn', '使用できるリセットクレジットがありません。'],
    alreadyRedeemed: ['info', 'このリセットは適用済みです。'],
  };

  async function redeemResetCredit(p, close) {
    const l = state.limits;
    l.redeeming = true;
    let res; let failure;
    try { res = await api('/api/usage/limits/reset-credit', { method: 'POST', json: { provider: p.rawProvider || p.id } }); } catch (e) { failure = e; }
    // a limits request that is still in flight may predate the redemption: drop its answer
    uiFence.invalidate('limits'); l.pending = null; l.refreshing = false; l.redeeming = false;
    close();
    let data = null;
    try { if (res?.limits) data = normalizeLimits(res.limits); } catch { /* unusable payload: fetch it again below */ }
    if (data) { l.data = data; l.error = ''; l.fetchedAt = Date.now(); renderLimitSurfaces(); } else loadUsageLimits({ refresh: true });
    if (failure) { toast(`リセットを適用できませんでした: ${failure.message || failure}`, 'err', 6000); return; }
    const [kind, fallback] = Object.hasOwn(RESET_OUTCOMES, res?.outcome) ? RESET_OUTCOMES[res.outcome] : ['warn', 'リセットの結果を確認できませんでした。'];
    toast(uText(res?.message, 400) || fallback, kind, 6000);
  }

  function limitsView(d) {
    const now = Date.now();
    const pools = d.providers.filter((p) => p.windows.length);
    const notes = d.providers.filter((p) => !p.windows.length);
    if (!d.providers.length) return uEmpty('上限を確認できるプロバイダがありません');
    return h('div', { class: 'u-limits' },
      pools.map((p) => limitPool(p, now)),
      notes.length ? h('section', { class: 'u-limit-notes', 'aria-label': '上限を表示できないプロバイダ' },
        h('h3', { text: '上限を表示できないプロバイダ' }),
        h('ul', {}, notes.map((p) => h('li', { dataset: { provider: p.id, status: p.status } },
          h('div', { class: 'u-limit-note-head' }, uDot(p.color), h('b', { text: p.label }),
            h('span', { class: 'u-limit-source', text: p.status === 'unsupported' ? '非対応' : p.status === 'unavailable' ? '取得不可' : '情報なし' })),
          p.message ? h('p', { text: p.message }) : null,
          p.status === 'unavailable' ? h('p', { text: '更新ボタンで再試行できます。' }) : null)))) : null);
  }

  const limitsSkeleton = () => h('div', { class: 'u-limits u-skel', 'aria-busy': 'true', 'aria-label': '上限を取得中' },
    h('i', { class: 'card' }), h('i', { class: 'card' }), h('p', { class: 'muted', text: '上限を取得中…' }));

  // ───────────────────────── usage: view ─────────────────────────
  const uMetricKey = () => (state.usage.metric === 'cost' ? 'cost_usd' : 'total_tokens');
  const uShareKey = () => (state.usage.metric === 'cost' ? 'cost_share' : 'token_share');
  const uFormat = (v) => (state.usage.metric === 'cost' ? fmtUsd(v) : fmtCompact(v));

  /** Applies the provider filter and the active metric to one payload. */
  function usageView(d) {
    const key = uMetricKey();
    const rank = (a, b) => b[key] - a[key] || b.total_tokens - a.total_tokens;
    const ranked = [...d.providers].sort(rank);
    const visible = ranked.filter((p) => !state.usage.hidden.has(p.id));
    const filtered = visible.length !== ranked.length;
    const totals = filtered ? { ...uSum(visible), reasoning_tokens: 0 } : d.totals;
    // the server's shares are authoritative until the filter changes the denominator
    const share = (row) => (!filtered && row[uShareKey()]) || (totals[key] > 0 ? Math.min(1, row[key] / totals[key]) : 0);
    const models = d.models.filter((m) => !state.usage.hidden.has(m.id)).sort(rank);
    const columns = d.buckets.map((b) => {
      const parts = visible.map((p) => ({ p, cost_usd: b.by.get(p.id)?.cost_usd || 0, total_tokens: b.by.get(p.id)?.total_tokens || 0 }));
      return { bucket: b, parts, cost_usd: parts.reduce((a, x) => a + x.cost_usd, 0), total_tokens: parts.reduce((a, x) => a + x.total_tokens, 0) };
    });
    return { key, ranked, visible, filtered, totals, share, models, columns, hourly: d.window.hourly };
  }

  const uTint = (el, color) => { el.style.background = color; return el; };
  const uDot = (color) => uTint(h('i', { class: 'u-dot', 'aria-hidden': 'true' }), color);
  function uBar(fraction, color, cls = '') {
    const fill = uTint(h('i'), color);
    fill.style.width = fraction > 0 ? `max(4px, ${Math.min(100, fraction * 100)}%)` : '0';
    return h('div', { class: `u-bar ${cls}`, 'aria-hidden': 'true' }, fill);
  }
  const uEmpty = (text = 'この期間の利用はありません') => h('div', { class: 'u-empty', text });

  function tickText(v, step) {
    if (state.usage.metric === 'tokens') return v === 0 ? '0' : fmtCompact(v);
    if (v === 0) return '$0';
    let digits = 0;
    while (digits < 4 && Math.abs(step * 10 ** digits - Math.round(step * 10 ** digits)) > 1e-6) digits += 1;
    if (digits === 1) digits = 2;
    return `$${v.toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits })}`;
  }

  /** UsageProviderChart: overlapping monotone areas, one per provider, each from the zero baseline. */
  function usageChart(view) {
    const { columns, visible, key, hourly } = view;
    const n = columns.length;
    const scale = niceScale(Math.max(0, ...columns.flatMap((c) => c.parts.map((x) => x[key]))));
    const px = (i) => (n > 1 ? (i / (n - 1)) * 100 : 50); // percent
    const py = (v) => (1 - v / scale.max) * 100;
    const at = (el, v) => { el.style.top = `${py(v)}%`; return el; };
    const yaxis = h('div', { class: 'u-yaxis', 'aria-hidden': 'true' },
      scale.labeled ? scale.ticks.map((v) => at(h('span', { text: tickText(v, scale.step) }), v)) : null);
    const graph = svgNode('svg', { class: 'u-svg', viewBox: '0 0 1000 1000', preserveAspectRatio: 'none', 'aria-hidden': 'true' });
    const series = visible.map((p, k) => ({ p, values: columns.map((c) => c.parts[k][key]) }))
      .filter((s) => s.values.some((v) => v > 0))
      .sort((a, b) => b.values.reduce((x, y) => x + y, 0) - a.values.reduce((x, y) => x + y, 0)); // small series paint on top
    for (const s of series) {
      const pts = s.values.map((v, i) => [px(i) * 10, py(v) * 10]);
      if (pts.length === 1) pts.splice(0, 1, [0, pts[0][1]], [1000, pts[0][1]]);
      const line = monotonePath(pts);
      const area = svgNode('path', { class: 'u-area', d: `${line}L${pts.at(-1)[0]} 1000L${pts[0][0]} 1000Z`, 'fill-opacity': '0.12', stroke: 'none' });
      const stroke = svgNode('path', { class: 'u-line', d: line, fill: 'none', 'stroke-width': '2', 'vector-effect': 'non-scaling-stroke', 'stroke-linejoin': 'round', 'stroke-linecap': 'round' });
      area.style.fill = s.p.color; stroke.style.stroke = s.p.color;
      area.dataset.provider = s.p.id; stroke.dataset.provider = s.p.id;
      graph.append(area, stroke);
    }
    const cross = h('div', { class: 'u-cross', hidden: true, 'aria-hidden': 'true' });
    const dots = series.map((s) => { const d = h('i', { class: 'u-hdot', hidden: true, 'aria-hidden': 'true', dataset: { provider: s.p.id } }); d.style.color = s.p.color; return d; });
    const tip = h('div', { class: 'u-tip', role: 'status', hidden: true });
    const plot = h('div', {
      class: 'u-plot', tabindex: 0, role: 'group',
      'aria-label': `${hourly ? '時間別' : '日別'}の${state.usage.metric === 'cost' ? 'コスト' : 'トークン'}グラフ。左右キーで期間を移動`,
    }, scale.ticks.map((v) => at(h('div', { class: `u-grid${v === 0 ? ' base' : ''}`, 'aria-hidden': 'true' }), v)), graph, cross, dots,
    n && scale.labeled ? null : uEmpty(), tip);

    let active = -1;
    const hide = () => { active = -1; tip.hidden = true; cross.hidden = true; dots.forEach((d) => { d.hidden = true; }); };
    const show = (i, x, y) => {
      if (i !== active) {
        active = i;
        const c = columns[i];
        cross.style.left = `${px(i)}%`;
        dots.forEach((d, k) => { d.style.left = `${px(i)}%`; d.style.top = `${py(series[k].values[i])}%`; });
        const line = (cls, head, row) => h('div', { class: cls }, head, h('span', { class: 'u-tip-v' },
          h('b', { text: fmtUsd(row.cost_usd) }), h('small', { text: `${fmtNum(Math.round(row.total_tokens))} tok` })));
        const used = c.parts.filter((p) => p.cost_usd > 0 || p.total_tokens > 0);
        tip.replaceChildren(h('div', { class: 'u-tip-h', text: bucketTitle(c.bucket, hourly) }),
          ...(used.length ? used.map((p) => line('u-tip-row', h('span', { class: 'u-tip-l' }, uDot(p.p.color), p.p.label), p)) : [h('div', { class: 'u-tip-l', text: '利用なし' })]),
          line('u-tip-row total', h('span', { class: 'u-tip-l', text: '合計' }), c));
      }
      cross.hidden = false; tip.hidden = false;
      dots.forEach((d) => { d.hidden = false; });
      const w = tip.offsetWidth; const th = tip.offsetHeight;
      const left = x + 14 + w <= plot.clientWidth ? x + 14 : x - 14 - w;
      const top = y + 12 + th <= plot.clientHeight ? y + 12 : y - 12 - th;
      tip.style.left = `${Math.max(0, Math.min(left, plot.clientWidth - w))}px`;
      tip.style.top = `${Math.max(0, Math.min(top, plot.clientHeight - th))}px`;
    };
    const point = (e) => {
      const r = plot.getBoundingClientRect();
      if (!n || !r.width) return;
      const x = e.clientX - r.left;
      show(Math.max(0, Math.min(n - 1, Math.round((x / r.width) * (n - 1)))), x, e.clientY - r.top);
    };
    plot.addEventListener('pointermove', point);
    plot.addEventListener('pointerdown', point);
    plot.addEventListener('pointerleave', (e) => { if (e.pointerType === 'mouse') hide(); }); // touch keeps the tooltip until it taps elsewhere
    plot.addEventListener('blur', hide);
    plot.addEventListener('keydown', (e) => {
      if (!n || (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight')) return;
      e.preventDefault();
      const i = active < 0 ? n - 1 : Math.max(0, Math.min(n - 1, active + (e.key === 'ArrowLeft' ? -1 : 1)));
      show(i, (px(i) / 100) * plot.clientWidth, 8);
    });

    const xaxis = h('div', { class: 'u-xaxis', 'aria-hidden': 'true' }, axisMarks(columns, hourly).map((i) => {
      const x = px(i);
      const el = h('span', { class: x < 4 ? 'start' : x > 96 ? 'end' : '', text: bucketTick(columns[i].bucket, hourly) });
      el.style.left = `${x}%`;
      return el;
    }));
    return { el: h('div', { class: 'u-chart-box' }, h('div', { class: 'u-chart' }, yaxis, plot), xaxis), hide, plot };
  }

  /** Left hero column: headline metric and the ranked provider list, which doubles as the filter. */
  function usageSummary(view, rerender) {
    const cost = state.usage.metric === 'cost';
    const t = view.totals;
    const providers = view.ranked.map((p) => {
      const off = state.usage.hidden.has(p.id);
      const gemini = p.id === 'gemini-web' || p.id === 'gemini-app';
      const unavailable = gemini && (cost || !p.total_tokens);
      const share = off ? 0 : view.share(p);
      return h('button', {
        type: 'button', class: `u-prov${off ? ' off' : ''}`, dataset: { provider: p.id }, 'aria-pressed': String(!off),
        title: off ? `${p.label} を表示する` : `${p.label} を非表示にする`,
        onclick: () => { off ? state.usage.hidden.delete(p.id) : state.usage.hidden.add(p.id); rerender(); },
      },
      h('span', { class: 'u-prov-top' }, uDot(p.color), h('span', { class: 'u-prov-name', text: p.label }), h('span', { class: 'u-prov-val', text: off || unavailable ? '—' : uFormat(p[view.key]) })),
      uBar(share, p.color),
      h('span', { class: 'u-prov-sub' }, h('span', { text: off ? '非表示' : gemini
        ? `T3実行記録 ${fmtNum(p.requests)} 回（失敗を含む記録件数・Googleの利用上限ではありません）${unavailable ? ` · ${cost ? '料金' : 'トークン数'}未取得` : ''}`
        : `${fmtNum(p.sessions)} セッション` }), h('span', { text: off || gemini ? '' : fmtShare(share) })));
    });
    return h('div', { class: 'u-summary' },
      h('div', { class: 'u-headline' },
        h('p', { class: 'u-big', text: uFormat(t[view.key]) }),
        h('p', { class: 'u-sub', text: cost ? `${fmtNum(t.sessions)} セッション · API 推定` : `${fmtNum(t.sessions)} セッション · ${fmtNum(t.requests)} リクエスト` }),
        view.filtered ? h('button', { type: 'button', class: 'link u-reset', text: '絞り込み中 — すべて表示', onclick: () => { state.usage.hidden.clear(); rerender(); } }) : null),
      providers.length ? providers : uEmpty('プロバイダのデータがありません'));
  }

  function usageTotals(view) {
    const t = view.totals;
    const stat = (label, value, title) => h('div', { title }, h('dt', { text: label }), h('dd', { text: value }));
    const mix = U_KINDS.map((k) => ({ ...k, value: t[k.key] })).filter((k) => k.value > 0);
    const mixSum = mix.reduce((a, k) => a + k.value, 0);
    const prompt = t.input_tokens + t.cache_read_tokens + t.cache_write_tokens;
    const exact = (v) => `${fmtNum(v)} tok`;
    return [
      h('section', { class: 'u-section' },
        h('div', { class: 'u-thead' }, h('h3', { text: '合計' }),
          prompt > 0 ? h('span', { class: 'u-hit', title: `キャッシュ読込 ÷ (入力 + キャッシュ読込 + キャッシュ書込)\n${fmtNum(t.cache_read_tokens)} / ${fmtNum(prompt)} tok` }, 'キャッシュヒット率 ', h('b', { text: fmtShare(t.cache_read_tokens / prompt) })) : null),
        h('dl', { class: 'u-totals' },
          stat('処理トークン', fmtCompact(t.total_tokens), exact(t.total_tokens)),
          stat('入力', fmtCompact(t.input_tokens), exact(t.input_tokens)),
          stat('出力', fmtCompact(t.output_tokens), t.reasoning_tokens ? `${exact(t.output_tokens)}（うち推論 ${fmtNum(t.reasoning_tokens)}）` : exact(t.output_tokens)),
          stat('キャッシュ読込', fmtCompact(t.cache_read_tokens), exact(t.cache_read_tokens)),
          stat('キャッシュ書込', fmtCompact(t.cache_write_tokens), exact(t.cache_write_tokens)))),
      state.usage.metric === 'tokens' && mixSum > 0 ? h('section', { class: 'u-section u-mix' }, h('h3', { text: '種類別トークン' }),
        h('div', { class: 'u-mixbar', 'aria-hidden': 'true' }, mix.map((k) => {
          const seg = uTint(h('i', { title: `${k.label} · ${fmtCompact(k.value)} · ${fmtShare(k.value / mixSum)}` }), k.color);
          seg.style.flexGrow = String(k.value / mixSum);
          return seg;
        })),
        h('ul', {}, mix.map((k) => h('li', {}, uDot(k.color), h('span', { class: 'muted', text: k.label }), h('span', { text: fmtCompact(k.value) }))))) : null,
    ];
  }

  function usageModels(view) {
    if (!view.models.length) return uEmpty();
    const peak = Math.max(0, ...view.models.map((m) => m[view.key]));
    return h('ol', { class: 'u-models' }, view.models.map((m, i) => h('li', { class: 'u-model' },
      h('span', { class: 'u-rank', text: String(i + 1) }),
      h('span', { class: 'u-model-name', title: `${m.label} / ${m.model} · ${fmtNum(m.sessions)} セッション · ${fmtNum(m.requests)} リクエスト` }, uDot(m.color), h('code', { text: m.model })),
      h('span', { class: 'u-model-val', text: uFormat(m[view.key]) }),
      h('span', { class: 'u-model-share', text: fmtShare(view.share(m)) }),
      uBar(peak > 0 ? m[view.key] / peak : 0, m.color),
      h('span', { class: 'u-chips' }, U_KINDS.map((k) => h('span', { class: 'u-chip', title: `${k.label}: ${fmtNum(m[k.key])} tok` }, k.label, h('b', { text: fmtCompact(m[k.key]) })))))));
  }

  function usageTimeline(view) {
    const rows = view.columns.filter((c) => c.total_tokens > 0 || c.cost_usd > 0).reverse();
    if (!rows.length) return uEmpty();
    const peak = Math.max(0, ...rows.map((c) => c[view.key]));
    return h('table', { class: 'u-times' },
      h('thead', {}, h('tr', {}, h('th', { text: view.hourly ? '時間' : '日付' }), h('th', { class: 'u-t-bar', text: 'プロバイダ内訳' }), h('th', { text: 'トークン' }), h('th', { text: '推定コスト' }))),
      h('tbody', {}, rows.map((c) => {
        const bar = h('div', { class: 'u-hbar' }, c.parts.filter((x) => x[view.key] > 0).map((x) => {
          const seg = uTint(h('i', { title: `${x.p.label}: ${fmtUsd(x.cost_usd)} · ${fmtNum(x.total_tokens)} tok` }), x.p.color);
          seg.style.flexGrow = String(x[view.key] / c[view.key]);
          return seg;
        }));
        bar.style.width = c[view.key] > 0 ? `max(4px, ${(c[view.key] / peak) * 100}%)` : '0';
        return h('tr', {}, h('th', { scope: 'row', text: bucketTitle(c.bucket, view.hourly, true) }), h('td', { class: 'u-t-bar' }, bar),
          h('td', { class: 'muted', title: `${fmtNum(c.total_tokens)} tok`, text: fmtCompact(c.total_tokens) }), h('td', { text: fmtUsd(c.cost_usd) }));
      })));
  }

  const usageSkeleton = () => h('div', { class: 'u-hero u-skel', 'aria-busy': 'true', 'aria-label': '使用量を読み込み中' },
    h('div', { class: 'u-summary' }, ['big', 'sub', 'row', 'row', 'row', 'row'].map((c) => h('i', { class: c }))),
    h('div', {}, h('i', { class: 'chart' }), h('p', { class: 'muted', text: '使用量を集計しています…' })));

  /** Opens the usage modal. A string selects a breakdown tab; { metric: 'limits' } opens the Limits view. */
  function usageDialog(arg) {
    const { tab, metric } = typeof arg === 'string' ? { tab: arg } : arg || {};
    const u = state.usage;
    const l = state.limits;
    if (tab) u.tab = tab;
    if ($('dialog.usage[open]')) return;
    closeDrawer();
    if (metric) u.metric = metric;
    else if (tab && u.metric === 'limits') u.metric = 'cost'; // breakdown tabs do not exist in the Limits view
    const range = h('span', { class: 'u-range' });
    const top = h('div', { class: 'u-top' });
    const tabs = h('div', { class: 'u-tabs' });
    const panel = h('div', { class: 'u-panel' });
    const foot = h('p', { class: 'u-foot' });
    let system = null; // the DB / privacy panel loads on first use
    let chart = null;
    let drawn = []; // what the top half currently shows
    let breakdown = null;
    let period = null;
    const inLimits = () => u.metric === 'limits';

    const refresh = ibtn('refresh', '使用量を再スキャン', () => {
      if (inLimits()) { loadUsageLimits({ refresh: true }); return; }
      if (u.refreshing.has(u.days)) return;
      loadUsage(u.days, { refresh: true });
      if (u.tab === 'system') system?.load();
    }, 'sm u-refresh');

    const renderBreakdown = () => {
      const d = u.cache.get(u.days);
      const hourly = d ? d.window.hourly : u.days === 1;
      const focused = tabs.contains(document.activeElement);
      tabs.replaceChildren(segmented([['model', 'モデル別'], ['time', hourly ? '時間別' : '日別'], ['system', 'DB・プライバシー']], u.tab,
        (v) => { u.tab = v; renderBreakdown(); }, { label: '内訳の表示', cls: 'mini' }));
      if (focused) $('button.on', tabs)?.focus();
      if (u.tab === 'system') {
        system ||= systemPanel();
        if (panel.firstChild !== system.el) panel.replaceChildren(system.el);
      } else if (d) panel.replaceChildren(u.tab === 'model' ? usageModels(usageView(d)) : usageTimeline(usageView(d)));
      else panel.replaceChildren(uEmpty(u.errors.has(u.days) ? '使用量を取得できないため表示できません' : '読み込み中…'));
    };

    const setBusy = (busy, label) => {
      refresh.classList.toggle('busy', busy);
      refresh.setAttribute('aria-busy', String(busy));
      refresh.title = label; refresh.setAttribute('aria-label', label);
    };
    const errorBanner = (text, retry) => h('div', { class: 'u-error', role: 'alert' }, h('span', { text }),
      h('button', { type: 'button', class: 'btn xs', text: '再試行', onclick: retry }));

    const renderLimits = () => {
      const d = l.data;
      const busy = !!l.pending;
      range.textContent = '';
      setBusy(busy, '上限を再取得');
      const checked = d ? new Date(d.checkedAt || l.fetchedAt) : null;
      foot.textContent = `取得元はプロバイダごとに表示します${checked ? ` · 最終確認 ${checked.toLocaleTimeString('ja-JP', { hour12: false })}` : ''}`;
      // countdowns have minute resolution, so an unchanged minute needs no rebuild
      const st = [d, l.error, u.metric, !d && busy, l.redeeming, Math.floor(Date.now() / 60000)];
      if (st.every((v, i) => v === drawn[i])) return;
      drawn = st;
      chart = null;
      const focused = top.contains(document.activeElement) ? document.activeElement.dataset.win : null;
      const curPop = getPopover();
      const open = curPop && top.contains(curPop.anchor) ? { win: curPop.anchor.dataset.win, focus: curPop.el.contains(document.activeElement) } : null;
      if (open) closePopover();
      const banner = l.error && (d || !busy)
        ? errorBanner(`上限の${d ? '更新' : '取得'}に失敗しました: ${l.error}${d ? '（前回の結果を表示中）' : ''}`, () => loadUsageLimits({ refresh: true })) : null;
      top.replaceChildren(...[banner, d ? limitsView(d) : banner ? null : limitsSkeleton()].filter(Boolean));
      const barOf = (win) => top.querySelector(`.u-lwin-bar[data-win="${CSS.escape(win)}"]`);
      if (focused) barOf(focused)?.focus();
      // an open detail panel follows its window into the rebuilt view, with the new numbers
      const anchor = open && barOf(open.win);
      if (anchor) {
        const p = d.providers.find((x) => open.win.startsWith(`${x.id}:`) && x.windows.length);
        const w = p?.windows.find((x) => open.win === `${p.id}:${x.id || x.label}`);
        if (w) openLimitPopover(anchor, p, w, { focus: open.focus });
      }
    };

    const renderTop = () => {
      const d = u.cache.get(u.days);
      const error = u.errors.get(u.days);
      range.textContent = d ? rangeText(d.window) : '';
      setBusy(u.pending.has(u.days), '使用量を再スキャン');
      foot.textContent = d ? `コストは API 料金からの推定です${d.scannedAt ? ` · 最終スキャン ${new Date(d.scannedAt).toLocaleString('ja-JP')}` : ''}` : '';
      const banner = error ? errorBanner(`使用量の${d ? '更新' : '取得'}に失敗しました: ${error}${d ? '（前回の結果を表示中）' : ''}`, () => loadUsage(u.days)) : null;
      // starting a re-fetch changes nothing here; rebuilding would drop the tooltip under the pointer
      const st = [d, error, u.metric, [...u.hidden].join()];
      if (st.every((v, i) => v === drawn[i])) return;
      drawn = st;
      chart = null;
      if (!d) { top.replaceChildren(banner || usageSkeleton()); return; }
      const view = usageView(d);
      chart = usageChart(view);
      const focused = top.contains(document.activeElement) ? document.activeElement.dataset.provider : null;
      const title = `${view.hourly ? '時間別' : '日別'}${u.metric === 'cost' ? 'コスト' : '処理トークン'}`;
      top.replaceChildren(...[banner,
        h('section', { class: 'u-hero' }, usageSummary(view, () => { renderTop(); renderBreakdown(); }),
          h('div', { class: 'u-main' }, h('h3', { text: title }), chart.el)),
        ...usageTotals(view)].filter(Boolean));
      if (focused) top.querySelector(`.u-prov[data-provider="${CSS.escape(focused)}"]`)?.focus();
    };
    const render = () => {
      const limits = inLimits();
      period.hidden = limits;
      breakdown.hidden = limits;
      if (!limits && getPopover() && top.contains(getPopover().anchor)) closePopover();
      if (limits) renderLimits(); else { renderTop(); renderBreakdown(); }
    };
    const onchange = (days) => { if (days === u.days && !inLimits()) render(); };
    const onlimits = () => { if (inLimits()) render(); };
    const selectMetric = (v) => {
      u.metric = v;
      render();
      if (v === 'limits') loadUsageLimits(); else if (!u.cache.has(u.days)) loadUsage(u.days);
    };

    const head = (close) => h('div', { class: 'u-head' },
      h('div', { class: 'u-title' }, h('h2', { text: '使用量' }), range),
      h('div', { class: 'u-controls' },
        period = segmented(U_PERIODS, String(u.days), (v) => { u.days = Number(v); render(); loadUsage(u.days); }, { label: '期間', cls: 'mini u-period' }),
        segmented(U_METRICS, u.metric, selectMetric, { label: '指標', cls: 'mini u-metric' })),
      h('div', { class: 'u-actions' }, refresh, ibtn('close', '閉じる (Esc)', close, 'sm u-close')));

    openModal('使用量', (body, _close, dlg) => {
      breakdown = h('section', { class: 'u-section u-breakdown' }, h('div', { class: 'u-bhead' }, h('h3', { text: '内訳' }), tabs), panel);
      body.append(top, breakdown, foot);
      dlg.addEventListener('pointerdown', (e) => { if (chart && !chart.plot.contains(e.target)) chart.hide(); });
      body.addEventListener('scroll', () => getPopover()?.place(), { passive: true });
      dlg.tabIndex = -1; dlg.focus();
      u.onchange = onchange;
      l.onchange = onlimits;
      render();
      if (inLimits()) loadUsageLimits(); else loadUsage(u.days);
      if (tab === 'system') system.ready.then(() => tabs.parentElement.scrollIntoView({ block: 'start' })); // deep link from the stat pill
    }, { cls: 'usage', head, onclose: () => { if (u.onchange === onchange) u.onchange = null; if (l.onchange === onlimits) l.onchange = null; } });
  }

  // ───────────────────────── session stats pill ─────────────────────────
  async function loadThreadRunCounts() {
    try { state.dbCounts = await api('/api/stats/counts'); } catch { state.dbCounts = null; }
    renderStatPill();
  }
  const loadThreadRunCountsSoon = debounce(loadThreadRunCounts, 800);

  function renderStatPill() {
    const box = $('#stat-pill');
    const parts = [];
    if (!state.wsOk) parts.push(h('span', { class: 'sp off', text: '再接続中…' }));
    const runs = state.detail?.runs;
    if (runs) {
      const sum = (k) => runs.reduce((a, r) => a + (Number(r[k]) || 0), 0);
      // A compact detail only lists the visible runs, so prefer the server's thread-wide totals.
      const ctx = state.detail?.context;
      const runCount = Number(ctx?.runs_count ?? runs.length);
      parts.push(h('span', { class: 'sp', title: 'このスレッドの Run 数', dataset: { utab: 'model' }, text: `${fmtNum(runCount)} runs` }));
      const up = ctx?.total_input_tokens != null ? Number(ctx.total_input_tokens) || 0 : sum('input_tokens');
      const down = ctx?.total_output_tokens != null ? Number(ctx.total_output_tokens) || 0 : sum('output_tokens');
      if (up || down) parts.push(h('span', { class: 'sp', title: 'このスレッドの入力 / 出力トークン', dataset: { utab: 'model' }, text: `↑${fmtTok(up)} ↓${fmtTok(down)}` }));
      const estCost = Number(state.detail?.context?.estimated_cost_usd) || 0;
      if (estCost > 0) parts.push(h('span', { class: 'sp', title: 'このスレッドの推定コスト', dataset: { utab: 'model' }, text: fmtUsd(estCost) }));
    } else if (state.dbCounts) {
      parts.push(h('span', { class: 'sp', dataset: { utab: 'system' }, text: `${fmtNum(state.dbCounts.threads_count)} スレッド` }), h('span', { class: 'sp', dataset: { utab: 'model' }, text: `${fmtNum(state.dbCounts.runs_count)} runs` }));
    }
    if (state.meta) {
      const clean = state.meta.telemetry_enabled === false && state.meta.privacy?.telemetry_enabled !== true;
      parts.push(h('span', { class: `sp shield ${clean ? 'good' : 'bad'}`, dataset: { utab: 'system' } }, iconEl(clean ? 'shield' : 'alert'), clean ? 'ゼロテレメトリ' : 'テレメトリ有効'));
    }
    if (!parts.length) parts.push(h('span', { class: 'sp', text: '使用量' }));
    box.replaceChildren(...parts);
  }


  // ───────────────────────── usage: DB / privacy tab ─────────────────────────
  const scard = (l, v) => h('div', { class: 'scard' }, h('div', { class: 'sl', text: l }), h('div', { class: 'sv', text: v }));

  function systemPanel() {
    const el = h('div', { class: 'u-system' }, h('div', { class: 'loading', text: '読み込み中…' }));
    let seq = 0;
    const load = async () => {
      const my = ++seq;
      const [meta, orch, db] = await Promise.allSettled([api('/api/meta'), api('/api/stats/orch'), api('/api/stats/db')]);
      if (my !== seq) return;
      const out = [];
      // ── privacy
      out.push(h('div', { class: 'sec-h', text: 'プライバシー / 認証' }));
      if (meta.status === 'fulfilled') {
        const m = meta.value; const pv = m.privacy || {};
        const noTelemetry = m.telemetry_enabled === false && pv.telemetry_enabled !== true;
        const noCreds = pv.reads_provider_credentials !== true;
        state.meta = m;
        const authMode = pv.auth_mode || m.auth_identity?.method;
        out.push(h('div', { class: 'privacy-badges' },
          h('span', { class: `pbadge ${noTelemetry ? 'good' : 'bad'}`, text: noTelemetry ? '✓ テレメトリ完全無効' : '✗ テレメトリが有効です' }),
          h('span', { class: `pbadge ${noCreds ? 'good' : 'bad'}`, text: noCreds ? '✓ 認証ファイル不読' : '✗ 認証情報を読み取ります' }),
          h('span', { class: 'pbadge info', text: `認証: ${authLabel(authMode)}` }),
          pv.passed != null ? h('span', { class: `pbadge ${pv.passed ? 'good' : 'bad'}`, text: pv.passed ? '✓ プライバシー監査 PASS' : '✗ プライバシー監査 FAIL' }) : null));
        const rows = [['バージョン', m.version], ['認証ユーザー', m.auth_identity ? [m.auth_identity.email, m.auth_identity.subject].filter(Boolean).join(' / ') : '（なし）'],
          ['バインド', pv.bind_host], ['既定モデル', m.default_model ? `${provLabel(m.default_model.provider)} / ${m.default_model.model}` : null],
          ['追加指示の既定', m.follow_up_behavior === 'queue' ? 'Queue (予約)' : m.follow_up_behavior ? 'Steer (割り込み)' : null],
          ['許可された外部通信', (pv.allowed_outbound_urls || []).length ? pv.allowed_outbound_urls.join(', ') : 'なし（完全ローカル）']].filter((r) => r[1]);
        const dl = h('dl', { class: 'kv' });
        rows.forEach(([k, v]) => dl.append(h('dt', { text: k }), h('dd', { text: String(v) })));
        out.push(dl);
        if ((pv.notes || []).length) out.push(h('ul', { class: 'notes' }, pv.notes.map((n) => h('li', { text: n }))));
      } else out.push(h('div', { class: 'errtxt', text: `取得に失敗: ${meta.reason.message}` }));
      // ── providers
      if (state.providers.length) {
        out.push(h('div', { class: 'sec-h', text: 'プロバイダ' }), h('div', { class: 'provs' }, state.providers.map((p) => h('div', { class: `prov-card${p.available ? '' : ' off'}`, title: p.error || p.binary_path || '' },
          provDot(p.provider), h('b', { text: provLabel(p.provider) }), h('small', { text: p.available ? p.version || '利用可能' : p.error || '未導入' })))));
      }
      // ── storage
      out.push(h('div', { class: 'sec-h', text: 'ストレージ（SQLite + zstd 圧縮）' }));
      if (db.status === 'fulfilled') {
        const d = db.value;
        const raw = Number(d.raw_payload_bytes) || 0; const st = Number(d.stored_payload_bytes) || 0;
        const ratio = st > 0 ? raw / st : 0;
        const saved = Math.max(0, raw - st);
        const pct = raw > 0 ? (saved / raw) * 100 : 0;
        const bar = (v, cls) => { const i = h('i', { class: cls }); i.style.width = `${raw > 0 ? Math.max(1, (v / raw) * 100) : 0}%`; return h('div', { class: 'bar' }, i); };
        out.push(h('div', { class: 'sgrid' },
          scard('DB ファイル', fmtBytes(d.db_size_bytes)), scard('圧縮率', ratio ? `×${ratio.toFixed(2)}` : '–'), scard('節約量', `${fmtBytes(saved)} (${pct.toFixed(0)}%)`),
          scard('スレッド / Run', `${fmtNum(d.threads_count)} / ${fmtNum(d.runs_count)}`), scard('ターン項目', fmtNum(d.turn_items_count)),
          scard('重複排除ブロブ / 添付', `${fmtNum(d.dedup_blobs_count)} / ${fmtNum(d.attachments_count)}`)));
        out.push(h('div', { class: 'dbrow' }, h('span', { text: '元サイズ' }), bar(raw, ''), h('span', { text: fmtBytes(raw) })));
        out.push(h('div', { class: 'dbrow' }, h('span', { text: '保存サイズ' }), bar(st, 'ok'), h('span', { text: fmtBytes(st) })));
      } else out.push(h('div', { class: 'errtxt', text: `取得に失敗: ${db.reason.message}` }));
      // ── orch
      out.push(h('div', { class: 'sec-h' }, h('span', { text: 'orch-stats（プロバイダ / モデル別）' }), h('button', { class: 'btn xs', type: 'button', text: '更新', onclick: load })));
      if (orch.status === 'fulfilled') {
        const rows = [...orch.value].sort((a, b) => b.total_runs - a.total_runs);
        if (!rows.length) out.push(h('div', { class: 'muted', text: 'まだ実行履歴がありません' }));
        else {
          const tot = rows.reduce((a, r) => ({ n: a.n + r.total_runs, ok: a.ok + r.completed_runs, f: a.f + r.failed_runs, i: a.i + r.total_input_tokens, o: a.o + r.total_output_tokens }), { n: 0, ok: 0, f: 0, i: 0, o: 0 });
          const rate = (r) => (r.total_runs > 0 ? r.completed_runs / r.total_runs : 0);
          const rateCell = (v, n) => { const i = h('i', { class: v >= .9 ? 'ok' : v >= .6 ? 'warn' : 'err' }); i.style.width = `${v * 100}%`; return h('td', { class: 'rate' }, h('div', { class: 'bar' }, i), n ? `${(v * 100).toFixed(0)}%` : '–'); };
          const tb = h('tbody');
          for (const r of rows) {
            tb.append(h('tr', {}, h('td', {}, provDot(r.provider), ` ${provLabel(r.provider)} / ${r.model}`), h('td', { text: `${fmtNum(r.total_runs)}` }), h('td', { text: `${fmtNum(r.completed_runs)} / ${fmtNum(r.failed_runs)}` }),
              rateCell(rate(r), r.total_runs), h('td', { text: fmtDur(r.avg_duration_ms) }), h('td', { text: fmtTok(r.total_input_tokens) }), h('td', { text: fmtTok(r.total_output_tokens) })));
          }
          tb.append(h('tr', { class: 'total' }, h('td', { text: '合計' }), h('td', { text: fmtNum(tot.n) }), h('td', { text: `${fmtNum(tot.ok)} / ${fmtNum(tot.f)}` }),
            rateCell(tot.n ? tot.ok / tot.n : 0, tot.n), h('td'), h('td', { text: fmtTok(tot.i) }), h('td', { text: fmtTok(tot.o) })));
          out.push(h('div', { class: 'twrap' }, h('table', { class: 'tbl' },
            h('thead', {}, h('tr', {}, ['モデル', '実行', '成功 / 失敗', '成功率', '平均所要', '入力tok', '出力tok'].map((x) => h('th', { text: x })))), tb)));
        }
      } else out.push(h('div', { class: 'errtxt', text: `取得に失敗: ${orch.reason.message}` }));
      el.replaceChildren(...out);
      renderStatPill();
    };
    refreshWithModels({ el, refresh: load });
    return { el, load, ready: load() };
  }

  return {
    uDot,
    monitorDialog,
    refreshMonitorSoon,
    loadUsage,
    loadUsageSoon,
    renderUsagePill,
    loadUsageLimits,
    loadUsageLimitsSoon,
    renderLimitSurfaces,
    syncLimitAlert,
    usageDialog,
    settingsDialog,
    loadThreadRunCounts,
    loadThreadRunCountsSoon,
    renderStatPill,
  };
}
