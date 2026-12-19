// The catalog sets page: the shared catalog sets of the instance, as
// `narsor-cli catalog-set list` shows them (the commit of each copy, its
// last update and its problems), "Update now" for all sets or one set (a git
// fetch), and "Check now" (the server reads `catalog-sets.yaml` at once
// instead of at its next check, every 15 minutes).
// The server does not wait for an update: it answers at once with the sets
// `requested` or `updating`, and the page reads the list again every 2 s
// until no set is. Only the owner can use it. Everything a set file or a
// fetch supplied is shown as text.

import { html, useEffect, useState } from '../lib.js';
import { dateTime } from '../text.js';
import { ReadState, Spinner, useLoaded } from './read.js';

/** How often the page reads the list while a set waits for or runs its update. */
export const SETS_POLL_MS = 2000;

/** Whether a set of `list` waits for its update or runs it. */
export function updatePending(list) {
  return (list?.sets ?? []).some((set) => set.requested || set.updating);
}

/** The first 12 characters of a commit id; `—` without a copy. */
export function shortCommit(commit) {
  return commit ? String(commit).slice(0, 12) : '—';
}

/** The state of one set with its role (the color). */
export function setState(set) {
  if (set.updating) return { text: 'updating', role: 'live' };
  if (set.requested) return { text: 'update requested', role: 'attention' };
  if (set.problems?.length) return { text: 'problem', role: 'problem' };
  if (set.commit) return { text: 'up to date', role: 'done' };
  return { text: 'no copy', role: 'muted' };
}

/** The page: reads the list, polls while an update waits or runs. */
export function CatalogSets({ store }) {
  const [tick, setTick] = useState(0);
  const [read, setRead] = useLoaded(() => store.api.catalogSets(), tick);
  useEffect(() => {
    if (read.loading || !updatePending(read.data)) return undefined;
    const timer = setTimeout(() => setTick((value) => value + 1), SETS_POLL_MS);
    return () => clearTimeout(timer);
  }, [read]);

  const update = async (prefix) => {
    try {
      const data = await store.mutate((api) => api.updateCatalogSets(prefix), {
        success: prefix ? `update of ${prefix} requested` : 'update of all sets requested',
        failure: 'update not requested',
      });
      if (data) setRead({ data, error: null, loading: false });
    } catch { /* shown */ }
  };

  const check = async () => {
    try {
      const data = await store.mutate((api) => api.checkCatalogSets(), {
        success: 'check of catalog-sets.yaml requested',
        failure: 'check not requested',
      });
      if (data) setRead({ data, error: null, loading: false });
      // The check runs after the answer: read the list again to show its result.
      setTimeout(() => setTick((value) => value + 1), SETS_POLL_MS);
    } catch { /* shown */ }
  };

  return html`<main class="view-page" aria-label="Catalog sets">
    <section class="pane view-pane">
      <div class="pane-head">
        <h2 class="details-title">Catalog sets<${Spinner} read=${read} /></h2>
      </div>
      <div class="view-body">
        <${ReadState} read=${read} />
        ${read.data && html`<${SetList} list=${read.data} onUpdate=${update} onCheck=${check} />`}
      </div>
    </section>
  </main>`;
}

/** The sets with their copy, updates and problems, and the problems of the registration file. */
export function SetList({ list, onUpdate, onCheck }) {
  const sets = list.sets ?? [];
  const problems = list.problems ?? [];
  return html`
    <div class="observer-head">
      <button disabled=${!sets.length || updatePending(list)} onClick=${() => onUpdate(null)}
        aria-label="Update all sets now">Update now</button>
      <span class="muted small-text">fetches every set from git again; the page shows a set as updating until the update ends</span>
    </div>
    <div class="observer-head">
      <button onClick=${() => onCheck()} aria-label="Check catalog-sets.yaml now">Check now</button>
      <span class="muted small-text">reads catalog-sets.yaml at once instead of at the next check (every 15 minutes); fetches only a new or changed set</span>
    </div>
    ${!sets.length && html`<p class="empty">no catalog sets are registered. Register them in <code>catalog-sets.yaml</code> in the catalogue.</p>`}
    ${sets.map((set) => html`<${SetCard} key=${set.prefix} set=${set} onUpdate=${onUpdate} />`)}
    ${problems.length > 0 && html`<h3 class="role-problem">Problems of catalog-sets.yaml (${problems.length})</h3>
      <ul class="entry-observers">
        ${problems.map((problem) => html`<li key=${problem} class="role-problem">${problem}</li>`)}
      </ul>`}`;
}

function SetCard({ set, onUpdate }) {
  const state = setState(set);
  const problems = set.problems ?? [];
  return html`<article class="card observer-card" aria-label=${`Catalog set ${set.prefix}`}>
    <div class="observer-head">
      <strong class="mono">${set.prefix}</strong>
      ${set.name && html`<span>${set.name}</span>`}
      <span class=${state.role === 'muted' ? 'muted' : `role-${state.role}`}>${state.text}</span>
      <button class="small" disabled=${set.requested || set.updating} onClick=${() => onUpdate(set.prefix)}
        aria-label=${`Update ${set.prefix} now`}>Update now</button>
    </div>
    ${set.description && html`<p class="muted small-text">${set.description}</p>`}
    <dl class="facts compact">
      <dt>url</dt><dd class="mono">${set.url}</dd>
      <dt>ref</dt><dd class="mono">${set.ref ?? 'the default branch'}</dd>
      <dt>commit</dt><dd class="mono" title=${set.commit ?? ''}>${shortCommit(set.commit)}</dd>
      <dt>last update</dt><dd>${set.updated_at ? dateTime(set.updated_at) : 'never updated'}</dd>
      ${set.last_attempt_at && html`<dt>last attempt</dt><dd>${dateTime(set.last_attempt_at)}</dd>`}
      ${set.next_attempt_at && html`<dt>next attempt</dt><dd>${dateTime(set.next_attempt_at)}</dd>`}
    </dl>
    ${problems.length > 0 && html`<ul class="entry-observers">
      ${problems.map((problem) => html`<li key=${problem} class="role-problem">${problem}</li>`)}
    </ul>`}
  </article>`;
}
