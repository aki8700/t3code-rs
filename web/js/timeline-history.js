/** Build the presentation for one completed run from its ordered items. */
export function createFinishedHistory({ appendItem, workFold, noticeType, searchNotices, fileEntries, isStep, isErrorNotice, isKeptOpen }) {
  return function appendFinished(items, group, durationMs) {
    if (items.length === 1 && items[0].payload?.source === 'gemini_app') {
      appendItem(items[0], group);
      return;
    }
    const chunks = [{ users: [], rest: [] }];
    for (const it of items) {
      let c = chunks.at(-1);
      if (it.kind === 'user_message') {
        if (c.rest.length) { c = { users: [], rest: [] }; chunks.push(c); }
        c.users.push(it);
      } else c.rest.push(it);
    }
    for (const { users, rest } of chunks) {
      users.forEach((it) => appendItem(it, group));
      const final = rest.findLast((it) => it.kind === 'assistant_message');
      const tail = []; const inner = [];
      for (const it of rest) {
        if (it === final) continue;
        const type = noticeType(it);
        if (type === 'checkpoint') { if (fileEntries(it.payload).length) tail.push(it); }
        else if (it.kind === 'system_notice' && !searchNotices.has(type) && isErrorNotice(it.payload)) tail.push(it);
        else inner.push(it);
      }
      const worked = inner.some((it) => it.kind !== 'assistant_message' && (it.kind !== 'system_notice' || isStep(it)));
      if (!worked) { rest.forEach((it) => appendItem(it, group)); continue; }
      const fold = workFold(inner, chunks.length === 1 ? durationMs : null);
      if (inner.some((it) => isKeptOpen(it.id))) { fold.build(); fold.open = true; }
      group.append(fold);
      if (final) appendItem(final, group);
      tail.forEach((it) => appendItem(it, group));
    }
  };
}
