import { $, $$, h, iconEl, ibtn, debounce, kindLetter, copyText, toast } from './util.js';
import { patchLines, latestTurnChangedPaths, filterDiffFilesByPaths } from './patch.js';

export function createDiffPanel({
  state,
  api,
  uiFence,
  ls,
  shownRail,
  setRail,
  curThread,
  projectById,
  threadById,
  closePopover,
  onContextChanged,
} = {}) {
  let diffShownFor = null;
  const diffOpenFiles = new Set();
  const nonGitProjects = new Set();

  function renderDiffBadge() {
    const b = $('#diff-badge');
    const d = state.diffStat;
    const dirty = !!d && d.threadId === state.threadId && d.files > 0;
    b.hidden = !dirty;
    if (dirty) b.replaceChildren(h('span', { class: 'plus', text: `+${d.add}` }), h('span', { class: 'minus', text: `−${d.del}` }));
    const tabBadge = $('#ctx-tab-diff-badge');
    if (tabBadge) {
      tabBadge.hidden = !dirty;
      if (dirty) tabBadge.textContent = String(d.files);
    }
  }

  const fetchDiff = (id) => api(`/api/threads/${id}/diff?ignore_whitespace=${state.ignoreWs}`);

  function noteDiffStat(threadId, d) {
    const thread = threadById(threadId) || (curThread()?.id === threadId ? curThread() : null);
    if (d.git_managed === false && thread?.project_id) nonGitProjects.add(thread.project_id);
    state.diffStat = { threadId, add: d.total_additions, del: d.total_deletions, files: d.clean ? 0 : d.files.length };
    state.diffData = { threadId, data: d };
    state.diffError = null;
    renderDiffBadge();
    if (shownRail() === 'context' && threadId === state.threadId) onContextChanged?.();
  }

  async function refreshDiffStat() {
    const id = state.threadId;
    if (!id) return;
    const project = curThread()?.id === id ? curThread().project_id : null;
    if (project && nonGitProjects.has(project)) return;
    try {
      const d = await fetchDiff(id);
      if (id === state.threadId) noteDiffStat(id, d);
    } catch (e) {
      if (id === state.threadId) {
        state.diffError = { threadId: id, message: e.message || String(e) };
      }
      if (shownRail() === 'context' && id === state.threadId) onContextChanged?.();
    }
  }

  function syncDiffScopeButtons() {
    $$('#diff-scope button').forEach((b) => {
      const on = b.dataset.scope === state.diffScope;
      b.classList.toggle('on', on);
      b.setAttribute('aria-checked', String(on));
    });
  }

  function diffFile(f) {
    const t = curThread();
    const L = kindLetter(f.status);
    const slash = f.path.lastIndexOf('/');
    const d = h('details', { class: 'dfile', dataset: { path: f.path } }, // collapsed by default
      h('summary', {}, iconEl('chevron', 's-chev'), h('span', { class: `fk ${L}`, text: L }),
        h('span', { class: 'fp', title: f.path }, h('b', { text: f.path.slice(slash + 1) }), slash > 0 ? h('small', { text: f.path.slice(0, slash) }) : null),
        ibtn('copy', 'パスをコピー', (e) => { e.preventDefault(); e.stopPropagation(); copyText(f.path); }, 'xs dcopy'),
        h('button', {
          class: 'btn xs dgit', type: 'button', text: 'Stage', title: 'ステージする',
          onclick: async (e) => {
            e.preventDefault(); e.stopPropagation();
            if (!t) return;
            const b = e.currentTarget; b.disabled = true;
            try {
              await api(`/api/threads/${t.id}/git/stage`, { method: 'POST', json: { path: f.path } });
              toast('ステージしました', 'ok');
              loadDiff();
            } catch (err) { toast(`ステージに失敗: ${err.message}`, 'err'); b.disabled = false; }
          },
        }),
        h('button', {
          class: 'btn xs dgit danger-ghost', type: 'button', text: '破棄', title: 'このファイルの変更を破棄する',
          onclick: async (e) => {
            e.preventDefault(); e.stopPropagation();
            if (!t) return;
            const b = e.currentTarget;
            // two-step confirm (window.confirm is unavailable in some webviews)
            if (!b.dataset.armed) { b.dataset.armed = '1'; b.textContent = '本当に破棄'; setTimeout(() => { if (!b.isConnected) return; delete b.dataset.armed; b.textContent = '破棄'; }, 3000); return; }
            b.disabled = true;
            try {
              await api(`/api/threads/${t.id}/git/discard`, { method: 'POST', json: { path: f.path } });
              toast('変更を破棄しました', 'ok');
              loadDiff();
            } catch (err) { toast(`破棄に失敗: ${err.message}`, 'err'); b.disabled = false; }
          },
        }),
        h('span', { class: 'sbadge plus', text: `+${f.additions}` }), h('span', { class: 'sbadge minus', text: `−${f.deletions}` })));
    let drawn = false;
    const draw = () => { if (d.open && !drawn) { drawn = true; d.append(patchLines(f.patch, 3000, f.path)); } };
    d.addEventListener('toggle', () => { d.open ? diffOpenFiles.add(f.path) : diffOpenFiles.delete(f.path); draw(); });
    if (diffOpenFiles.has(f.path)) { d.open = true; draw(); }
    return d;
  }

  /** One-line commit form shown at the end of the diff body when files changed. */
  function diffCommitForm(t) {
    const inp = h('input', { class: 'inp sm dp-commit-input', type: 'text', placeholder: 'コミットメッセージ', 'aria-label': 'コミットメッセージ', autocomplete: 'off' });
    const btn = h('button', { class: 'btn sm primary', type: 'submit', text: 'コミット' });
    return h('form', {
      class: 'dp-commit',
      onsubmit: async (e) => {
        e.preventDefault();
        const message = inp.value.trim();
        if (!message) { inp.focus(); return; }
        btn.disabled = true;
        try {
          const r = await api(`/api/threads/${t.id}/git/commit`, { method: 'POST', json: { message } });
          inp.value = '';
          toast(`コミットしました (${(r?.sha || '').slice(0, 7)})`, 'ok');
          loadDiff();
        } catch (err) { toast(`コミットに失敗: ${err.message}`, 'err'); }
        btn.disabled = false;
      },
    }, inp, btn);
  }

  function renderDiffView(d) {
    const t = curThread();
    const body = $('#diff-body'); const sum = $('#diff-sum'); const branch = $('#diff-branch');
    syncDiffScopeButtons();
    if (d.git_managed === false) {
      branch.textContent = '';
      sum.replaceChildren();
      body.replaceChildren(h('div', { class: 'dp-empty' }, iconEl('fork'), h('span', { text: 'このプロジェクトは Git リポジトリではありません' })));
      return;
    }
    branch.textContent = d.branch ? `⎇ ${d.branch}` : '';
    const pd = state.parentDiff && state.parentDiff.data === d ? state.parentDiff : null;
    const banner = pd ? h('div', { class: 'dp-parent-banner' }, iconEl('fork'),
      h('span', { class: 'dp-parent-label', text: `親スレッドとの差分（${pd.branch || d.branch || ''}）` }),
      h('span', { class: 'grow' }),
      h('button', { type: 'button', class: 'btn xs', text: '通常の差分に戻る', onclick: () => { state.parentDiff = null; loadDiff(); } })) : null;
    const latestOnly = state.diffScope === 'latest';
    let files = d.files || [];
    if (latestOnly && t && !pd) {
      const turnPaths = latestTurnChangedPaths(state.detail, projectById(t.project_id)?.workspace_root || '');
      files = filterDiffFilesByPaths(files, turnPaths);
    }
    const add = files.reduce((a, f) => a + (Number(f.additions) || 0), 0);
    const del = files.reduce((a, f) => a + (Number(f.deletions) || 0), 0);
    const risk = d.risk && !d.clean && files.length ? d.risk : null;
    const riskMeta = risk?.tier === 'no-undo'
      ? { cls: 'bad', label: 'No Undo · 人間承認必須', bannerCls: 'no-undo', text: '取り消し困難な変更（マイグレーション・機密設定・デプロイ等）を含みます。エージェントによる自動マージはブロックされます。人間が確認のうえマージしてください。' }
      : risk?.tier === 'cleanup'
        ? { cls: 'warn', label: 'Cleanup · 要レビュー', bannerCls: 'cleanup', text: '認証・スキーマ・依存設定または広範な変更を含みます。テスト緑＋別視点レビューを推奨します。' }
        : risk?.tier === 'one-click'
          ? { cls: 'good', label: 'One-Click', bannerCls: null, text: '' }
          : null;
    const riskTitle = risk
      ? [...(risk.reasons || []), ...(risk.flagged_paths?.length ? [`対象: ${risk.flagged_paths.join(', ')}`] : [])].join('\n')
      : '';
    sum.replaceChildren(
      ...[
        h('span', { class: 'sbadge plus', text: `+${add}` }),
        h('span', { class: 'sbadge minus', text: `−${del}` }),
        h('span', { class: 'muted', text: `${files.length} ファイル` }),
        riskMeta ? h('span', { class: `sbadge ${riskMeta.cls}`, text: riskMeta.label, title: riskTitle || riskMeta.label }) : null,
      ].filter(Boolean),
    );
    const riskBanner = riskMeta?.bannerCls ? h('div', { class: `dp-risk-banner ${riskMeta.bannerCls}` },
      h('div', { class: 'dp-risk-head', text: riskMeta.label }),
      h('div', { class: 'dp-risk-text', text: riskMeta.text }),
      risk.flagged_paths?.length
        ? h('div', { class: 'dp-risk-paths mono', text: risk.flagged_paths.join(', ') })
        : null,
    ) : null;
    if (d.clean || !d.files.length) {
      body.replaceChildren(...[banner, h('div', { class: 'dp-empty' }, iconEl('check'), h('span', { text: '変更はありません（クリーン）' }))].filter(Boolean));
      return;
    }
    if (!files.length && latestOnly) {
      body.replaceChildren(...[banner, h('div', { class: 'dp-empty' },
        iconEl('file'),
        h('span', { text: '最新ターンで変更されたファイルはありません' }),
        h('button', { type: 'button', class: 'btn xs', text: `全 ${d.files.length} ファイルを表示`, onclick: () => { state.diffScope = 'all'; ls.set('t3.diffScope', 'all'); renderDiffView(d); } }))].filter(Boolean));
      return;
    }
    const top = body.scrollTop;
    body.replaceChildren(...[banner, riskBanner, h('div', { class: 'dp-files' }, files.map(diffFile))].filter(Boolean));
    if (!pd) body.append(diffCommitForm(t));
    body.scrollTop = top;
  }

  async function loadDiff() {
    const t = curThread();
    const body = $('#diff-body'); const sum = $('#diff-sum'); const branch = $('#diff-branch');
    const token = uiFence.next('diff');
    syncDiffScopeButtons();
    if (!t) { diffShownFor = null; body.replaceChildren(h('div', { class: 'dp-empty', text: 'スレッドを選択すると、作業ツリーの差分が表示されます' })); sum.replaceChildren(); branch.textContent = ''; return; }
    if (state.parentDiff) return; // 親との差分表示中は通常差分で上書きしない
    if (diffShownFor !== t.id) { sum.replaceChildren(); branch.textContent = ''; body.replaceChildren(h('div', { class: 'dp-empty', text: '読み込み中…' })); }
    try {
      const d = await fetchDiff(t.id);
      if (!uiFence.isCurrent('diff', token)) return;
      diffShownFor = t.id;
      noteDiffStat(t.id, d);
      renderDiffView(d);
    } catch (e) {
      if (!uiFence.isCurrent('diff', token)) return;
      diffShownFor = null; state.diffStat = null; renderDiffBadge();
      sum.replaceChildren(); branch.textContent = '';
      body.replaceChildren(h('div', { class: 'dp-empty errtxt', text: `差分を取得できません: ${e.message}` }));
    }
  }

  const refreshDiffSoon = debounce(() => { if (state.rail === 'diff') loadDiff(); else refreshDiffStat(); }, 600);

  /** 親スレッドとの差分を取得し、#diff-panel にバナー付きで表示する。 */
  async function showParentDiff(parentId, childId) {
    const child = threadById(childId) || (state.detail?.children || []).find((k) => k.id === childId) || null;
    closePopover();
    uiFence.invalidate('diff'); // 進行中の通常差分取得を無効化する
    state.parentDiff = { parentId, childId, branch: child?.branch || '', data: null };
    setRail('diff'); // loadDiff は parentDiff 表示中は何もしない
    const body = $('#diff-body');
    body?.replaceChildren(h('div', { class: 'dp-empty', text: '親との差分を読み込み中…' }));
    try {
      const d = await api(`/api/threads/${parentId}/children/${childId}/diff?ignore_whitespace=${state.ignoreWs}`);
      if (!state.parentDiff || state.parentDiff.childId !== childId) return; // 別スレッドへ移動済み
      uiFence.invalidate('diff'); // setRail 経由の通常差分取得が残っていれば無効化する
      state.parentDiff.data = d;
      if (!state.parentDiff.branch) state.parentDiff.branch = d.branch || '';
      diffShownFor = childId;
      renderDiffView(d);
    } catch (e) {
      state.parentDiff = null;
      toast(`親との差分を取得できません: ${e.message}`, 'err');
      loadDiff();
    }
  }

  const openDiffFile = (path) => { diffOpenFiles.add(path); setRail('diff'); };
  const clearOpenFiles = () => diffOpenFiles.clear();
  const isNonGitProject = (projectId) => nonGitProjects.has(projectId);

  return {
    loadDiff,
    refreshDiffStat,
    refreshDiffSoon,
    renderDiffView,
    renderDiffBadge,
    showParentDiff,
    syncDiffScopeButtons,
    openDiffFile,
    clearOpenFiles,
    isNonGitProject,
  };
}
