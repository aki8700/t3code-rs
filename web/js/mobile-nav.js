// Mobile PWA bottom navigation controller (T3-69).
// Derives active tab purely from existing store / drawer / rail state (zero duplicate state).

import { $, $$ } from './util.js';

const EDITABLE_SELECTOR = 'input, textarea, select, [contenteditable="true"]';

/**
 * Pure derivation of the active mobile navigation tab from existing app state.
 */
export function activeMobileNavTab({ boardView = false, drawerOpen = false, shownRail = null } = {}) {
  if (drawerOpen) return 'list';
  if (shownRail === 'swarm' || shownRail === 'context' || shownRail === 'diff') return 'swarm';
  if (boardView) return 'board';
  return 'chat';
}

/**
 * Determines whether the mobile virtual keyboard should be treated as open.
 */
export function isVirtualKeyboardOpen({ focusedEditable = false, viewportHeight = null, innerHeight = null } = {}) {
  if (typeof viewportHeight === 'number' && typeof innerHeight === 'number' && innerHeight > 0) {
    if (innerHeight - viewportHeight > 140) return true;
  }
  return Boolean(focusedEditable);
}

/**
 * Wires #mobile-nav buttons to existing sidebar drawer, right rail / Swarm, and SPA board views.
 */
export function createMobileNav({
  state,
  ui = {},
  doc = document,
  win = window,
  isDrawerOpen,
  closeDrawer,
  toggleSidebar,
  shownRail,
  curBoard,
  toggleSwarm,
  toggleContext,
  closeRail,
  openBoard,
  goHome,
}) {
  const q = ui.$ || $;
  const qa = ui.$$ || $$;

  function sync() {
    const nav = q('#mobile-nav');
    if (!nav) return;
    const drawerOpen = Boolean(isDrawerOpen());
    const rail = shownRail();
    const active = activeMobileNavTab({
      boardView: Boolean(state.boardView),
      drawerOpen,
      shownRail: rail,
    });
    for (const btn of qa('[data-mnav]', nav)) {
      const tab = btn.dataset?.mnav;
      const on = tab === active;
      btn.classList?.toggle('on', on);
      if (tab === 'chat' || tab === 'board') {
        if (on) btn.setAttribute?.('aria-current', 'page');
        else btn.removeAttribute?.('aria-current');
      } else if (tab === 'list') {
        btn.setAttribute?.('aria-expanded', String(drawerOpen));
      } else if (tab === 'swarm') {
        btn.setAttribute?.('aria-pressed', String(active === 'swarm'));
        btn.setAttribute?.('aria-controls', curBoard() ? 'swarm-panel' : 'context-panel');
      }
    }
  }

  function activate(tab, event = null) {
    switch (tab) {
      case 'chat':
        closeDrawer();
        if (shownRail()) closeRail();
        if (state.boardView) goHome();
        sync();
        break;
      case 'list':
        if (isDrawerOpen()) {
          closeDrawer();
        } else {
          if (shownRail()) closeRail();
          toggleSidebar();
        }
        sync();
        break;
      case 'swarm':
        closeDrawer();
        if (curBoard()) toggleSwarm();
        else toggleContext();
        sync();
        break;
      case 'board':
        event?.preventDefault?.();
        closeDrawer();
        if (shownRail()) closeRail();
        openBoard();
        sync();
        break;
      default:
        break;
    }
  }

  function syncKeyboardState() {
    const app = q('#app');
    if (!app) return;
    const activeEl = doc.activeElement;
    const focusedEditable = Boolean(activeEl?.closest?.(EDITABLE_SELECTOR));
    const open = isVirtualKeyboardOpen({
      focusedEditable,
      viewportHeight: win.visualViewport?.height ?? null,
      innerHeight: win.innerHeight ?? null,
    });
    app.dataset.kbdOpen = open ? 'true' : 'false';
  }

  function wire() {
    const nav = q('#mobile-nav');
    if (!nav) return;
    for (const btn of qa('[data-mnav]', nav)) {
      btn.addEventListener('click', (e) => activate(btn.dataset?.mnav, e));
    }
    const app = q('#app');
    if (app && typeof win.MutationObserver === 'function') {
      const mo = new win.MutationObserver(() => sync());
      mo.observe(app, { attributes: true, attributeFilter: ['data-drawer', 'data-rail'] });
    }
    doc.addEventListener?.('focusin', syncKeyboardState);
    doc.addEventListener?.('focusout', () => setTimeout(syncKeyboardState, 0));
    win.visualViewport?.addEventListener?.('resize', syncKeyboardState);
    syncKeyboardState();
    sync();
  }

  return { sync, activate, wire, syncKeyboardState };
}
