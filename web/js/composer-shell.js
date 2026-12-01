// t3code-rs composer, attachments, command palette, slash commands, and live shell cards.
import {
  $, $$, h, ls, iconEl, ibtn,
  fmtDur, fmtBytes, oneLine, isCoarse, isNarrow, compactPath,
  cleanTitle, toast, copyText, provLabel, provDot, MODE_LABEL, MODE_HINT, isBusy, THEMES,
} from './util.js';
import {
  allCommands, GROUP_LABEL, parseShellInput, parseSlashInput, findCommand,
  getPaletteSuggestions, pushShellHistory,
} from './commands.js';

export const SWARM_COMMAND = /^\s*\/swarm(\s|$)/i;
export const isShellModeInput = (val) => !!parseShellInput(val) || /^\s*\/(sh|shell|bash|run)(\s|$)/i.test(val || '');
const SHELL_LIVE_MAX_CHARS = 200000;

export function createComposerShell({
  state: S,
  api,
  ui = {},
  storage = ls,
  doc = document,
  win = window,
  curThread,
  projectById,
  workspaceMetaFor,
  modelLabel,
  effortLevels,
  withEffort,
  sameSel,
  setComposeSel,
  composerPerm,
  patchPerm,
  patchThread,
  openPopover,
  openModal,
  openModelPopover,
  projectDialog,
  settingsDialog,
  forkDialog,
  delegateDialog,
  searchDialog,
  usageDialog,
  monitorDialog,
  routineDialog,
  themeMenu,
  setTheme,
  goHome,
  openThread,
  loadThreads,
  loadDetail,
  loadDetailSoon,
  refreshDiffSoon,
  renderSidebarSoon,
  loadSwarm,
  setRail,
  loadDiff,
  toggleDiff,
  toggleContext,
  syncLimitAlert,
  renderContextMeters,
  scrollBottom,
  optimisticEl,
  badge,
  outputBlock,
  interrupt,
  downloadThreadMarkdown,
  copyThreadMarkdown,
}) {
  const q = ui.$ || $;
  const qa = ui.$$ || $$;
  const elH = ui.h || h;
  const elIcon = ui.iconEl || iconEl;
  const elIbtn = ui.ibtn || ibtn;
  const showToast = ui.toast || toast;
  const copy = ui.copyText || copyText;
  const dot = ui.provDot || provDot;
  const pLabel = ui.provLabel || provLabel;
  const narrowFn = ui.isNarrow || isNarrow;
  const coarseFn = ui.isCoarse || isCoarse;
  const busyFn = ui.isBusy || isBusy;

  let sending = false;
  let cmdMenu = null; // { mode, items, index }
  let cmdDismissed = false;
  const liveShells = new Map(); // exec_id -> { execId, threadId, command, el, out, status, stopBtn, chars }

  const ta = () => q('#prompt');
  const draftKey = () => S.threadId || 'new';

  function autosize() {
    const el = ta();
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, Math.max(120, win.innerHeight * 0.36))}px`;
  }

  function stashDraft() {
    const el = ta();
    if (!el) return;
    const text = el.value;
    if (text || S.atts.length) S.drafts.set(draftKey(), { text, atts: S.atts });
    else S.drafts.delete(draftKey());
  }

  function restoreDraft() {
    const d = S.drafts.get(draftKey());
    const el = ta();
    if (el) el.value = d?.text || '';
    S.atts = d?.atts || [];
    autosize();
    renderAtts();
  }

  function removeAtt(a) {
    S.atts = S.atts.filter((x) => x !== a);
    for (const d of S.drafts.values()) d.atts = d.atts.filter((x) => x !== a);
    if (a.local && win.URL?.revokeObjectURL) win.URL.revokeObjectURL(a.local);
    renderAtts();
  }

  function renderAtts() {
    const box = q('#att-chips');
    if (box) {
      box.hidden = !S.atts.length;
      box.replaceChildren(...S.atts.map((a) => elH('span', { class: `achip${a.uploading ? ' up' : ''}`, title: a.name },
        a.local ? elH('img', { src: a.local, alt: '' }) : elIcon('file', 'aicon'),
        elH('span', { class: 'meta' }, elH('span', { class: 'n', text: a.name }), elH('small', { text: a.uploading ? 'アップロード中…' : fmtBytes(a.size) })),
        elIbtn('close', `${a.name} を削除`, () => removeAtt(a), 'xs'))));
    }
    syncSendEnabled();
  }

  async function addFiles(files) {
    for (const f of files) {
      const localUrl = /^image\//.test(f.type) && win.URL?.createObjectURL ? win.URL.createObjectURL(f) : null;
      const a = { name: f.name || 'clipboard.png', size: f.size, mime: f.type, uploading: true, id: null, local: localUrl };
      S.atts = [...S.atts, a];
      renderAtts();
      const fd = new FormData();
      fd.append('file', f, a.name);
      if (S.threadId) fd.append('thread_id', S.threadId);
      try {
        const res = await api('/api/attachments', { method: 'POST', form: fd });
        a.id = res.id;
        a.uploading = false;
      } catch (e) {
        removeAtt(a);
        showToast(`アップロード失敗 (${a.name}): ${e.message}`, 'err');
      }
      renderAtts();
    }
  }

  function renderQueueStrip() {
    const hint = q('#swarm-hint');
    if (!hint) return;
    let strip = q('#queue-strip');
    if (!strip) { strip = elH('div', { id: 'queue-strip', class: 'queue-strip', role: 'status' }); hint.after(strip); }
    const queue = S.detail?.queue || [];
    if (!queue.length) { strip.replaceChildren(); return; }
    strip.replaceChildren(
      elH('span', { class: 'q-label', text: `予約中 (${queue.length})` }),
      ...queue.map((qu) => elH('span', { class: 'q-item' },
        elH('span', { class: 'q-text', text: oneLine(qu.prompt, 70) }),
        elH('button', {
          class: 'q-cancel', type: 'button', text: '×', title: 'この予約をキャンセル', 'aria-label': '予約をキャンセル',
          onclick: async (e) => {
            const b = e.currentTarget; b.disabled = true;
            try {
              await api(`/api/threads/${S.threadId}/queue/${qu.id}`, { method: 'DELETE' });
              loadDetailSoon();
              showToast('予約をキャンセルしました');
            } catch (err) { showToast(`予約をキャンセルできません: ${err.message}`, 'err'); b.disabled = false; }
          },
        }))),
    );
  }

  function syncComposerHints() {
    const box = q('#swarm-hint');
    const el = ta();
    if (!box || !el) return;
    const val = el.value;
    const shellOn = isShellModeInput(val);
    const swarmOn = !shellOn && SWARM_COMMAND.test(val);
    q('#composer')?.classList.toggle('shell-mode', shellOn);
    const sendBtn = q('#btn-send');
    if (shellOn && sendBtn) {
      sendBtn.title = 'シェルコマンドを実行';
      sendBtn.setAttribute('aria-label', 'シェルコマンドを実行');
    }
    const t = curThread();
    const proj = projectById(t?.project_id || S.projectId);
    const where = t?.worktree_path ? compactPath(t.worktree_path) : proj?.title || '作業ディレクトリ';
    const key = shellOn ? `shell:${where}` : swarmOn ? 'swarm' : '';
    if ((box.dataset.key || '') === key) return;
    box.dataset.key = key;
    if (shellOn) {
      box.replaceChildren(elH('span', { class: 'shell-pill' }, elIcon('terminal'), elH('span', { text: `シェル実行 · ${where} · Enter で実行` })));
    } else if (swarmOn) {
      box.replaceChildren(elH('span', { class: 'swarm-pill' }, elIcon('swarm'), elH('span', { text: 'Swarm モード · マルチエージェント協調ボードを起動' })));
    } else {
      box.replaceChildren();
    }
  }

  function syncSendEnabled() {
    const el = ta();
    const btn = q('#btn-send');
    if (btn && el) btn.disabled = sending || (!el.value.trim() && !S.atts.length);
    syncComposerHints();
    updateCommandPalette();
  }

  function renderComposer() {
    const t = curThread();
    const busy = t ? busyFn(t.status) : false;
    qa('.run-only').forEach((el) => { el.hidden = !busy; });
    qa('#behavior button').forEach((b) => { const on = b.dataset.b === S.behavior; b.classList.toggle('on', on); b.setAttribute('aria-checked', String(on)); });
    const mode = t ? t.runtime_mode : S.compose.mode;
    const plan = t ? t.interaction_mode === 'plan' : S.compose.plan;
    const perm = q('#btn-perm');
    if (perm) {
      perm.className = `chip-btn perm m-${mode}`;
      perm.title = `実行権限: ${MODE_LABEL[mode] || mode} — ${MODE_HINT[mode] || ''}`;
      perm.replaceChildren(elIcon(mode === 'full-access' ? 'alert' : 'shield'), elH('span', { text: MODE_LABEL[mode] || mode }));
    }
    const planChip = q('#btn-plan-chip');
    if (planChip) planChip.hidden = !plan;
    const sel = S.compose.sel;
    const pill = q('#btn-model');
    if (pill) {
      pill.title = sel ? `${pLabel(sel.provider)} / ${sel.model}${sel.effort ? ` · effort ${sel.effort}` : ''}` : 'モデルを選択';
      pill.replaceChildren(...[
        dot(sel?.provider),
        elH('span', { class: 'mname', text: modelLabel(sel).replace(/^[\w-]+\//, '') }),
        sel?.effort ? elH('span', { class: `effort e-${sel.effort}` }, elH('i'), elH('span', { text: sel.effort })) : null,
        elIcon('chevDown', 'mchev'),
      ].filter(Boolean));
    }
    const el = ta();
    if (el) {
      el.placeholder = narrowFn() ? (busy ? '追加の指示…' : t ? '追加の指示（/ コマンド · ! シェル）' : '依頼内容（/ コマンド · ! シェル）')
        : busy ? (S.behavior === 'steer' ? '実行中のターンに指示を割り込ませる（/ コマンド · ! シェル）…' : '次のターンに予約する指示（/ コマンド · ! シェル）…')
          : t ? '追加の指示を入力（/ コマンド · ! シェル実行 · Shift+Enter で改行）' : 'やりたいことを入力（/ コマンド · ! シェル実行 · Enter で送信）';
    }
    const sendBtn = q('#btn-send');
    if (sendBtn && el) {
      const shellOn = isShellModeInput(el.value);
      const label = shellOn ? 'シェルコマンドを実行' : !busy ? '送信' : S.behavior === 'steer' ? '割り込み送信 (Steer)' : '予約送信 (Queue)';
      sendBtn.title = label; sendBtn.setAttribute('aria-label', label);
      sendBtn.disabled = sending || (!el.value.trim() && !S.atts.length);
    }
    const stopBtn = q('#btn-stop');
    if (stopBtn) stopBtn.disabled = !t || !busy;
    syncComposerHints();
    syncLimitAlert();
    renderContextMeters();
    renderQueueStrip();
  }

  function insertSwarmCommand() {
    const input = ta();
    if (!input) return;
    if (!SWARM_COMMAND.test(input.value)) input.value = `/swarm ${input.value}`;
    else if (input.value.trim() === '/swarm') input.value = '/swarm ';
    cmdDismissed = false;
    autosize(); syncSendEnabled();
    input.focus();
    input.setSelectionRange(input.value.length, input.value.length);
  }

  function hideCommandPalette() {
    cmdMenu = null;
    const el = q('#cmd-palette');
    if (el) { el.hidden = true; el.replaceChildren(); }
    ta()?.setAttribute('aria-expanded', 'false');
  }

  function dismissCommandPalette() {
    cmdDismissed = true;
    hideCommandPalette();
  }

  function commandPaletteContext() {
    const models = [];
    for (const p of S.providers) {
      const providerLabel = pLabel(p.provider);
      for (const m of p.models || []) models.push({ provider: p.provider, providerLabel, id: m.id, label: m.label || m.id });
    }
    const meta = workspaceMetaFor(curThread()?.project_id || S.projectId);
    return {
      provider: S.compose.sel?.provider || curThread()?.model_selection?.provider,
      hasThread: !!curThread(),
      isBusy: busyFn(curThread()?.status),
      effortLevels: effortLevels(S.compose.sel),
      models,
      themes: THEMES,
      shellHistory: S.shellHistory,
      workspaceCommands: meta.commands,
      workspaceFiles: meta.files,
    };
  }

  function updateCommandPalette() {
    if (cmdDismissed || sending) { hideCommandPalette(); return; }
    const el = ta();
    if (!el) { hideCommandPalette(); return; }
    const res = getPaletteSuggestions(el.value, commandPaletteContext());
    if (!res || !res.items.length) { hideCommandPalette(); return; }
    const defIdx = res.mode === 'shell' ? -1 : 0;
    const prevIdx = cmdMenu && cmdMenu.mode === res.mode
      ? (cmdMenu.index < 0 ? defIdx : Math.min(cmdMenu.index, res.items.length - 1))
      : defIdx;
    cmdMenu = { ...res, index: prevIdx };
    renderCommandPalette();
  }

  function renderCommandPalette() {
    const box = q('#cmd-palette');
    if (!box || !cmdMenu || !cmdMenu.items.length) { hideCommandPalette(); return; }
    const headerText = cmdMenu.mode === 'shell' ? '最近のシェルコマンド（↑↓ 選択 · Tab 補完 · Enter 実行）'
      : cmdMenu.mode === 'file' ? 'ファイル参照（↑↓ 選択 · Tab 補完 · Enter 補完）'
      : cmdMenu.mode === 'arg' ? `/${cmdMenu.command.name} の引数候補（↑↓ 選択 · Tab 補完 · Enter 実行）`
        : 'スラッシュコマンド（↑↓ 選択 · Tab 補完 · Enter 実行 · Esc 閉じる）';
    const list = elH('div', { class: 'cmd-list' }, cmdMenu.items.map((item, i) => {
      const sel = i === cmdMenu.index;
      return elH('button', {
        type: 'button',
        role: 'option',
        class: `cmd-opt${sel ? ' sel' : ''}`,
        'aria-selected': String(sel),
        onmousedown: (e) => { e.preventDefault(); },
        onmousemove: () => { if (cmdMenu && cmdMenu.index !== i) moveCommandSelection(i); },
        onclick: () => applyCommandChoice(item, { execute: item.execute }),
      },
      item.provider ? dot(item.provider) : elIcon(item.icon || 'terminal', 'cmd-ic'),
      elH('span', { class: 'cmd-name' }, elH('b', { text: item.label }), item.args ? elH('em', { text: item.args }) : null),
      elH('span', { class: 'cmd-desc', text: item.desc }),
      item.fuzzy ? elH('span', { class: 'cmd-tag warn', text: '候補' })
        : item.group ? elH('span', { class: 'cmd-tag', text: item.provider ? pLabel(item.provider) : item.group }) : null);
    }));
    box.replaceChildren(elH('div', { class: 'cmd-head', text: headerText }), list);
    box.hidden = false;
    ta()?.setAttribute('aria-expanded', 'true');
    q('.cmd-opt.sel', box)?.scrollIntoView({ block: 'nearest' });
  }

  function moveCommandSelection(nextIdx) {
    if (!cmdMenu || !cmdMenu.items.length) return;
    const n = cmdMenu.items.length;
    cmdMenu.index = ((nextIdx % n) + n) % n;
    const opts = qa('#cmd-palette .cmd-opt');
    opts.forEach((el, i) => {
      const on = i === cmdMenu.index;
      el.classList.toggle('sel', on);
      el.setAttribute('aria-selected', String(on));
      if (on) el.scrollIntoView({ block: 'nearest' });
    });
  }

  function applyCommandChoice(item, { execute = false } = {}) {
    if (!item) return;
    const input = ta();
    if (!input) return;
    if (item.kind === 'file') {
      const m = /@([^\s@]{0,80})$/.exec(input.value);
      input.value = m ? input.value.slice(0, input.value.length - m[0].length) + item.insert : `${input.value}${item.insert}`;
      cmdDismissed = false;
      hideCommandPalette();
      autosize();
      syncSendEnabled();
      input.focus();
      input.setSelectionRange(input.value.length, input.value.length);
      return;
    }
    if (execute) {
      input.value = item.insert.trim();
      hideCommandPalette();
      autosize();
      send();
      return;
    }
    input.value = item.insert;
    cmdDismissed = false;
    autosize();
    syncSendEnabled();
    input.focus();
    input.setSelectionRange(input.value.length, input.value.length);
  }

  async function runShellCommand(command) {
    const cmd = String(command || '').trim();
    if (!cmd) { showToast('実行するコマンドを入力してください（例: !git status）', 'warn'); return; }
    const t = curThread();
    const project = projectById(t?.project_id || S.projectId);
    if (!t && !project) { showToast('先にプロジェクトを追加してください', 'err'); projectDialog(); return; }
    S.shellHistory = pushShellHistory(storage, cmd);
    const input = ta();
    input.value = '';
    hideCommandPalette();
    autosize();
    syncSendEnabled();
    const label = oneLine(cmd, 56);
    const streamPath = t ? `/api/threads/${t.id}/exec/stream` : `/api/projects/${project.id}/exec/stream`;
    let res;
    try {
      res = await api(streamPath, { method: 'POST', json: { command: cmd } });
    } catch (e) {
      if (e.status === 404 || e.status === 405) { await runShellCommandSync(t, project, cmd, label); return; }
      input.value = `!${cmd}`;
      autosize();
      showToast(`コマンド実行に失敗: ${e.message}`, 'err', 6000);
      return;
    }
    const execId = res?.exec_id;
    if (!execId) { await runShellCommandSync(t, project, cmd, label); return; }
    shellStartCard({ execId, threadId: t?.id || null, command: res.command || cmd, cwd: res.cwd || '' });
    if (!coarseFn() && !q('dialog[open]')) ta().focus();
  }

  async function runShellCommandSync(t, project, cmd, label) {
    try {
      if (t) {
        const res = await api(`/api/threads/${t.id}/exec`, { method: 'POST', json: { command: cmd } });
        loadDetailSoon();
        refreshDiffSoon();
        if (res.timed_out) showToast(`タイムアウトしました: $ ${label}`, 'warn', 5000);
        else if (res.exit_code !== 0) showToast(`exit ${res.exit_code}: $ ${label}`, 'warn', 4000);
        else showToast(`完了 (${fmtDur(res.duration_ms)}): $ ${label}`, 'ok', 2200);
      } else {
        const res = await api(`/api/projects/${project.id}/exec`, { method: 'POST', json: { command: cmd } });
        shellResultDialog(res);
      }
    } catch (e) {
      const input = ta();
      input.value = `!${cmd}`;
      autosize();
      showToast(`コマンド実行に失敗: ${e.message}`, 'err', 6000);
    }
  }

  function shellStartCard({ execId, threadId, command, cwd }) {
    const out = elH('pre', { class: 'shell-live-out', 'aria-live': 'polite' });
    const status = elH('span', { class: 'shell-live-status' }, elH('span', { class: 'pulse', 'aria-hidden': 'true' }), elH('span', { text: '実行中' }));
    const stopBtn = elH('button', {
      type: 'button', class: 'btn xs danger-ghost', text: '停止', title: 'このシェル実行を停止する',
      onclick: async () => {
        stopBtn.disabled = true;
        try { await api(`/api/exec/${encodeURIComponent(execId)}/cancel`, { method: 'POST' }); }
        catch (e) { showToast(`停止に失敗: ${e.message}`, 'err'); stopBtn.disabled = false; }
      },
    });
    const card = elH('div', { class: 'shell-live', dataset: { exec: execId } },
      elH('div', { class: 'shell-live-head' }, elIcon('terminal'), elH('code', { class: 'shell-live-cmd', text: `$ ${command}` }), elH('span', { class: 'grow' }), status, stopBtn),
      cwd ? elH('div', { class: 'muted mono shell-live-cwd', text: cwd }) : null,
      out);
    const live = q('#live');
    if (threadId && live?.isConnected) live.before(card);
    else q('#approval')?.after(card);
    liveShells.set(execId, { execId, threadId, command, el: card, out, status, stopBtn, chars: 0 });
    scrollBottom();
  }

  function shellAppendChunk(execId, stream, chunk) {
    const s = liveShells.get(execId);
    if (!s || !s.el.isConnected) return;
    const text = String(chunk ?? '');
    if (!text) return;
    s.out.append(elH('span', { class: stream === 'stderr' ? 'sh-err' : 'sh-out', text }));
    s.chars += text.length;
    while (s.chars > SHELL_LIVE_MAX_CHARS && s.out.firstChild) {
      s.chars -= (s.out.firstChild.textContent || '').length;
      s.out.firstChild.remove();
    }
    if (S.stick) scrollBottom();
  }

  function shellFinish(m) {
    const s = liveShells.get(m.exec_id);
    if (!s) return;
    liveShells.delete(m.exec_id);
    const label = oneLine(s.command, 56);
    if (m.thread_id != null && m.item_id) {
      s.el.remove();
      if (m.thread_id === S.threadId) loadDetailSoon();
      return;
    }
    const bad = m.timed_out || m.cancelled || (m.exit_code != null && m.exit_code !== 0);
    if (m.thread_id != null && !m.item_id && bad) {
      showToast(m.timed_out ? `タイムアウトしました: $ ${label}` : m.cancelled ? `キャンセルしました: $ ${label}` : `exit ${m.exit_code}: $ ${label}`, 'warn', 5000);
    }
    s.el.classList.add('done');
    s.status.replaceChildren(
      m.timed_out ? badge('timeout', 'bad') : badge(`exit ${m.exit_code ?? '?'}`, bad ? 'bad' : 'good'),
      badge(fmtDur(m.duration_ms)),
      m.truncated ? badge('一部省略', 'warn') : null,
      m.cancelled ? badge('キャンセル済み', 'warn') : null,
    );
    s.stopBtn.replaceWith(elH('button', {
      type: 'button', class: 'btn xs', text: '閉じる',
      onclick: () => s.el.remove(),
    }));
    if (S.stick) scrollBottom();
  }

  function shellResultDialog(res) {
    const out = [res.stdout, res.stderr].filter(Boolean).join(res.stdout && !res.stdout.endsWith('\n') ? '\n' : '');
    const bad = res.timed_out || (res.exit_code != null && res.exit_code !== 0);
    openModal('シェル実行結果', (body, close) => {
      const badges = [
        res.timed_out ? badge('timeout', 'bad') : badge(`exit ${res.exit_code ?? '?'}`, bad ? 'bad' : 'good'),
        badge(fmtDur(res.duration_ms)),
        res.truncated ? badge('一部省略', 'warn') : null,
      ].filter(Boolean);
      body.append(
        elH('div', { class: 'shell-res' },
          elH('div', { class: 'shell-res-meta' },
            elH('code', { class: 'shell-res-cmd', text: `$ ${res.command}` }),
            elH('div', { class: 'shell-res-badges' }, badges)),
          elH('div', { class: 'muted mono shell-res-cwd', text: res.cwd }),
          out ? outputBlock(out) : elH('div', { class: 'muted', text: '出力はありません' }),
          elH('div', { class: 'actions' },
            elH('button', { type: 'button', class: 'btn sm', text: '出力をコピー', onclick: () => copy(out || `$ ${res.command}`, 'コピーしました') }),
            elH('button', {
              type: 'button', class: 'btn sm primary', text: 'この出力を AI に渡す',
              onclick: () => {
                close();
                const snippet = `コマンド実行結果:\n\`\`\`sh\n$ ${res.command}\n${(out || '(出力なし)').slice(0, 6000)}\n\`\`\`\n\n`;
                ta().value = snippet;
                autosize(); syncSendEnabled(); ta().focus();
              },
            }))));
    }, { cls: 'wide' });
  }

  function commandHelpDialog() {
    const provider = S.compose.sel?.provider || curThread()?.model_selection?.provider;
    const cmds = allCommands(provider);
    const groups = new Map();
    for (const c of cmds) {
      const label = c.provider ? `${pLabel(c.provider)} コマンド` : (GROUP_LABEL[c.group] || c.group);
      if (!groups.has(label)) groups.set(label, []);
      groups.get(label).push(c);
    }
    openModal('コマンド一覧（入力欄）', (body, close) => {
      const runOrInsert = (c) => {
        close();
        applyCommandChoice({
          insert: c.needsArg || c.args ? `/${c.name} ` : `/${c.name}`,
          execute: !c.needsArg && !c.args && (!c.requiresThread || !!curThread()),
        }, { execute: !c.needsArg && !c.args && (!c.requiresThread || !!curThread()) });
      };
      body.append(
        elH('div', { class: 'help-banner' },
          elIcon('terminal'),
          elH('div', {},
            elH('b', { text: '直接シェル実行: !<コマンド>' }),
            elH('p', { class: 'muted', text: '先頭に ! を付けて入力すると（例: !git status / !cargo test）、現在の作業ディレクトリで直接実行し、結果をタイムラインに記録します。' }))),
        ...[...groups.entries()].map(([title, list]) => elH('section', { class: 'help-sec' },
          elH('h3', { class: 'sec-h', text: title }),
          elH('div', { class: 'help-cmds' }, list.map((c) => elH('button', {
            type: 'button', class: 'help-row',
            onclick: () => runOrInsert(c),
          },
          elH('code', { class: 'help-cmd', text: `/${c.name}${c.args ? ` ${c.args}` : ''}` }),
          elH('span', { class: 'help-desc', text: c.desc })))))));
    }, { cls: 'wide' });
  }

  async function executeSlashCommand(parsed) {
    const provider = S.compose.sel?.provider || curThread()?.model_selection?.provider;
    const cmd = findCommand(parsed.name, provider);
    if (!cmd || cmd.sendToProvider) return { handled: false };

    const t = curThread();
    const arg = parsed.arg;
    const clearInput = () => {
      const el = ta();
      if (el) el.value = '';
      hideCommandPalette();
      autosize();
      syncSendEnabled();
    };

    if (cmd.requiresThread && !t) {
      clearInput();
      showToast(`/${cmd.name} はスレッドを開いた状態で実行してください`, 'warn');
      return { handled: true };
    }

    switch (cmd.name) {
      case 'help':
        clearInput();
        commandHelpDialog();
        return { handled: true };
      case 'new':
        clearInput();
        goHome(S.projectId);
        showToast('新規スレッドを開きました', 'ok', 1800);
        return { handled: true };
      case 'gemini': {
        if (!arg || S.atts.length) {
          showToast(S.atts.length ? '/gemini はテキストのみ受け付けます' : '/gemini に続けて質問を入力してください', 'info');
          return { handled: true };
        }
        if (!t && !projectById(S.projectId)) {
          showToast('先にプロジェクトを追加してください', 'err');
          return { handled: true };
        }
        const flags = /^(?:(?:--new|--(?:model|effort) [^\s]+)\s+)*/.exec(arg)[0];
        const newThread = flags.split(/\s+/).includes('--new');
        if (!arg.slice(flags.length).trim()) {
          showToast('/gemini のオプションに続けて質問を入力してください', 'info');
          return { handled: true };
        }
        const input = ta();
        sending = true;
        syncSendEnabled();
        let target = newThread ? null : t;
        try {
          if (!target) {
            target = await createThread({ title: oneLine(arg.slice(flags.length).replace(/^--\s+/, ''), 40), model_selection: S.compose.sel });
            clearInput();
            await openThread(target.id);
          } else {
            clearInput();
          }
          showToast('Gemini の回答を待っています', 'info');
          await api(`/api/threads/${target.id}/gemini-app`, { method: 'POST', json: { prompt: arg } });
          if (S.threadId === target.id) loadDetailSoon();
          showToast('Gemini の回答を保存しました', 'ok');
        } catch (e) {
          if ((!target || S.threadId === target.id) && input && !input.value) input.value = `/gemini ${arg}`;
          showToast(e.message, 'err', 6500);
        } finally {
          sending = false;
          autosize();
          renderComposer();
        }
        return { handled: true };
      }
      case 'sh':
        if (!arg) {
          const el = ta();
          if (el) { el.value = '/sh '; autosize(); syncSendEnabled(); el.focus(); }
          showToast('実行するシェルコマンドを入力してください（例: /sh git status）', 'info');
          return { handled: true };
        }
        await runShellCommand(arg);
        return { handled: true };
      case 'compact': {
        const p = t.model_selection?.provider;
        if (p === 'claude') {
          return { handled: false, overrideText: arg ? `/compact ${arg}` : '/compact' };
        }
        clearInput();
        sending = true; syncSendEnabled();
        try {
          if (p === 'codex') {
            await api(`/api/threads/${t.id}/compact`, { method: 'POST' });
            showToast('会話を圧縮しました', 'ok');
            await loadDetail(t.id);
            return { handled: true };
          }
          const req = {
            title: `${cleanTitle(t.title)} (圧縮)`,
            target_model: S.compose.sel || t.model_selection,
          };
          if (arg) req.handoff_summary = arg;
          const r = await api(`/api/threads/${t.id}/fork`, { method: 'POST', json: req });
          const nt = r.thread || r;
          showToast('会話を要約して新しいスレッドに圧縮しました', 'ok');
          await loadThreads();
          await openThread(nt.id);
        } catch (e) {
          showToast(`圧縮に失敗: ${e.message}`, 'err');
        } finally {
          sending = false; renderComposer();
        }
        return { handled: true };
      }
      case 'model': {
        clearInput();
        if (!arg) { openModelPopover(q('#btn-model')); return { handled: true }; }
        const ql = arg.toLowerCase();
        const all = [];
        for (const p of S.providers) {
          for (const m of p.models || []) all.push({ provider: p.provider, id: m.id, label: m.label || m.id });
        }
        const exact = all.find((m) => `${m.provider}/${m.id}`.toLowerCase() === ql || m.id.toLowerCase() === ql || m.label.toLowerCase() === ql);
        const matches = exact ? [exact] : all.filter((m) => `${m.provider}/${m.id} ${m.label}`.toLowerCase().includes(ql));
        if (matches.length === 1) {
          const m = matches[0];
          setComposeSel(withEffort({ provider: m.provider, model: m.id }, S.compose.sel?.effort));
          showToast(`モデルを ${m.label} (${pLabel(m.provider)}) に変更しました`, 'ok', 2200);
        } else {
          openModelPopover(q('#btn-model'), arg);
        }
        return { handled: true };
      }
      case 'effort': {
        clearInput();
        const levels = effortLevels(S.compose.sel);
        if (!levels.length) { showToast('現在のモデルでは Effort を変更できません', 'warn'); return { handled: true }; }
        const v = arg.toLowerCase();
        if (!v || !levels.includes(v)) {
          showToast(`Effort を指定してください: ${levels.join(' / ')}（現在: ${S.compose.sel?.effort || 'default'}）`, 'info', 4000);
          return { handled: true };
        }
        setComposeSel({ ...S.compose.sel, effort: v });
        showToast(`Effort を ${v} に変更しました`, 'ok', 2000);
        return { handled: true };
      }
      case 'plan': {
        clearInput();
        const cur = t ? t.interaction_mode === 'plan' : S.compose.plan;
        const v = arg.toLowerCase();
        const next = v === 'on' || v === 'true' || v === '1' ? true : v === 'off' || v === 'false' || v === '0' ? false : !cur;
        if (t) await patchPerm(t.id, { interaction_mode: next ? 'plan' : 'default' });
        else { S.compose.plan = next; renderComposer(); showToast(`Plan モードを${next ? '有効' : '無効'}にしました`, 'ok', 2000); }
        return { handled: true };
      }
      case 'mode': {
        clearInput();
        if (!arg) { openPopover(q('#btn-perm'), composerPerm(), { cls: 'perm-pop', align: 'start' }); return { handled: true }; }
        const map = {
          approval: 'approval-required', 'approval-required': 'approval-required', default: 'approval-required',
          auto: 'auto-accept-edits', edit: 'auto-accept-edits', edits: 'auto-accept-edits', 'auto-accept-edits': 'auto-accept-edits',
          full: 'full-access', 'full-access': 'full-access',
        };
        const next = map[arg.toLowerCase()];
        if (!next) { showToast('権限モード: approval-required / auto-accept-edits / full-access', 'warn', 4000); return { handled: true }; }
        if (t) await patchPerm(t.id, { runtime_mode: next });
        else { S.compose.mode = next; renderComposer(); showToast(`実行権限を「${MODE_LABEL[next]}」に変更しました`, 'ok', 2000); }
        return { handled: true };
      }
      case 'settings':
        clearInput();
        settingsDialog();
        return { handled: true };
      case 'diff': {
        clearInput();
        const v = arg.toLowerCase();
        if (v === 'latest' || v === 'all') {
          S.diffScope = v;
          storage.set('t3.diffScope', v);
          setRail('diff');
          loadDiff();
        } else {
          toggleDiff();
        }
        return { handled: true };
      }
      case 'context':
        clearInput();
        toggleContext();
        return { handled: true };
      case 'stop':
        clearInput();
        if (busyFn(t.status)) await interrupt();
        else showToast('実行中のターンはありません', 'info', 2000);
        return { handled: true };
      case 'fork':
        clearInput();
        if (arg) {
          try {
            const r = await api(`/api/threads/${t.id}/fork`, { method: 'POST', json: { title: arg, target_model: S.compose.sel || t.model_selection } });
            const nt = r.thread || r;
            showToast('分岐しました', 'ok');
            await loadThreads();
            await openThread(nt.id);
          } catch (e) { showToast(`分岐に失敗: ${e.message}`, 'err'); }
        } else {
          forkDialog();
        }
        return { handled: true };
      case 'delegate':
        clearInput();
        delegateDialog(arg);
        return { handled: true };
      case 'title':
        if (!arg) {
          const el = ta();
          if (el) { el.value = '/title '; autosize(); syncSendEnabled(); el.focus(); }
          showToast('新しいタイトルを入力してください', 'info');
          return { handled: true };
        }
        clearInput();
        await patchThread(t.id, { title: arg });
        showToast('タイトルを変更しました', 'ok', 2000);
        return { handled: true };
      case 'pin':
        clearInput();
        await patchThread(t.id, { pinned: !t.pinned });
        showToast(t.pinned ? 'ピン留めを解除しました' : 'ピン留めしました', 'ok', 1800);
        return { handled: true };
      case 'archive':
        clearInput();
        await patchThread(t.id, { archived: !t.archived });
        showToast(t.archived ? 'アーカイブを解除しました' : 'アーカイブしました', 'ok', 1800);
        return { handled: true };
      case 'export':
        clearInput();
        if (arg.toLowerCase() === 'copy') await copyThreadMarkdown(t);
        else await downloadThreadMarkdown(t);
        return { handled: true };
      case 'search':
        clearInput();
        searchDialog(arg);
        return { handled: true };
      case 'usage':
        clearInput();
        usageDialog();
        return { handled: true };
      case 'monitor':
        clearInput();
        monitorDialog();
        return { handled: true };
      case 'routine':
        clearInput();
        routineDialog();
        return { handled: true };
      case 'limits':
        clearInput();
        usageDialog({ metric: 'limits' });
        return { handled: true };
      case 'theme': {
        clearInput();
        if (!arg) { themeMenu(q('#btn-theme')); return { handled: true }; }
        const ql = arg.toLowerCase();
        const found = THEMES.find(([id, label]) => id.toLowerCase() === ql || label.toLowerCase().includes(ql));
        if (!found) { showToast(`テーマ: ${THEMES.map(([id]) => id).join(' / ')}`, 'warn', 4000); return { handled: true }; }
        setTheme(found[0]);
        showToast(`テーマを「${found[1]}」に変更しました`, 'ok', 2000);
        return { handled: true };
      }
      default:
        return { handled: false };
    }
  }

  async function createThread(o) {
    const body = {
      project_id: S.projectId, title: o.title || '新規スレッド', model_selection: o.model_selection,
      runtime_mode: o.runtime_mode || 'approval-required', interaction_mode: o.interaction_mode || 'default',
      isolation: o.isolation || 'shared', base_ref: o.base_ref || null,
    };
    const r = await api('/api/threads', { method: 'POST', json: body });
    const t = r.thread || r;
    S.threads.unshift(t);
    renderSidebarSoon();
    return t;
  }

  async function send() {
    if (sending) return;
    const input = ta();
    if (!input) return;
    let text = input.value.trim();
    if (!text && !S.atts.length) return;
    hideCommandPalette();

    const shell = parseShellInput(text);
    if (shell) {
      await runShellCommand(shell.command);
      return;
    }

    const slash = parseSlashInput(text);
    if (slash) {
      const res = await executeSlashCommand(slash);
      if (res.handled) return;
      if (res.overrideText) text = res.overrideText;
    }

    if (S.atts.some((a) => a.uploading)) { showToast('添付のアップロード完了を待っています…'); return; }
    let t = curThread();
    if (S.threadId && !t) return;
    if (!t && !projectById(S.projectId)) { showToast('先にプロジェクトを追加してください', 'err'); projectDialog(); return; }
    const sel = { ...S.compose.sel };
    if (!sel.model) { showToast('モデルを選択してください', 'err'); openModelPopover(q('#btn-model')); return; }
    const atts = S.atts.slice();
    sending = true; syncSendEnabled();
    try {
      if (!t) {
        try {
          t = await createThread({
            title: oneLine(text.replace(/^[\s#>*`-]+/, ''), 40) || '新規スレッド', model_selection: sel, runtime_mode: S.compose.mode,
            interaction_mode: S.compose.plan ? 'plan' : 'default', isolation: S.compose.isolation, base_ref: S.compose.baseRef.trim(),
          });
        } catch (e) { showToast(`スレッド作成に失敗: ${e.message}`, 'err'); return; }
        input.value = ''; S.atts = []; S.drafts.delete('new');
        await openThread(t.id);
        S.compose.sel = sel;
      } else { input.value = ''; S.atts = []; }
      autosize(); renderAtts();
      const busy = busyFn(curThread()?.id === t.id ? curThread().status : t.status);
      const body = { prompt: text };
      if (busy) body.behavior = S.behavior;
      if (atts.length) body.attachment_ids = atts.map((a) => a.id);
      if (!sameSel(sel, t.model_selection)) body.model_selection = sel.provider === t.model_selection?.provider && t.model_selection.agent ? { ...sel, agent: t.model_selection.agent } : sel;
      const key = String(Date.now());
      const opt = { key, threadId: t.id, text: text || `📎 ${atts.length}件の添付` };
      S.optimistic.push(opt);
      if (S.threadId === t.id) { q('#timeline .blank')?.remove(); q('#live')?.before(optimisticEl(opt)); scrollBottom(true); }
      try {
        await api(`/api/threads/${t.id}/messages`, { method: 'POST', json: body });
        atts.forEach((a) => { if (a.local && win.URL?.revokeObjectURL) win.URL.revokeObjectURL(a.local); });
        loadDetailSoon();
        if (SWARM_COMMAND.test(text)) loadSwarm(t.id);
      } catch (e) {
        S.optimistic = S.optimistic.filter((o) => o.key !== key);
        q(`[data-opt="${key}"]`)?.remove();
        if (S.threadId === t.id) { input.value = text; S.atts = atts; autosize(); renderAtts(); } else S.drafts.set(t.id, { text, atts });
        showToast(`送信に失敗: ${e.message}`, 'err');
      }
    } finally { sending = false; renderComposer(); }
  }

  function focusSlashPalette() {
    const inp = ta();
    if (!inp) return;
    inp.focus();
    if (!inp.value) {
      inp.value = '/';
      cmdDismissed = false;
      autosize(); syncSendEnabled();
      inp.setSelectionRange(1, 1);
    }
  }

  function wireComposer() {
    qa('#behavior button').forEach((b) => { b.onclick = () => { S.behavior = b.dataset.b; storage.set('t3.behavior', S.behavior); renderComposer(); }; });
    const input = ta();
    if (input) {
      input.addEventListener('input', () => { cmdDismissed = false; autosize(); syncSendEnabled(); });
      input.addEventListener('keydown', (e) => {
        if (e.isComposing || e.keyCode === 229) return;
        if (cmdMenu && cmdMenu.items.length) {
          if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
            e.preventDefault();
            const next = cmdMenu.index < 0
              ? (e.key === 'ArrowDown' ? 0 : cmdMenu.items.length - 1)
              : cmdMenu.index + (e.key === 'ArrowDown' ? 1 : -1);
            moveCommandSelection(next);
            return;
          }
          if (e.key === 'Tab') {
            e.preventDefault();
            const idx = cmdMenu.index < 0 ? 0 : cmdMenu.index;
            applyCommandChoice(cmdMenu.items[idx], { execute: false });
            return;
          }
          if (e.key === 'Escape') {
            e.preventDefault();
            cmdDismissed = true;
            hideCommandPalette();
            return;
          }
          if (e.key === 'Enter' && !e.shiftKey && !e.altKey && cmdMenu.index >= 0) {
            if (coarseFn() && !(e.metaKey || e.ctrlKey)) return;
            e.preventDefault();
            const choice = cmdMenu.items[cmdMenu.index];
            applyCommandChoice(choice, { execute: choice.execute });
            return;
          }
        }
        if (e.key !== 'Enter') return;
        if (e.shiftKey || e.altKey) return;
        if (coarseFn() && !(e.metaKey || e.ctrlKey)) return;
        e.preventDefault(); send();
      });
      input.addEventListener('paste', (e) => {
        const files = [...(e.clipboardData?.files || [])];
        if (files.length) { e.preventDefault(); addFiles(files); }
      });
    }
    doc.addEventListener('pointerdown', (e) => {
      if (cmdMenu && !q('#composer')?.contains(e.target)) hideCommandPalette();
    }, true);
    const comp = q('#composer');
    if (comp) {
      comp.addEventListener('submit', (e) => { e.preventDefault(); send(); });
      comp.addEventListener('mousedown', (e) => { if (e.target.id === 'composer' || e.target.classList.contains('cbar')) { e.preventDefault(); input?.focus(); } });
    }
    const attachBtn = q('#btn-attach');
    if (attachBtn) attachBtn.onclick = () => q('#file-input')?.click();
    const fileInput = q('#file-input');
    if (fileInput) fileInput.onchange = (e) => { addFiles([...e.target.files]); e.target.value = ''; };

    const main = q('#main'); const hint = q('#drop-hint');
    if (main && hint) {
      const hasFiles = (e) => !!e.dataTransfer?.types?.includes('Files');
      let hideHint = null;
      win.addEventListener('dragover', (e) => {
        if (!hasFiles(e)) return;
        e.preventDefault();
        const inside = main.contains(e.target) && !q('dialog[open]');
        e.dataTransfer.dropEffect = inside ? 'copy' : 'none';
        hint.hidden = !inside;
        clearTimeout(hideHint); hideHint = setTimeout(() => { hint.hidden = true; }, 160);
      });
      win.addEventListener('drop', (e) => {
        if (!hasFiles(e)) return;
        e.preventDefault(); hint.hidden = true;
        if (main.contains(e.target) && e.dataTransfer.files.length) addFiles([...e.dataTransfer.files]);
      });
    }
  }

  return {
    ta,
    autosize,
    stashDraft,
    restoreDraft,
    removeAtt,
    renderAtts,
    addFiles,
    renderComposer,
    syncSendEnabled,
    renderQueueStrip,
    syncComposerHints,
    insertSwarmCommand,
    hideCommandPalette,
    dismissCommandPalette,
    updateCommandPalette,
    moveCommandSelection,
    applyCommandChoice,
    runShellCommand,
    shellStartCard,
    shellAppendChunk,
    shellFinish,
    executeSlashCommand,
    createThread,
    send,
    focusSlashPalette,
    wireComposer,
  };
}
