// Texts the views show that are not about one task's state: harness names,
// usage limits, the harness of the header. Pure functions, tested in Node.

import { percent, scaled, timeToReset } from './model.js';

const HARNESS_SHORT = {
  'claude-code': 'claude',
  codex: 'codex',
  opencode: 'opencode',
  'github-copilot': 'copilot',
};

/** The short name of a harness id; an unknown id as it is. */
export function harnessShort(id) {
  return HARNESS_SHORT[id] ?? id;
}

/**
 * How old a usage reading is: `3m temu`, in the units of `timeToReset`;
 * `null` while it is under a minute old or has no time. The harness reports a
 * limit only when one of its own requests sees it change, so a reading can
 * trail the value the person sees in the harness itself.
 */
export function usageAge(now, observedAt) {
  if (!observedAt) return null;
  const minutes = Math.floor((new Date(now) - new Date(observedAt)) / 60000);
  if (!(minutes >= 1)) return null;
  return `${timeToReset(observedAt, now)} temu`;
}

/**
 * The usage limits of the header: one group per harness, each with its
 * limits as `{text, role}`, and `age` when the reading is not fresh. Example
 * text: `5h 1% ↻4h10m`.
 */
export function usageGroups(usage, now) {
  return (usage?.harnesses ?? []).map((harness) => {
    const age = usageAge(now, harness.observed_at);
    return {
      name: harnessShort(harness.harness),
      limits: (harness.limits ?? []).map((limit) => ({
        text: `${limit.window} ${percent(limit.utilization)}% ↻${timeToReset(now, limit.resets_at)}`,
        role: limit.status === 'allowed_warning' ? 'attention' : limit.status === 'rejected' ? 'problem' : null,
      })),
      ...(age ? { age } : {}),
    };
  });
}

/** The harness text of the header, as in the TUI. */
export function harnessText(snapshot, pending) {
  if (pending) return `harness ${pending}…`;
  if (!snapshot) return 'harness ?';
  return snapshot.override ? `harness ${snapshot.effective}` : `harness ${snapshot.effective} (konfiguracja)`;
}

// ---------------------------------------------------------------------------
// Task details (U6)


/** The first line of a text, trimmed, cut to `limit` characters with `…`. */
export function firstLine(text, limit = 80) {
  return elide(String(text ?? '').split('\n')[0], limit);
}

export function elide(text, limit) {
  const chars = [...String(text ?? '').trim()];
  return chars.length <= limit ? chars.join('') : `${chars.slice(0, limit).join('')}…`;
}

/** The first 8 characters of an id, or `unknown`. */
export function shortAttempt(id) {
  return id ? String(id).slice(0, 8) : 'unknown';
}

function shownValue(value) {
  return firstLine(typeof value === 'string' ? value : JSON.stringify(value));
}

/** The one-line detail of a workflow event, as in `src/tui/event_text.rs`. */
export function eventDetail(data) {
  const d = data ?? {};
  switch (d.type) {
    case 'workflow_started': return `workflow_started  ${d.workflow_id}`;
    case 'workflow_paused': return `workflow_paused  ${d.reason}`;
    case 'workflow_resumed': return 'workflow_resumed';
    case 'workflow_completed': return 'workflow_completed';
    case 'workflow_failed': return `workflow_failed  ${d.error}`;
    case 'workflow_cancelled': return `workflow_cancelled  ${d.reason}`;
    case 'state_entered': return `state_entered  ${d.state_id}`;
    case 'state_exited': return `state_exited  ${d.state_id} → ${d.output_label}`;
    case 'action_started': return `action_started  ${d.state_id} (${d.action_type})`;
    case 'action_completed': return `action_completed  ${d.output_label}`;
    case 'action_failed': return `action_failed  ${d.error}`;
    case 'action_attempt_failed': return `action_attempt_failed  ${d.error} (retrying in ${d.retry_in_ms}ms)`;
    case 'action_retrying': return `action_retrying  attempt ${d.retry_count}`;
    case 'action_output_rejected':
      return `action_output_rejected  attempt ${shortAttempt(d.action_execution_id)}: ${firstLine(d.reason)}`;
    case 'output_reprompted':
      return `output_reprompted  by ${d.by} (attempt ${shortAttempt(d.action_execution_id)}, after ${shortAttempt(d.previous_attempt)})`;
    case 'decision_requested': return `decision_requested  ${d.provider}`;
    case 'decision_made': return `decision_made  ${d.provider} → ${d.output_label}`;
    case 'human_input_requested': return `human_input_requested  ${d.instruction}`;
    case 'human_input_received': {
      const by = d.answered_by ?? 'operator';
      if (d.close_reason && d.close_reason !== 'answered') return `human_input_received  closed by ${d.close_reason} (${by})`;
      return d.output_label ? `human_input_received  ${by} → ${d.output_label}` : `human_input_received  ${by}`;
    }
    case 'problem_raised': return `problem_raised  ${d.kind} in ${d.state_id}: ${firstLine(d.reason)}`;
    case 'conductor_started': return `conductor_started  ${d.purpose} (${d.trigger})`;
    case 'conductor_finished':
      return d.error ? `conductor_finished  ${d.outcome}: ${firstLine(d.error)}` : `conductor_finished  ${d.outcome}`;
    case 'conductor_decision': {
      const confidence = d.confidence ?? 'low';
      return d.output_label
        ? `conductor_decision  ${d.kind} → ${d.output_label} (${confidence})`
        : `conductor_decision  ${d.kind} (${confidence})`;
    }
    case 'conductor_decision_undone': return `conductor_decision_undone  ${d.decision_id} → ${d.state_id}`;
    case 'human_transition_selected': return `human_transition_selected  ${d.from_state} → ${d.to_state}`;
    case 'step_profile_changed': {
      const clamp = d.clamped ? ` (clamped, requested ${d.requested_model ?? '-'} / ${d.requested_effort ?? '-'})` : '';
      return `step_profile_changed  ${d.step_id}: ${d.to_model ?? 'default'} / ${d.to_effort ?? 'default'}${clamp}`;
    }
    case 'variable_changed_by_conductor':
      return `variable_changed  ${d.variable} = ${shownValue(d.to)}`;
    case 'variable_set_by_workflow':
      return `variable_set  ${d.variable} = ${shownValue(d.value)} (${d.state_id}, ${d.output_label})`;
    case 'transition_taken': return `transition_taken  ${d.from_state} → ${d.to_state} (${d.output_label})`;
    case 'entry_limit_reached': return `entry_limit_reached  ${d.state_id} (${d.entries}/${d.max_entries})`;
    case 'entry_limit_decision': return `entry_limit_decision  ${d.state_id} → ${d.decision}`;
    case 'entry_limit_counter_reset': return `entry_limit_reset  ${d.state_id} (${d.previous_entries})`;
    case 'artifact_created': return `artifact_created  ${d.artifact_id}`;
    case 'external_event_received': return `external_event_received  ${d.event_type}`;
    case 'error': return `error  ${d.message}`;
    case 'agent_session_started':
      return d.resumed_session
        ? `agent_session_started  ${d.harness} (attempt ${shortAttempt(d.action_execution_id)}, resuming ${shortAttempt(d.resumed_session)})`
        : `agent_session_started  ${d.harness} (attempt ${shortAttempt(d.action_execution_id)})`;
    case 'agent_session_completed':
      return `agent_session_completed  attempt ${shortAttempt(d.action_execution_id)} (session ${shortAttempt(d.harness_session_id)})`;
    case 'agent_session_failed':
      return `agent_session_failed  ${d.error} (attempt ${shortAttempt(d.action_execution_id)})`;
    case 'permission_denied_ignored': {
      const source = d.source ? `subagent ${elide(d.source.name, 40)}` : 'agent';
      return ['odmowa pominięta', source, elide(d.tool_name, 40), elide(d.summary, 80)].filter(Boolean).join(' · ');
    }
    case 'environment_refreshed': return `environment_refreshed  by ${d.requested_by}`;
    case 'agent_message':
      return `agent_message  (${d.role}) attempt ${shortAttempt(d.action_execution_id)}: ${firstLine(d.content)}`;
    default:
      return 'unknown_event';
  }
}

function addCounts(sum, counts) {
  if (!counts) return sum;
  const base = sum ?? { input: 0, output: 0 };
  return { input: base.input + (counts.input ?? 0), output: base.output + (counts.output ?? 0) };
}

function addCost(sum, cost) {
  return typeof cost === 'number' ? (sum ?? 0) + cost : sum;
}

/** Adds the subagents the conductor started, and their tokens, when any ran. */
function addConductorSubagents(sum, stats) {
  if (!(stats?.spawned > 0)) return;
  sum.conductorCount += stats.spawned;
  sum.conductorTokens += stats.tokens ?? 0;
}

/** Adds one reading of the conductor's use: tokens, cost and subagents. */
function addConductor(sum, total, cost, stats) {
  sum.conductor = addCounts(sum.conductor, total);
  sum.conductorCost = addCost(sum.conductorCost, cost);
  addConductorSubagents(sum, stats);
}

/**
 * The usage of a timeline, summed: its positions, and what its conductor
 * used in runs without a position (`conductor_usage`); `null` when none
 * reported. The conductor's subagents add no cost: its cost includes them.
 */
export function sumUsage(timeline) {
  let sum = null;
  const start = () => sum ??= {
    total: null, subagents: null, count: 0, cost: null,
    conductor: null, conductorCost: null, conductorCount: 0, conductorTokens: 0,
  };
  for (const position of timeline?.positions ?? []) {
    const usage = position.usage;
    if (!usage) continue;
    start();
    sum.total = addCounts(sum.total, usage.total);
    sum.subagents = addCounts(sum.subagents, usage.subagents);
    sum.count += usage.subagent_count ?? 0;
    sum.cost = addCost(sum.cost, usage.cost_usd);
    addConductor(sum, usage.conductor_total, usage.conductor_cost_usd, usage.conductor_subagent_stats);
  }
  const bucket = timeline?.conductor_usage;
  if (bucket) {
    start();
    addConductor(sum, bucket.total, bucket.cost_usd, bucket.subagent_stats);
  }
  return sum;
}

const money = (value) => `$${value.toFixed(2)}`;
const tokens = (counts) => `↑${scaled(counts.input)} ↓${scaled(counts.output)}`;
const together = (count) => `↕${scaled(count)}`;
const group = (parts) => parts.filter(Boolean).join(' ');

/** The task usage row: `razem $… · ✨ $… ↑… ↓… (◈ n …) · ⚡ $… ↑… ↓… (◈ n ↕…)`; `null` when nothing. */
export function usageLine(sum) {
  if (!sum) return null;
  const parts = [];
  if (sum.cost !== null || sum.conductorCost !== null) parts.push(`razem ${money((sum.cost ?? 0) + (sum.conductorCost ?? 0))}`);
  const subs = sum.subagents && sum.subagents.input + sum.subagents.output > 0
    ? `(${group(['◈', sum.count > 0 ? String(sum.count) : null, tokens(sum.subagents)])})`
    : null;
  if (sum.cost !== null || sum.total) {
    parts.push(group(['✨', sum.cost !== null ? money(sum.cost) : null, sum.total ? tokens(sum.total) : null, subs]));
  }
  const conductorSubs = sum.conductorCount > 0
    ? `(${group(['◈', String(sum.conductorCount), sum.conductorTokens > 0 ? together(sum.conductorTokens) : null])})`
    : null;
  if (sum.conductorCost !== null || sum.conductor || conductorSubs) {
    parts.push(group(['⚡', sum.conductorCost !== null ? money(sum.conductorCost) : null, sum.conductor ? tokens(sum.conductor) : null, conductorSubs]));
  }
  return parts.length ? parts.join(' · ') : null;
}

/**
 * The second line of a *Przebieg* step: harness, model, effort, cost,
 * tokens, subagents. A figure the harness did not report is left out.
 */
export function stepDetails(position) {
  const usage = position.usage;
  return [
    position.harness,
    position.model,
    position.effort,
    typeof usage?.cost_usd === 'number' ? money(usage.cost_usd) : null,
    usage?.total ? tokens({ input: usage.total.input ?? 0, output: usage.total.output ?? 0 }) : null,
    usage?.subagent_count ? `◈ ${usage.subagent_count}` : null,
  ].filter(Boolean).join(' · ');
}

export const STORAGE_DELETED = 'storage usunięty przy archiwizacji';

/**
 * What the history shows of an archived task's run, from its timeline read
 * `{data, error, loading}`: a loading or error text, the "storage deleted"
 * text when no timeline came back, else the usage row and the timeline.
 */
export function archivedRun(read) {
  if (read.loading) return { kind: 'loading', text: 'wczytuję…' };
  if (read.error) return { kind: 'error', text: read.error };
  const timeline = read.data?.timeline ?? null;
  if (!timeline?.positions?.length) return { kind: 'missing', text: STORAGE_DELETED };
  return { kind: 'steps', usage: usageLine(sumUsage(timeline)), timeline };
}

/**
 * The *Info* row that says whether the task's environment still matches the
 * catalogue, from the read of the task with `?drift=true` (`{data, error,
 * loading}`), as `{text, role}` — or `null`: while it is read, when the
 * environment matches, when the task has ended and when the server does not
 * compare. Texts as in `src/tui/task_app/tabs/info.rs`.
 */
export function driftRow(read) {
  if (read.loading) return null;
  if (read.error) return { text: 'nie udało się sprawdzić zgodności z katalogiem', role: 'done' };
  const drift = read.data?.environment_drift;
  switch (drift?.status) {
    case 'differs': return { text: 'różni się od katalogu — użyj akcji „Odśwież środowisko”', role: 'attention' };
    case 'catalogue_problem': return { text: `katalogu nie da się odczytać: ${drift.reason ?? ''}`, role: 'attention' };
    default: return null;
  }
}

/** Whether a conversation read stops after `page`, asked `from`. */
export function pagingDone(page, from) {
  if (page?.status !== 'recorded') return true;
  return !page.entries?.length || page.closed || page.truncated_tail || page.next_entry <= from;
}

/**
 * The entries of a conversation as items to draw: an entry of the main
 * agent stays one item; consecutive entries of one subagent become one
 * group `{subagent, entries, errors}`.
 */
export function groupEntries(entries) {
  const items = [];
  for (const entry of entries) {
    const sub = entry.subagent;
    if (!sub) {
      items.push({ entry });
      continue;
    }
    const last = items[items.length - 1];
    const errors = (entry.elements ?? []).filter((element) => element.kind === 'tool_result' && element.status === 'error').length;
    if (last?.subagent?.id === sub.id) {
      last.entries.push(entry);
      last.errors += errors;
    } else {
      items.push({ subagent: sub, entries: [entry], errors });
    }
  }
  return items;
}

/** The attempts of a position whose conversation is recorded. */
export function attemptsOf(position) {
  if (position?.conversation?.state !== 'recorded') return [];
  if (position.attempts?.length) return position.attempts;
  return position.action_execution_id ? [position.action_execution_id] : [];
}

/** The status glyph of a timeline position. */
export function positionGlyph(status) {
  return { succeeded: '✓', failed: '✗', interrupted: '✗', in_progress: '●', awaiting_decision: '?' }[status] ?? '·';
}

/** The role of a timeline position status. */
export function positionRole(status) {
  return { succeeded: 'done', failed: 'problem', interrupted: 'problem', in_progress: 'live', awaiting_decision: 'attention' }[status] ?? 'done';
}

/** A duration in one or two units: `45s`, `3m 05s`, `1h 02m`. */
export function duration(ms) {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${String(seconds % 60).padStart(2, '0')}s`;
  return `${Math.floor(minutes / 60)}h ${String(minutes % 60).padStart(2, '0')}m`;
}

/** A clock time `HH:MM:SS` in the browser's zone. */
export function clock(at) {
  const date = new Date(at);
  return Number.isNaN(date.getTime()) ? '' : date.toLocaleTimeString('pl-PL', { hour12: false });
}

// ---------------------------------------------------------------------------
// Automation queues (U11)

/** A date and time in the browser's zone; `''` for none. */
export function dateTime(at) {
  if (!at) return '';
  const date = new Date(at);
  return Number.isNaN(date.getTime()) ? '' : date.toLocaleString('pl-PL', { hour12: false });
}

/** An interval in the largest whole unit: `co 45s`, `co 5m`, `co 2h`. */
export function intervalText(seconds) {
  if (seconds % 3600 === 0) return `co ${seconds / 3600}h`;
  if (seconds % 60 === 0) return `co ${seconds / 60}m`;
  return `co ${seconds}s`;
}

/** The schedule of a queue: `co 5m` or `cron 0 9 * * 1 (UTC)`. */
export function scheduleText(queue) {
  if (queue?.cron) return `cron ${queue.cron} (UTC)`;
  if (typeof queue?.interval_secs === 'number') return intervalText(queue.interval_secs);
  return '—';
}

const MODE_TEXT = {
  on_episodes: 'on_episodes — dla wpisów kolejki',
  always: 'always — przy każdym uruchomieniu harmonogramu',
};

/** The run mode with what it means; an unknown mode as it is. */
export function modeText(mode) {
  if (!mode) return '—';
  return MODE_TEXT[mode] ?? mode;
}

const AUTOMATION_STATE = {
  active: { text: 'aktywna', role: 'live', stopped: false },
  error: { text: 'błąd', role: 'problem', stopped: true },
};

/**
 * The state of an automation as `{text, role, stopped}`. A stopped one runs
 * again when its queue file, `automation.yaml` or `check` script changes in
 * the catalogue.
 */
export function automationState(state) {
  return AUTOMATION_STATE[state] ?? { text: String(state ?? '?'), role: 'done', stopped: false };
}

/** The latest finished run: `#4 succeeded · 12.11.2026, 10:05:00`; `null` for none. */
export function lastRunText(run) {
  if (!run) return null;
  return `#${run.sequence} ${run.status} · ${dateTime(run.finished_at)}`;
}

/**
 * How one automation processed one queue entry (R23), as `{text, role}`
 * parts: a run checks it now, the last run time, the newest error.
 */
export function entryAutomationParts(view) {
  const parts = [];
  if (view?.running) parts.push({ text: 'sprawdza teraz', role: 'live' });
  if (view?.last_run_at) parts.push({ text: `ostatni przebieg ${dateTime(view.last_run_at)}`, role: 'done' });
  const error = view?.last_error;
  if (error) {
    const code = error.exit_code !== undefined && error.exit_code !== null ? `, kod ${error.exit_code}` : '';
    parts.push({ text: `błąd ${error.status}${code}: ${firstLine(error.error, 160)}`, role: 'problem' });
  }
  if (!parts.length) parts.push({ text: 'jeszcze nie sprawdzony', role: 'done' });
  return parts;
}

// ---------------------------------------------------------------------------
// Entry and exit scripts of a watched gate (R20): a control-plane overlay on
// the runner timeline. Without `task.gate_automation` (a server from before
// it, a gate without scripts) the runner status shows unchanged.

const GATE_PHASE = {
  entering: { text: '⏳ czeka na skrypty wejścia', role: 'live' },
  ready: { text: 'wejście gotowe', role: 'done' },
  entry_failed: { text: '✗ skrypt wejścia nie powiódł się', role: 'problem' },
  exiting: { text: '⏳ czeka na skrypty wyjścia', role: 'live' },
  released: { text: 'skrypty wyjścia zakończone', role: 'done' },
};

const EXIT_AUTHOR = {
  person: 'osoba', automation: 'automatyzacja', operator: 'operator', task_end: 'koniec zadania', runner: 'runner',
};

/** The label of the gate's position: the latest entry into its state; `null` for none. */
export function gatePositionLabel(positions, gate) {
  if (!gate?.step) return null;
  const found = [...(positions ?? [])].reverse().find((p) => p.state_id === gate.step);
  return found?.label ?? null;
}

/**
 * `positions` with the gate's overlay: while an entry script failed its last
 * attempt and the runner still has the gate in progress, the gate shows
 * `failed`, with the failed script as its error.
 */
export function gateOverlay(positions, gate) {
  const list = positions ?? [];
  if (gate?.phase !== 'entry_failed') return list;
  const label = gatePositionLabel(list, gate);
  return list.map((p) => {
    if (p.label !== label || !['in_progress', 'awaiting_decision'].includes(p.status)) return p;
    const hook = (gate.hooks ?? []).find((h) => h.hook === 'in' && h.status === 'failed');
    const error = hook
      ? `skrypt wejścia ${hook.automation}: próba ${hook.attempts} z ${hook.max_attempts} nieudana${hook.last_error ? `: ${firstLine(hook.last_error, 120)}` : ''}`
      : 'skrypt wejścia nie powiódł się';
    return { ...p, status: 'failed', error };
  });
}

/**
 * The lines under the gate's step, as `{text, role}`: where its scripts
 * stand, then every ended attempt (never a step of its own).
 */
export function gateLines(gate) {
  if (!gate) return [];
  const phase = GATE_PHASE[gate.phase] ?? { text: 'stan skryptów nieznany', role: 'done' };
  let head = `kolejka ${gate.queue} · ${phase.text}`;
  if (gate.exit) head += ` · wyjście ${gate.exit.choice ?? ''} (${EXIT_AUTHOR[gate.exit.author] ?? 'nieznany autor'})`;
  const lines = [{ text: head, role: phase.role }];
  for (const hook of gate.hooks ?? []) {
    const word = hook.hook === 'out' ? 'wyjście' : 'wejście';
    for (const entry of hook.log ?? []) {
      let text = `${word} · ${hook.automation} · próba ${entry.attempt} z ${hook.max_attempts}`;
      let role = 'done';
      if (entry.error) {
        text += ` · ✗ ${firstLine(entry.error, 120)}`;
        role = 'problem';
      } else if (entry.skipped) {
        text += ` · pominięta: ${firstLine(entry.skipped, 120)}`;
      } else {
        text += ' · ✓ udana';
      }
      if (entry.retry_at) text += ` · następna próba ${clock(entry.retry_at)}`;
      lines.push({ text, role });
    }
    if (hook.waiting_for) {
      lines.push({
        text: `${word} · ${hook.automation} · ⏳ czeka na plik katalogu ${hook.waiting_for}: popraw lub usuń plik albo uruchom krok ponownie`,
        role: 'attention',
      });
    }
  }
  return lines;
}

/**
 * The `scrollTop` that keeps the bottom visible line of a scroll container
 * in place when its visible height changes from `oldHeight` to `newHeight`
 * (the answer panel below it grew or shrank). Clamped to the content.
 */
export function bottomAnchoredScrollTop({ scrollTop, scrollHeight, oldHeight, newHeight }) {
  const top = scrollTop + oldHeight - newHeight;
  return Math.min(Math.max(0, top), Math.max(0, scrollHeight - newHeight));
}
