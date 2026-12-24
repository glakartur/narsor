// The catalog sets page: the sets of the approved catalogue, each with the
// commit that the instance uses. New versions come with an approval, on the
// Catalogue page. What a set supplied is shown as text.

import { html } from '../lib.js';
import { ReadState, Spinner, useLoaded } from './read.js';

export function CatalogSets({ store }) {
  const [read] = useLoaded(() => store.api.approvedCatalogue(), 'once');
  return html`<main class="view-page" aria-label="Catalog sets">
    <section class="pane view-pane">
      <div class="pane-head">
        <h2 class="details-title">Catalog sets<${Spinner} read=${read} /></h2>
      </div>
      <div class="view-body">
        <${ReadState} read=${read} />
        ${read.data && html`<${SetList} sets=${read.data.active?.content.sets ?? {}} />`}
      </div>
    </section>
  </main>`;
}

/** The sets by their prefix. */
export function SetList({ sets }) {
  const entries = Object.entries(sets);
  return html`
    <p class="muted small-text">The sets of the approved catalogue. The <a href="#/catalogue">Catalogue</a> page shows and approves new versions.</p>
    ${!entries.length && html`<p class="empty">the approved catalogue has no catalog sets. Register them in <code>catalog-sets.yaml</code> in your catalogue folder.</p>`}
    ${entries.map(([prefix, set]) => html`<article key=${prefix} class="card" aria-label=${`Catalog set ${prefix}`}>
      <strong class="mono">${prefix}</strong>
      <dl class="facts compact">
        <dt>repository</dt><dd class="mono">${set.repository}</dd>
        <dt>ref</dt><dd class="mono">${set.ref ?? 'the default branch'}</dd>
        <dt>commit</dt><dd class="mono">${set.commit}</dd>
      </dl>
    </article>`)}`;
}
