// U10: history, repositories, the default harness and the task limit.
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
      <div class="dialog-head"><h2>${title}</h2><button class="icon" onClick=${onClose} aria-label="Zamknij">✕</button></div>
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
  return html`<${Page} title="Historia">
    <section>
      <h3>Zadania zarchiwizowane</h3>
      ${archived.loading && html`<p class="muted">wczytuję…</p>`}
      ${archived.error && html`<p class="role-problem">${archived.error}</p>`}
      ${!archived.loading && !tasks.length && html`<p class="muted">brak</p>`}
      <ul class="history-list">
        ${tasks.map((task) => html`<li key=${task.task_id}>
          <button class=${`action-item${task.task_id === chosen ? ' chosen' : ''}`} data-task-id=${task.task_id} onClick=${() => onOpen(task)}>
            <span class="action-label"><span class=${`role-${stateIcon(task).role}`}>${stateIcon(task).glyph}</span> ${titleOf(task)}</span>
            <span class="muted small-text">${shortIdentifier(task)} · ${task.workflow_id} v${task.workflow_version}${task.archive?.completed_at ? ` · ${new Date(task.archive.completed_at).toLocaleString('pl-PL')}` : ''}</span>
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
  ['id', true, 'identyfikator, np. narsor'],
  ['remote', true, 'adres git (https://, ssh://, git@host:ścieżka)'],
  ['name', false, null],
  ['provider', false, 'np. gitlab, github'],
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
    for (const [name, required] of REPO_FIELDS) if (required && !(texts[name] ?? '').trim()) found[name] = `Pole '${name}' jest wymagane.`;
    setProblems(found);
    if (Object.keys(found).length) return;
    const body = Object.fromEntries(REPO_FIELDS.map(([name]) => [name, (texts[name] ?? '').trim() || null]));
    try {
      const result = await store.mutate((client) => client.addRepository(body), { success: `repozytorium ${body.id} dodane`, failure: 'nie dodano' });
      if (result !== undefined) { setAdding(false); setTexts({}); reload(); }
    } catch { /* shown */ }
  };

  const remove = async (id) => {
    try {
      const result = await store.mutate((client) => client.removeRepository(id), { success: `repozytorium ${id} usunięte`, failure: 'nie usunięto' });
      if (result !== undefined) { setRemoving(null); reload(); }
    } catch { /* shown */ }
  };

  const repos = list.data?.repositories ?? [];
  return html`<${Page} title="Repozytoria">
    ${list.loading && html`<p class="muted">wczytuję…</p>`}
    ${list.error && html`<p class="role-problem">${list.error}</p>`}
    ${!list.loading && !repos.length && html`<p class="muted">brak zarejestrowanych repozytoriów</p>`}
    <ul class="history-list">
      ${repos.map((repo) => html`<li key=${repo.id} class="card">
        <div><strong>${repo.id}</strong>${repo.name && repo.name !== repo.id ? html` <span class="muted">${repo.name}</span>` : ''}
          <span class="muted small-text"> · ${repo.provider ?? ''}${repo.default_branch ? ` · ${repo.default_branch}` : ''}</span></div>
        <code class="small-text">${repo.remote}</code>
        ${repo.description && html`<span class="muted small-text">${repo.description}</span>`}
        <div class="buttons">${removing === repo.id
          ? html`<span class="role-problem small-text">Usunąć ${repo.id}?</span><button class="danger small" onClick=${() => remove(repo.id)}>Usuń</button><button class="small" onClick=${() => setRemoving(null)}>Anuluj</button>`
          : html`<button class="small" onClick=${() => setRemoving(repo.id)}>Usuń…</button>`}</div>
      </li>`)}
    </ul>
    ${(list.data?.unreadable ?? []).map((line) => html`<p class="role-attention small-text">nieczytelne: ${line}</p>`)}
    ${adding
      ? html`<form class="answer-form" onSubmit=${add}>
          ${REPO_FIELDS.map(([name, required, hint], i) => html`<${Field} id=${`repo-${i}`} name=${name} kind=${{ type: 'text', options: [] }}
            required=${required} description=${hint} problem=${problems[name]} value=${texts[name] ?? ''}
            onInput=${(text) => setTexts((old) => ({ ...old, [name]: text }))} />`)}
          <div class="buttons"><button type="submit" class="primary">Dodaj</button><button type="button" onClick=${() => setAdding(false)}>Anuluj</button></div>
        </form>`
      : html`<div class="buttons"><button class="primary" onClick=${() => setAdding(true)}>+ Dodaj repozytorium</button></div>`}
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
        { success: harness ? `domyślny harness: ${harness}` : 'harness z konfiguracji', failure: 'nie zmieniono harnessu' },
      );
      if (result !== undefined) { store.set({ harness: result, harnessPending: null }); onClose(); } else store.set({ harnessPending: null });
    } catch { store.set({ harnessPending: null }); }
  };
  if (!snapshot) return html`<${Dialog} title="Domyślny harness" onClose=${onClose}><p class="muted">brak danych z serwera</p></${Dialog}>`;
  const current = snapshot.override ?? null;
  return html`<${Dialog} title="Domyślny harness" onClose=${onClose}>
    <ul class="action-list">
      <li><button class=${`action-item${current === null ? ' chosen' : ''}`} onClick=${() => choose(null)}>
        <span class="action-label">domyślny z konfiguracji (${snapshot.configured})${current === null ? ' ✓' : ''}</span></button></li>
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
      const result = await store.mutate((client) => client.setConcurrencyLimit(limit), { success: `limit zadań: ${limit}`, failure: 'nie zmieniono limitu' });
      if (result !== undefined) reload();
    } catch { /* shown */ }
  };
  const data = view.data;
  return html`<${Dialog} title="Limit zadań" onClose=${onClose}>
    ${view.loading && !data && html`<p class="muted">wczytuję…</p>`}
    ${view.error && html`<p class="role-problem">${view.error}</p>`}
    ${data && html`
      <dl class="facts">
        <dt>limit</dt><dd><strong>${data.limit ?? 'bez limitu'}</strong></dd>
        <dt>zajęte sloty</dt><dd>${data.slots_held}</dd>
        ${data.overshoot > 0 && html`<dt>ponad limit</dt><dd class="role-attention">${data.overshoot}</dd>`}
        ${data.waiting_to_stop > 0 && html`<dt>czeka na zatrzymanie</dt><dd>${data.waiting_to_stop}</dd>`}
      </dl>
      <div class="buttons">
        <button disabled=${!data.limit || data.limit <= 1} onClick=${() => change(data.limit - 1)}>− 1</button>
        <button onClick=${() => change((data.limit ?? data.slots_held) + 1)}>+ 1</button>
      </div>
      <p class="muted small-text">Zmiana trwa do restartu serwera. Potem obowiązuje <code>max_concurrent_tasks</code> z konfiguracji.</p>`}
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
    <h3>Przebieg</h3>
    ${run.kind === 'steps'
      ? html`<${Progress} task=${task} timeline=${run.timeline} now=${new Date(task.as_of ?? Date.now())} readOnly />`
      : html`<p class=${run.kind === 'error' ? 'role-problem' : 'muted'}>${run.text}</p>`}
    <p class="muted small-text">Rozmowa, zdarzenia i dyrygent zostały usunięte razem ze storage przy archiwizacji.</p>
    <${Info} task=${task} />
  </${Dialog}>`;
}
