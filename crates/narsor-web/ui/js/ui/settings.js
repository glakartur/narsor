// History, repositories, the default harness and the task limit.
// History and repositories are pages (views of the header menu); the
// harness, the limit and an archived task are dialogs over the shell.

import { html, useEffect, useRef, useState } from '../lib.js';
import { shortIdentifier, stateIcon, titleOf } from '../model.js';
import { archivedRun } from '../text.js';
import { StatusRow, Workspaces } from './details.js';
import { Field } from './fields.js';
import { useRead } from './read.js';
import { Info } from './tabs/info.js';
import { Progress } from './tabs/progress.js';

export function Dialog({ title, onClose, children, wide = false }) {
  const ref = useRef(null);
  useEffect(() => { ref.current?.focus(); }, []);
  return html`<div class="overlay" onClick=${onClose}>
    <div class=${`dialog${wide ? ' wide-dialog' : ''}`} role="dialog" aria-modal="true" aria-label=${title} tabindex="-1" ref=${ref}
      onClick=${(event) => event.stopPropagation()}
      onKeyDown=${(event) => { if (event.key === 'Escape') { event.stopPropagation(); onClose(); } }}>
      <div class="dialog-head"><h2>${title}</h2><button class="icon" onClick=${onClose} aria-label="Close">✕</button></div>
      ${children}
    </div>
  </div>`;
}

/** A view page: a title over a body that scrolls. */
export function Page({ title, children }) {
  return html`<main class="view-page" aria-label=${title}>
    <section class="pane view-pane">
      <div class="pane-head"><h2 class="details-title">${title}</h2></div>
      <div class="view-body">${children}</div>
    </section>
  </main>`;
}

function useLoad(load, deps = []) {
  const [state, setState] = useState({ loading: true });
  const reload = () => {
    setState((old) => ({ ...old, loading: true }));
    load().then((data) => setState({ data }), (error) => setState({ error: error.message }));
  };
  useEffect(reload, deps);
  return [state, reload];
}

// ---------------------------------------------------------------------------

/**
 * The archived tasks. The last one opened (`state.historyTaskId`) stays
 * marked and takes the focus, so the page comes back where it was left.
 */
export function History({ store, state, onOpen }) {
  const api = store.api;
  const [archived] = useLoad(() => api.tasks(true));
  const tasks = archived.data?.tasks ?? [];
  const chosen = state.historyTaskId;
  useEffect(() => { if (archived.data) focusHistoryItem(chosen); }, [archived.data]);
  return html`<${Page} title="History">
    <section>
      <h3>Archived tasks</h3>
      ${archived.loading && html`<p class="muted">loading…</p>`}
      ${archived.error && html`<p class="role-problem">${archived.error}</p>`}
      ${!archived.loading && !tasks.length && html`<p class="muted">none</p>`}
      <ul class="history-list">
        ${tasks.map((task) => html`<li key=${task.task_id}>
          <button class=${`action-item${task.task_id === chosen ? ' chosen' : ''}`} data-task-id=${task.task_id} onClick=${() => onOpen(task)}>
            <span class="action-label"><span class=${`role-${stateIcon(task).role}`}>${stateIcon(task).glyph}</span> ${titleOf(task)}</span>
            <span class="muted small-text">${shortIdentifier(task)} · ${task.workflow_id} v${task.workflow_version}${task.archive?.completed_at ? ` · ${new Date(task.archive.completed_at).toLocaleString('en-GB')}` : ''}</span>
          </button></li>`)}
      </ul>
    </section>
  </${Page}>`;
}

/** Moves the focus to the history row of `taskId`, when it is shown. */
export function focusHistoryItem(taskId) {
  if (!taskId) return;
  const rows = document.querySelectorAll('.history-list [data-task-id]');
  [...rows].find((row) => row.dataset.taskId === taskId)?.focus();
}

// ---------------------------------------------------------------------------

const REPO_FIELDS = [
  ['id', true, 'identifier, for example narsor'],
  ['remote', true, 'git address (https://, ssh://, git@host:path)'],
  ['name', false, null],
  ['provider', false, 'for example gitlab, github'],
  ['default_branch', false, null],
  ['description', false, null],
];

export function Repositories({ store }) {
  const api = store.api;
  const [list, reload] = useLoad(() => api.repositories());
  const [adding, setAdding] = useState(false);
  const [texts, setTexts] = useState({});
  const [problems, setProblems] = useState({});
  const [removing, setRemoving] = useState(null);

  const add = async (event) => {
    event.preventDefault();
    const found = {};
    for (const [name, required] of REPO_FIELDS) if (required && !(texts[name] ?? '').trim()) found[name] = `Field '${name}' is required.`;
    setProblems(found);
    if (Object.keys(found).length) return;
    const body = Object.fromEntries(REPO_FIELDS.map(([name]) => [name, (texts[name] ?? '').trim() || null]));
    try {
      const result = await store.mutate((client) => client.addRepository(body), { success: `repository ${body.id} added`, failure: 'not added' });
      if (result !== undefined) { setAdding(false); setTexts({}); reload(); }
    } catch { /* shown */ }
  };

  const remove = async (id) => {
    try {
      const result = await store.mutate((client) => client.removeRepository(id), { success: `repository ${id} removed`, failure: 'not removed' });
      if (result !== undefined) { setRemoving(null); reload(); }
    } catch { /* shown */ }
  };

  const repos = list.data?.repositories ?? [];
  return html`<${Page} title="Repositories">
    ${list.loading && html`<p class="muted">loading…</p>`}
    ${list.error && html`<p class="role-problem">${list.error}</p>`}
    ${!list.loading && !repos.length && html`<p class="muted">no registered repositories</p>`}
    <ul class="history-list">
      ${repos.map((repo) => html`<li key=${repo.id} class="card">
        <div><strong>${repo.id}</strong>${repo.name && repo.name !== repo.id ? html` <span class="muted">${repo.name}</span>` : ''}
          <span class="muted small-text"> · ${repo.provider ?? ''}${repo.default_branch ? ` · ${repo.default_branch}` : ''}</span></div>
        <code class="small-text">${repo.remote}</code>
        ${repo.description && html`<span class="muted small-text">${repo.description}</span>`}
        <div class="buttons">${removing === repo.id
          ? html`<span class="role-problem small-text">Remove ${repo.id}?</span><button class="danger small" onClick=${() => remove(repo.id)}>Remove</button><button class="small" onClick=${() => setRemoving(null)}>Cancel</button>`
          : html`<button class="small" onClick=${() => setRemoving(repo.id)}>Remove…</button>`}</div>
      </li>`)}
    </ul>
    ${(list.data?.unreadable ?? []).map((line) => html`<p class="role-attention small-text">unreadable: ${line}</p>`)}
    ${adding
      ? html`<form class="answer-form" onSubmit=${add}>
          ${REPO_FIELDS.map(([name, required, hint], i) => html`<${Field} id=${`repo-${i}`} name=${name} kind=${{ type: 'text', options: [] }}
            required=${required} description=${hint} problem=${problems[name]} value=${texts[name] ?? ''}
            onInput=${(text) => setTexts((old) => ({ ...old, [name]: text }))} />`)}
          <div class="buttons"><button type="submit" class="primary">Add</button><button type="button" onClick=${() => setAdding(false)}>Cancel</button></div>
        </form>`
      : html`<div class="buttons"><button class="primary" onClick=${() => setAdding(true)}>+ Add repository</button></div>`}
  </${Page}>`;
}

// ---------------------------------------------------------------------------

export function Harness({ store, onClose }) {
  const snapshot = store.state.harness;
  const choose = async (harness) => {
    store.set({ harnessPending: harness ?? `${snapshot?.configured ?? ''}` });
    try {
      const result = await store.mutate(
        (client) => (harness ? client.setHarness(harness) : client.clearHarness()),
        { success: harness ? `default harness: ${harness}` : 'harness from the configuration', failure: 'harness not changed' },
      );
      if (result !== undefined) { store.set({ harness: result, harnessPending: null }); onClose(); } else store.set({ harnessPending: null });
    } catch { store.set({ harnessPending: null }); }
  };
  if (!snapshot) return html`<${Dialog} title="Default harness" onClose=${onClose}><p class="muted">no data from the server</p></${Dialog}>`;
  const current = snapshot.override ?? null;
  return html`<${Dialog} title="Default harness" onClose=${onClose}>
    <ul class="action-list">
      <li><button class=${`action-item${current === null ? ' chosen' : ''}`} onClick=${() => choose(null)}>
        <span class="action-label">default from the configuration (${snapshot.configured})${current === null ? ' ✓' : ''}</span></button></li>
      ${(snapshot.supported ?? []).map((harness) => html`<li><button class=${`action-item${current === harness ? ' chosen' : ''}`} onClick=${() => choose(harness)}>
        <span class="action-label">${harness}${current === harness ? ' ✓' : ''}</span></button></li>`)}
    </ul>
  </${Dialog}>`;
}

// ---------------------------------------------------------------------------

export function Limit({ store, onClose }) {
  const api = store.api;
  const [view, reload] = useLoad(() => api.concurrencyLimit());
  const change = async (limit) => {
    try {
      const result = await store.mutate((client) => client.setConcurrencyLimit(limit), { success: `task limit: ${limit}`, failure: 'limit not changed' });
      if (result !== undefined) reload();
    } catch { /* shown */ }
  };
  const data = view.data;
  return html`<${Dialog} title="Task limit" onClose=${onClose}>
    ${view.loading && !data && html`<p class="muted">loading…</p>`}
    ${view.error && html`<p class="role-problem">${view.error}</p>`}
    ${data && html`
      <dl class="facts">
        <dt>limit</dt><dd><strong>${data.limit ?? 'no limit'}</strong></dd>
        <dt>slots in use</dt><dd>${data.slots_held}</dd>
        ${data.overshoot > 0 && html`<dt>over the limit</dt><dd class="role-attention">${data.overshoot}</dd>`}
        ${data.waiting_to_stop > 0 && html`<dt>waiting to stop</dt><dd>${data.waiting_to_stop}</dd>`}
      </dl>
      <div class="buttons">
        <button disabled=${!data.limit || data.limit <= 1} onClick=${() => change(data.limit - 1)}>− 1</button>
        <button onClick=${() => change((data.limit ?? data.slots_held) + 1)}>+ 1</button>
      </div>
      <p class="muted small-text">The change lasts until the server restarts. After that, <code>max_concurrent_tasks</code> from the configuration applies.</p>`}
  </${Dialog}>`;
}

/**
 * An archived task: its header and the step rows of its run, frozen at
 * archive. The conversation, the events and the conductor went with the
 * storage, so the steps do not open.
 */
export function ArchivedTask({ store, task, onClose }) {
  const read = useRead((signal) => store.api.timeline(task.task_id, signal), task.task_id);
  const run = archivedRun(read);
  return html`<${Dialog} title=${titleOf(task)} onClose=${onClose} wide>
    <div class="details-meta">
      <${Workspaces} task=${task} />
      <${StatusRow} task=${task} parts=${[{ text: `${task.workflow_id} v${task.workflow_version}`, role: 'done' }]} />
      ${run.usage && html`<div class="usage-row muted mono">${run.usage}</div>`}
    </div>
    <h3>Run</h3>
    ${run.kind === 'steps'
      ? html`<${Progress} task=${task} timeline=${run.timeline} now=${new Date(task.as_of ?? Date.now())} readOnly />`
      : html`<p class=${run.kind === 'error' ? 'role-problem' : 'muted'}>${run.text}</p>`}
    <p class="muted small-text">The conversation, the events and the conductor were removed with the storage when the task was archived.</p>
    <${Info} task=${task} />
  </${Dialog}>`;
}
