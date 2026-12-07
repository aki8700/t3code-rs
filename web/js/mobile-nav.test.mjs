import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  activeMobileNavTab,
  isVirtualKeyboardOpen,
  createMobileNav,
} from './mobile-nav.js';

const webDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

test('activeMobileNavTab derives active tab from drawer, rail, and board state without duplicate state', () => {
  assert.equal(activeMobileNavTab({ boardView: false, drawerOpen: false, shownRail: null }), 'chat');
  assert.equal(activeMobileNavTab({ boardView: true, drawerOpen: false, shownRail: null }), 'board');
  assert.equal(activeMobileNavTab({ boardView: false, drawerOpen: true, shownRail: null }), 'list');
  assert.equal(activeMobileNavTab({ boardView: false, drawerOpen: false, shownRail: 'swarm' }), 'swarm');
  assert.equal(activeMobileNavTab({ boardView: false, drawerOpen: false, shownRail: 'context' }), 'swarm');
  // Open drawer takes precedence over underlying view
  assert.equal(activeMobileNavTab({ boardView: true, drawerOpen: true, shownRail: 'swarm' }), 'list');
});

test('isVirtualKeyboardOpen detects focused editable elements and visualViewport shrink', () => {
  assert.equal(isVirtualKeyboardOpen({ focusedEditable: false, viewportHeight: 844, innerHeight: 844 }), false);
  assert.equal(isVirtualKeyboardOpen({ focusedEditable: true, viewportHeight: 844, innerHeight: 844 }), true);
  assert.equal(isVirtualKeyboardOpen({ focusedEditable: false, viewportHeight: 520, innerHeight: 844 }), true);
});

test('createMobileNav connects chat, list, swarm/rail, and board actions and updates ARIA states', () => {
  const makeBtn = (tab) => {
    const classes = new Set(['mnav-btn']);
    const attrs = {};
    const listeners = new Map();
    return {
      dataset: { mnav: tab },
      attrs,
      classList: {
        contains: (c) => classes.has(c),
        toggle(c, force) {
          if (force) classes.add(c);
          else classes.delete(c);
        },
      },
      setAttribute(k, v) { attrs[k] = String(v); },
      removeAttribute(k) { delete attrs[k]; },
      addEventListener(type, fn) { listeners.set(type, fn); },
      click(e = { preventDefault() {} }) { listeners.get('click')?.(e); },
    };
  };

  const buttons = ['chat', 'list', 'swarm', 'board'].map(makeBtn);
  const [chatBtn, listBtn, swarmBtn, boardBtn] = buttons;
  const appNode = { dataset: {} };
  const navNode = { id: 'mobile-nav' };

  const state = { boardView: false, threadId: 't-1' };
  let drawerOpen = false;
  let rail = null;
  let hasSwarm = true;
  let goHomeCalls = 0;
  let openBoardCalls = 0;

  const nav = createMobileNav({
    state,
    ui: {
      $: (sel) => (sel === '#mobile-nav' ? navNode : sel === '#app' ? appNode : null),
      $$: () => buttons,
    },
    doc: { activeElement: null, addEventListener() {} },
    win: { innerHeight: 844 },
    isDrawerOpen: () => drawerOpen,
    closeDrawer: () => { drawerOpen = false; },
    toggleSidebar: () => { drawerOpen = !drawerOpen; },
    shownRail: () => rail,
    curBoard: () => (hasSwarm ? { board_id: 'b-1' } : null),
    toggleSwarm: () => { rail = rail === 'swarm' ? null : 'swarm'; },
    toggleContext: () => { rail = rail === 'context' ? null : 'context'; },
    closeRail: () => { rail = null; },
    openBoard: () => { openBoardCalls += 1; state.boardView = true; },
    goHome: () => { goHomeCalls += 1; state.boardView = false; },
  });

  nav.wire();
  assert.equal(chatBtn.attrs['aria-current'], 'page');
  assert.equal(listBtn.attrs['aria-expanded'], 'false');
  assert.equal(swarmBtn.attrs['aria-pressed'], 'false');
  assert.equal(swarmBtn.attrs['aria-controls'], 'swarm-panel');

  // Tap list -> opens sidebar drawer
  listBtn.click();
  assert.equal(drawerOpen, true);
  assert.equal(listBtn.attrs['aria-expanded'], 'true');
  assert.equal(listBtn.classList.contains('on'), true);
  assert.equal(chatBtn.attrs['aria-current'], undefined);

  // Tap swarm -> closes drawer and opens Swarm rail
  swarmBtn.click();
  assert.equal(drawerOpen, false);
  assert.equal(rail, 'swarm');
  assert.equal(swarmBtn.attrs['aria-pressed'], 'true');

  // Tap board -> closes rail and opens SPA board
  let prevented = false;
  boardBtn.click({ preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(rail, null);
  assert.equal(openBoardCalls, 1);
  assert.equal(boardBtn.attrs['aria-current'], 'page');

  // Tap chat -> exits board back to conversation
  chatBtn.click();
  assert.equal(goHomeCalls, 1);
  assert.equal(state.boardView, false);
  assert.equal(chatBtn.attrs['aria-current'], 'page');

  // When no Swarm board exists, Swarm button falls back to existing context right-rail toggle
  hasSwarm = false;
  swarmBtn.click();
  assert.equal(rail, 'context');
  assert.equal(swarmBtn.attrs['aria-controls'], 'context-panel');
  assert.equal(swarmBtn.attrs['aria-pressed'], 'true');
});

test('index.html exposes accessible #mobile-nav and responsive.css hides it on desktop', () => {
  const html = fs.readFileSync(path.join(webDir, 'index.html'), 'utf8');
  assert.ok(html.includes('id="mobile-nav"'), '#mobile-nav present in index.html');
  assert.ok(html.includes('aria-label="モバイル画面切替"'), 'mobile nav has accessible name');
  for (const tab of ['chat', 'list', 'swarm', 'board']) {
    assert.ok(html.includes(`data-mnav="${tab}"`), `mobile nav includes ${tab} control`);
  }

  const css = fs.readFileSync(path.join(webDir, 'css/responsive.css'), 'utf8');
  assert.ok(css.includes('.mobile-nav { display: none; }'), 'desktop hides .mobile-nav');
  assert.ok(css.includes('env(safe-area-inset-bottom)'), 'safe-area inset applied');
  assert.ok(css.includes('data-kbd-open="true"'), 'virtual keyboard rule present');

  const appLines = fs.readFileSync(path.join(webDir, 'app.js'), 'utf8').trimEnd().split('\n');
  assert.ok(appLines.length <= 250, `expected web/app.js <= 250 lines, got ${appLines.length}`);
});
