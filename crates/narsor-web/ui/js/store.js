// The state of the application and the schedule that keeps it fresh: the
// task list (at start, every 10 s, 400 ms after a stream event, after each
// write, with a back-off after failures), the event stream, the usage
// limits and the connection state. The rules are the TUI's
// (`docs/sources/narsor-tui-inventory-part-a.md`, A.2, A.3, A.7, A.8).
//
// The clock comes from outside (`clock`), so `ui-tests/` can drive it.

import { isDone, matchesFilter, needsOperator, shortAge, stateIcon, titleOf } from './model.js';

export const REFRESH_INTERVAL_MS = 10_000;
export const DEBOUNCE_MS = 400;
export const USAGE_PERIOD_MS = 15_000;
export const NOTIFICATION_MS = 6_000;

/** The delay before list read number `failures + 1`: 1, 2, 4, 8, 10, 10 … s. */
export function retryDelay(failures) {
  if (failures <= 0) return 0;
  return Math.min(1000 * 2 ** (failures - 1), 10_000);
}

/**
 * What the bar says about one stream frame: the reason of a command the
 * runner refused after the server queued it, as the TUI says it; `null` for
 * any other frame.
 */
export function refusalOf(envelope, tasks) {
  const event = envelope?.event;
  const kind = event?.kind;
  if (kind?.type !== 'operator_command_resolved' || kind.status !== 'rejected') return null;
  const task = (tasks ?? []).find((row) => row.task_id === event.task_id);
  const command = (task?.operator_commands ?? []).find((row) => row.command_id === kind.command_id)?.command;
  const reason = String(kind.detail ?? '').replace(/\s+/g, ' ').trim() || 'no reason given';
  return `${task ? titleOf(task) : event.task_id}: ${commandName(command)} rejected by the runner: ${reason}`;
}

/** The name of a command in the bar, as the TUI says it. */
function commandName(command) {
  switch (command?.kind) {
    case 'interrupt': return 'step interrupt';
    case 'stop_step': return 'step stop';
    case 'select_step': return `step selection "${command.target}"`;
    case 'transition': return `${command.override ? 'override' : 'transition'} to "${command.target}"`;
    case 'restart_step': return 'step restart';
    default: return 'operator command';
  }
}

/** The delay before stream connection attempt `failures + 1`: 0, 250 ms × 2ⁿ, at most 15 s. */
export function reconnectDelay(failures) {
  if (failures <= 0) return 0;
  return Math.min(250 * 2 ** (failures - 1), 15_000);
}

/** How long the interface waits for a waking instance before it treats
 * the answers as an ordinary failure (as `narsor-cli` does). */
export const WAKE_BUDGET_MS = 180_000;

/** The wait a `503 instance_waking` asks for: its `Retry-After`, at least a second. */
export function wakingDelay(error, fallback) {
  return Math.max(1000, error?.retryAfterMs ?? fallback);
}

/** The text and role of the connection state. */
export function connectionText(connection, now) {
  switch (connection.state) {
    case 'live':
      return { icon: '●', text: 'live', role: 'live' };
    case 'retrying': {
      const seconds = Math.max(1, Math.ceil((connection.retryAt - now) / 1000));
      return { icon: '◌', text: `retrying (${seconds}s)`, role: 'attention' };
    }
    case 'waking': {
      const seconds = Math.max(1, Math.ceil((connection.retryAt - now) / 1000));
      return { icon: '◌', text: `Waking the instance… (${seconds}s)`, role: 'attention' };
    }
    case 'disconnected':
      return { icon: '✖', text: 'no connection', role: 'problem' };
    default:
      return { icon: '◌', text: `connecting to ${connection.name}`, role: 'attention' };
  }
}

/** `state from 40s ago` while not live after data arrived; else `null`. */
export function staleLabel(connection, now) {
  if (connection.state === 'live' || connection.lastData === null) return null;
  return `state from ${shortAge(Math.max(0, Math.floor((now - connection.lastData) / 1000)))} ago`;
}

/** `null` when writes may run; else the warning that blocks them. */
export function mutationGate(connection, now) {
  if (connection.state === 'live') return null;
  const state = {
    retrying: 'retrying the connection',
    waking: 'waking the instance',
    disconnected: 'no connection',
  }[connection.state] ?? 'connecting to the backend';
  const age = staleLabel(connection, now);
  return `${state}${age ? ` (${age})` : ''}: actions that change state are blocked`;
}

/**
 * The reason a refused request shows on its page: the server's own
 * message, or what failed when the server gave none.
 */
export function refusalReason(error) {
  if (error?.kind === 'unavailable') return 'no connection to the server';
  if (error?.kind === 'not_found') return 'not found (removed, or not yours)';
  const message = String(error?.message ?? '').trim();
  return message || error?.code || String(error ?? 'failed');
}

/**
 * The views of the application, in the order of the view menu, each with its
 * name; each is a page with its own address.
 */
export const VIEWS = [
  ['tasks', 'Tasks'],
  ['history', 'History'],
  ['automations', 'Automations'],
  ['repositories', 'Repositories'],
  ['catalogue', 'Catalogue'],
  ['sets', 'Catalog sets'],
  ['egress', 'Task egress'],
];

/** The ids of the views, from `VIEWS`. */
export const PAGES = VIEWS.map(([page]) => page);

/**
 * The view an address names: `#/tasks`, `#/task/<id>/<tab>`, `#/history`,
 * `#/history/<id>`, `#/automations`, `#/automations/<queue>`,
 * `#/repositories`, `#/catalogue`, `#/catalog-sets` or `#/task-egress`. The old
 * `#/queues…` addresses name the automations page. Any other address
 * names the tasks page.
 */
export function routeOf(hash) {
  const [, kind, id, tab] = String(hash ?? '').split('/');
  const name = id ? decodeURIComponent(id) : null;
  switch (kind) {
    case 'task': if (name) return { page: 'tasks', taskId: name, tab: tab ?? null }; break;
    case 'automations':
    case 'queues': return { page: 'automations', queue: name };
    case 'history': return { page: 'history', taskId: name };
    case 'repositories':
    case 'catalogue': return { page: kind };
    case 'catalog-sets': return { page: 'sets' };
    case 'task-egress': return { page: 'egress' };
    default: break;
  }
  return { page: 'tasks', taskId: null, tab: null };
}

/** The address of the view in `state`. The token is never in it. */
export function hashOf(state) {
  switch (state.page) {
    case 'automations': return state.queue ? `#/automations/${encodeURIComponent(state.queue)}` : '#/automations';
    case 'history': return state.historyTaskId ? `#/history/${encodeURIComponent(state.historyTaskId)}` : '#/history';
    case 'repositories': return '#/repositories';
    case 'catalogue': return '#/catalogue';
    case 'sets': return '#/catalog-sets';
    case 'egress': return '#/task-egress';
    default: return state.selectedTaskId ? `#/task/${encodeURIComponent(state.selectedTaskId)}/${state.tab}` : '#/tasks';
  }
}

/** The rows the list shows, in server order. */
export function shownTasks(tasks, filter, hideDone) {
  return tasks.filter((task) => (!hideDone || !isDone(task)) && matchesFilter(task, filter));
}

/**
 * The selection after the shown rows changed from `before` to `after`
 * (arrays of task ids): the same task when still shown; else the first
 * row that was below it, else the nearest above, else the first row.
 */
export function settleSelection(before, after, selected) {
  if (after.length === 0) return null;
  if (selected !== null && after.includes(selected)) return selected;
  const shown = new Set(after);
  const index = before.indexOf(selected);
  if (index >= 0) {
    for (let i = index + 1; i < before.length; i += 1) if (shown.has(before[i])) return before[i];
    for (let i = index - 1; i >= 0; i -= 1) if (shown.has(before[i])) return before[i];
  }
  return after[0];
}

/** The next task after `selected` that waits for the operator, wrapping round. */
export function nextWaiting(rows, selected) {
  const start = rows.findIndex((task) => task.task_id === selected);
  for (let step = 1; step <= rows.length; step += 1) {
    const task = rows[(start + step + rows.length) % rows.length];
    if (needsOperator(stateIcon(task))) return task.task_id;
  }
  return null;
}

/**
 * The History selection after a step of `delta` over the shown rows (task
 * ids, in table order): the next or previous row, staying at the ends.
 * With no selection, or one the search hides, it is the first shown row.
 */
export function historyStep(shownIds, selected, delta) {
  if (!shownIds.length) return selected;
  const index = shownIds.indexOf(selected);
  if (index < 0) return shownIds[0];
  return shownIds[Math.min(shownIds.length - 1, Math.max(0, index + delta))];
}

/**
 * The notice for a History selection that is not in the loaded archive
 * (`archived`: the task summaries); `null` when it is, or nothing is selected.
 */
export function missingHistoryTask(taskId, archived) {
  if (!taskId || (archived ?? []).some((task) => task.task_id === taskId)) return null;
  return `task ${taskId} is not in the archive`;
}

const browserClock = {
  now: () => Date.now(),
  setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimeout: (id) => globalThis.clearTimeout(id),
};

export class Store {
  constructor(api, { clock = browserClock, connectionName = 'server' } = {}) {
    this.api = api;
    this.clock = clock;
    this.listeners = new Set();
    this.state = {
      tasks: null,
      cursor: null,
      selectedTaskId: null,
      filter: '',
      hideDone: false,
      tab: 'conversation',
      page: 'tasks',
      queue: null,
      historyTaskId: null,
      connection: { state: 'connecting', name: connectionName, lastData: null, retryAt: null },
      harness: null,
      harnessPending: null,
      capabilities: null,
      usage: null,
      notification: null,
      auth: null,
      loading: false,
    };
    this.timers = {};
    this.failures = 0;
    this.streamFailures = 0;
    this.stream = null;
    this.refreshing = false;
    this.refreshAgain = false;
    this.stopped = false;
  }

  // Subscription

  subscribe(listener) {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  set(patch) {
    this.state = { ...this.state, ...patch };
    for (const listener of this.listeners) listener(this.state);
  }

  // Lifecycle

  start() {
    this.refresh();
    this.readUsage();
  }

  stop() {
    this.stopped = true;
    for (const id of Object.values(this.timers)) this.clock.clearTimeout(id);
    this.stream?.abort();
  }

  schedule(name, ms, fn) {
    this.clock.clearTimeout(this.timers[name]);
    this.timers[name] = this.clock.setTimeout(() => {
      delete this.timers[name];
      if (!this.stopped) fn();
    }, ms);
  }

  /** Asks for a list read `DEBOUNCE_MS` from now; later asks in the window join it. */
  requestRefresh() {
    if (this.timers.debounce !== undefined) return;
    this.schedule('debounce', DEBOUNCE_MS, () => this.refresh());
  }

  // List read

  async refresh() {
    if (this.refreshing) {
      this.refreshAgain = true;
      return;
    }
    this.refreshing = true;
    this.set({ loading: true });
    try {
      const [listing, harness] = await Promise.all([
        this.api.tasks(false),
        this.api.harness().catch(() => this.state.harness),
      ]);
      this.failures = 0;
      this.applyListing(listing, harness);
      if (!this.state.capabilities) {
        this.api.capabilities().then(
          (capabilities) => this.set({
            capabilities,
            connection: { ...this.state.connection, name: capabilities.connection_name ?? this.state.connection.name },
          }),
          () => {},
        );
      }
      this.ensureStream();
      this.schedule('refresh', REFRESH_INTERVAL_MS, () => this.refresh());
    } catch (error) {
      this.onFailure(error);
    } finally {
      this.refreshing = false;
      this.set({ loading: false });
      if (this.refreshAgain && !this.stopped) {
        this.refreshAgain = false;
        this.refresh();
      }
    }
  }

  applyListing(listing, harness) {
    const now = this.clock.now();
    const old = this.state.tasks ?? [];
    const tasks = listing.tasks ?? [];
    const { filter, hideDone } = this.state;
    const before = shownTasks(old, filter, hideDone).map((task) => task.task_id);
    const after = shownTasks(tasks, filter, hideDone).map((task) => task.task_id);
    const selected = this.state.selectedTaskId;
    const next = settleSelection(before, after, selected);
    const patch = {
      tasks,
      cursor: listing.cursor ?? '',
      selectedTaskId: next,
      harness,
      harnessPending: null,
      connection: { ...this.state.connection, state: 'live', lastData: now, retryAt: null },
    };
    this.wakingSince = null;
    this.set(patch);
    if (selected !== null && old.some((task) => task.task_id === selected) && !tasks.some((task) => task.task_id === selected)) {
      const gone = old.find((task) => task.task_id === selected);
      const chosen = tasks.find((task) => task.task_id === next);
      this.notify('warning', `${titleOf(gone)}: gone from the list (archived)${chosen ? `; selected ${titleOf(chosen)}` : ''}`);
    }
  }

  /** Whether the instance has been waking for less than the budget; the
   * first waking answer starts the budget, any data ends it. */
  withinWakeBudget() {
    const now = this.clock.now();
    if (this.wakingSince === null || this.wakingSince === undefined) this.wakingSince = now;
    return now - this.wakingSince < WAKE_BUDGET_MS;
  }

  onFailure(error) {
    if (error?.kind === 'unauthorized' || error?.kind === 'forbidden') {
      this.set({ auth: error.kind });
      this.stop();
      return;
    }
    this.failures += 1;
    let delay = retryDelay(this.failures);
    let connection = this.state.connection;
    if (error?.waking && this.withinWakeBudget()) {
      delay = wakingDelay(error, delay);
      this.set({ connection: { ...connection, state: 'waking', retryAt: this.clock.now() + delay } });
    } else if (!error?.transient) {
      this.set({ connection: { ...connection, state: 'disconnected', retryAt: null } });
    } else if (connection.lastData === null) {
      if (connection.state === 'waking') {
        this.set({ connection: { ...connection, state: 'connecting', retryAt: null } });
      }
    } else {
      this.set({ connection: { ...connection, state: 'retrying', retryAt: this.clock.now() + delay } });
    }
    this.schedule('refresh', delay, () => this.refresh());
  }

  // Event stream

  ensureStream() {
    if (this.stream || this.state.cursor === null) return;
    const controller = new AbortController();
    this.stream = controller;
    this.follow(controller);
  }

  async follow(controller) {
    let delivered = false;
    try {
      for await (const envelope of this.api.streamEvents(this.state.cursor, controller.signal)) {
        delivered = true;
        this.streamFailures = 0;
        this.wakingSince = null;
        this.set({
          cursor: envelope.cursor,
          connection: { ...this.state.connection, state: 'live', lastData: this.clock.now(), retryAt: null },
        });
        const refusal = refusalOf(envelope, this.state.tasks);
        if (refusal) this.notify('error', refusal);
        this.requestRefresh();
      }
      if (controller.signal.aborted) return;
      // The server ended the stream (token expiry, a proxy): open it again.
      this.stream = null;
      if (delivered) this.streamFailures = 0;
      else this.streamFailures += 1;
      this.schedule('stream', reconnectDelay(this.streamFailures), () => this.ensureStream());
    } catch (error) {
      this.stream = null;
      if (controller.signal.aborted) return;
      if (error?.transient) {
        this.streamFailures += 1;
        const waking = error.waking && this.withinWakeBudget();
        const delay = waking ? wakingDelay(error, reconnectDelay(this.streamFailures)) : reconnectDelay(this.streamFailures);
        const state = waking ? 'waking' : 'retrying';
        this.set({ connection: { ...this.state.connection, state, retryAt: this.clock.now() + delay } });
        this.schedule('stream', delay, () => this.ensureStream());
      } else if (error?.kind === 'unauthorized' || error?.kind === 'forbidden') {
        this.onFailure(error);
      } else {
        // Ended for good; the next list read gives a new cursor and opens it again.
        this.set({ connection: { ...this.state.connection, state: 'disconnected', retryAt: null } });
        this.notify('error', `event stream ended: ${error?.message ?? error}`);
      }
    }
  }

  // Usage limits

  async readUsage() {
    try {
      const usage = await this.api.usage();
      this.set({ usage: usage?.harnesses?.length ? usage : null });
    } catch (error) {
      if (error?.kind === 'unauthorized' || error?.kind === 'forbidden') return;
      this.set({ usage: null });
    }
    this.schedule('usage', USAGE_PERIOD_MS, () => this.readUsage());
  }

  // Notifications

  notify(kind, text) {
    const notification = { kind, text, id: this.clock.now() + Math.random() };
    this.set({ notification });
    this.schedule('notification', NOTIFICATION_MS, () => {
      if (this.state.notification === notification) this.set({ notification: null });
    });
  }

  // View state

  shown() {
    return shownTasks(this.state.tasks ?? [], this.state.filter, this.state.hideDone);
  }

  select(taskId) {
    this.set({ selectedTaskId: taskId });
  }

  setView(patch) {
    const before = this.shown().map((task) => task.task_id);
    this.state = { ...this.state, ...patch };
    const after = this.shown().map((task) => task.task_id);
    this.set({ selectedTaskId: settleSelection(before, after, this.state.selectedTaskId) });
  }

  /**
   * Opens the view `route` names (see `routeOf`). A page keeps its own state
   * (the selected task and tab, the queue), so it shows its last selection
   * when the route does not name one.
   */
  openRoute(route, tabs = null) {
    const patch = { page: PAGES.includes(route?.page) ? route.page : 'tasks' };
    if (patch.page === 'tasks' && route.taskId) {
      patch.selectedTaskId = route.taskId;
      if (route.tab && (!tabs || tabs.includes(route.tab))) patch.tab = route.tab;
    }
    if (patch.page === 'automations' && route.queue !== undefined) patch.queue = route.queue;
    if (patch.page === 'history' && route.taskId) patch.historyTaskId = route.taskId;
    this.set(patch);
  }

  /** Moves the History selection by `delta` over the shown rows (task ids). */
  stepHistory(shownIds, delta) {
    this.set({ historyTaskId: historyStep(shownIds, this.state.historyTaskId, delta) });
  }

  /**
   * Once the archive is loaded: a selection not in it is dropped, with a
   * notice, so History shows no selection (an old or foreign link).
   */
  settleHistorySelection(archived) {
    const notice = missingHistoryTask(this.state.historyTaskId, archived);
    if (!notice) return;
    this.set({ historyTaskId: null });
    this.notify('warning', notice);
  }

  /** Opens the automations page: the list of queues, or one queue. */
  openAutomations(queue = null) {
    this.set({ page: 'automations', queue });
  }

  /** Back to the tasks, with `taskId` selected when given. */
  openTasks(taskId = null) {
    this.set({ page: 'tasks', ...(taskId ? { selectedTaskId: taskId } : {}) });
  }

  step(delta) {
    const rows = this.shown();
    if (!rows.length) return;
    const index = rows.findIndex((task) => task.task_id === this.state.selectedTaskId);
    const next = Math.min(rows.length - 1, Math.max(0, (index < 0 ? 0 : index) + delta));
    this.select(rows[next].task_id);
  }

  selectNextWaiting() {
    const next = nextWaiting(this.shown(), this.state.selectedTaskId);
    if (next === null) this.notify('warning', 'no task is waiting for you');
    else this.select(next);
  }

  // Writes

  /**
   * Runs a write when the connection is live. Shows `success` (a text or a
   * function of the result) and reads the list again; on a refusal shows the
   * reason. Resolves to the result, or `undefined` when it did not run.
   */
  async mutate(run, { success, failure = 'failed' } = {}) {
    const blocked = mutationGate(this.state.connection, this.clock.now());
    if (blocked) {
      this.notify('warning', blocked);
      return undefined;
    }
    try {
      const result = await run(this.api);
      const text = typeof success === 'function' ? success(result) : success;
      if (text) this.notify('success', text);
      return result;
    } catch (error) {
      if (error?.kind === 'unauthorized' || error?.kind === 'forbidden') {
        this.onFailure(error);
      } else {
        this.notify('error', `${failure} — ${error?.message ?? error}`);
      }
      throw error;
    } finally {
      this.refresh();
    }
  }
}
