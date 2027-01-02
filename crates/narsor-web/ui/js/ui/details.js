// The details of the selected task: the header (workspaces, status row,
// usage row, notice) and the six tabs, in the TUI's order, then the answer
// panel.

import { html } from '../lib.js';
import {
  branchText, lossTermination, notice, provisioningFailure, pullRequest, queueEntryMark, queueText, readiness, secondsBetween, shortAge,
  shortIdentifier, stateIcon, statusWord, stepIcon, titleOf,
} from '../model.js';
import { STORAGE_DELETED, sumUsage, usageLine } from '../text.js';
import { AnswerPanel } from './answer.js';
import { useRead } from './read.js';
import { Conductor } from './tabs/conductor.js';
import { Conversation } from './tabs/conversation.js';
import { Events } from './tabs/events.js';
import { Info } from './tabs/info.js';
import { Progress } from './tabs/progress.js';
import { State } from './tabs/state.js';

export const TABS = [
  ['conversation', 'Conversation'],
  ['progress', 'Progress'],
  ['events', 'Events'],
  ['conductor', 'Conductor'],
  ['state', 'State'],
  ['info', 'Info'],
];

const TERMINAL = new Set(['completed', 'failed', 'cancelled']);

/** The parts of the status row after the word, sorted by role as in the TUI. */
function statusParts(task, timeline) {
  const parts = [];
  const workflow = { text: `${task.workflow_id} v${task.workflow_version}`, role: 'done' };
  if (task.state === 'queued') return [{ text: queueText(task), role: 'calm' }, workflow];
  const cursor = task.runner?.execution_cursor;
  const count = timeline?.positions?.length;
  const name = cursor?.current_state ? `${stepIcon(cursor.current_action_type, cursor.current_decision_by)} ${cursor.current_state}`.trim() : '';
  if (count || name) parts.push({ text: ['step', count ? String(count) : null, count && name ? '·' : null, name || null].filter(Boolean).join(' '), role: 'calm' });
  parts.push(workflow);
  const until = TERMINAL.has(task.runner?.execution_status) ? task.runner.observed_at : task.as_of;
  parts.push({ text: shortAge(secondsBetween(task.created_at, until)), role: 'done' });
  if (task.state === 'running' && task.controller?.freshness !== 'live') {
    let text = 'no controller';
    if (task.controller) {
      text = task.controller.last_heartbeat_at
        ? `controller offline ${shortAge(secondsBetween(task.controller.last_heartbeat_at, task.as_of))}`
        : 'controller offline';
    }
    parts.push({ text, role: 'attention' });
  }
  const order = { attention: 0, calm: 1, done: 2 };
  return parts.sort((a, b) => order[a.role] - order[b.role]);
}

/**
 * The status row: the state's icon and word, then `parts` (`{ text, role }`)
 * each after a separator, then whatever `children` add.
 */
export function StatusRow({ task, parts, children }) {
  const icon = stateIcon(task);
  return html`<div class="status-row">
    <span class=${`role-${icon.role}`}><span aria-hidden="true">${icon.glyph}</span> ${statusWord(task)}</span>
    ${parts.map((part) => html`<span class="muted"> · </span><span class=${`role-${part.role}`}>${part.text}</span>`)}
    ${children}
  </div>`;
}

export function Workspaces({ task }) {
  return (task.workspaces ?? []).map((workspace) => {
    const pr = pullRequest(workspace);
    const branches = branchText(workspace);
    return html`<div class="ws-row">
      <span class="muted">${workspace.name}</span>
      <strong>${workspace.repo}</strong>
      ${branches && html`<code>${branches}</code>`}
      ${(workspace.added !== undefined || workspace.removed !== undefined) && html`<span><span class="role-live">+${workspace.added ?? 0}</span> <span class="role-problem">−${workspace.removed ?? 0}</span></span>`}
      ${pr && (pr.url
        ? html`<a href=${pr.url} target="_blank" rel="noopener noreferrer">${pr.label} ↗</a>`
        : html`<span>${pr.label}</span>`)}
    </div>`;
  });
}

function Unstarted({ task }) {
  if (readiness(task) === 'archived') return html`<p class="empty">${STORAGE_DELETED}</p>`;
  return html`<p class="empty">not started yet, in the queue</p>`;
}

export function Details(props) {
  const { state, task } = props;
  if (!task) {
    return html`<section class="pane details-pane empty-details"><p class="empty">${state.tasks?.length ? 'select a task' : 'no tasks'}</p></section>`;
  }
  return html`<${DetailsBody} key=${task.task_id} ...${props} />`;
}

function DetailsBody({ store, state, task, now, onBack, onActions, onQueue }) {
  const api = store.api;
  const mark = queueEntryMark(task);
  const note = notice(task);
  const provisioning = provisioningFailure(task);
  const ended = lossTermination(task);
  const started = readiness(task) === 'started';
  const timelineRead = useRead(
    (signal) => (started ? api.timeline(task.task_id, signal) : Promise.resolve(null)),
    `${task.task_id}:${task.revision}:${started}`,
  );
  const timeline = timelineRead.data?.task_id === task.task_id ? timelineRead.data.timeline : null;
  const usage = usageLine(sumUsage(timeline));
  const tab = state.tab;

  let content;
  if (tab !== 'info' && !started) content = html`<${Unstarted} task=${task} />`;
  else if (tab === 'conversation') content = html`<${Conversation} api=${api} task=${task} positions=${timeline?.positions ?? []} emptyText=${timelineRead.loading ? 'loading…' : 'no recorded conversation'} />`;
  else if (tab === 'progress') content = html`<${Progress} api=${api} task=${task} timeline=${timeline} now=${now} />`;
  else if (tab === 'events') content = html`<${Events} api=${api} task=${task} />`;
  else if (tab === 'conductor') content = html`<${Conductor} key=${task.task_id} store=${store} task=${task} />`;
  else if (tab === 'state') content = html`<${State} key=${task.task_id} api=${api} task=${task} />`;
  else content = html`<${Info} api=${api} task=${task} />`;

  return html`
    <section class="pane details-pane" aria-label="Task details">
      <div class="details-head">
        <div class="pane-head">
          <button class="small back" onClick=${onBack} aria-label="Back to the list">←</button>
          <h2 class="details-title" title=${task.task_id}>
            <span class="muted mono">${shortIdentifier(task)}</span> ${titleOf(task)}
          </h2>
          <button class="small" onClick=${onActions} title="Actions (.)">Actions</button>
        </div>
        <div class="details-meta">
          <${Workspaces} task=${task} />
          <${StatusRow} task=${task} parts=${statusParts(task, timeline)}>
            ${mark && html`<span class="muted"> · </span><button class="link queue-mark" title=${`${mark.text} — open the queue`}
              aria-label=${`${mark.text} — open the queue`} onClick=${() => onQueue?.(mark.queue)}>${mark.glyph}</button>`}
          </${StatusRow}>
          ${usage && html`<div class="usage-row muted mono">${usage}</div>`}
          ${note && html`<p class=${`notice role-${note.role}`}>${note.text}</p>`}
          ${provisioning?.explanation && html`<p class="notice role-problem">${provisioning.explanation}</p>`}
          ${provisioning?.nextStep && html`<p class="notice role-attention">Next step: ${provisioning.nextStep}</p>`}
          ${provisioning?.detail && html`<p class="notice small-text pre-line">Detail: ${provisioning.detail}</p>`}
          ${ended && html`<p class="notice role-problem">Ended: ${ended.summary}</p>`}
          ${ended?.lines.length > 0 && html`<p class="notice small-text pre-line mono">Last lines:\n${ended.lines.join('\n')}</p>`}
          ${timelineRead.error && html`<p class="tab-note role-attention">${timelineRead.error}</p>`}
        </div>
        <div class="tabs" role="tablist" aria-label="Tabs">
          ${TABS.map(([key, label]) => html`
            <button role="tab" id=${`tab-${key}`} aria-selected=${tab === key} aria-controls="tab-panel"
              class=${`tab${tab === key ? ' active' : ''}`} onClick=${() => store.set({ tab: key })}>${label}</button>`)}
        </div>
      </div>
      <div class="tab-panel" id="tab-panel" role="tabpanel" aria-labelledby=${`tab-${tab}`}>${content}</div>
      <${AnswerPanel} store=${store} task=${task} onActions=${onActions} />
    </section>`;
}
