import assert from 'node:assert/strict';

export function makeContainer() {
  const ownerDocument = {
    createElement(tagName) {
      const children = [];
      const attributes = new Map();
      const listeners = new Map();
      return {
        tagName, ownerDocument, children, attributes, textContent: '', value: '',
        append(node) { children.push(node); },
        replaceChildren() { children.length = 0; },
        setAttribute(name, value) { attributes.set(name, value); },
        addEventListener(type, handler) { listeners.set(type, handler); },
        dispatch(type) { listeners.get(type)(); },
        set innerHTML(_) { assert.fail('Panel must construct DOM nodes'); },
      };
    },
  };
  return ownerDocument.createElement('div');
}

export function nodes(root) {
  return [root, ...root.children.flatMap(nodes)];
}
