export function focusReturnTarget(target, fallback) {
  const visible = (element) => element?.isConnected === true
    && element.hidden !== true
    && typeof element.getClientRects === 'function'
    && element.getClientRects().length > 0;

  if (visible(target)) target.focus();
  else if (visible(fallback)) fallback.focus();
}
