// The task egress page: whether the filter is on, the owner's own entries,
// the read-only entries of the catalog sets, and the blocked attempts of the
// instance. A change sends the complete own settings with the revision that
// was read; the server checks each entry and refuses a stale revision.

import { html, useState } from '../lib.js';
import { refusalReason } from '../store.js';
import { Page } from './settings.js';
import { ReadState, Spinner, useLoaded } from './read.js';

/** The `code` of the `409` for a change based on a stale revision. */
const REVISION_CONFLICT = 'revision_conflict';
/** The `code` of the `400` for an entry that breaks the rules. */
const INVALID_ENTRY = 'invalid_egress_entry';

export const LOCAL_NOTICE = 'The egress filter applies only to tasks on Kubernetes.';

const KIND_TEXT = { dns: 'DNS', tls: 'TLS', http: 'HTTP', tcp: 'TCP' };

/**
 * The wire form of a shorthand entry: `host[:port,port]` gives
 * `{host, ports?}`, `cidr:port,port` gives `{cidr, ports}`. Returns
 * `{entry}` or `{problem}`. Only the shape is read here: the server checks
 * the host, the CIDR and the ports and names what is wrong.
 */
export function parseEntry(text) {
  const shorthand = String(text ?? '').trim();
  if (!shorthand) return { problem: 'Write a host or a CIDR, for example api.example.com or 10.2.0.0/16:5432.' };
  const at = shorthand.indexOf(':');
  const target = at < 0 ? shorthand : shorthand.slice(0, at);
  const key = target.includes('/') ? 'cidr' : 'host';
  if (at < 0) return { entry: { [key]: target } };
  const ports = shorthand.slice(at + 1).split(',').map((port) => port.trim());
  if (ports.some((port) => !/^\d{1,5}$/.test(port))) {
    return { problem: `The ports of ${shorthand} must be numbers with commas between them, for example ${target}:22,2222.` };
  }
  return { entry: { [key]: target, ports: ports.map(Number) } };
}

/** An entry in the shorthand form. */
export function entryText(entry) {
  const target = entry.host ?? entry.cidr ?? '';
  return entry.ports?.length ? `${target}:${entry.ports.join(',')}` : target;
}

/**
 * Sends the own settings of `view` changed by `patch`, with the revision of
 * `view`. Returns `{saved}` with the new view, `{reload: true}` when the
 * settings changed in another place, `{problem}` with the server's reason
 * for an invalid entry, or `{}` when the change was not sent or failed
 * otherwise (the notification says why).
 */
export async function saveEgress(store, view, patch, texts) {
  const request = { enabled: view.enabled, own_entries: view.own_entries, revision: view.revision, ...patch };
  try {
    const saved = await store.mutate((client) => client.setTaskEgress(request), texts);
    return saved === undefined ? {} : { saved };
  } catch (error) {
    if (error?.code === REVISION_CONFLICT) {
      store.notify('warning', 'The egress settings changed in another place. The page shows them again: make your change again.');
      return { reload: true };
    }
    if (error?.code === INVALID_ENTRY) return { problem: refusalReason(error) };
    return {};
  }
}

/** Adds the shorthand entry `text` to the own entries of `view`. */
export function addOwnEntry(store, view, text) {
  const { entry, problem } = parseEntry(text);
  if (problem) return Promise.resolve({ problem });
  return saveEgress(store, view, { own_entries: [...view.own_entries, entry] }, {
    success: `egress entry ${entryText(entry)} added`, failure: 'entry not added',
  });
}

/** Removes the own entry at `index` of `view`. */
export function removeOwnEntry(store, view, index) {
  const entry = view.own_entries[index];
  return saveEgress(store, view, { own_entries: view.own_entries.filter((_, at) => at !== index) }, {
    success: `egress entry ${entryText(entry)} removed`, failure: 'entry not removed',
  });
}

/** Turns the filter on or off for tasks started after the change. */
export function setEnabled(store, view, enabled) {
  return saveEgress(store, view, { enabled }, {
    success: `egress filter ${enabled ? 'on' : 'off'} for new tasks`, failure: 'filter not changed',
  });
}

/** A host without ports allows port 443 only. */
function portNote(entry) {
  return entry.host && !entry.ports?.length ? html` <span class="muted small-text">port 443</span>` : '';
}

function when(at) {
  return new Date(at).toLocaleString('en-GB');
}

/**
 * The blocked attempts, one row per merged record. `withTask` adds the
 * column of the task (the instance's list; a task's own list has none).
 */
export function AttemptTable({ records, withTask = false }) {
  if (!records.length) return html`<p class="muted small-text">no blocked attempts in the last 7 days</p>`;
  return html`<div class="table-scroll"><table class="event-table egress-table">
    <thead><tr>${withTask && html`<th>task</th>`}<th>target</th><th class="num">port</th><th>check</th><th class="num">count</th><th>last time</th></tr></thead>
    <tbody>${records.map((record) => html`<tr key=${`${record.task}:${record.target}:${record.port}:${record.kind}`}>
      ${withTask && html`<td class="mono"><a href=${`#/task/${encodeURIComponent(record.task)}/info`}>${record.task}</a></td>`}
      <td class="mono egress-target">${record.target}</td>
      <td class="num">${record.port}</td>
      <td>${KIND_TEXT[record.kind] ?? record.kind}</td>
      <td class="num">${record.count}</td>
      <td title=${`first ${when(record.first_at)}`}>${when(record.last_at)}</td>
    </tr>`)}</tbody>
  </table></div>`;
}

/**
 * The settings of `view`. Set entries have no controls: they change only
 * with a catalogue approval. When the filter is required, the toggle is
 * disabled and says so.
 */
export function EgressSettings({
  view, busy, text = '', problem = null, removing = null,
  onInput = () => {}, onAdd, onToggle, onAskRemove = () => {}, onRemove, onCancelRemove = () => {},
}) {
  const on = view.effective_enabled;
  return html`
    ${view.applies_to === 'local' && html`<p class="role-attention">${LOCAL_NOTICE}</p>`}
    <dl class="facts compact">
      <dt>filter</dt><dd><strong>${on ? 'on' : 'off'}</strong>${view.required ? html` <span class="muted">· required by the platform administrator</span>` : ''}</dd>
    </dl>
    <div class="buttons">
      <button id="egress-toggle" disabled=${view.required || busy} onClick=${() => onToggle(!view.enabled)}>
        ${view.required ? 'required' : view.enabled ? 'Turn off' : 'Turn on'}</button>
    </div>
    <p class="muted small-text">On or off applies to tasks started after the change. A change of the entries reaches running tasks within 2 minutes.</p>

    <h3>Own entries</h3>
    ${!view.own_entries.length && html`<p class="muted small-text">no own entries: tasks reach only the hosts of the catalog sets below</p>`}
    <ul class="history-list">
      ${view.own_entries.map((entry, index) => html`<li key=${`own:${index}:${entryText(entry)}`} class="card egress-entry">
        <span><code class="egress-target">${entryText(entry)}</code>${portNote(entry)}</span>
        <div class="buttons">${removing === index
          ? html`<span class="role-problem small-text">Remove ${entryText(entry)}?</span><button class="danger small" disabled=${busy} onClick=${() => onRemove(index)}>Remove</button><button class="small" onClick=${onCancelRemove}>Cancel</button>`
          : html`<button class="small" disabled=${busy} onClick=${() => onAskRemove(index)}>Remove…</button>`}</div>
      </li>`)}
    </ul>
    <form class="answer-form egress-add" onSubmit=${onAdd}>
      <div class="field">
        <label for="egress-entry">New entry</label>
        <input id="egress-entry" type="text" spellcheck="false" autocomplete="off" value=${text}
          aria-invalid=${problem ? 'true' : undefined} aria-describedby="egress-entry-help"
          onInput=${(event) => onInput(event.currentTarget.value)} />
        <div id="egress-entry-help" class="field-help">${problem
          ? html`<span class="role-problem">${problem}</span>`
          : html`<span class="muted">host[:port,port] or cidr:port,port, for example api.example.com, git.internal.example:22, *.registry.example.org or 10.2.0.0/16:5432</span>`}</div>
      </div>
      <div class="buttons"><button type="submit" class="primary" disabled=${busy}>Add</button></div>
    </form>

    <h3>Entries of catalog sets</h3>
    <p class="muted small-text">Read-only: they change with a catalogue approval.</p>
    ${!view.set_entries.length && html`<p class="muted small-text">the approved catalogue's sets have no entries</p>`}
    <ul class="history-list">
      ${view.set_entries.map((item, index) => html`<li key=${`set:${index}`} class="card egress-entry">
        <span><strong class="mono">${item.set}</strong> <code class="egress-target">${entryText(item.entry)}</code>${portNote(item.entry)}</span>
      </li>`)}
    </ul>`;
}

/** The page: the settings and the blocked attempts of the instance. */
export function TaskEgress({ store }) {
  const api = store.api;
  const [reads, setReads] = useState(0);
  const [read, setRead] = useLoaded(() => api.taskEgress(), reads);
  const [attempts] = useLoaded(() => api.taskEgressAttempts(), reads);
  const [text, setText] = useState('');
  const [problem, setProblem] = useState(null);
  const [removing, setRemoving] = useState(null);
  const [busy, setBusy] = useState(false);

  const run = async (change) => {
    setBusy(true);
    try {
      const result = await change();
      if (result.saved) setRead({ data: result.saved, error: null, loading: false });
      if (result.saved || result.reload) setRemoving(null);
      if (result.reload) setReads((count) => count + 1);
      setProblem(result.problem ?? null);
      return result;
    } finally {
      setBusy(false);
    }
  };

  const view = read.data;
  return html`<${Page} title="Task egress">
    <p class="muted small-text">The hosts that tasks on Kubernetes may reach. Tasks reach your own entries and the entries of the catalog sets.
      <${Spinner} read=${read} /></p>
    <${ReadState} read=${read} />
    ${view && html`<${EgressSettings} view=${view} busy=${busy} text=${text} problem=${problem} removing=${removing}
      onInput=${(value) => { setText(value); setProblem(null); }}
      onAdd=${async (event) => { event.preventDefault(); if ((await run(() => addOwnEntry(store, view, text))).saved) setText(''); }}
      onToggle=${(enabled) => run(() => setEnabled(store, view, enabled))}
      onAskRemove=${setRemoving} onCancelRemove=${() => setRemoving(null)}
      onRemove=${(index) => run(() => removeOwnEntry(store, view, index))} />`}
    <h3>Blocked attempts<${Spinner} read=${attempts} /></h3>
    <${ReadState} read=${attempts} />
    ${attempts.data && html`<${AttemptTable} records=${attempts.data.records} withTask=${true} />`}
  </${Page}>`;
}
