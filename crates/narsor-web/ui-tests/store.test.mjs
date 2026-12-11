import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  Store, WAKE_BUDGET_MS, connectionText, historyStep, missingHistoryTask, mutationGate, nextWaiting, reconnectDelay, refusalOf, retryDelay,
  settleSelection, staleLabel,
} from '../ui/js/store.js';
import { ApiError } from '../ui/js/api.js';

test('retryDelay doubles from 1 s up to 10 s', () => {
  assert.deepEqual([1, 2, 3, 4, 5, 6].map(retryDelay), [1000, 2000, 4000, 8000, 10000, 10000]);
});

test('reconnectDelay doubles from 250 ms up to 15 s', () => {
  assert.deepEqual([0, 1, 2, 3, 7, 9].map(reconnectDelay), [0, 250, 500, 1000, 15000, 15000]);
});

test('settleSelection keeps the task, else takes the row below, else above', () => {
  assert.equal(settleSelection(['a', 'b', 'c'], ['a', 'b', 'c'], 'b'), 'b');
  assert.equal(settleSelection(['a', 'b', 'c'], ['a', 'c'], 'b'), 'c');
  assert.equal(settleSelection(['a', 'b', 'c'], ['a'], 'c'), 'a');
  assert.equal(settleSelection([], ['x'], null), 'x');
  assert.equal(settleSelection(['a'], [], 'a'), null);
});

test('nextWaiting wraps round and checks the selected row last', () => {
  const rows = [
    { task_id: 'a', state: 'human_needed' },
    { task_id: 'b', state: 'running' },
    { task_id: 'c', state: 'error' },
  ];
  assert.equal(nextWaiting(rows, 'a'), 'c');
  assert.equal(nextWaiting(rows, 'c'), 'a');
  assert.equal(nextWaiting([{ task_id: 'b', state: 'running' }], 'b'), null);
});

test('the mutation gate blocks writes unless live, with the age of the data', () => {
  assert.equal(mutationGate({ state: 'live', lastData: 0 }, 0), null);
  assert.equal(
    mutationGate({ state: 'disconnected', lastData: 0 }, 40_000),
    'no connection (state from 40s ago): actions that change state are blocked',
  );
  assert.equal(
    mutationGate({ state: 'connecting', lastData: null }, 0),
    'connecting to the backend: actions that change state are blocked',
  );
});

function fakeClock() {
  let now = 0;
  let next = 1;
  const timers = new Map();
  return {
    now: () => now,
    setTimeout(fn, ms) { const id = next++; timers.set(id, { at: now + ms, fn }); return id; },
    clearTimeout(id) { timers.delete(id); },
    pending: () => [...timers.values()].map((timer) => timer.at - now).sort((a, b) => a - b),
    advance(ms) {
      now += ms;
      for (const [id, timer] of [...timers]) if (timer.at <= now) { timers.delete(id); timer.fn(); }
    },
  };
}

function fakeApi(listings, events = []) {
  let calls = 0;
  return {
    calls: () => calls,
    async tasks() {
      const next = listings[Math.min(calls, listings.length - 1)];
      calls += 1;
      if (next instanceof Error) throw next;
      return next;
    },
    async harness() { return { effective: 'claude-code', override: null }; },
    async capabilities() { return { connection_name: 'local' }; },
    async usage() { return { harnesses: [] }; },
    async *streamEvents() {
      yield* events;
      await new Promise(() => {});
    },
  };
}

const flush = () => new Promise((resolve) => setImmediate(resolve));

test('a failed read backs off and shows the countdown once data arrived', async () => {
  const clock = fakeClock();
  const offline = new ApiError({ kind: 'unavailable' });
  const api = fakeApi([{ tasks: [{ task_id: 'a', state: 'running' }], cursor: '' }, offline, offline]);
  const store = new Store(api, { clock });
  await store.refresh();
  assert.equal(store.state.connection.state, 'live');
  assert.equal(store.state.selectedTaskId, 'a');

  clock.advance(10_000);
  await flush();
  assert.equal(store.state.connection.state, 'retrying');
  assert.equal(store.state.connection.retryAt - clock.now(), 1000);
  assert.ok(mutationGate(store.state.connection, clock.now()));
  store.stop();
});

test('a task that left the list moves the selection and warns', async () => {
  const clock = fakeClock();
  const api = fakeApi([
    { tasks: [{ task_id: 'a', state: 'running', title: 'A' }, { task_id: 'b', state: 'running', title: 'B' }], cursor: '' },
    { tasks: [{ task_id: 'b', state: 'running', title: 'B' }], cursor: '' },
  ]);
  const store = new Store(api, { clock });
  await store.refresh();
  assert.equal(store.state.selectedTaskId, 'a');
  await store.refresh();
  assert.equal(store.state.selectedTaskId, 'b');
  assert.equal(store.state.notification.text, 'A: gone from the list (archived); selected B');
  store.stop();
});

test('a 401 stops the schedule and asks for a token', async () => {
  const clock = fakeClock();
  const store = new Store(fakeApi([new ApiError({ status: 401, kind: 'unauthorized' })]), { clock });
  await store.refresh();
  assert.equal(store.state.auth, 'unauthorized');
  store.stop();
});

test('a command the runner refused after it was queued shows its reason', () => {
  const tasks = [{
    task_id: 't-1',
    title: 'Fix login',
    operator_commands: [{ command_id: 'k-1', command: { kind: 'select_step', target: 'two' } }],
  }];
  const frame = (kind) => ({ cursor: 'c-2', event: { task_id: 't-1', kind } });
  const resolved = (status, detail) => frame({ type: 'operator_command_resolved', command_id: 'k-1', status, detail });

  assert.equal(
    refusalOf(resolved('rejected', "step 'two' is already running; stop the task and choose the step again"), tasks),
    "Fix login: step selection \"two\" rejected by the runner: step 'two' is already running; stop the task and choose the step again",
  );
  assert.equal(refusalOf(resolved('rejected', null), []), 't-1: operator command rejected by the runner: no reason given');
  assert.equal(
    refusalOf(resolved('rejected', 'first line\n  second line'), tasks),
    'Fix login: step selection \"two\" rejected by the runner: first line second line',
  );
  assert.equal(refusalOf(resolved('applied', null), tasks), null);
  assert.equal(refusalOf(frame({ type: 'priority_changed', priority: 1 }), tasks), null);
});

test('the stream shows the reason of a command the runner refused after it was queued', async () => {
  const clock = fakeClock();
  const tasks = [{
    task_id: 't-1',
    state: 'paused',
    title: 'Fix login',
    operator_commands: [{ command_id: 'k-1', command: { kind: 'select_step', target: 'two' } }],
  }];
  const refused = {
    cursor: 'c-2',
    event: { task_id: 't-1', kind: { type: 'operator_command_resolved', command_id: 'k-1', status: 'rejected', detail: 'no state' } },
  };
  const store = new Store(fakeApi([{ tasks, cursor: 'c-1' }], [refused]), { clock });
  await store.refresh();
  await flush();
  assert.equal(store.state.notification.text, 'Fix login: step selection \"two\" rejected by the runner: no state');
  store.stop();
});

test('a waking instance has its own text, countdown and gate', () => {
  assert.deepEqual(connectionText({ state: 'waking', retryAt: 5000 }, 0), {
    icon: '◌',
    text: 'Waking the instance… (5s)',
    role: 'attention',
  });
  assert.equal(
    mutationGate({ state: 'waking', lastData: null, retryAt: 5000 }, 0),
    'waking the instance: actions that change state are blocked',
  );
});

test('a waking instance waits at least a second and only for a while', async () => {
  const clock = fakeClock();
  const waking = new ApiError({ status: 503, code: 'instance_waking', kind: 'degraded', retryAfterMs: 0 });
  const api = fakeApi([waking]);
  const store = new Store(api, { clock });
  await store.refresh();
  assert.equal(store.state.connection.state, 'waking');
  assert.equal(store.state.connection.retryAt - clock.now(), 1000);

  // Still waking after the budget: an ordinary retry with its back-off.
  clock.advance(WAKE_BUDGET_MS + 1000);
  await flush();
  assert.equal(store.state.connection.state, 'connecting');
  store.stop();
});

test('History steps over the shown rows; with no shown selection it starts at the first row', () => {
  const cases = [
    [null, 1, 'b'],
    [null, -1, 'b'],
    ['hidden', 1, 'b', 'a selection the search hides goes to the first shown row'],
    ['b', 1, 'c'],
    ['c', 1, 'c', 'the last row stays'],
    ['c', -1, 'b'],
  ];
  for (const [selected, delta, expected, why] of cases) {
    assert.equal(historyStep(['b', 'c'], selected, delta), expected, why ?? `${selected} ${delta}`);
  }
  assert.equal(historyStep([], 'b', 1), 'b', 'no shown rows keep the selection');
});

test('an addressed task not in the archive leaves History without a selection and says so', () => {
  const archive = [{ task_id: 'T1' }];
  assert.equal(missingHistoryTask('T1', archive), null);
  assert.equal(missingHistoryTask(null, archive), null);
  const store = new Store({}, { clock: fakeClock() });
  store.openRoute({ page: 'history', taskId: 'gone' });
  store.settleHistorySelection(archive);
  assert.equal(store.state.historyTaskId, null);
  assert.match(store.state.notification.text, /gone.*not in the archive/);
  store.openRoute({ page: 'history', taskId: 'T1' });
  store.settleHistorySelection(archive);
  assert.equal(store.state.historyTaskId, 'T1');
});
