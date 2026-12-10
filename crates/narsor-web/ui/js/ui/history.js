// The History page: the archived tasks as a table (search, sortable
// columns) beside the details of the selected one (header, run summary,
// step timeline, *Info*). The selection is in the address
// (`#/history/<id>`); the page keys (`keys.js`) move it over the shown rows.
// The logic is in `../history.js`; this file only draws it.
//
// On a narrow screen one pane shows at a time, as on the Tasks page: the
// shell's `details-open` class shows the details, *Back* the table.

import { html, useEffect, useMemo, useRef, useState } from '../lib.js';
import {
  DEFAULT_SORT, historyRow, runSummary, shownHistoryRows, spanText, summaryText, timelineLayout, toggleSort,
} from '../history.js';
import { archivedRun, positionRole } from '../text.js';
import { StatusRow, Workspaces } from './details.js';
import { useRead } from './read.js';
import { Info } from './tabs/info.js';

const NARROW = '(max-width: 900px)';

const COLUMNS = [
  ['ticket', 'Ticket'],
  ['name', 'Name'],
  ['workflow', 'Workflow'],
  ['outcome', 'Outcome'],
  ['start', 'Start'],
  ['end', 'End'],
  ['duration', 'Duration'],
  ['cost', 'Cost'],
];

const dateText = (ms) => (ms === null ? '—' : new Date(ms).toLocaleString('en-GB'));

/** Moves the focus to the table row of `taskId`, when it is shown. */
export function focusHistoryRow(taskId) {
  if (!taskId) return;
  const rows = document.querySelectorAll('.history-table [data-task-id]');
  [...rows].find((row) => row.dataset.taskId === taskId)?.focus();
}

function useArchive(api) {
  const [state, setState] = useState({ loading: true, data: null, error: null });
  const load = () => {
    setState((old) => ({ ...old, loading: true, error: null }));
    api.tasks(true).then(
      (data) => setState({ loading: false, data, error: null }),
      (error) => setState({ loading: false, data: null, error: error.message || String(error) }),
    );
  };
  useEffect(load, []);
  return [state, load];
}

function SortHeader({ column, label, sort, onSort }) {
  const active = sort.key === column;
  const direction = active ? (sort.direction === 'asc' ? 'ascending' : 'descending') : 'none';
  return html`<th scope="col" aria-sort=${direction} class=${`col-${column}`}>
    <button class="sort-button" onClick=${() => onSort(column)}>
      ${label}<span class="sort-mark" aria-hidden="true">${active ? (sort.direction === 'asc' ? ' ▲' : ' ▼') : ''}</span>
    </button>
  </th>`;
}

function Row({ row, selected, focusable, onSelect }) {
  return html`<tr data-task-id=${row.taskId} aria-selected=${selected} tabindex=${focusable ? 0 : -1}
    class=${`history-row${selected ? ' selected' : ''}`} onClick=${() => onSelect(row.taskId)}>
    <td class="col-ticket mono">${row.ticket}</td>
    <td class="col-name" title=${row.name}>${row.name}</td>
    <td class="col-workflow" title=${row.workflowText}>${row.workflowText}</td>
    <td class="col-outcome" title=${row.outcomeDetail ?? undefined}>${row.outcomeText}</td>
    <td class="col-start">${dateText(row.start)}</td>
    <td class="col-end">${dateText(row.end)}</td>
    <td class="col-duration num">${row.durationText}</td>
    <td class="col-cost num" title=${row.costSplit ?? undefined}>${row.costText}</td>
  </tr>`;
}

function HistoryTable({ archive, onRetry, rows, total, query, onQuery, sort, onSort, selectedId, filterRef, onSelect }) {
  let body;
  if (archive.loading && !archive.data) body = html`<p class="empty">loading…</p>`;
  else if (archive.error) {
    body = html`<div class="empty"><p class="role-problem">${archive.error}</p><button onClick=${onRetry}>Retry</button></div>`;
  } else if (!total) body = html`<p class="empty">no archived tasks</p>`;
  else if (!rows.length) body = html`<p class="empty">no task matches</p>`;
  else {
    const anySelected = rows.some((row) => row.taskId === selectedId);
    body = html`<div class="history-scroll">
      <table class="history-table" role="grid" aria-readonly="true" aria-label="Archived tasks">
        <thead><tr>${COLUMNS.map(([column, label]) => html`<${SortHeader} column=${column} label=${label} sort=${sort} onSort=${onSort} />`)}</tr></thead>
        <tbody>
          ${rows.map((row, index) => html`<${Row} key=${row.taskId} row=${row} selected=${row.taskId === selectedId}
            focusable=${anySelected ? row.taskId === selectedId : index === 0} onSelect=${onSelect} />`)}
        </tbody>
      </table>
    </div>`;
  }
  return html`<section class="pane list-pane history-list-pane" aria-label="Archived tasks">
    <div class="pane-head">
      <h2>History${archive.loading && archive.data ? html` <span class="spinner" aria-hidden="true">⠋</span>` : ''}</h2>
      ${total ? html`<span class="muted small-text">${rows.length === total ? total : `${rows.length} of ${total}`}</span>` : ''}
    </div>
    <div class="list-tools">
      <label class="sr-only" for="history-search">Search archived tasks</label>
      <input id="history-search" ref=${filterRef} type="search" placeholder="Search ticket, name, workflow (/)" value=${query}
        onInput=${(event) => onQuery(event.currentTarget.value)}
        onKeyDown=${(event) => { if (event.key === 'Escape' || event.key === 'Enter') event.currentTarget.blur(); }} />
    </div>
    ${body}
  </section>`;
}

/** The status word of a timeline position: `in_progress` → "in progress". */
const statusWord = (status) => String(status ?? 'unknown').replaceAll('_', ' ');

function Timeline({ timeline }) {
  const rows = timelineLayout(timeline);
  return html`<ol class="history-timeline" aria-label="Steps">
    ${rows.map((row) => html`<li key=${row.key} class="timeline-row">
      <span class="timeline-name" title=${row.label}>${row.label}${row.visit > 1 ? html` <span class="muted">#${row.visit}</span>` : ''}</span>
      <span class="timeline-track" aria-hidden="true">
        ${row.bar && html`<svg class="timeline-bar" viewBox="0 0 100 10" preserveAspectRatio="none" focusable="false">
          <rect class=${`bar-${positionRole(row.status)}`} x=${row.bar.offset} y="0" width=${row.bar.width} height="10" rx="1" />
        </svg>`}
      </span>
      <span class="timeline-duration num">${row.durationText}</span>
      <span class=${`timeline-status role-${positionRole(row.status)}`}><span aria-hidden="true">${row.glyph}</span> ${statusWord(row.status)}</span>
      <span class="timeline-share num" title="share of the cost">${row.costShareText}</span>
    </li>`)}
  </ol>`;
}

function SummaryCard({ row, summary }) {
  const total = summary?.totalMs ?? row.durationMs;
  return html`<div class="card history-summary">
    <div><strong>${row.outcomeText}</strong>${row.outcomeDetail ? html` <span class="muted">at ${row.outcomeDetail}</span>` : ''}
      <span class="muted"> · </span>${spanText(total)}</div>
    ${summary && html`<div class="small-text">${summaryText(summary)}</div>`}
    ${summary && html`<div class="small-text muted">${summary.repeats ? `${summary.repeats} repeated step${summary.repeats === 1 ? '' : 's'}` : 'no repeated steps'}</div>`}
  </div>`;
}

/** The address of a History selection: this page's address and the task, never the token. */
function historyLink(taskId) {
  return `${window.location.origin}${window.location.pathname}#/history/${encodeURIComponent(taskId)}`;
}

function CopyLink({ store, taskId }) {
  const [shown, setShown] = useState(null);
  const field = useRef(null);
  useEffect(() => { field.current?.select(); }, [shown]);
  const copy = async () => {
    const link = historyLink(taskId);
    try {
      await navigator.clipboard.writeText(link);
      setShown(null);
      store.notify('success', 'link copied');
    } catch {
      setShown(link);
      store.notify('warning', 'the browser did not allow copying: copy the selected link');
    }
  };
  return html`<button class="small" onClick=${copy}>Copy link</button>
    ${shown && html`<input class="copy-link-field" type="text" readonly aria-label="Link to this task" value=${shown} ref=${field}
      onFocus=${(event) => event.currentTarget.select()} />`}`;
}

// *Clone* reads the clone draft once per selected task: while it loads the
// button says "checking…"; a refusal or an error disables it with the reason.
function CloneButton({ store, taskId, onClone }) {
  const read = useRead((signal) => store.api.cloneDraft(taskId, signal), taskId);
  const draft = read.data;
  const reason = read.loading ? null : read.error;
  return html`<button class="small" disabled=${!draft || Boolean(reason)} title=${reason ?? undefined}
      onClick=${() => onClone?.(draft)}>${read.loading ? 'checking…' : 'Clone'}</button>
    ${reason && html`<span class="role-attention small-text clone-reason">${reason}</span>`}`;
}

function HistoryDetailsBody({ store, row, onClone, onBack }) {
  const task = row.task;
  const read = useRead((signal) => store.api.timeline(task.task_id, signal), task.task_id);
  const run = archivedRun(read);
  const summary = run.kind === 'steps' ? runSummary(run.timeline) : null;
  return html`<section class="pane details-pane history-details" aria-label="Archived task details">
    <div class="details-head">
      <div class="pane-head">
        <button class="small back" onClick=${onBack} aria-label="Back to the list">←</button>
        <h2 class="details-title" title=${task.task_id}><span class="muted mono">${row.ticket}</span> ${row.name}</h2>
        <span class="buttons history-actions">
          <${CopyLink} store=${store} taskId=${task.task_id} />
          <${CloneButton} store=${store} taskId=${task.task_id} onClone=${onClone} />
        </span>
      </div>
      <div class="details-meta">
        <${Workspaces} task=${task} />
        <${StatusRow} task=${task} parts=${[{ text: row.workflowText, role: 'done' }]} />
        <div class="history-cost muted mono small-text">${row.costSplit ?? 'cost —'}</div>
      </div>
    </div>
    <div class="tab-panel history-body">
      <${SummaryCard} row=${row} summary=${summary} />
      <h3>Steps</h3>
      ${run.kind === 'steps'
        ? html`<${Timeline} timeline=${run.timeline} />`
        : html`<p class=${run.kind === 'error' ? 'role-problem' : 'muted'}>${run.text}</p>`}
      <p class="muted small-text">The conversations, the events and the conductor chat were removed with the storage when the task was archived.</p>
      <${Info} api=${store.api} task=${task} />
    </div>
  </section>`;
}

function HistoryDetails({ store, archive, row, onClone, onBack }) {
  if (!row) {
    const text = archive.loading && !archive.data ? 'loading…' : 'select a task';
    return html`<section class="pane details-pane empty-details" aria-label="Archived task details"><p class="empty">${text}</p></section>`;
  }
  return html`<${HistoryDetailsBody} key=${row.taskId} store=${store} row=${row} onClone=${onClone} onBack=${onBack} />`;
}

/**
 * The History page. `shownRef.current` gets the task ids of the shown rows
 * (searched, sorted), which the page keys step over; `filterRef` is the
 * search field. `onOpen` shows the details on a narrow screen, `onBack`
 * the table. `onClone(draft)` opens the new-task dialog from a clone draft.
 */
export function History({ store, state, shownRef, filterRef, onOpen, onBack, onClone }) {
  const [archive, reload] = useArchive(store.api);
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState(DEFAULT_SORT);
  const tasks = archive.data?.tasks ?? [];
  const rows = useMemo(() => shownHistoryRows(tasks, query, sort), [archive.data, query, sort]);
  const selectedId = state.historyTaskId;
  shownRef.current = rows.map((row) => row.taskId);

  // A selection not in the archive (an old or foreign link) is dropped, with a notice.
  useEffect(() => { if (archive.data) store.settleHistorySelection(tasks); }, [archive.data, selectedId]);

  // The selected row stays in view; the focus follows it when it was in the table.
  useEffect(() => {
    if (!selectedId) return;
    const row = document.querySelector(`.history-table [data-task-id="${CSS.escape(selectedId)}"]`);
    if (!row) return;
    row.scrollIntoView({ block: 'nearest' });
    const active = document.activeElement;
    if (active === document.body || active?.closest?.('.history-table')) row.focus({ preventScroll: true });
  }, [selectedId, rows]);

  // The selected task is found in the whole archive: one the search hides stays shown.
  const selectedTask = tasks.find((task) => task.task_id === selectedId) ?? null;
  const selectedRow = useMemo(() => (selectedTask ? historyRow(selectedTask) : null), [selectedTask]);
  const select = (taskId) => {
    store.set({ historyTaskId: taskId });
    if (window.matchMedia(NARROW).matches) onOpen();
  };

  return html`<main class="panes history-panes">
    <${HistoryTable} archive=${archive} onRetry=${reload} rows=${rows} total=${tasks.length} query=${query} onQuery=${setQuery}
      sort=${sort} onSort=${(key) => setSort((old) => toggleSort(old, key))} selectedId=${selectedId} filterRef=${filterRef} onSelect=${select} />
    <${HistoryDetails} store=${store} archive=${archive} row=${selectedRow} onClone=${onClone} onBack=${onBack} />
  </main>`;
}
