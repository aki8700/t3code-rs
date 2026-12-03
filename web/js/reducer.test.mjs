import test from 'node:test';
import assert from 'node:assert/strict';
import { createInitialState } from './store.js';
import { reduce } from './reducer.js';

test('navigation actions transition cleanly between home, board, and thread views without mutating input', () => {
  const base = createInitialState({ viewportWidth: 1280 });
  const s1 = reduce(base, { type: 'NAV_BOARD' });
  assert.equal(base.boardView, false, 'input state is not mutated');
  assert.equal(s1.boardView, true);
  assert.equal(s1.threadId, null);

  const s2 = reduce(s1, { type: 'NAV_THREAD', threadId: 't-1' });
  assert.equal(s2.boardView, false);
  assert.equal(s2.threadId, 't-1');
  assert.equal(s2.detail, null);
  assert.equal(s2.stick, true);

  const s3 = reduce(s2, { type: 'NAV_HOME', projectId: 'p-2' });
  assert.equal(s3.threadId, null);
  assert.equal(s3.boardView, false);
  assert.equal(s3.projectId, 'p-2');
});

test('SET_DETAIL and SET_THREAD_STATUS update threads, active detail, and children immutably', () => {
  const base = createInitialState();
  const detail = {
    thread: { id: 't-1', project_id: 'p-1', status: 'idle', model_selection: { provider: 'claude', model: 'sonnet' } },
    runs: [],
    items: [],
    children: [{ id: 'c-1', status: 'idle' }],
    attachments: [],
  };
  const s1 = reduce(base, { type: 'SET_DETAIL', detail, composeSel: detail.thread.model_selection });
  assert.equal(s1.projectId, 'p-1');
  assert.equal(s1.threads.length, 1);
  assert.equal(s1.compose.sel.model, 'sonnet');

  const s2 = reduce(s1, { type: 'SET_THREAD_STATUS', threadId: 't-1', status: 'running' });
  assert.equal(s1.threads[0].status, 'idle', 'previous state remains untouched');
  assert.equal(s2.threads[0].status, 'running');
  assert.equal(s2.detail.thread.status, 'running');

  const s3 = reduce(s2, { type: 'SET_THREAD_STATUS', threadId: 'c-1', status: 'completed' });
  assert.equal(s2.detail.children[0].status, 'idle');
  assert.equal(s3.detail.children[0].status, 'completed');
});

test('WS_EVENT handles run lifecycle, live usage, and pending requests immutably', () => {
  const base = reduce(createInitialState(), {
    type: 'SET_DETAIL',
    detail: {
      thread: { id: 't-1', project_id: 'p-1', status: 'idle' },
      runs: [],
      items: [],
      children: [],
      attachments: [],
    },
  });
  const active = { ...base, threadId: 't-1' };

  const started = reduce(active, {
    type: 'WS_EVENT',
    event: { type: 'run_started', thread_id: 't-1', run: { id: 'r-1', status: 'running' } },
  });
  assert.equal(active.live.size, 0, 'original Map is not mutated');
  assert.equal(started.live.get('t-1').runId, 'r-1');
  assert.equal(started.detail.runs.length, 1);
  assert.equal(started.detail.thread.status, 'running');

  const withUsage = reduce(started, {
    type: 'WS_EVENT',
    event: {
      type: 'run_usage_updated',
      thread_id: 't-1',
      run_id: 'r-1',
      context_tokens: 1200,
      input_tokens: 800,
      output_tokens: 400,
    },
  });
  assert.equal(withUsage.liveUsage.get('t-1').context_tokens, 1200);

  const withPending = reduce(withUsage, {
    type: 'WS_EVENT',
    event: { type: 'pending_request', request: { id: 'req-1', thread_id: 't-1', kind: 'approval' } },
  });
  assert.equal(withPending.pending.get('t-1').length, 1);
  // Duplicate pending request is ignored
  const dedup = reduce(withPending, {
    type: 'WS_EVENT',
    event: { type: 'pending_request', request: { id: 'req-1', thread_id: 't-1', kind: 'approval' } },
  });
  assert.equal(dedup, withPending);

  const finished = reduce(withPending, {
    type: 'WS_EVENT',
    event: { type: 'run_status_changed', thread_id: 't-1', run_id: 'r-1', status: 'completed' },
  });
  assert.equal(finished.live.has('t-1'), false);
  assert.equal(finished.liveUsage.has('t-1'), false);
  assert.equal(finished.detail.runs[0].status, 'completed');

  const cleared = reduce(finished, { type: 'CLEAR_PENDING_THREAD', threadId: 't-1' });
  assert.equal(cleared.pending.has('t-1'), false);
});

test('unknown action returns the exact same state reference', () => {
  const s = createInitialState();
  assert.equal(reduce(s, { type: 'NO_SUCH_ACTION' }), s);
});
