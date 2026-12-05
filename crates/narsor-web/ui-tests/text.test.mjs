import { test } from 'node:test';
import assert from 'node:assert/strict';
import { driftRow, harnessShort, harnessText, usageGroups } from '../ui/js/text.js';

test('a usage reading that is not fresh shows how old it is', () => {
  const now = '2026-11-13T10:00:00Z';
  const limits = [{ window: '5h', utilization: 0.4, resets_at: '2026-11-13T10:45:00Z', status: null }];
  const ageAt = (observedAt) => usageGroups({ harnesses: [{ harness: 'claude-code', observed_at: observedAt, limits }] }, now)[0].age;
  assert.deepEqual(
    ['2026-11-13T09:59:30Z', '2026-11-13T09:57:00Z', '2026-11-13T07:55:00Z'].map(ageAt),
    [undefined, '3m temu', '2h5m temu'],
  );
});

test('usage groups follow the TUI format and colour by status', () => {
  const now = '2026-11-13T10:00:00Z';
  const groups = usageGroups({
    harnesses: [
      { harness: 'claude-code', limits: [
        { window: '5h', utilization: 0.01, resets_at: '2026-11-13T14:10:00Z', status: 'allowed' },
        { window: '7d', utilization: 0.9, resets_at: '2026-11-15T13:00:00Z', status: 'allowed_warning' },
      ] },
      { harness: 'x-new', limits: [{ window: '5h', utilization: 1, resets_at: '2026-11-13T09:00:00Z', status: 'rejected' }] },
    ],
  }, now);
  assert.deepEqual(groups, [
    { name: 'claude', limits: [{ text: '5h 1% ↻4h10m', role: null }, { text: '7d 90% ↻2d3h', role: 'attention' }] },
    { name: 'x-new', limits: [{ text: '5h 100% ↻0m', role: 'problem' }] },
  ]);
});

test('harness names and header text', () => {
  assert.equal(harnessShort('github-copilot'), 'copilot');
  assert.equal(harnessText(null, null), 'harness ?');
  assert.equal(harnessText({ effective: 'codex', override: null }, null), 'harness codex (konfiguracja)');
  assert.equal(harnessText({ effective: 'codex', override: 'codex' }, null), 'harness codex');
  assert.equal(harnessText({ effective: 'codex', override: null }, 'opencode'), 'harness opencode…');
});

import { eventDetail, groupEntries, pagingDone, stepDetails, sumUsage, usageLine, attemptsOf, duration } from '../ui/js/text.js';

test('event details follow the TUI texts', () => {
  assert.equal(eventDetail({ type: 'state_exited', state_id: 'work', output_label: 'done' }), 'state_exited  work → done');
  assert.equal(eventDetail({ type: 'environment_refreshed', requested_by: 'alice', diff: {} }), 'environment_refreshed  by alice');
  assert.equal(eventDetail({ type: 'human_input_received', close_reason: 'cancel', answered_by: 'conductor' }), 'human_input_received  closed by cancel (conductor)');
  assert.equal(eventDetail({ type: 'human_input_received', output_label: 'ok' }), 'human_input_received  operator → ok');
  assert.equal(eventDetail({ type: 'agent_session_started', harness: 'codex', action_execution_id: '0123456789' }), 'agent_session_started  codex (attempt 01234567)');
  assert.equal(eventDetail({ type: 'conductor_decision', kind: 'retry' }), 'conductor_decision  retry (low)');
  assert.equal(eventDetail({ type: 'permission_denied_ignored', tool_name: 'Bash', summary: 'rm -rf' }), 'odmowa pominięta · agent · Bash · rm -rf');
  assert.equal(eventDetail({ type: 'variable_set_by_workflow', variable: 'x', value: { a: 1 }, state_id: 's', output_label: 'o' }), 'variable_set  x = {"a":1} (s, o)');
  assert.equal(eventDetail({ type: 'variable_changed_by_conductor', variable: 'mode', from: 'fast', to: 'careful' }), 'variable_changed  mode = careful');
  assert.equal(
    eventDetail({ type: 'step_profile_changed', step_id: 'review', to_model: 'medium', to_effort: null, requested_model: 'large', clamped: true }),
    'step_profile_changed  review: medium / default (clamped, requested large / -)',
  );
  assert.equal(eventDetail({ type: 'brand_new' }), 'unknown_event');
});

test('usage line matches the TUI example', () => {
  const half = {
    total: { input: 152, output: 36000 }, subagents: { input: 50, output: 10000 }, subagent_count: 1,
    cost_usd: 17.075, conductor_total: { input: 152, output: 36000 }, conductor_cost_usd: 17.075,
  };
  const line = usageLine(sumUsage({ positions: [{ usage: half }, { usage: half }, { usage: null }] }));
  assert.equal(line, 'razem $68.30 · ✨ $34.15 ↑304 ↓72k (◈ 2 ↑100 ↓20k) · ⚡ $34.15 ↑304 ↓72k');
  assert.equal(usageLine(sumUsage({ positions: [{}] })), null);
  assert.equal(usageLine(sumUsage(null)), null);
});

test('the conductor task bucket adds to the conductor part and to the total', () => {
  const step = { usage: { cost_usd: 1.0, conductor_cost_usd: 0.1 } };
  const bucket = { cost_usd: 0.05 };
  assert.equal(usageLine(sumUsage({ positions: [step], conductor_usage: bucket })), 'razem $1.15 · ✨ $1.00 · ⚡ $0.15');
  assert.equal(usageLine(sumUsage({ positions: [], conductor_usage: bucket })), 'razem $0.05 · ⚡ $0.05');
});

test('the conductor subagents have a block of their own in its group', () => {
  const step = { usage: { cost_usd: 1.0, subagents: { input: 100, output: 20000 }, subagent_count: 1 } };
  const bucket = { cost_usd: 0.05, subagent_stats: { spawned: 2, tokens: 3000 } };
  assert.equal(
    usageLine(sumUsage({ positions: [step], conductor_usage: bucket })),
    'razem $1.05 · ✨ $1.00 (◈ 1 ↑100 ↓20k) · ⚡ $0.05 (◈ 2 ↕3k)',
  );
});

test('the conductor subagents of a gate add to the task figure and not to the step', () => {
  const gate = { usage: { conductor_cost_usd: 0.1, conductor_subagent_stats: { spawned: 1, tokens: 1000 } } };
  const bucket = { cost_usd: 0.05, subagent_stats: { spawned: 2, tokens: 3000 } };
  assert.equal(
    usageLine(sumUsage({ positions: [gate], conductor_usage: bucket })),
    'razem $0.15 · ⚡ $0.15 (◈ 3 ↕4k)',
  );
  assert.equal(stepDetails(gate), stepDetails({ usage: { conductor_cost_usd: 0.1 } }));
});

test('conversation paging stops like the TUI', () => {
  assert.equal(pagingDone({ status: 'no_record' }, 0), true);
  assert.equal(pagingDone({ status: 'recorded', entries: [], next_entry: 0 }, 0), true);
  assert.equal(pagingDone({ status: 'recorded', entries: [{}], next_entry: 5, closed: true }, 0), true);
  assert.equal(pagingDone({ status: 'recorded', entries: [{}], next_entry: 5 }, 5), true);
  assert.equal(pagingDone({ status: 'recorded', entries: [{}], next_entry: 5 }, 0), false);
});

test('subagent entries become one group with an error count', () => {
  const sub = { id: 's1', name: 'Explore' };
  const items = groupEntries([
    { entry_number: 1 },
    { entry_number: 2, subagent: sub, elements: [{ kind: 'tool_result', status: 'error' }] },
    { entry_number: 3, subagent: sub, elements: [] },
    { entry_number: 4 },
  ]);
  assert.equal(items.length, 3);
  assert.equal(items[1].entries.length, 2);
  assert.equal(items[1].errors, 1);
});

test('attempts and durations', () => {
  assert.deepEqual(attemptsOf({ conversation: { state: 'recorded' }, action_execution_id: 'a' }), ['a']);
  assert.deepEqual(attemptsOf({ conversation: { state: 'no_record' }, attempts: ['a'] }), []);
  assert.equal(duration(185_000), '3m 05s');
  assert.equal(duration(3_720_000), '1h 02m');
});

import { gateLines, gateOverlay } from '../ui/js/text.js';

const gatePositions = () => [
  { label: 'review #1', state_id: 'review', status: 'succeeded' },
  { label: 'fix #1', state_id: 'fix', status: 'succeeded' },
  { label: 'review #2', state_id: 'review', status: 'awaiting_decision' },
];

const failedIn = (at) => ({
  automation: 'label', hook: 'in', status: 'failed', attempts: 3, max_attempts: 3, last_error: 'api down\ntrace',
  log: [1, 2, 3].map((attempt) => ({ attempt, at, error: 'api down', ...(attempt < 3 ? { retry_at: at } : {}) })),
});

test('R20: a failed entry script shows the gate as failed with the attempt count', () => {
  const gate = { step: 'review', queue: 'mr', episode: 'ep', phase: 'entry_failed', hooks: [failedIn('2026-11-18T10:00:00Z')] };
  const positions = gateOverlay(gatePositions(), gate);
  assert.equal(positions.length, 3);
  assert.equal(positions[0].status, 'succeeded', 'an earlier entry into the gate state stays');
  assert.equal(positions[2].status, 'failed');
  assert.equal(positions[2].error, 'skrypt wejścia label: próba 3 z 3 nieudana: api down');

  const lines = gateLines(gate);
  assert.equal(lines[0].text, 'kolejka mr · ✗ skrypt wejścia nie powiódł się');
  const attempts = lines.slice(1);
  assert.equal(attempts.length, 3, 'three attempts are three lines under one step');
  assert.match(attempts[0].text, /^wejście · label · próba 1 z 3 · ✗ api down · następna próba /);
  assert.equal(attempts[2].text, 'wejście · label · próba 3 z 3 · ✗ api down');
});

test('a script waiting for a broken catalogue file says which file', () => {
  const waiting = { automation: 'label', hook: 'in', status: 'pending', attempts: 0, max_attempts: 3, waiting_for: 'queues/mr.yaml' };
  const lines = gateLines({ step: 'review', queue: 'mr', episode: 'ep', phase: 'entering', hooks: [waiting] });
  assert.equal(lines.length, 2);
  assert.match(lines[1].text, /^wejście · label · ⏳ czeka na plik katalogu queues\/mr\.yaml/);
  assert.equal(lines[1].role, 'attention');
});

test('R20: without the overlay, or after a successful retry, the runner status stays', () => {
  assert.deepEqual(gateOverlay(gatePositions(), undefined), gatePositions());
  const ready = { step: 'review', queue: 'mr', episode: 'ep', phase: 'ready', hooks: [] };
  assert.equal(gateOverlay(gatePositions(), ready)[2].status, 'awaiting_decision');
});

import { bottomAnchoredScrollTop } from '../ui/js/text.js';

test('a conversation keeps its bottom line when its height changes', () => {
  const shrunk = bottomAnchoredScrollTop({ scrollTop: 1000, scrollHeight: 3000, oldHeight: 600, newHeight: 540 });
  assert.equal(shrunk, 1060);
  assert.equal(bottomAnchoredScrollTop({ scrollTop: shrunk, scrollHeight: 3000, oldHeight: 540, newHeight: 600 }), 1000);
  assert.equal(bottomAnchoredScrollTop({ scrollTop: 10, scrollHeight: 3000, oldHeight: 500, newHeight: 600 }), 0);
  assert.equal(bottomAnchoredScrollTop({ scrollTop: 2400, scrollHeight: 3000, oldHeight: 600, newHeight: 300 }), 2700);
  assert.equal(bottomAnchoredScrollTop({ scrollTop: 0, scrollHeight: 200, oldHeight: 600, newHeight: 300 }), 0);
});

test('the catalogue row names the refresh, a catalogue problem or a failed check, and nothing otherwise', () => {
  const read = (environment_drift, extra = {}) => ({ data: { environment_drift }, error: null, loading: false, ...extra });
  assert.deepEqual(driftRow(read({ status: 'differs', catalogue_identity: 'e2' })),
    { text: 'różni się od katalogu — użyj akcji „Odśwież środowisko”', role: 'attention' });
  assert.deepEqual(driftRow(read({ status: 'catalogue_problem', code: 'invalid_runtime', reason: 'runtime.yaml is broken' })),
    { text: 'katalogu nie da się odczytać: runtime.yaml is broken', role: 'attention' });
  assert.deepEqual(driftRow({ data: null, error: 'brak połączenia z serwerem', loading: false }),
    { text: 'nie udało się sprawdzić zgodności z katalogiem', role: 'done' });
  for (const quiet of [
    read({ status: 'current' }), read({ status: 'not_applicable' }), read({ status: 'from_the_future' }), read(undefined),
    read({ status: 'differs' }, { loading: true }),
  ]) assert.equal(driftRow(quiet), null, JSON.stringify(quiet));
});
