// The logic of the History page: the table rows of the archived tasks, the
// search, the sort, the run summary and the timeline layout of the details
// panel. Pure functions, tested in Node; the views only draw them.
//
// No data is not zero: a figure the server does not know shows "—".

import { shortIdentifier, titleOf } from './model.js';
import { dateTime, duration, money, positionGlyph, usageLine } from './text.js';

const NONE = '—';
const DAY_MS = 86_400_000;

/** A time on the wire as milliseconds; `null` for none or an unreadable one. */
function timeOf(at) {
  if (!at) return null;
  const ms = Date.parse(at);
  return Number.isNaN(ms) ? null : ms;
}

/** A span in one or two units (`45s`, `3m 05s`, `2h 10m`, `2d 03h`); "—" for none. */
export function spanText(ms) {
  if (ms === null || ms === undefined) return NONE;
  if (ms < DAY_MS) return duration(ms);
  const hours = Math.floor(ms / 3_600_000);
  return `${Math.floor(hours / 24)}d ${String(hours % 24).padStart(2, '0')}h`;
}

/**
 * How a task ended, from `archived_run.outcome`, as `{text, detail}`:
 * terminal → its status word with the state as detail; stopped and error →
 * that word; unfinished → "in <state>"; none or unknown → "unknown".
 * " (forced)" follows the text of a forced archive (`narsor-cli task
 * archive --force`).
 */
export function outcomeText(outcome) {
  const { text, detail } = outcomeWords(outcome);
  return { text: outcome?.forced ? `${text} (forced)` : text, detail };
}

/** {@link outcomeText} without the forced marker. */
function outcomeWords(outcome) {
  const state = outcome?.state ?? null;
  switch (outcome?.kind) {
    case 'terminal': return { text: outcome.status ?? 'ended', detail: state };
    case 'stopped':
    case 'error': return { text: outcome.kind, detail: state };
    case 'unfinished': return { text: state ? `in ${state}` : 'unfinished', detail: null };
    default: return { text: 'unknown', detail: null };
  }
}

/** The archived run totals (`TaskUsage`) in the shape `usageLine` reads. */
function usageSum(usage) {
  return {
    total: usage.total ?? null,
    subagents: usage.subagents ?? null,
    count: usage.subagent_count ?? 0,
    cost: usage.cost_usd ?? null,
    conductor: usage.conductor_total ?? null,
    conductorCost: usage.conductor_cost_usd ?? null,
    conductorCount: usage.conductor_subagent_count ?? 0,
    conductorTokens: usage.conductor_subagent_tokens ?? 0,
  };
}

/**
 * The table row of an archived task (`TaskSummary`). Start is when the task
 * was created; end is when its last step ended, else when it was archived.
 * `cost` is `null` when no cost was reported; `costSplit` is the full usage
 * line (steps, conductor, tokens), `null` when nothing was reported.
 */
export function historyRow(task) {
  const run = task.archived_run ?? null;
  const usage = run?.usage ?? null;
  const steps = usage?.cost_usd ?? null;
  const conductor = usage?.conductor_cost_usd ?? null;
  const cost = steps === null && conductor === null ? null : (steps ?? 0) + (conductor ?? 0);
  const start = timeOf(task.created_at);
  const end = timeOf(run?.ended_at) ?? timeOf(task.archive?.completed_at);
  const durationMs = start !== null && end !== null ? Math.max(0, end - start) : null;
  const outcome = outcomeText(run?.outcome);
  return {
    taskId: task.task_id,
    ticket: shortIdentifier(task),
    name: titleOf(task),
    workflow: task.workflow_id,
    workflowText: `${task.workflow_id} v${task.workflow_version}`,
    outcomeText: outcome.text,
    outcomeDetail: outcome.detail,
    start,
    startText: dateTime(start) || NONE,
    end,
    endText: dateTime(end) || NONE,
    durationMs,
    durationText: spanText(durationMs),
    cost,
    costText: cost === null ? NONE : money(cost),
    costSplit: usage ? usageLine(usageSum(usage)) : null,
    task,
  };
}

/** Whether a row matches the search: a case-insensitive part of its ticket, name or workflow. */
export function matchesHistory(row, query) {
  const needle = String(query ?? '').trim().toLowerCase();
  if (!needle) return true;
  return [row.ticket, row.name, row.workflow].some((text) => String(text ?? '').toLowerCase().includes(needle));
}

/** The value each sortable column compares. */
const SORT_VALUES = {
  ticket: (row) => row.ticket,
  name: (row) => row.name,
  workflow: (row) => row.workflowText,
  outcome: (row) => row.outcomeText,
  start: (row) => row.start,
  end: (row) => row.end,
  duration: (row) => row.durationMs,
  cost: (row) => row.cost,
};

/** The order the page opens with: the run that ended last first. */
export const DEFAULT_SORT = Object.freeze({ key: 'end', direction: 'desc' });

const TEXT_KEYS = new Set(['ticket', 'name', 'workflow', 'outcome']);

/**
 * The sort after a click on the header of `key`: the same column reverses
 * its direction; another one starts ascending for text and descending for
 * times, durations and costs.
 */
export function toggleSort(sort, key) {
  if (sort?.key === key) return { key, direction: sort.direction === 'asc' ? 'desc' : 'asc' };
  return { key, direction: TEXT_KEYS.has(key) ? 'asc' : 'desc' };
}

const collator = new Intl.Collator('en', { sensitivity: 'base', numeric: true });

function compareValues(a, b) {
  if (typeof a === 'number' && typeof b === 'number') return a - b;
  return collator.compare(String(a), String(b));
}

/**
 * The rows in the order of `sort` (`{key, direction}`). Rows without a value
 * go last in both directions; equal values go by task id.
 */
export function sortRows(rows, sort = DEFAULT_SORT) {
  const value = SORT_VALUES[sort?.key] ?? SORT_VALUES[DEFAULT_SORT.key];
  const sign = sort?.direction === 'asc' ? 1 : -1;
  const missing = (v) => v === null || v === undefined || v === '';
  return [...rows].sort((left, right) => {
    const a = value(left);
    const b = value(right);
    if (missing(a) !== missing(b)) return missing(a) ? 1 : -1;
    const order = missing(a) ? 0 : sign * compareValues(a, b);
    return order || compareValues(left.taskId, right.taskId);
  });
}

/** The rows the table shows: the rows (`historyRow`) that match the search, sorted. */
export function shownHistoryRows(rows, query, sort = DEFAULT_SORT) {
  return sortRows((rows ?? []).filter((row) => matchesHistory(row, query)), sort);
}

// ---------------------------------------------------------------------------
// Details panel

/** The start and end of a position in milliseconds; `null` when one is missing. */
function spanOf(position) {
  const start = timeOf(position.started_at);
  const end = timeOf(position.ended_at);
  return start !== null && end !== null && end >= start ? { start, end } : null;
}

/** Whether a person was waited for in a position: a human step or a decision a person makes. */
function waitsForPerson(position) {
  return position.action_type === 'human' || position.decision_by === 'human';
}

/**
 * The summary of an archived run from its timeline: the total from the first
 * start to the last end, the time waiting for a person (human steps and
 * human decisions), the time of the other timed steps (agents and scripts),
 * the rest (`other`: gaps, pauses, usage-limit waits) and the number of
 * repeated steps (a later visit, or more than one attempt). A time is
 * `null` when no position has both times.
 */
export function runSummary(timeline) {
  const positions = timeline?.positions ?? [];
  let first = null;
  let last = null;
  let humanMs = 0;
  let workMs = 0;
  for (const position of positions) {
    const span = spanOf(position);
    if (!span) continue;
    first = first === null ? span.start : Math.min(first, span.start);
    last = last === null ? span.end : Math.max(last, span.end);
    if (waitsForPerson(position)) humanMs += span.end - span.start;
    else workMs += span.end - span.start;
  }
  const repeats = positions.filter((position) => position.visit > 1 || (position.attempts?.length ?? 0) > 1).length;
  if (first === null) return { totalMs: null, humanMs: null, workMs: null, otherMs: null, repeats };
  const totalMs = last - first;
  return { totalMs, humanMs, workMs, otherMs: Math.max(0, totalMs - humanMs - workMs), repeats };
}

/** A part of the summary: "0m" for none, "—" when unknown. */
function partText(ms) {
  return ms === 0 ? '0m' : spanText(ms);
}

/** The summary line: "Waiting for a person 2h 10m · Agent and script 14m · Other 3m". */
export function summaryText(summary) {
  return [
    `Waiting for a person ${partText(summary.humanMs)}`,
    `Agent and script ${partText(summary.workMs)}`,
    `Other ${partText(summary.otherMs)}`,
  ].join(' · ');
}

/**
 * The rows of the timeline: per position its bar on the axis from the run's
 * first start to its last end (`{offset, width}` in percent, at least
 * `minWidth` wide; `null` when a time is missing), its duration, status and
 * glyph, and its share of the summed cost (`costShare` in percent, `null`
 * and "—" when the position reported no cost).
 */
export function timelineLayout(timeline, { minWidth = 1 } = {}) {
  const positions = timeline?.positions ?? [];
  const spans = positions.map(spanOf);
  const timed = spans.filter(Boolean);
  const axisStart = timed.length ? Math.min(...timed.map((span) => span.start)) : 0;
  const axisEnd = timed.length ? Math.max(...timed.map((span) => span.end)) : 0;
  const axis = axisEnd - axisStart;
  const costOf = (position) => (typeof position.usage?.cost_usd === 'number' ? position.usage.cost_usd : null);
  const totalCost = positions.reduce((sum, position) => sum + (costOf(position) ?? 0), 0);
  return positions.map((position, index) => {
    const span = spans[index];
    let bar = null;
    if (span) {
      const width = Math.max(minWidth, axis > 0 ? ((span.end - span.start) / axis) * 100 : 100);
      const offset = axis > 0 ? ((span.start - axisStart) / axis) * 100 : 0;
      bar = { offset: Math.min(offset, 100 - width), width };
    }
    const cost = costOf(position);
    const costShare = cost === null ? null : totalCost > 0 ? (cost / totalCost) * 100 : 0;
    return {
      key: `${position.state_id}:${position.visit}:${index}`,
      label: position.label,
      visit: position.visit,
      status: position.status,
      glyph: positionGlyph(position.status),
      bar,
      durationText: span ? spanText(span.end - span.start) : NONE,
      costShare,
      costShareText: costShare === null ? NONE : `${Math.round(costShare)}%`,
    };
  });
}
