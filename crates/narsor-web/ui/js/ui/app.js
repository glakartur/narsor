// The shell: the header with the view menu, the current view (tasks,
// history, automations, repositories, catalogue, catalog sets or task
// egress, each a page with its own address),
// the notification and the dialogs. Keyboard shortcuts (`keys.js`) follow
// the TUI where they make sense in a browser; they do nothing while the
// focus is in a text field.

import { html, useEffect, useRef, useState } from '../lib.js';
import { titleOf } from '../model.js';
import { ActionPanel } from './actions.js';
import { hasUnsentDraft } from './answer.js';
import { Details, TABS } from './details.js';
import { Header } from './header.js';
import { NewTask, hasTypedNewTask } from './newtask.js';
import { Harness, Limit, Repositories } from './settings.js';
import { Catalogue } from './catalogue.js';
import { readCatalogue } from '../catalogue.js';
import { History, focusHistoryRow } from './history.js';
import { Help } from './help.js';
import { useNow, useStore } from './hooks.js';
import { Queues } from './queues.js';
import { CatalogSets } from './sets.js';
import { TaskEgress } from './egress.js';
import { pageKeyAction } from '../keys.js';
import { hashOf, routeOf } from '../store.js';
import { TaskList } from './tasklist.js';
import { JUMP_EVENT } from './tabs/conversation.js';
import { Toast } from './toast.js';

const TAB_KEYS = TABS.map(([key]) => key);

function typing(target) {
  return target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));
}

/** Opens the view the current address names; `true` when it names a task. */
function openAddressed(store) {
  const route = routeOf(window.location.hash);
  store.openRoute(route, TAB_KEYS);
  return route.page === 'tasks' && route.taskId !== null;
}

export function App({ store, onSignOut }) {
  // The address is read before the first draw, so the first draw is the
  // addressed view and the default view does not overwrite the address.
  const [addressedTask] = useState(() => openAddressed(store));
  const state = useStore(store);
  const now = useNow(1000);
  const [help, setHelp] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(addressedTask);
  const [actionsOpen, setActionsOpen] = useState(false);
  const [newOpen, setNewOpen] = useState(false);
  // The clone draft the new-task dialog opens from, if any.
  const [cloneDraft, setCloneDraft] = useState(null);
  // A History address that names a task opens its details (narrow screen), as on Tasks.
  const [historyDetailsOpen, setHistoryDetailsOpen] = useState(() => store.state.page === 'history' && store.state.historyTaskId !== null);
  const [dialog, setDialog] = useState(null);
  const filterRef = useRef(null);
  const historySearchRef = useRef(null);
  // The task ids of the History rows as shown (searched, sorted); the History view fills it.
  const historyShownRef = useRef([]);
  const rows = store.shown();
  const selected = (state.tasks ?? []).find((task) => task.task_id === state.selectedTaskId) ?? null;

  const move = (task, delta) => {
    const queue = rows.filter((row) => row.runner_state === 'queued');
    const index = queue.indexOf(task);
    const anchor = queue[index + delta];
    if (!anchor) {
      store.notify('warning', `move: this task is already ${delta < 0 ? 'first' : 'last'} in the queue`);
      return;
    }
    const target = { to: delta < 0 ? 'before' : 'after', task_id: anchor.task_id };
    store.mutate((api) => api.move(task.task_id, target, task.generation), {
      success: `${titleOf(task)}: moved ${delta < 0 ? 'before' : 'after'} ${titleOf(anchor)}`,
      failure: `${titleOf(task)}: move rejected`,
    }).catch(() => {});
  };

  // The address mirrors the view (`#/task/<id>/<tab>`, `#/history`,
  // `#/automations/<queue>` …), so a reload comes back to the same place.
  // Another view (or queue) is a new history entry, so the browser's back
  // and forward switch views; another selection or tab only replaces the
  // address. The token is never in it.
  useEffect(() => {
    const hash = hashOf(state);
    if (window.location.hash === hash) return;
    const shown = routeOf(window.location.hash);
    const sameView = shown.page === state.page && (state.page !== 'automations' || shown.queue === state.queue);
    if (sameView) window.history.replaceState(null, '', hash);
    else window.history.pushState(null, '', hash);
  }, [state.page, state.queue, state.selectedTaskId, state.tab, state.historyTaskId]);
  useEffect(() => {
    // An address that names another task opens its details (narrow screen);
    // coming back to the tasks view keeps the details as they were.
    const onHashChange = () => {
      const before = store.state.selectedTaskId;
      const beforeHistory = store.state.historyTaskId;
      const addressed = openAddressed(store);
      if (addressed && store.state.selectedTaskId !== before) setDetailsOpen(true);
      if (store.state.page === 'history' && store.state.historyTaskId && store.state.historyTaskId !== beforeHistory) setHistoryDetailsOpen(true);
    };
    window.addEventListener('hashchange', onHashChange);
    return () => window.removeEventListener('hashchange', onHashChange);
  }, [store]);
  // Opens the new-task dialog filled from a clone draft; asks first when the
  // dialog holds typed text. Returns whether it opened.
  const openClone = (draft) => {
    if (hasTypedNewTask() && !window.confirm('The new-task form has text you typed. Replace it with the copy of this task?')) return false;
    setCloneDraft(draft);
    setNewOpen(true);
    return true;
  };
  const closeNew = () => { setNewOpen(false); setCloneDraft(null); };
  const openTask = (taskId) => {
    store.openTasks(taskId);
    setDetailsOpen(true);
  };

  // The approval of a local narsor-web: read once, then polled.
  useEffect(() => { readCatalogue(store); }, [store]);

  // Ask before the tab closes while a form has text that was not sent.
  useEffect(() => {
    const onUnload = (event) => {
      if (!hasUnsentDraft()) return;
      event.preventDefault();
      event.returnValue = '';
    };
    window.addEventListener('beforeunload', onUnload);
    return () => window.removeEventListener('beforeunload', onUnload);
  }, []);

  const cycleTab = (delta) => {
    const index = TAB_KEYS.indexOf(store.state.tab);
    store.set({ tab: TAB_KEYS[(index + delta + TAB_KEYS.length) % TAB_KEYS.length] });
  };
  // Only a row the list shows moves: its place in the queue is among them.
  const queuedSelected = () => (selected?.runner_state === 'queued' && rows.includes(selected) ? selected : null);
  const jump = (to) => {
    if (!selected || !['conversation', 'progress'].includes(store.state.tab)) return false;
    window.dispatchEvent(new CustomEvent(JUMP_EVENT, { detail: to }));
    return true;
  };
  // The actions of `pageKeyAction`. One that returns `false` did not apply,
  // and the browser keeps the key.
  const keyActions = {
    next: () => store.step(1),
    previous: () => store.step(-1),
    nextWaiting: () => store.selectNextWaiting(),
    filter: () => filterRef.current?.focus(),
    hideDone: () => store.setView({ hideDone: !store.state.hideDone }),
    openDetails: () => setDetailsOpen(true),
    newTask: () => setNewOpen(true),
    actions: () => { if (selected) setActionsOpen(true); },
    previousTab: () => cycleTab(-1),
    nextTab: () => cycleTab(1),
    moveUp: () => { const task = queuedSelected(); if (task) move(task, -1); },
    moveDown: () => { const task = queuedSelected(); if (task) move(task, 1); },
    jumpStart: () => jump('start'),
    jumpEnd: () => jump('end'),
    help: () => setHelp(true),
    refresh: () => store.refresh(),
  };
  // The History page's own actions; the keys it does not name do what they do everywhere.
  const historyKeyActions = {
    ...keyActions,
    next: () => store.stepHistory(historyShownRef.current, 1),
    previous: () => store.stepHistory(historyShownRef.current, -1),
    filter: () => historySearchRef.current?.focus(),
    openDetails: () => { if (store.state.historyTaskId) setHistoryDetailsOpen(true); },
  };
  const closeHistoryDetails = () => {
    setHistoryDetailsOpen(false);
    const taskId = store.state.historyTaskId;
    requestAnimationFrame(() => focusHistoryRow(taskId));
  };

  useEffect(() => {
    const onKey = (event) => {
      if (typing(event.target) || actionsOpen || newOpen || dialog) return;
      if (help) {
        if (event.key === 'Escape') setHelp(false);
        return;
      }
      const action = pageKeyAction(event, store.state.page);
      const actions = store.state.page === 'history' ? historyKeyActions : keyActions;
      if (action && actions[action]() !== false) event.preventDefault();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  });

  const pages = {
    tasks: () => html`<main class="panes">
      <${TaskList} store=${store} state=${state} rows=${rows} now=${now} filterRef=${filterRef}
        onOpen=${(id) => { store.select(id); setDetailsOpen(true); }} onMove=${move} onNew=${() => setNewOpen(true)} />
      <${Details} store=${store} state=${state} task=${selected} now=${now} onBack=${() => setDetailsOpen(false)}
        onActions=${() => setActionsOpen(true)} onQueue=${(queue) => store.openAutomations(queue)} />
    </main>`,
    history: () => html`<${History} store=${store} state=${state} shownRef=${historyShownRef} filterRef=${historySearchRef}
      onOpen=${() => setHistoryDetailsOpen(true)} onBack=${closeHistoryDetails} onClone=${openClone} />`,
    automations: () => html`<${Queues} store=${store} state=${state} onOpenTask=${openTask} />`,
    repositories: () => html`<${Repositories} store=${store} state=${state} />`,
    catalogue: () => html`<${Catalogue} store=${store} state=${state} />`,
    sets: () => html`<${CatalogSets} store=${store} />`,
    egress: () => html`<${TaskEgress} store=${store} />`,
  };

  return html`
    <div class=${`shell${(state.page === 'history' ? historyDetailsOpen : detailsOpen) ? ' details-open' : ''}`}>
      <${Header} state=${state} now=${now} onHelp=${() => setHelp(true)} onSignOut=${onSignOut} onDialog=${(kind) => setDialog({ kind })} />
      ${pages[state.page]()}
      <${Toast} notification=${state.notification} />
      ${help && html`<${Help} onClose=${() => setHelp(false)} />`}
      ${newOpen && html`<${NewTask} store=${store} clone=${cloneDraft} onClose=${closeNew}
        onCreated=${(id) => { closeNew(); store.select(id); }} />`}
      ${dialog?.kind === 'harness' && html`<${Harness} store=${store} onClose=${() => setDialog(null)} />`}
      ${dialog?.kind === 'limit' && html`<${Limit} store=${store} onClose=${() => setDialog(null)} />`}
      ${actionsOpen && selected && html`<${ActionPanel} store=${store} task=${selected} onClose=${() => setActionsOpen(false)} onClone=${openClone}
        onAnswer=${() => document.querySelector('.answer-panel input, .answer-panel textarea')?.focus()} />`}
    </div>`;
}
