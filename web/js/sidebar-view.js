import {
  $, $$, h, ls, iconEl, ibtn,
  fmtAgo, debounce, rafThrottle, isNarrow, hashNum, cleanTitle,
  provLabel, provDot, REL_LABEL, isBusy, toast,
} from './util.js';
import {
  buildTree, treeHas, orderProjects, threadsForProject, visibleProjectTree,
} from './thread-helpers.js';

const MONO_HUES = [217, 265, 330, 12, 35, 150, 175, 195, 290, 95];
const THREADS_PER_PROJECT = 10;

export function monogram(project, cls = '', { hFn = h } = {}) {
  const title = project?.title || '?';
  const letters = [...title.replace(/^[\d\-_. ]+/, '') || title];
  const el = hFn('span', { class: `mono-badge ${cls}`, 'aria-hidden': 'true', text: (letters[0] || '?').toUpperCase() });
  el.style.setProperty('--hue', MONO_HUES[hashNum(title) % MONO_HUES.length]);
  return el;
}

export function createSidebarView({
  state,
  api,
  ui = {},
  curThread,
  projectById,
  threadById,
  statusLabel,
  openThread,
  goHome,
  syncSubscriptions,
  closePopover,
  onRenderHeader,
  onRenderHero,
  onRenderHeroRecent,
  doc = typeof document !== 'undefined' ? document : null,
  cssEscape = (v) => (typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : String(v).replace(/["\\]/g, '\\$&')),
  now = () => Date.now(),
} = {}) {
  const S = state;
  const $q = ui.$ || $;
  const $$q = ui.$$ || $$;
  const hFn = ui.h || h;
  const lsObj = ui.ls || ls;
  const iconFn = ui.iconEl || iconEl;
  const ibtnFn = ui.ibtn || ibtn;
  const fmtAgoFn = ui.fmtAgo || fmtAgo;
  const cleanTitleFn = ui.cleanTitle || cleanTitle;
  const provLabelFn = ui.provLabel || provLabel;
  const provDotFn = ui.provDot || provDot;
  const isNarrowFn = ui.isNarrow || isNarrow;
  const isBusyFn = ui.isBusy || isBusy;
  const toastFn = ui.toast || toast;
  const rafFn = ui.rafThrottle || rafThrottle;
  const debounceFn = ui.debounce || debounce;

  const mono = (project, cls = '') => monogram(project, cls, { hFn });

  function threadRow(t, { shelf = false, kids = [] } = {}) {
    const pend = (S.pending.get(t.id) || []).length;
    const hasKids = !shelf && kids.length > 0;
    const collapsed = !(S.kidsOpen.get(t.id) ?? (S.showKids || kids.some((k) => treeHas(k, S.threadId))));
    const rel = t.parent_thread_id ? (REL_LABEL[t.relationship] || t.relationship || '子') : null;
    const status = statusLabel(t.status);

    const title = cleanTitleFn(t.title);
    const act = (name, ic, label, fn, on) => {
      const b = ibtnFn(ic, label, (e) => { e.stopPropagation(); fn(); }, `xs${on ? ' on' : ''}`);
      b.dataset.act = name;
      return b;
    };
    const main = hFn('div', {
      class: 'trow-main', role: 'button', tabindex: 0,
      title: `${title}\n${provLabelFn(t.model_selection?.provider)} / ${t.model_selection?.model} · ${status}${rel ? ` · ${rel}` : ''}`,
      onclick: () => openThread(t.id),
      onkeydown: (e) => { if ((e.key === 'Enter' || e.key === ' ') && e.target === e.currentTarget) { e.preventDefault(); openThread(t.id); } },
    },
    hasKids ? hFn('button', {
      class: `caret${collapsed ? '' : ' open'}`, type: 'button', 'aria-label': collapsed ? '子スレッドを展開' : '子スレッドを折りたたむ', 'aria-expanded': String(!collapsed),
      onclick: (e) => { e.stopPropagation(); S.kidsOpen.set(t.id, collapsed); renderSidebar(); },
    }, iconFn('chevron')) : null,
    shelf ? mono(projectById(t.project_id), 'sm') : null,
    provDotFn(t.model_selection?.provider, `${t.status === 'running' ? 'live' : ''} s-${t.status}`),
    hFn('span', { class: 'trow-title', text: title }),
    t.pinned ? iconFn('pin', 'pinmark') : null,
    hasKids && collapsed ? hFn('span', { class: 'kidcount', title: `子スレッド ${kids.length} 件`, text: String(kids.length) }) : null,
    pend ? hFn('span', { class: 'flag warn', text: '承認待ち' })
      : t.status === 'failed' ? hFn('span', { class: 'flag bad', text: '失敗' })
      : t.status === 'rate-limited' ? hFn('span', { class: 'flag warn', text: '制限中' })
      : t.status === 'waiting-for-children' ? hFn('span', { class: 'flag', text: '子待ち' }) : null,
    hFn('span', { class: 'trow-time', text: fmtAgoFn(t.updated_at) }),
    hFn('span', { class: 'trow-actions' },
      act('pin', 'pin', t.pinned ? 'ピン留め解除' : 'ピン留め', () => patchThread(t.id, { pinned: !t.pinned }), t.pinned),
      act('archive', 'archive', t.archived ? 'アーカイブ解除' : 'アーカイブ', () => patchThread(t.id, { archived: !t.archived }), t.archived)));

    return hFn('li', { class: `trow${t.id === S.threadId ? ' active' : ''}${t.archived ? ' archived' : ''}`, dataset: { id: t.id } },
      main, hasKids && !collapsed ? hFn('ul', { class: 'tkids' }, kids.map((k) => threadRow(k.t, { kids: k.kids }))) : null);
  }

  function projectGroup(p) {
    const list = threadsForProject(S.threads, p.id, S.showArchived);
    const tree = buildTree(list);
    const collapsed = S.collapsedProjects.has(p.id);
    const all = S.expandedProjects.has(p.id);
    const shown = visibleProjectTree(tree, S.threadId, all, THREADS_PER_PROJECT);
    const current = p.id === S.projectId;
    return hFn('div', { class: `pgroup${current ? ' current' : ''}`, dataset: { project: p.id } },
      hFn('div', { class: 'pg-head' },
        hFn('button', {
          type: 'button', class: 'pg-toggle', 'aria-expanded': String(!collapsed), title: p.workspace_root,
          onclick: () => {
            collapsed ? S.collapsedProjects.delete(p.id) : S.collapsedProjects.add(p.id);
            lsObj.set('t3.pcollapsed', JSON.stringify([...S.collapsedProjects]));
            renderSidebar();
          },
        }, mono(p), hFn('span', { class: 'pg-title', text: p.title }), iconFn('chevron', `pg-chev${collapsed ? '' : ' open'}`),
        hFn('span', { class: 'pg-count', text: list.length ? String(list.length) : '' })),
        ibtnFn('plus', `${p.title} で新規スレッド`, () => goHome(p.id), 'xs pg-add')),
      collapsed ? null : hFn('ul', { class: 'tlist' },
        shown.map((n) => threadRow(n.t, { kids: n.kids })),
        tree.length > shown.length || (all && tree.length > THREADS_PER_PROJECT) ? hFn('li', {}, hFn('button', {
          type: 'button', class: 'more', dataset: { more: p.id }, text: all ? '折りたたむ' : `さらに ${tree.length - shown.length} 件を表示`,
          onclick: () => { all ? S.expandedProjects.delete(p.id) : S.expandedProjects.add(p.id); renderSidebar(); },
        })) : null));
  }

  /** Projects with threads, most recently active first; projects without threads separately. */
  function orderedProjects() {
    return orderProjects(S.projects, S.threads, S.showArchived);
  }
  const hasThreads = (projectId) => S.threads.some((t) => t.project_id === projectId && !t.archived);
  /** New threads default to the current project, unless it is empty: then to the most recently active one. */
  function preferActiveProject() {
    const top = orderedProjects().active[0];
    if (top && !hasThreads(S.projectId)) { S.projectId = top.id; lsObj.set('t3.project', top.id); }
  }

  function projectList() {
    if (!S.projects.length) return [hFn('div', { class: 'empty-note', text: 'プロジェクトを追加すると、ここにスレッドが並びます' })];
    const { active, empty } = orderedProjects();
    if (!active.length) return empty.map(projectGroup);
    const open = S.showEmpty;
    return [
      ...active.map(projectGroup),
      empty.length ? hFn('button', {
        type: 'button', class: 'empty-toggle', 'aria-expanded': String(open),
        onclick: () => { S.showEmpty = !open; lsObj.set('t3.pempty', S.showEmpty ? '1' : '0'); renderSidebar(); },
      }, iconFn('chevron', `pg-chev${open ? ' open' : ''}`), hFn('span', { text: `スレッドなし (${empty.length})` })) : null,
      ...(open ? empty.map(projectGroup) : []),
    ].filter(Boolean);
  }

  /** Remembers which sidebar control had focus so that a re-render does not drop keyboard users to <body>. */
  function sidebarFocus() {
    const a = doc?.activeElement;
    const scrollBox = $q('#sidebar .sb-scroll');
    if (!a || !scrollBox || !scrollBox.contains(a)) return null;
    const row = a.closest('.trow');
    if (row) {
      const box = a.closest('#shelf') ? '#shelf-list' : '#project-groups';
      const main = `${box} .trow[data-id="${cssEscape(row.dataset.id)}"] > .trow-main`;
      return a.classList.contains('trow-main') ? main : a.classList.contains('caret') ? `${main} > .caret` : `${main} [data-act="${a.dataset.act}"]`;
    }
    if (a.classList.contains('more')) return `.more[data-more="${cssEscape(a.dataset.more)}"]`;
    if (a.classList.contains('empty-toggle')) return '.empty-toggle';
    const g = a.closest('.pgroup');
    return g ? `.pgroup[data-project="${cssEscape(g.dataset.project)}"] ${a.classList.contains('pg-add') ? '.pg-add' : '.pg-toggle'}` : null;
  }

  /** Unfolds whatever hides the open thread and scrolls its row into view. */
  function revealActiveRow() {
    const t = curThread();
    if (!t || (isNarrowFn() && $q('#app')?.dataset?.drawer !== 'open')) return;
    S.collapsedProjects.delete(t.project_id);
    for (let p = threadById(t.parent_thread_id), n = 0; p && n < 20; p = threadById(p.parent_thread_id), n++) S.kidsOpen.delete(p.id);
    renderSidebar();
    const activeRow = $q('#project-groups .trow.active > .trow-main') || $q('#shelf-list .trow.active > .trow-main');
    activeRow?.scrollIntoView?.({ block: 'nearest' });
  }

  let sidebarSig = '';
  function renderSidebar() {
    // skip DOM churn (and hover flicker) when nothing visible changed
    const sig = JSON.stringify([Math.floor(now() / 60000), S.threadId, S.projectId, S.showArchived, S.showKids, S.showEmpty, [...S.kidsOpen], [...S.collapsedProjects], [...S.expandedProjects],
      [...S.pending].map(([k, v]) => [k, v.length]), S.projects.map((p) => [p.id, p.title]),
      S.threads.map((t) => [t.id, t.title, t.status, t.pinned, t.archived, t.updated_at, t.project_id, t.parent_thread_id, t.model_selection?.provider])]);
    const shelf = S.threads.filter((t) => !t.archived && (isBusyFn(t.status) && t.status !== 'waiting-for-children' || (S.pending.get(t.id) || []).length));
    if (doc) doc.title = `${[...S.pending.values()].some((a) => a.length) ? '⚠ ' : shelf.length ? `● ${shelf.length} ` : ''}${curThread() ? `${cleanTitleFn(curThread().title)} — ` : ''}t3code-rs`;
    if (sig === sidebarSig) return;
    sidebarSig = sig;
    const focus = sidebarFocus();
    shelf.sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at));
    $q('#shelf').hidden = !shelf.length;
    $q('#shelf-count').textContent = String(shelf.length);
    $q('#shelf-list').replaceChildren(...shelf.map((t) => threadRow(t, { shelf: true })));
    $q('#project-groups').replaceChildren(...projectList());
    if (focus) $q(`#sidebar ${focus}`)?.focus({ preventScroll: true });
  }
  const renderSidebarSoon = rafFn(renderSidebar);

  async function loadThreads() {
    let list;
    const q = 'include_archived=true&limit=500';
    try {
      list = await api(`/api/threads?${q}`);
    } catch (e) {
      if (e.status !== 400 && e.status !== 422) throw e;
      list = (await Promise.all(S.projects.map((p) => api(`/api/threads?project_id=${p.id}&${q}`)))).flat();
    }
    S.threads = Array.isArray(list) ? list : [];
    syncSubscriptions?.();
    renderSidebar();
    if (!S.threadId) onRenderHeroRecent?.();
  }
  const loadThreadsSoon = debounceFn(() => loadThreads().catch(() => {}), 300);

  async function loadProjects() {
    S.projects = await api('/api/projects');
    if (!projectById(S.projectId)) S.projectId = S.projects[0]?.id || '';
    lsObj.set('t3.project', S.projectId);
    renderSidebar();
    if (!S.threadId) { onRenderHeader?.(); onRenderHero?.(); }
    loadWorkspaceMeta(S.projectId);
  }

  /** Cached workspace metadata (local skills + file list) for `/` and `@file` completion. Failures stay silent and yield an empty set. */
  async function loadWorkspaceMeta(projectId) {
    if (!projectId) return { commands: [], files: [] };
    const hit = S.workspaceMeta.get(projectId);
    if (hit) return hit;
    try {
      const meta = await api(`/api/projects/${projectId}/workspace-meta`);
      const out = { commands: Array.isArray(meta?.commands) ? meta.commands : [], files: Array.isArray(meta?.files) ? meta.files : [] };
      S.workspaceMeta.set(projectId, out);
      return out;
    } catch { /* silent: completion simply offers nothing extra */
      const empty = { commands: [], files: [] };
      S.workspaceMeta.set(projectId, empty);
      return empty;
    }
  }
  const workspaceMetaFor = (projectId) => S.workspaceMeta.get(projectId) || { commands: [], files: [] };

  async function patchThread(id, body) {
    try {
      const t = await api(`/api/threads/${id}`, { method: 'PATCH', json: body });
      const i = S.threads.findIndex((x) => x.id === id);
      if (i >= 0 && t?.id) S.threads[i] = t;
      if (S.detail?.thread?.id === id && t?.id) S.detail.thread = t;
      renderSidebar(); onRenderHeader?.();
      await loadThreads();
    } catch (e) { toastFn(`更新に失敗: ${e.message}`, 'err'); }
  }

  function openDrawer() { $q('#app').dataset.drawer = 'open'; $q('#scrim').hidden = false; revealActiveRow(); }
  function closeDrawer() { $q('#app').dataset.drawer = 'closed'; $q('#scrim').hidden = true; }
  function toggleSidebar() {
    closePopover?.();
    const app = $q('#app');
    if (isNarrowFn()) { app.dataset.drawer === 'open' ? closeDrawer() : openDrawer(); return; }
    app.dataset.sb = app.dataset.sb === 'collapsed' ? 'open' : 'collapsed';
    lsObj.set('t3.sb', app.dataset.sb);
  }

  function wireSidebar() {
    $q('#app').dataset.sb = lsObj.get('t3.sb', 'open') === 'collapsed' ? 'collapsed' : 'open';
    $q('#btn-archived').setAttribute('aria-pressed', String(S.showArchived));
    $q('#btn-sb-open').onclick = toggleSidebar;
    $q('#btn-sb-collapse').onclick = toggleSidebar;
    $q('#scrim').onclick = closeDrawer;
    $q('#btn-kids').setAttribute('aria-pressed', String(S.showKids));
    $q('#btn-kids').onclick = (e) => {
      S.showKids = !S.showKids; lsObj.set('t3.kids', S.showKids ? '1' : '0'); S.kidsOpen.clear();
      e.currentTarget.setAttribute('aria-pressed', String(S.showKids));
      renderSidebar();
    };
    $q('#btn-archived').onclick = (e) => {
      S.showArchived = !S.showArchived; lsObj.set('t3.archived', S.showArchived ? '1' : '0');
      e.currentTarget.setAttribute('aria-pressed', String(S.showArchived));
      renderSidebar(); loadThreads().catch(() => {});
    };
    // sidebar: arrow keys walk the visible rows
    $q('#sidebar').addEventListener('keydown', (e) => {
      if ((e.key !== 'ArrowDown' && e.key !== 'ArrowUp') || e.altKey || e.metaKey || e.ctrlKey) return;
      const rows = $$q('.sb-scroll .trow-main, .sb-scroll .pg-toggle, .sb-scroll .more, .sb-scroll .empty-toggle').filter((el) => el.offsetParent);
      if (!rows.length) return;
      const from = e.target.closest('.trow-main') || e.target.closest('.pg-head')?.querySelector('.pg-toggle') || e.target;
      const i = rows.indexOf(from);
      const next = rows[i < 0 ? (e.key === 'ArrowDown' ? 0 : rows.length - 1) : Math.max(0, Math.min(rows.length - 1, i + (e.key === 'ArrowDown' ? 1 : -1)))];
      e.preventDefault();
      next.focus();
      next.scrollIntoView({ block: 'nearest' });
    });
  }

  return {
    monogram: mono,
    orderedProjects,
    preferActiveProject,
    revealActiveRow,
    renderSidebar,
    renderSidebarSoon,
    loadThreads,
    loadThreadsSoon,
    loadProjects,
    loadWorkspaceMeta,
    workspaceMetaFor,
    patchThread,
    openDrawer,
    closeDrawer,
    toggleSidebar,
    wireSidebar,
  };
}
