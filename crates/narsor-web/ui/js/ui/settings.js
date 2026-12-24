// Repositories, the default harness and the task limit. Repositories is a
// page (a view of the header menu); the harness and the limit are dialogs
// over the shell. History is its own page (`history.js`).

import { html, useEffect, useRef, useState } from '../lib.js';
import { Field } from './fields.js';
import { useLoad } from './read.js';
import { catalogueOf, change } from '../catalogue.js';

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

// ---------------------------------------------------------------------------

const REPO_FIELDS = [
  ['id', true, 'identifier, for example narsor'],
  ['remote', true, 'git address (https://, ssh://, git@host:path)'],
  ['name', false, null],
  ['provider', false, 'for example gitlab, github'],
  ['default_branch', false, null],
  ['description', false, null],
];

/**
 * The approved repositories. Adding and removing one edits the owner's folder
 * on this computer, so without a folder here both are not offered.
 */
export function Repositories({ store, state }) {
  const api = store.api;
  const { overview, busy } = catalogueOf(state);
  const hasFolder = overview?.has_folder === true;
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
    const added = await change(store, (client) => client.addRepository(body), {
      success: `repository ${body.id} added to your folder: approve the change on the Catalogue page`, failure: 'not added',
    });
    if (added !== undefined) { setAdding(false); setTexts({}); reload(); }
  };

  const remove = async (id) => {
    const removed = await change(store, (client) => client.removeRepository(id), {
      success: `repository ${id} removed from your folder: approve the change on the Catalogue page`, failure: 'not removed',
    });
    if (removed !== undefined) { setRemoving(null); reload(); }
  };

  const repos = list.data?.repositories ?? [];
  return html`<${Page} title="Repositories">
    <p class="muted small-text">The repositories of the approved catalogue. ${hasFolder
      ? html`Adding or removing one changes your folder; the instance uses the change after an approval on the <a href="#/catalogue">Catalogue</a> page.`
      : 'They change with an approval from the computer that has the catalogue folder.'}</p>
    ${list.loading && html`<p class="muted">loading…</p>`}
    ${list.error && html`<p class="role-problem">${list.error}</p>`}
    ${!list.loading && !repos.length && html`<p class="muted">no registered repositories</p>`}
    <ul class="history-list">
      ${repos.map((repo) => html`<li key=${repo.id} class="card">
        <div><strong>${repo.id}</strong>${repo.name && repo.name !== repo.id ? html` <span class="muted">${repo.name}</span>` : ''}
          <span class="muted small-text"> · ${repo.provider ?? ''}${repo.default_branch ? ` · ${repo.default_branch}` : ''}</span></div>
        <code class="small-text">${repo.remote}</code>
        ${repo.description && html`<span class="muted small-text">${repo.description}</span>`}
        ${hasFolder && !repo.id.includes('/') && html`<div class="buttons">${removing === repo.id
          ? html`<span class="role-problem small-text">Remove ${repo.id}?</span><button class="danger small" disabled=${busy} onClick=${() => remove(repo.id)}>Remove</button><button class="small" onClick=${() => setRemoving(null)}>Cancel</button>`
          : html`<button class="small" onClick=${() => setRemoving(repo.id)}>Remove…</button>`}</div>`}
      </li>`)}
    </ul>
    ${(list.data?.unreadable ?? []).map((line) => html`<p class="role-attention small-text">unreadable: ${line}</p>`)}
    ${hasFolder && (adding
      ? html`<form class="answer-form" onSubmit=${add}>
          ${REPO_FIELDS.map(([name, required, hint], i) => html`<${Field} id=${`repo-${i}`} name=${name} kind=${{ type: 'text', options: [] }}
            required=${required} description=${hint} problem=${problems[name]} value=${texts[name] ?? ''}
            onInput=${(text) => setTexts((old) => ({ ...old, [name]: text }))} />`)}
          <div class="buttons"><button type="submit" class="primary" disabled=${busy}>Add</button><button type="button" onClick=${() => setAdding(false)}>Cancel</button></div>
        </form>`
      : html`<div class="buttons"><button class="primary" onClick=${() => setAdding(true)}>+ Add repository</button></div>`)}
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
