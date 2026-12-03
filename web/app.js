// t3code-rs web UI — vanilla ES modules (no build step, zero external requests).
// Thin bootstrap: wires central store + pure reducer + DOM/network effects.
import { ls } from './js/util.js';
import { loadShellHistory } from './js/commands.js';
import { createInitialState, createStore } from './js/store.js';
import { reduce } from './js/reducer.js';
import { createEffects } from './js/effects.js';

const initialState = createInitialState({
  storage: ls,
  viewportWidth: innerWidth,
  loadShellHistory,
});

const store = createStore(reduce, initialState);
const effects = createEffects({ store });

effects.boot();
