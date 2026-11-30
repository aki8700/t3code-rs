export function createReconnectReconciler(fetchSnapshot, applySnapshot, {
  setTimeout: schedule = globalThis.setTimeout,
  clearTimeout: cancel = globalThis.clearTimeout,
  retryDelayMs = 500,
  maxRetryDelayMs = 5000,
} = {}) {
  let generation = 0;
  let retryTimer = null;

  function cancelRetry() {
    if (!retryTimer) return;
    cancel(retryTimer.id);
    retryTimer.resolve();
    retryTimer = null;
  }

  function waitForRetry(delay) {
    return new Promise((resolve) => {
      const timer = { id: null, resolve };
      timer.id = schedule(() => {
        if (retryTimer === timer) retryTimer = null;
        resolve();
      }, delay);
      retryTimer = timer;
    });
  }

  return async function reconcile() {
    const requestGeneration = ++generation;
    cancelRetry();
    let failures = 0;

    while (requestGeneration === generation) {
      try {
        const snapshot = await fetchSnapshot();
        if (requestGeneration !== generation) return false;
        applySnapshot(snapshot);
        return true;
      } catch {
        if (requestGeneration !== generation) return false;
        const delay = Math.min(retryDelayMs * (2 ** failures), maxRetryDelayMs);
        failures += 1;
        await waitForRetry(delay);
      }
    }
    return false;
  };
}
