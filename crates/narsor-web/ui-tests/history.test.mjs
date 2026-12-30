// Checks of the History page logic (`history.js`): the table rows, the
// search, the sort, the run summary and the timeline layout.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_SORT,
  historyRow,
  matchesHistory,
  outcomeText,
  runSummary,
  shownHistoryRows,
  sortRows,
  summaryText,
  timelineLayout,
  toggleSort,
} from '../ui/js/history.js';

const archived = (id, { created, ended, completed, ...rest } = {}) => ({
  task_id: id,
  workflow_id: 'feature',
  workflow_version: 3,
  created_at: created ?? '2026-12-01T10:00:00Z',
  archive: { completed_at: completed ?? '2026-12-05T10:00:00Z' },
  archived_run: ended ? { ended_at: ended } : undefined,
  ...rest,
});

test('AE1: the run that ended last is first by default, whatever its start', () => {
  const a = archived('A', { created: '2026-12-01T09:00:00Z', ended: '2026-12-03T09:00:00Z' });
  const b = archived('B', { created: '2026-12-02T09:00:00Z', ended: '2026-12-02T18:00:00Z' });
  const ids = shownHistoryRows([b, a].map(historyRow), '', DEFAULT_SORT).map((row) => row.taskId);
  assert.deepEqual(ids, ['A', 'B']);
});

test('a row without data says so: archive time as end, "—" cost, "unknown" outcome', () => {
  const row = historyRow(archived('T1', { created: '2026-12-01T10:00:00Z', completed: '2026-12-01T12:10:00Z' }));
  assert.equal(row.end, Date.parse('2026-12-01T12:10:00Z'));
  assert.equal(row.durationText, '2h 10m');
  assert.equal(row.costText, '—');
  assert.equal(row.costSplit, null);
  assert.equal(row.outcomeText, 'unknown');
  assert.equal(row.ticket, 'id:T1');
  assert.equal(row.workflowText, 'feature v3');
});

test('a row with usage totals the steps and the conductor and keeps the split', () => {
  const row = historyRow(archived('T1', {
    ticket: 'ABC-1',
    title: 'Fix login',
    archived_run: { ended_at: '2026-12-01T11:00:00Z', usage: { cost_usd: 1.2, conductor_cost_usd: 0.3 } },
  }));
  assert.equal(row.cost, 1.5);
  assert.equal(row.costText, '$1.50');
  assert.equal(row.costSplit, 'total $1.50 · ✨ $1.20 · ⚡ $0.30');
  assert.equal(row.name, 'Fix login');
  assert.equal(row.end, Date.parse('2026-12-01T11:00:00Z'), 'the end of the last step wins over the archive time');
});

test('the outcome reads as the contract says', () => {
  const cases = [
    [undefined, 'unknown', null],
    [{ kind: 'terminal', state: 'merged', status: 'completed' }, 'completed', 'merged'],
    [{ kind: 'terminal', state: 'rejected', status: 'failed' }, 'failed', 'rejected'],
    [{ kind: 'stopped', state: 'review' }, 'stopped', 'review'],
    [{ kind: 'error', state: 'build' }, 'error', 'build'],
    [{ kind: 'unfinished', state: 'review' }, 'in review', null],
    [{ kind: 'something_new' }, 'unknown', null],
    [{ kind: 'stopped', forced: true }, 'stopped (forced)', null],
    [{ kind: 'terminal', state: 'rejected', status: 'failed', forced: true }, 'failed (forced)', 'rejected'],
  ];
  for (const [outcome, text, detail] of cases) {
    assert.deepEqual(outcomeText(outcome), { text, detail }, JSON.stringify(outcome));
  }
});

test('search matches ticket, name or workflow, ignoring case', () => {
  const tasks = [
    archived('1', { ticket: 'FIX-1', title: 'Login' }),
    archived('2', { ticket: 'ABC-2', title: 'Quick fix of the menu' }),
    archived('3', { ticket: 'ABC-3', title: 'Menu', workflow_id: 'bugfix' }),
    archived('4', { ticket: 'ABC-4', title: 'Docs' }),
  ];
  const ids = shownHistoryRows(tasks.map(historyRow), '  Fix ', DEFAULT_SORT).map((row) => row.taskId).sort();
  assert.deepEqual(ids, ['1', '2', '3']);
  assert.equal(matchesHistory(historyRow(tasks[3]), ''), true, 'an empty search shows every row');
});

test('a second click on a header reverses the order; missing values stay last; ties go by task id', () => {
  const rows = [
    historyRow(archived('c', { archived_run: { usage: { cost_usd: 2 } } })),
    historyRow(archived('b')),
    historyRow(archived('a', { archived_run: { usage: { cost_usd: 1 } } })),
    historyRow(archived('d', { archived_run: { usage: { cost_usd: 1 } } })),
  ];
  const first = toggleSort(DEFAULT_SORT, 'cost');
  const second = toggleSort(first, 'cost');
  assert.notEqual(first.direction, second.direction);
  const asc = first.direction === 'asc' ? first : second;
  const desc = first.direction === 'asc' ? second : first;
  assert.deepEqual(sortRows(rows, asc).map((row) => row.taskId), ['a', 'd', 'c', 'b']);
  assert.deepEqual(sortRows(rows, desc).map((row) => row.taskId), ['c', 'a', 'd', 'b']);
});

const position = (label, from, to, extra = {}) => ({
  label,
  state_id: label,
  visit: 1,
  status: 'succeeded',
  started_at: from,
  ended_at: to,
  ...extra,
});

test('the summary splits waiting for a person from agent work and counts repeats', () => {
  const timeline = {
    positions: [
      position('implement', '2026-12-01T10:00:00Z', '2026-12-01T10:10:00Z', { action_type: 'agent' }),
      position('approve', '2026-12-01T10:10:00Z', '2026-12-01T12:10:00Z', { action_type: 'human' }),
      position('route', '2026-12-01T12:10:00Z', '2026-12-01T12:20:00Z', { action_type: 'decision', decision_by: 'human' }),
      position('implement', '2026-12-01T12:25:00Z', '2026-12-01T12:29:00Z', { action_type: 'agent', visit: 2 }),
      position('test', '2026-12-01T12:29:00Z', '2026-12-01T12:30:00Z', { action_type: 'script', attempts: ['x1', 'x2'] }),
      position('open', null, null, { action_type: 'agent', status: 'interrupted' }),
    ],
  };
  const summary = runSummary(timeline);
  assert.equal(summary.totalMs, 150 * 60_000);
  assert.equal(summary.humanMs, 130 * 60_000);
  assert.equal(summary.workMs, 15 * 60_000);
  assert.equal(summary.otherMs, 5 * 60_000);
  assert.equal(summary.repeats, 2);
  assert.equal(summaryText(summary), 'Waiting for a person 2h 10m · Agent and script 15m 00s · Other 5m 00s');
});

test('a summary of a run without times says "—", a zero part "0m"', () => {
  assert.equal(summaryText(runSummary({ positions: [position('a', null, null)] })), 'Waiting for a person — · Agent and script — · Other —');
  const one = runSummary({ positions: [position('a', '2026-12-01T10:00:00Z', '2026-12-01T10:01:00Z', { action_type: 'agent' })] });
  assert.equal(summaryText(one), 'Waiting for a person 0m · Agent and script 1m 00s · Other 0m');
});

test('the timeline places bars on one axis, skips a step without times and shares the cost', () => {
  const timeline = {
    positions: [
      position('a', '2026-12-01T10:00:00Z', '2026-12-01T10:30:00Z', { usage: { cost_usd: 3 } }),
      position('b', '2026-12-01T10:30:00Z', '2026-12-01T10:30:00Z', { usage: { cost_usd: 1 }, status: 'failed' }),
      position('c', '2026-12-01T10:30:00Z', '2026-12-01T11:40:00Z'),
      position('d', '2026-12-01T11:40:00Z', null, { status: 'interrupted' }),
    ],
  };
  const [a, b, c, d] = timelineLayout(timeline, { minWidth: 2 });
  assert.deepEqual(a.bar, { offset: 0, width: 30 });
  assert.equal(b.bar.width, 2, 'an instant step keeps a visible width');
  assert.ok(b.bar.offset + b.bar.width <= 100);
  assert.equal(c.bar.offset + c.bar.width, 100);
  assert.equal(d.bar, null);
  assert.equal(d.durationText, '—');
  assert.equal(a.durationText, '30m 00s');
  assert.deepEqual([a.status, a.glyph, b.status, b.glyph], ['succeeded', '✓', 'failed', '✗']);
  assert.deepEqual([a.costShareText, b.costShareText, c.costShareText], ['75%', '25%', '—']);
  assert.equal(a.costShare + b.costShare, 100);
});
