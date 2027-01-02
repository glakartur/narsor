// The rules that turn the server's task summaries into what the operator
// sees: the state icon, the counters, the ages, the queue text. They are the
// same rules as the TUI's (`src/tui/task_app/list.rs`, `detail.rs`), so the
// two interfaces always say the same thing about a task.
//
// Everything here is a pure function of its arguments. Nothing reads the
// clock or the page, so `ui-tests/` can check the rules with plain Node.

/** How many automatic resumes a lost task gets (`RESUME_ATTEMPT_LIMIT`). */
export const RESUME_ATTEMPT_LIMIT = 5;

/** The colour role of a piece of text; a CSS class `role-<name>` shows it. */
export const Role = Object.freeze({
  attention: 'attention',
  problem: 'problem',
  live: 'live',
  calm: 'calm',
  done: 'done',
});

/** Every state icon: its glyph, its word and its role. */
export const StateIcon = Object.freeze({
  archived: { key: 'archived', glyph: '▪', word: 'archived', role: Role.done },
  problem: { key: 'problem', glyph: '!', word: 'problem', role: Role.problem },
  needsReply: { key: 'needsReply', glyph: '?', word: 'awaiting input', role: Role.attention },
  blocked: { key: 'blocked', glyph: '⊘', word: 'blocked', role: Role.calm },
  done: { key: 'done', glyph: '✓', word: 'done', role: Role.done },
  pausing: { key: 'pausing', glyph: '◑', word: 'pausing', role: Role.calm },
  starting: { key: 'starting', glyph: '⟳', word: 'starting', role: Role.live },
  resuming: { key: 'resuming', glyph: '↺', word: 'resuming', role: Role.calm },
  stopped: { key: 'stopped', glyph: '‖', word: 'paused', role: Role.calm },
  queued: { key: 'queued', glyph: '◷', word: 'queued', role: Role.calm },
  running: { key: 'running', glyph: '●', word: 'running', role: Role.live },
  unknown: { key: 'unknown', glyph: '·', word: 'unknown', role: Role.done },
  sending: { key: 'sending', glyph: '↻', word: 'sending', role: Role.calm },
});

const PROBLEM_KINDS = new Set(['problem', 'failed_step', 'provisioning_failed']);
const QUESTION_KINDS = new Set(['question', 'approval', 'conductor_proposal']);

/**
 * What became of a task whose workload was lost: resumed automatically,
 * given up on, or lost while it was pausing. `null` when nothing was lost.
 */
export function lossState(task) {
  if (task.runner_state !== 'interrupted') return null;
  const resume = task.resume ?? {};
  if (resume.exhausted) return { kind: 'exhausted', reason: resume.exhausted.reason ?? '' };
  if (resume.next_attempt_at) {
    return {
      kind: 'auto_resume',
      attempt: Math.max(resume.consecutive_losses ?? 0, 1),
      limit: RESUME_ATTEMPT_LIMIT,
    };
  }
  if (resume.last_loss?.from === 'pause_requested') return { kind: 'lost_while_pausing' };
  return null;
}

/**
 * How the removed workload of an interrupted task ended, as its loss record
 * keeps it (#325): the summary line and the last lines the runner wrote, in
 * the words of the TUI and the CLI. `null` when the loss kept nothing.
 */
export function lossTermination(task) {
  if (task.runner_state !== 'interrupted') return null;
  const ended = task.resume?.last_loss?.termination;
  if (!ended) return null;
  let summary = ended.exit_code != null ? `the runner exited with code ${ended.exit_code}` : 'the runner ended';
  if (ended.reason) summary += ` (${ended.reason})`;
  const lines = String(ended.message ?? '').split('\n').filter((line) => line.trim() !== '');
  return { summary, lines };
}

/** Whether a loss leaves the task waiting for the operator. */
export function lossNeedsOwner(loss) {
  return loss !== null && loss.kind !== 'auto_resume';
}

/** `'problem'`, `'question'` or `null`: what the task wants from the operator. */
export function attentionOf(task) {
  const kinds = (task.attention ?? []).map((item) => item.kind);
  if (task.runner?.problem || lossNeedsOwner(lossState(task)) || kinds.some((kind) => PROBLEM_KINDS.has(kind))) {
    return 'problem';
  }
  return kinds.some((kind) => QUESTION_KINDS.has(kind)) ? 'question' : null;
}

/** Whether no live controller holds the server's lease. */
export function controllerOffline(task) {
  return !task.controller || task.controller.freshness !== 'live';
}

/** The state icon of a task. The first rule that holds wins. */
export function stateIcon(task) {
  const { state, runner_state: runnerState } = task;
  const attention = attentionOf(task);
  const loss = lossState(task);
  const autoResume = loss?.kind === 'auto_resume';
  const queueReason = task.queue?.reason?.reason;

  if (state === 'archived') return StateIcon.archived;
  if (attention === 'problem' || state === 'error') return StateIcon.problem;
  if (attention === 'question' || state === 'human_needed') return StateIcon.needsReply;
  const queueBlocked =
    state === 'queued' &&
    (queueReason === 'controller_offline' ||
      queueReason === 'docker_not_answering' ||
      queueReason === 'catalogue_missing' ||
      queueReason === 'task_image_missing' ||
      queueReason === 'backend_unknown');
  if (queueBlocked || ((state === 'running' || autoResume) && controllerOffline(task))) {
    return StateIcon.blocked;
  }
  if (state === 'finished') return StateIcon.done;
  if (state === 'paused' && runnerState === 'pause_requested') return StateIcon.pausing;
  if (runnerState === 'provisioning') return StateIcon.starting;
  if (autoResume) return StateIcon.resuming;
  if (state === 'paused') return StateIcon.stopped;
  if (state === 'queued') return StateIcon.queued;
  if (state === 'running') return StateIcon.running;
  return StateIcon.unknown;
}

/** Whether the icon is one of the loud ones: the task waits for the operator. */
export function needsOperator(icon) {
  return icon === StateIcon.needsReply || icon === StateIcon.problem;
}

/** The word of the status row: `failed` for a task that ended in an error. */
export function statusWord(task) {
  const icon = stateIcon(task);
  return icon === StateIcon.problem && task.state === 'error' ? 'failed' : icon.word;
}

/** How many tasks ask a question and how many have a problem. */
export function counters(tasks) {
  let questions = 0;
  let problems = 0;
  for (const task of tasks) {
    const icon = stateIcon(task);
    if (icon === StateIcon.needsReply) questions += 1;
    if (icon === StateIcon.problem) problems += 1;
  }
  return { questions, problems };
}

/** The ticket of a task, or `id:` and the start of its identifier. */
export function shortIdentifier(task) {
  const ticket = (task.ticket ?? '').trim();
  return ticket || `id:${shortId(task.task_id)}`;
}

/** The first characters of a task identifier, as every client shows it. */
export function shortId(taskId) {
  return String(taskId).slice(0, 11);
}

/** The title of a task, or its identifier when it has none. */
export function titleOf(task) {
  return (task.title ?? '').trim() || task.task_id;
}

/** Whether `task` matches the list filter (ticket, title or full id). */
export function matchesFilter(task, filter) {
  const needle = filter.trim().toLowerCase();
  if (!needle) return true;
  return [task.task_id, titleOf(task), task.ticket ?? ''].some((text) =>
    String(text).toLowerCase().includes(needle),
  );
}

/** Whether `z` hides the task: it is finished or archived. */
export function isDone(task) {
  return task.state === 'finished' || task.state === 'archived';
}

/** When the activity the list shows the age of began; `null` for none. */
export function activitySince(task) {
  if (task.runner_state === 'provisioning') return task.state_since ?? null;
  switch (task.state) {
    case 'queued':
      return task.queue?.since ?? null;
    case 'human_needed': {
      const times = (task.attention ?? []).map((item) => item.since).sort();
      return times[0] ?? null;
    }
    case 'finished':
    case 'error':
    case 'archived':
      return null;
    default:
      return task.state_since ?? null;
  }
}

/** Seconds from `since` to `now`, never negative. */
export function secondsBetween(since, now) {
  return Math.max(0, Math.floor((new Date(now) - new Date(since)) / 1000));
}

/** An age in one unit: `40s`, `14m`, `2h`, `3d`. */
export function shortAge(seconds) {
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86400)}d`;
}

/** The age of an activity on the list: `<1m`, `14m`, `2h 5m`, `3d`. */
export function activityAge(seconds) {
  if (seconds < 60) return '<1m';
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) {
    const hours = Math.floor(seconds / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    return minutes === 0 ? `${hours}h` : `${hours}h ${minutes}m`;
  }
  return `${Math.floor(seconds / 86400)}d`;
}

/** The time to the reset of a usage limit: `45m`, `4h10m`, `2d3h`. */
export function timeToReset(now, resetsAt) {
  const minutes = Math.max(0, Math.floor((new Date(resetsAt) - new Date(now)) / 60000));
  const days = Math.floor(minutes / 1440);
  const hours = Math.floor((minutes % 1440) / 60);
  if (days >= 1) return `${days}d${hours}h`;
  if (hours >= 1) return `${hours}h${minutes % 60}m`;
  return `${minutes}m`;
}

/** A utilization (0..1) as a whole percent between 0 and 100. */
export function percent(utilization) {
  const value = Math.round(Number(utilization) * 100);
  return Number.isNaN(value) ? 0 : Math.min(100, Math.max(0, value));
}

/** A token count in at most four characters: `304`, `1.5k`, `120k`, `2.4M`. */
export function scaled(count) {
  if (count < 1000) return String(count);
  const [divisor, unit] = count < 999_500 ? [1000, 'k'] : [1_000_000, 'M'];
  const quotient = count / divisor;
  if (quotient >= 10) return `${Math.round(quotient)}${unit}`;
  const tenths = Math.floor(quotient * 10 + 0.5) / 10;
  return `${Number.isInteger(tenths) ? tenths.toFixed(0) : tenths.toFixed(1)}${unit}`;
}

/** The icon of a step, by what runs in it and who decides. */
export function stepIcon(actionType, decisionBy) {
  switch (actionType) {
    case 'agent':
      return '✨';
    case 'script':
      return '💻';
    case 'profile':
      return '⚖️';
    case 'wait':
      return '✋';
    case 'decision':
      if (decisionBy === 'conductor') return '⚡🔀';
      if (decisionBy === 'human') return '🧑🔀';
      return '🔀';
    default:
      return '';
  }
}

/** The current step of a running task with its icon, or `''`. */
export function currentStep(task) {
  const cursor = task.runner?.execution_cursor;
  const name = (cursor?.current_state ?? '').trim();
  if (!name) return '';
  const icon = stepIcon(cursor.current_action_type, cursor.current_decision_by);
  return icon ? `${icon} ${name}` : name;
}

/**
 * What the queue says about a queued task: why it waits. The place in the
 * queue is not shown: the row order, which the server sets, is the queue.
 */
export function queueText(task) {
  const reason = task.queue?.reason;
  switch (reason?.reason) {
    case 'waiting_for_capacity':
      return `waiting for a slot (${reason.running}/${reason.limit})`;
    case 'controller_offline':
      return `controller offline ${shortAge(secondsBetween(task.queue.since, task.as_of))}`;
    case 'docker_not_answering':
      return 'waits for Docker on the controller';
    case 'admitted':
      return 'accepted, waiting to start';
    case 'catalogue_missing':
      return 'waiting for an approved catalogue';
    case 'task_image_missing':
      return 'waiting for a catalogue with a task image';
    case 'backend_unknown':
      return 'backend unknown';
    default:
      return 'queued';
  }
}

/** The slots of the server's one queue; `null` without tasks. */
export function slots(tasks) {
  if (tasks.length === 0) return null;
  for (const task of tasks) {
    const reason = task.queue?.reason;
    if (reason?.reason === 'waiting_for_capacity') return { used: reason.running, limit: reason.limit };
  }
  return { used: tasks.filter((task) => task.holds_slot).length, limit: null };
}

export function pauseReasonText(task) {
  const reason = task.state === 'paused' ? task.pause_reason : null;
  if (reason?.kind !== 'usage_limit') return null;
  const date = new Date(reason.resumes_at);
  const time = Number.isNaN(date.getTime()) ? '' : date.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', hour12: false });
  return `usage limit of ${reason.harness} — resumes at ${time}`;
}

/**
 * What a failed provisioning with a cause means and what to do next (#308).
 * The same words as `narsor_protocol::display::provisioning_guidance`; an
 * unknown cause has none, and the backend's message is all there is.
 */
const PROVISIONING_GUIDANCE = {
  quota_exceeded: {
    explanation: 'The cluster quota has no room for the workload of this task.',
    nextStep: 'Free resources (pause or archive other tasks) or ask an administrator to raise the quota, then start the task again.',
  },
  image_unavailable: {
    explanation: 'The image of the workload cannot be pulled or does not exist.',
    nextStep: 'Check the image in the catalog and the registry access, then start the task again.',
  },
  unschedulable: {
    explanation: 'No node of the cluster can take the workload now.',
    nextStep: 'Narsor tries again by itself. If it keeps failing, ask an administrator to check the cluster capacity.',
    // Once the resume policy stopped trying (`resume.exhausted`).
    stoppedNextStep: 'Narsor stopped trying. Ask an administrator to check the cluster capacity, then start the task again.',
  },
  refused: {
    explanation: 'The backend refused the workload of this task.',
    nextStep: 'Read the message below, fix its cause, then start the task again.',
  },
};

/**
 * Why the provisioning of `task` failed: the explanation and the next step of
 * its cause (when the backend named a known one) and the backend's own
 * message as the detail. `null` for a task whose provisioning did not fail.
 */
export function provisioningFailure(task) {
  if (!(task.attention ?? []).some((item) => item.kind === 'provisioning_failed')) return null;
  const cause = task.observation?.summary?.cause ?? task.resume?.last_loss?.cause ?? null;
  const guidance = PROVISIONING_GUIDANCE[cause] ?? null;
  const detail = task.observation?.summary?.detail ?? null;
  if (!guidance && !detail) return null;
  const stopped = task.resume?.exhausted != null;
  const nextStep = (stopped && guidance?.stoppedNextStep) || guidance?.nextStep || null;
  return { explanation: guidance?.explanation ?? null, nextStep, detail };
}

/** The line under the header for a lost task, a task the control plane paused or an unavailable harness. */
export function notice(task) {
  const loss = lossState(task);
  if (loss) {
    const role = lossNeedsOwner(loss) ? Role.problem : Role.attention;
    return { role, text: describeLoss(loss) };
  }
  const paused = pauseReasonText(task);
  if (paused) return { role: Role.calm, text: paused };
  const unavailable = task.runner?.default_harness_unavailable;
  if (unavailable) {
    return { role: Role.attention, text: `${unavailable.harness} is not available here; keeping ${unavailable.kept}` };
  }
  return null;
}

function describeLoss(loss) {
  switch (loss.kind) {
    case 'auto_resume':
      return `automatic resume, attempt ${loss.attempt}/${loss.limit}`;
    case 'exhausted':
      return `could not resume automatically: ${exhaustionDetail(loss.reason)}; start again (Actions)`;
    default:
      return 'lost while pausing; waiting for you (Actions)';
  }
}

/** The reason an automatic resume gave up, without the server's prefix. */
export function exhaustionDetail(reason) {
  const detail = String(reason).replace(/^could not resume automatically: /, '');
  return detail === 'the workload was lost' ? 'runner lost' : detail;
}

/** `'archived'`, `'not_started'` or `'started'`: whether a task has details to read. */
export function readiness(task) {
  if (task.state === 'archived') return 'archived';
  if (!task.runner && task.state === 'queued') return 'not_started';
  return 'started';
}

/** The pull request of a workspace: its label and, when safe, its address. */
export function pullRequest(workspace) {
  const url = safeLinkUrl(workspace.pr_url);
  let number = String(workspace.pr ?? '').trim().replace(/^#/, '');
  if (!number && workspace.pr_url) {
    const last = String(workspace.pr_url).split('/').filter(Boolean).pop() ?? '';
    if (/^\d+$/.test(last)) number = last;
  }
  if (!number && !url) return null;
  return { label: number ? `#${number}` : 'PR', url };
}

/**
 * The pull request links of a task a browser can open, one per workspace
 * with a safe address, labelled as in the TUI: `[workspace] PR #24`.
 */
export function pullRequestLinks(task) {
  return (task.workspaces ?? []).flatMap((workspace) => {
    const pr = pullRequest(workspace);
    if (!pr?.url) return [];
    const text = pr.label === 'PR' ? 'PR' : `PR ${pr.label}`;
    return [{ label: `[${workspace.name ?? ''}] ${text}`, url: pr.url }];
  });
}

/** `url` when it is an absolute http(s) address with a host; else `null`. */
export function safeLinkUrl(url) {
  if (typeof url !== 'string' || /[\s\u0000-\u001f\u007f]/.test(url)) return null;
  try {
    const parsed = new URL(url);
    return (parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.host ? url : null;
  } catch {
    return null;
  }
}

/** The branches of a workspace: `branch → base`, or the one that exists. */
export function branchText(workspace) {
  const { branch, base_branch: base } = workspace;
  if (branch && base && branch !== base) return `${branch} → ${base}`;
  return branch || base || '';
}

/** The form of a noun after `count`: `one` for 1, `other` for the rest. */
export function pluralEn(count, one, other) {
  return count === 1 ? one : other;
}

/** The word for `count` tasks. */
export function tasksWord(count) {
  return pluralEn(count, 'task', 'tasks');
}

// ---------------------------------------------------------------------------
// Automation queues (R21, R23)

/** The glyph of a task whose current wait episode is on an automation queue. */
export const QUEUE_ENTRY_GLYPH = '◎';

/**
 * The one mark of a task whose current episode has a queue entry (R21):
 * the control plane knows it from its own entries, so it says nothing about
 * automation runs. `null` when the task has no entry.
 */
export function queueEntryMark(task) {
  const entry = task?.queue_entry;
  if (!entry?.queue) return null;
  return { glyph: QUEUE_ENTRY_GLYPH, queue: entry.queue, text: `queue ${entry.queue} · ${entry.step}` };
}

// Prompt authors and the raw record. The words mirror the one table in
// `crates/narsor-protocol/src/chat.rs` (`PromptSpeaker`, `USER_CONTENT_MARK`,
// `ELEMENT_FIELDS`); a test in `src/lib.rs` fails when they drift.

/** The name a prompt header shows, by speaker. */
export const PROMPT_LABELS = Object.freeze({ user: 'USER', narsor: 'NARSOR', conductor: 'CONDUCTOR' });

/** Appended to the Narsor label when the prompt embeds content the user supplied. */
export const USER_CONTENT_MARK = ' (user content)';

/** The speaker of a prompt by its `author` wire value; absent or unknown is Narsor. */
export function promptSpeaker(author) {
  if (author === 'user') return 'user';
  if (author === 'conductor') return 'conductor';
  return 'narsor';
}

/** The name a prompt header shows for `author`, with the mark for user content. */
export function promptHeaderLabel(author) {
  const label = PROMPT_LABELS[promptSpeaker(author)];
  return author === 'engine_user' ? `${label}${USER_CONTENT_MARK}` : label;
}

/** The field names of every element kind, in the order the raw record lists them. */
export const ELEMENT_FIELDS = Object.freeze({
  prompt: ['text', 'resumed_session', 'purpose', 'author'],
  user_message: ['text'],
  thinking: ['text', 'redacted'],
  agent_text: ['text'],
  agent_question: ['question', 'options', 'source', 'call_id'],
  tool_call: ['call_id', 'tool', 'summary', 'input'],
  tool_result: ['call_id', 'tool', 'call_summary', 'status', 'content', 'truncated'],
  session_started: ['session_id', 'model', 'cli_version', 'cwd', 'permission_mode'],
  run_result: ['text', 'structured_output', 'stop_reason', 'is_error', 'cost_usd', 'usage', 'subagent_stats', 'turns', 'duration_ms'],
  technical: ['category', 'summary', 'data'],
  unclassified: ['reason'],
  unrecognized: [],
});

/**
 * The value of a field the server omits when it has its default. Such a
 * field is never absent, so the raw record shows the default, as the TUI does.
 */
const FIELD_DEFAULTS = Object.freeze({
  thinking: { redacted: false },
  agent_question: { options: [] },
  tool_call: { summary: '', input: null },
  tool_result: { content: '', truncated: false },
  run_result: { is_error: false },
  technical: { summary: '' },
});

const NONE = '(none)';

/** A value of the raw record: its JSON form on one line, `(none)` when absent. */
function recordValue(value) {
  return value === undefined ? NONE : JSON.stringify(value);
}

/**
 * Every datum of a conversation entry, one field per line, as the TUI's raw
 * view shows it: number, time, source, subagent, each element with all its
 * fields, then `raw:`.
 */
export function rawRecordLines(entry) {
  const lines = [
    `entry: ${entry.entry_number}`,
    `timestamp: ${entry.timestamp}`,
    `source: ${entry.source ?? NONE}`,
    `subagent.id: ${recordValue(entry.subagent?.id)}`,
    `subagent.name: ${recordValue(entry.subagent?.name)}`,
  ];
  const elements = entry.elements ?? [];
  if (elements.length === 0) lines.push(`elements: ${NONE}`);
  elements.forEach((element, index) => {
    const kind = Object.hasOwn(ELEMENT_FIELDS, element.kind) ? element.kind : 'unrecognized';
    const defaults = FIELD_DEFAULTS[kind] ?? {};
    lines.push(`element ${index + 1}:`, `  kind: ${kind}`);
    for (const field of ELEMENT_FIELDS[kind]) {
      const value = Object.hasOwn(element, field) ? element[field] : defaults[field];
      lines.push(`  ${field}: ${recordValue(value)}`);
    }
  });
  lines.push('raw:');
  return lines;
}
