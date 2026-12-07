// Use the container's document so panels also work in embedded documents.
export function element(parent, tag, label) {
  const node = parent.ownerDocument.createElement(tag);
  if (label !== undefined) node.textContent = label;
  parent.append(node);
  return node;
}

export function button(parent, label, onClick) {
  const node = element(parent, 'button', label);
  node.type = 'button';
  node.addEventListener('click', onClick);
  return node;
}
