export function createReconnectReconciler(fetchSnapshot, applySnapshot) {
  let generation = 0;

  return async function reconcile() {
    const requestGeneration = ++generation;
    const snapshot = await fetchSnapshot();
    if (requestGeneration !== generation) return false;
    applySnapshot(snapshot);
    return true;
  };
}
