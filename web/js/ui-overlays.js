import { focusReturnTarget } from './focus-return.js';

export function createOverlays({
  h,
  ibtn,
  doc = document,
  win = window,
  isSheet = () => win.matchMedia('(max-width: 640px)').matches,
} = {}) {
  let popover = null; // { el, anchor, place }

  function closePopover() {
    if (!popover) return;
    const { el, anchor } = popover;
    const hadFocus = el.contains(doc.activeElement);
    popover = null;
    el.remove();
    anchor.setAttribute('aria-expanded', 'false');
    if (hadFocus) focusReturnTarget(anchor);
  }

  function openModal(title, build, { cls = '', onclose, head } = {}) {
    closePopover();
    const dlg = h('dialog', { class: `modal ${cls}`, 'aria-label': title });
    const close = () => { try { dlg.close(); } catch { dlg.remove(); } };
    const body = h('div', { class: 'modal-body' });
    dlg.append(
      head ? head(close) : h('div', { class: 'modal-head' }, h('h2', { text: title }), ibtn('close', '閉じる', close)),
      body,
    );
    dlg.addEventListener('close', () => {
      if (popover && dlg.contains(popover.el)) closePopover();
      dlg.remove();
      onclose?.();
    });
    dlg.addEventListener('pointerdown', (e) => { if (e.target === dlg) close(); });
    doc.body.append(dlg);
    dlg.showModal();
    build(body, close, dlg);
    return { dlg, close, body };
  }

  /**
   * Opens a floating panel above the anchor (`below`: true = under it, 'auto' = whichever side has room; bottom sheet on phones).
   * Toggles when the same anchor is clicked again.
   */
  function openPopover(anchor, content, { cls = '', align = 'end', below = false } = {}) {
    const again = popover?.anchor === anchor;
    closePopover();
    if (again) return null;
    const el = h('div', { class: `popover ${cls}`, role: 'dialog' }, content);
    // a modal <dialog> sits in the top layer: anything mounted outside it is hidden behind it and inert
    (anchor.closest('dialog') || doc.body).append(el);
    const place = () => {
      if (isSheet()) { el.classList.add('sheet'); el.style.cssText = ''; return; }
      el.classList.remove('sheet');
      el.style.cssText = '';
      const r = anchor.getBoundingClientRect();
      const w = el.offsetWidth;
      const iw = win.innerWidth;
      const ih = win.innerHeight;
      const left = align === 'end' ? r.right - w : align === 'center' ? r.left + (r.width - w) / 2 : r.left;
      el.style.left = `${Math.max(8, Math.min(left, iw - w - 8))}px`;
      const spaceAbove = Math.max(0, r.top - 16);
      const spaceBelow = Math.max(0, ih - r.bottom - 16);
      const under = below === 'auto'
        ? el.offsetHeight <= spaceBelow || (el.offsetHeight > spaceAbove && spaceBelow >= spaceAbove)
        : below;
      if (under) {
        el.style.top = `${r.bottom + 6}px`;
        el.style.maxHeight = `${Math.max(96, Math.min(460, spaceBelow))}px`;
      } else {
        el.style.bottom = `${Math.max(8, ih - r.top + 8)}px`;
        el.style.maxHeight = `${Math.max(96, Math.min(460, spaceAbove))}px`;
      }
    };
    popover = { el, anchor, place };
    anchor.setAttribute('aria-expanded', 'true');
    place();
    return el;
  }

  function wireOverlayListeners() {
    doc.addEventListener('pointerdown', (e) => {
      if (popover && !popover.el.contains(e.target) && !popover.anchor.contains(e.target)) closePopover();
    }, true);
    doc.addEventListener('scroll', () => popover?.place(), true);
    win.addEventListener('resize', () => popover?.place());
  }

  return {
    openModal,
    openPopover,
    closePopover,
    getPopover: () => popover,
    placePopover: () => popover?.place(),
    wireOverlayListeners,
  };
}
