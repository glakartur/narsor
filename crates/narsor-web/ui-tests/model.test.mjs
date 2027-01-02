// Checks of the display rules in `ui/js/model.js`. Run: `node --test crates/narsor-web/ui-tests/`.
import assert from 'node:assert/strict';
import { test } from 'node:test';

import * as model from '../ui/js/model.js';
import { archivedRun, stepDetails } from '../ui/js/text.js';

const NOW = '2026-11-13T12:00:00Z';

function task(fields = {}) {
  return {
    task_id: 'task-0123456789abcdef',
    runner_state: 'running',
    state: 'running',
    controller: { freshness: 'live' },
    attention: [],
    resume: {},
    as_of: NOW,
    ...fields,
  };
}

test('the state icon follows the precedence of the TUI', () => {
  const icon = (fields) => model.stateIcon(task(fields)).key;

  assert.equal(icon({ state: 'archived', attention: [{ kind: 'problem' }] }), 'archived');
  assert.equal(icon({ attention: [{ kind: 'question' }, { kind: 'failed_step' }] }), 'problem');
  assert.equal(icon({ state: 'error' }), 'problem');
  assert.equal(icon({ runner: { problem: 'x' } }), 'problem');
  assert.equal(icon({ attention: [{ kind: 'approval' }] }), 'needsReply');
  assert.equal(icon({ state: 'human_needed' }), 'needsReply');
  assert.equal(icon({ attention: [{ kind: 'entry_limit' }] }), 'running');
  assert.equal(icon({ controller: null }), 'blocked');
  assert.equal(icon({ state: 'queued', queue: { reason: { reason: 'controller_offline' } } }), 'blocked');
  assert.equal(icon({ state: 'queued', queue: { reason: { reason: 'docker_not_answering' } } }), 'blocked');
  assert.equal(icon({ state: 'finished', controller: null }), 'done');
  assert.equal(icon({ state: 'paused', runner_state: 'pause_requested' }), 'pausing');
  assert.equal(icon({ state: 'queued', runner_state: 'provisioning' }), 'starting');
  assert.equal(icon({ state: 'paused' }), 'stopped');
  assert.equal(icon({ state: 'queued', runner_state: 'queued' }), 'queued');
  assert.equal(icon({}), 'running');
  assert.equal(icon({ state: 'something_new' }), 'unknown');
});

test('a lost task is resumed, given up on, or lost while pausing', () => {
  const lost = (resume) => task({ state: 'paused', runner_state: 'interrupted', resume });

  assert.equal(model.stateIcon(lost({ next_attempt_at: NOW, consecutive_losses: 2 })).key, 'resuming');
  assert.deepEqual(model.lossState(lost({ next_attempt_at: NOW })), { kind: 'auto_resume', attempt: 1, limit: 5 });
  assert.equal(model.stateIcon(lost({ exhausted: { reason: 'r' } })).key, 'problem');
  assert.equal(model.stateIcon(lost({ last_loss: { from: 'pause_requested' } })).key, 'problem');
  assert.equal(model.stateIcon(lost({})).key, 'stopped');
  assert.equal(model.lossState(task({ resume: { exhausted: { reason: 'r' } } })), null);
});

test('the status word says failed only for a task that ended in an error', () => {
  assert.equal(model.statusWord(task({ state: 'error' })), 'failed');
  assert.equal(model.statusWord(task({ attention: [{ kind: 'problem' }] })), 'problem');
  assert.equal(model.statusWord(task({ state: 'paused' })), 'paused');
});

test('the counters count a task once and a problem wins over a question', () => {
  const tasks = [
    task({ attention: [{ kind: 'question' }] }),
    task({ attention: [{ kind: 'question' }, { kind: 'problem' }] }),
    task({}),
  ];

  assert.deepEqual(model.counters(tasks), { questions: 1, problems: 1 });
});

test('ages use the formats of the TUI', () => {
  assert.deepEqual([0, 59, 60, 3599, 3600, 86400].map(model.shortAge), ['0s', '59s', '1m', '59m', '1h', '1d']);
  assert.deepEqual([59, 60, 3600, 3660, 90000].map(model.activityAge), ['<1m', '1m', '1h', '1h 1m', '1d']);
  assert.equal(model.secondsBetween('2026-11-13T12:00:10Z', NOW), 0);
});

test('the time to a reset is in whole minutes, rounded down', () => {
  const at = (minutes) => new Date(new Date(NOW).getTime() + minutes * 60000 + 59000).toISOString();

  assert.deepEqual(
    [45, 60, 250, 1440, 3060, -5].map((minutes) => model.timeToReset(NOW, at(minutes))),
    ['45m', '1h0m', '4h10m', '1d0h', '2d3h', '0m'],
  );
});

test('token counts are scaled like the TUI scales them', () => {
  assert.deepEqual(
    [304, 1000, 1500, 1960, 72000, 120400, 999499, 999500, 2400000].map(model.scaled),
    ['304', '1k', '1.5k', '2k', '72k', '120k', '999k', '1M', '2.4M'],
  );
  assert.deepEqual([0.014, 0.9, 1.4, NaN].map(model.percent), [1, 90, 100, 0]);
});

test('the activity of a task starts where its state says', () => {
  const since = (fields) => model.activitySince(task(fields));

  assert.equal(since({ runner_state: 'provisioning', state: 'queued', state_since: 'a' }), 'a');
  assert.equal(since({ state: 'queued', queue: { since: 'q' }, state_since: 'a' }), 'q');
  assert.equal(since({ state: 'human_needed', attention: [{ since: '2' }, { since: '1' }] }), '1');
  assert.equal(since({ state: 'finished', state_since: 'a' }), null);
  assert.equal(since({ state: 'paused', state_since: 'a' }), 'a');
});

test('the queue text says that a task waits for Docker on the controller', () => {
  const waiting = task({ state: 'queued', queue: { reason: { reason: 'docker_not_answering' } } });

  assert.equal(model.queueText(waiting), 'waits for Docker on the controller');
});

test('the slots come from a waiting task, else from the slots held', () => {
  const waiting = task({ queue: { reason: { reason: 'waiting_for_capacity', running: 2, limit: 3 } } });

  assert.deepEqual(model.slots([task({ holds_slot: true }), waiting]), { used: 2, limit: 3 });
  assert.deepEqual(model.slots([task({ holds_slot: true }), task({})]), { used: 1, limit: null });
  assert.equal(model.slots([]), null);
});

test('the filter looks in the ticket, the title and the full id', () => {
  const one = task({ ticket: 'NAR-12', title: 'Zmiana API' });

  assert.ok(model.matchesFilter(one, ' nar-1 '));
  assert.ok(model.matchesFilter(one, 'api'));
  assert.ok(model.matchesFilter(one, 'cdef'));
  assert.ok(!model.matchesFilter(one, 'brak'));
  assert.ok(model.matchesFilter(one, ''));
});

test('a pull request link is offered only for a safe address', () => {
  assert.deepEqual(model.pullRequest({ pr: '#42', pr_url: 'https://git.example/pr/42' }), {
    label: '#42',
    url: 'https://git.example/pr/42',
  });
  assert.deepEqual(model.pullRequest({ pr_url: 'https://git.example/pr/7' }), {
    label: '#7',
    url: 'https://git.example/pr/7',
  });
  assert.deepEqual(model.pullRequest({ pr: '5', pr_url: 'javascript:alert(1)' }), { label: '#5', url: null });
  assert.equal(model.pullRequest({}), null);
  assert.equal(model.safeLinkUrl('https://a b'), null);
});

test('the links of a task are one per workspace with a safe pull request address', () => {
  const task = {
    workspaces: [
      { name: 'code', pr: '#24', pr_url: 'https://git.example/pr/24' },
      { name: 'tests' },
      { name: 'docs', pr: '3', pr_url: 'javascript:alert(1)' },
      { name: 'web', pr_url: 'https://git.example/pr/7' },
    ],
  };
  assert.deepEqual(model.pullRequestLinks(task), [
    { label: '[code] PR #24', url: 'https://git.example/pr/24' },
    { label: '[web] PR #7', url: 'https://git.example/pr/7' },
  ]);
  assert.deepEqual(model.pullRequestLinks({}), []);
});

test('the plural of tasks follows the number', () => {
  assert.deepEqual([1, 2, 5, 12, 22, 25].map(model.tasksWord), [
    'task', 'tasks', 'tasks', 'tasks', 'tasks', 'tasks',
  ]);
});

test('an archived task shows its total cost and one row per reported step', () => {
  const step = (label, usage) => ({ label, status: 'succeeded', harness: 'claude-code', model: 'opus', usage });
  const read = {
    loading: false,
    error: null,
    data: { timeline: { positions: [step('plan', { cost_usd: 0.5 }), step('build', { cost_usd: 1.25, subagent_count: 2 }), step('review', null)] } },
  };

  const run = archivedRun(read);

  assert.equal(run.kind, 'steps');
  assert.match(run.usage, /^total \$1\.75/);
  assert.deepEqual(run.timeline.positions.map(stepDetails), [
    'claude-code · opus · $0.50',
    'claude-code · opus · $1.25 · ◈ 2',
    'claude-code · opus',
  ]);
});

test('an archived task without a timeline says its storage was deleted, a failed read says why', () => {
  assert.deepEqual(archivedRun({ loading: false, error: null, data: { timeline: null } }), {
    kind: 'missing',
    text: 'storage deleted when archived',
  });
  assert.deepEqual(archivedRun({ loading: false, error: 'no connection to the server', data: null }), {
    kind: 'error',
    text: 'no connection to the server',
  });
});

test('a failed provisioning says what its cause means, what to do next and keeps the message', () => {
  // #308.
  const failed = (cause) => task({
    runner_state: 'interrupted',
    state: 'error',
    attention: [{ kind: 'provisioning_failed' }],
    observation: { summary: { detail: 'pods is forbidden: exceeded quota: q', ...(cause ? { cause } : {}) } },
  });
  const quota = model.provisioningFailure(failed('quota_exceeded'));
  assert.equal(quota.explanation, 'The cluster quota has no room for the workload of this task.');
  assert.match(quota.nextStep, /^Free resources/);
  assert.equal(quota.detail, 'pods is forbidden: exceeded quota: q');
  const unknown = model.provisioningFailure(failed(null));
  assert.equal(unknown.explanation, null, 'no cause: only the message');
  assert.equal(unknown.detail, 'pods is forbidden: exceeded quota: q');
  assert.equal(model.provisioningFailure(task()), null);
  const unschedulable = failed('unschedulable');
  assert.match(model.provisioningFailure(unschedulable).nextStep, /^Narsor tries again by itself/);
  const stopped = { ...unschedulable, resume: { ...unschedulable.resume, exhausted: { reason: 'r' } } };
  assert.match(model.provisioningFailure(stopped).nextStep, /^Narsor stopped trying/, 'no retry promised past the limit');
});

test('a lost task shows how its removed runner ended like the TUI and the CLI', () => {
  // #325.
  const termination = { exit_code: 3, reason: 'Error', message: 'starting\n\nsecret missing\n' };
  const lost = task({ runner_state: 'interrupted', resume: { last_loss: { from: 'running', termination } } });
  assert.deepEqual(model.lossTermination(lost), {
    summary: 'the runner exited with code 3 (Error)',
    lines: ['starting', 'secret missing'],
  });
  assert.equal(model.lossTermination({ ...lost, runner_state: 'running' }), null);
});

test('a prompt header names its author like the TUI', () => {
  const cases = [
    ['engine', 'NARSOR', 'narsor'],
    ['engine_user', 'NARSOR (user content)', 'narsor'],
    ['conductor', 'CONDUCTOR', 'conductor'],
    ['user', 'USER', 'user'],
    [undefined, 'NARSOR', 'narsor'],
    ['something_new', 'NARSOR', 'narsor'],
  ];
  for (const [author, label, tone] of cases) {
    assert.equal(model.promptHeaderLabel(author), label, String(author));
    assert.equal(model.promptSpeaker(author), tone, String(author));
  }
});

test('the raw record lists every field and none for an absent one', () => {
  const entry = {
    entry_number: 7,
    timestamp: '2027-01-01T21:52:07Z',
    source: 'narsor',
    elements: [
      { kind: 'prompt', text: 'Fix it.', purpose: 'step', resumed_session: 's-1' },
      { kind: 'thinking', text: 'hm' },
    ],
  };

  const lines = model.rawRecordLines(entry);

  assert.deepEqual(lines, [
    'entry: 7',
    'timestamp: 2027-01-01T21:52:07Z',
    'source: narsor',
    'subagent.id: (none)',
    'subagent.name: (none)',
    'element 1:',
    '  kind: prompt',
    '  text: "Fix it."',
    '  resumed_session: "s-1"',
    '  purpose: "step"',
    '  author: (none)',
    'element 2:',
    '  kind: thinking',
    '  text: "hm"',
    '  redacted: false',
    'raw:',
  ]);
});
