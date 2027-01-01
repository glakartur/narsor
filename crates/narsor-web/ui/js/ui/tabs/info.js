// *Info*: the sealed inputs, the workflow, the workspace, the runner and the
// controller of the task (labels from `src/tui/task_app/tabs/info.rs`), and
// the attempts of the task that the egress filter blocked.

import { html } from '../../lib.js';
import { pauseReasonText, secondsBetween, shortAge } from '../../model.js';
import { AttemptTable } from '../egress.js';
import { useRead } from '../read.js';

const STATE_NAME = {
  queued: 'queued', running: 'running', human_needed: 'waiting for you', paused: 'paused',
  finished: 'finished', error: 'error', archived: 'archived',
};

function ago(task, at) {
  return at ? `${shortAge(secondsBetween(at, task.as_of))} ago` : '';
}

// The newer of the runner's last contact and its last snapshot: a heartbeat
// that changes nothing moves only the contact, so the snapshot time alone
// grows old on an idle task. Without a contact time: the snapshot time.
function lastHeardAt(runner) {
  const contact = runner.last_contact_at;
  return contact && Date.parse(contact) > Date.parse(runner.observed_at) ? contact : runner.observed_at;
}

function slotText(task) {
  if (task.holds_slot) return 'taken';
  if (task.queue && task.state === 'queued' && task.resume?.next_attempt_at) return 'queued after resume: gets a slot first';
  if (task.state === 'human_needed' || task.state === 'paused') return 'no slot: an answer or a resume brings the task back';
  return 'none';
}

function queueText(queue) {
  const reason = queue?.reason;
  switch (reason?.reason) {
    case 'waiting_for_capacity': return `waiting for a slot: ${reason.running} of ${reason.limit} taken`;
    case 'controller_offline': return 'controller offline: nothing starts';
    case 'docker_not_answering': return 'waits for Docker on the controller: start Docker there';
    case 'admitted': return 'admitted, waits for the controller to start it';
    case 'catalogue_missing': return 'no catalogue is approved: nothing starts before that (narsor-cli catalog approve)';
    case 'task_image_missing': return 'the catalogue has no task image: approve one with an image (narsor-cli catalog approve)';
    case 'backend_unknown': return `backend unknown: ${reason.detail ?? ''}`;
    default: return queue?.message ?? '';
  }
}

function Sheet({ title, rows }) {
  const shown = rows.filter(([, value]) => value !== null && value !== undefined && value !== '');
  return html`<section class="sheet">
    <h3>${title}</h3>
    <dl class="facts">${shown.map(([label, value, role]) => html`<dt>${label}</dt><dd class=${role ? `role-${role}` : ''}>${value}</dd>`)}</dl>
  </section>`;
}

/** The blocked attempts of one task, from a read of `useRead`. */
export function BlockedAttempts({ read }) {
  return html`<section class="sheet">
    <h3>Blocked network attempts</h3>
    ${read.loading && !read.data && html`<p class="muted">loading…</p>`}
    ${read.error && html`<p class="role-problem">${read.error}</p>`}
    ${read.data && html`<${AttemptTable} records=${read.data.records} />`}
  </section>`;
}

function TaskBlockedAttempts({ api, task }) {
  const read = useRead((signal) => api.taskEgressAttempts(task.task_id, signal), `${task.task_id}:${task.revision}`);
  return html`<${BlockedAttempts} read=${read} />`;
}

export function Info({ api, task }) {
  const runner = task.runner;
  const observation = task.observation;
  const controller = task.controller;
  const answers = (task.inputs ?? []).map((input) => ['answer', `${input.status} · ${ago(task, input.updated_at)}${input.detail ? ` · ${input.detail}` : ''}`]);
  return html`<div class="info">
    <${Sheet} title="Sealed inputs" rows=${[
      ['task', task.task_id],
      ['created', `${new Date(task.created_at).toLocaleString('en-GB')} (${ago(task, task.created_at)})`],
      ['launch digest', task.launch_digest],
      ['environment', task.environment_identity ?? 'not assembled yet: the controller assembles it at the first start'],
      ['ticket', task.ticket],
      ['title', task.title],
      ...(answers.length ? answers : [['answers', 'none', 'done']]),
    ]} />
    <${Sheet} title="Workflow" rows=${[
      ['workflow', `${task.workflow_id} v${task.workflow_version}`],
      ['state', STATE_NAME[task.state] ?? task.state],
      ['pause reason', pauseReasonText(task)],
      ['slot', slotText(task)],
      ['queue', task.queue ? queueText(task.queue) : null],
      ['archive', task.archive ? (task.archive.completed_at ? `archived ${ago(task, task.archive.completed_at)}` : `archiving requested ${ago(task, task.archive.requested_at)}`) : null, 'done'],
    ]} />
    <${Sheet} title="Workspace" rows=${observation ? [
      ['workload', observation.summary?.workload_present ? 'present' : 'none'],
      ['storage', observation.summary?.storage_present ? 'present' : 'none'],
      ['observation', `${observation.observation?.kind ?? ''} · ${observation.freshness === 'live' ? 'current' : 'stale'} · ${ago(task, observation.observed_at)}`],
      ['detail', observation.summary?.detail, 'done'],
    ] : [['observation', 'nothing yet', 'done']]} />
    <${Sheet} title="Runner" rows=${runner ? [
      ['status', runner.execution_status],
      ['step', runner.execution_cursor?.current_state],
      ['incarnation', runner.incarnation, 'done'],
      ['last contact', `${runner.freshness === 'live' ? 'current' : 'stale'} · ${ago(task, lastHeardAt(runner))}`],
      ['problem', runner.problem ? `${runner.problem.code}: ${runner.problem.message}` : null, 'problem'],
      ['conductor', runner.conductor_available ? 'available' : `unavailable: ${runner.conductor_unavailable_reason ?? ''}`],
      ['harness', runner.default_harness_unavailable ? `${runner.default_harness_unavailable.harness} unavailable: keeps ${runner.default_harness_unavailable.kept}` : null, 'attention'],
    ] : [['status', 'the runner has not reported yet', 'done']]} />
    <${Sheet} title="Controller" rows=${controller ? [
      ['controller', controller.controller_id],
      ['state', controller.freshness === 'live' ? 'online' : 'offline', controller.freshness === 'live' ? 'live' : 'attention'],
      ['heartbeat', controller.last_heartbeat_at ? ago(task, controller.last_heartbeat_at) : 'never', 'done'],
      ['lease epoch', String(controller.lease_epoch), 'done'],
    ] : [['controller', 'none holds the lease', 'attention']]} />
    ${api && html`<${TaskBlockedAttempts} api=${api} task=${task} />`}
  </div>`;
}
