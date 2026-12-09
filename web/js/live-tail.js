const workingLabel = (thread) => thread.status === 'rate-limited' ? '制限中 — 自動再開を待っています' : thread.status === 'waiting-for-children' ? '子スレッドの完了を待っています' : '作業中';

/** Create the live timeline tail using the DOM, formatting, and scheduling supplied by the app. */
export function createLiveTail({ $, h, iconEl, fmtNum, md, tickTimer, renderLive, now = () => performance.now(), schedule = setTimeout }) {
  let lastMarkdownAt = 0;
  let markdownTimer = 0;
  const renderedText = new WeakMap();

  function scheduleMarkdown() {
    if (markdownTimer) return;
    const delay = Math.max(0, 120 - (now() - lastMarkdownAt));
    markdownTimer = schedule(() => { markdownTimer = 0; renderLive(); }, delay);
  }

  function reasoningEl(live) {
    const el = h('details', { class: 'reasoning live', open: true },
      h('summary', {}, iconEl('brain'), h('span', { class: 'shimmer', text: '思考中…' }), h('small', { text: `${fmtNum(live.reasoning.length)}文字` }), iconEl('chevron', 's-chev')),
      h('pre', { text: live.reasoning }));
    const box = $('pre', el); box.scrollTop = box.scrollHeight;
    return el;
  }

  function assistantEl(live) {
    const el = h('div', { class: 'msg assistant live' }, h('div', { class: 'md' }));
    const text = live.assistant;
    const at = now();
    if (text.length > 4000 && at - lastMarkdownAt < 120) scheduleMarkdown();
    else {
      el.firstChild.innerHTML = md(text); // check-web-allow: innerHTML (md() escapes before building HTML)
      el.dataset.len = String(text.length);
      renderedText.set(el, text);
      lastMarkdownAt = at;
    }
    return el;
  }

  function workingEl(thread) {
    return h('div', { class: 'working' }, h('span', { class: 'dots' }, h('i'), h('i'), h('i')), h('span', { class: 'w-label', text: workingLabel(thread) }), h('span', { class: 'w-time' }));
  }

  function update(host, live, thread) {
    const reas = $('.reasoning', host);
    if (live?.reasoning && reas) {
      $('small', reas).textContent = `${fmtNum(live.reasoning.length)}文字`;
      const box = $('pre', reas); box.textContent = live.reasoning; box.scrollTop = box.scrollHeight;
    }
    const asst = $('.msg.assistant', host);
    if (live?.assistant && asst) {
      const text = live.assistant;
      if (renderedText.get(asst) !== text) {
        const at = now();
        if (text.length > 4000 && at - lastMarkdownAt < 120) scheduleMarkdown();
        else {
          lastMarkdownAt = at;
          asst.firstChild.innerHTML = md(text); // check-web-allow: innerHTML (md() escapes before building HTML)
          asst.dataset.len = String(text.length);
          renderedText.set(asst, text);
        }
      }
    }
    const work = $('.working', host);
    if (work) { $('.w-label', work).textContent = workingLabel(thread); tickTimer(); }
  }

  return { reasoningEl, assistantEl, workingEl, update };
}
