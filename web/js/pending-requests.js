/** Replace cached approval requests with the server's current snapshot. */
export function reconcilePending(pending, requests, changes = []) {
  pending.clear();
  const put = (request) => {
    if (!request?.thread_id || !request.id) return;
    const list = pending.get(request.thread_id) || [];
    if (!list.some((item) => item.id === request.id)) list.push(request);
    pending.set(request.thread_id, list);
  };
  for (const request of requests || []) put(request);
  for (const change of changes) {
    if (change.type === 'put') put(change.request);
    else if (change.type === 'clear') pending.delete(change.threadId);
    else if (change.type === 'remove') {
      const list = (pending.get(change.threadId) || []).filter((request) => request.id !== change.requestId);
      if (list.length) pending.set(change.threadId, list); else pending.delete(change.threadId);
    }
  }
}
