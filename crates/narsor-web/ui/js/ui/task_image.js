// The task image check of a local narsor-web (`/gateway/v1/task-image`):
// the proposal over the shell (the changes, **Build** or **Publish new
// version**, **Skip these versions**, **Later**), the section of the
// "Task image" dialog with **Check now**, and after a publication the
// stopped tasks on an older image with **Refresh environment**.
//
// The routes exist only when narsor-web runs with `web.token: server` and
// `web.image_check` on; a `404` turns the whole feature off for the tab.
// Component names, versions, digests and warnings come from scripts and
// registries: every one is rendered as text, never as markup.

import { html } from '../lib.js';
import { refreshOutcomeText } from '../panel.js';
import { dateTime } from '../text.js';

/** How often the overview is read; while a check or build runs, faster. */
export const TASK_IMAGE_POLL_MS = 60_000;
export const TASK_IMAGE_RUNNING_POLL_MS = 2000;

/** The first 12 hex digits of a digest. */
export function shortDigest(digest) {
  if (!digest) return '?';
  const text = String(digest);
  const hex = text.startsWith('sha256:') ? text.slice(7) : null;
  return hex && hex.length > 12 ? `sha256:${hex.slice(0, 12)}…` : text;
}

/** One line of the changes list; `null` for a finding that is only a warning. */
export function changeLine(finding) {
  switch (finding?.kind) {
    case 'component_changed':
      return finding.from != null
        ? `${finding.component} ${finding.from} → ${finding.to}`
        : `${finding.component} → ${finding.to} (no published version)`;
    case 'script_changed':
      return `${finding.component}: its scripts changed`;
    case 'base_new_digest':
    case 'publish_new_version':
      return `base ${finding.reference} ${shortDigest(finding.from)} → ${shortDigest(finding.to)}`;
    case 'definition_changed':
      return 'the task image definition changed';
    case 'not_published':
      return 'no task image is published yet';
    default:
      return null;
  }
}

/** One line of the warnings list; `null` for a finding that is a change. */
export function warningLine(finding) {
  switch (finding?.kind) {
    case 'component_unknown':
      return `${finding.component}: version unknown (${finding.warning})`;
    case 'script_not_accepted':
      return `${finding.component}: its version script changed in a catalog set and was not run. Check now runs and accepts it.`;
    default:
      return null;
  }
}

/** The changes and warnings of an overview, as lines of text. */
export function findingLines(overview) {
  const findings = overview?.findings ?? [];
  return {
    changes: findings.map(changeLine).filter((line) => line !== null),
    warnings: [...findings.map(warningLine).filter((line) => line !== null), ...(overview?.warnings ?? [])],
  };
}

/** The label of the build button: a ready image is only published again. */
export function buildLabel(overview) {
  return (overview?.findings ?? []).some((finding) => finding.kind === 'publish_new_version')
    ? 'Publish new version'
    : 'Build';
}

/** What the target is, in words. */
export function targetText(target) {
  switch (target?.kind) {
    case 'none': return 'none: the controller runs no task image';
    case 'local': return `this computer's Docker (task user ${target.user})`;
    case 'registry': return `a registry the controller pulls from (task user ${target.user})`;
    default: return 'unknown: the controller of the instance has not reported yet';
  }
}

/** Whether the proposal is shown over the shell. */
export function showsProposal(overview, laterAt) {
  if (!overview?.proposal || overview.running) return false;
  return laterAt === undefined || laterAt !== overview.checked_at;
}

// ---------------------------------------------------------------------------
// Reads and actions (state in the store: `taskImage`, `taskImageOff`,
// `taskImageLater`, `taskImageSeenBuild`)

/** Reads the overview and schedules the next read; a `404` turns it off. */
export async function readTaskImage(store) {
  if (store.stopped || store.state.taskImageOff) return;
  let next = TASK_IMAGE_POLL_MS;
  try {
    const overview = await store.api.taskImage();
    store.set({ taskImage: overview, taskImageError: null });
    if (overview?.running) next = TASK_IMAGE_RUNNING_POLL_MS;
  } catch (error) {
    if (error?.kind === 'not_found') {
      store.set({ taskImage: null, taskImageOff: true });
      return;
    }
    store.set({ taskImageError: error?.message ?? String(error) });
  }
  store.schedule('taskImage', next, () => readTaskImage(store));
}

async function act(store, run, texts) {
  try {
    const overview = await store.mutate(run, texts);
    if (overview) store.set({ taskImage: overview });
    if (overview?.running) store.schedule('taskImage', TASK_IMAGE_RUNNING_POLL_MS, () => readTaskImage(store));
    return overview;
  } catch {
    return undefined; /* shown */
  }
}

export const checkTaskImage = (store) =>
  act(store, (api) => api.checkTaskImage(), { success: 'task image checked', failure: 'task image not checked' });
export const buildTaskImage = (store) =>
  act(store, (api) => api.buildTaskImage(), { success: 'task image build started', failure: 'task image build not started' });
export const skipTaskImage = (store) =>
  act(store, (api) => api.skipTaskImage(), { success: 'these versions are skipped', failure: 'versions not skipped' });

function refreshTask(store, task) {
  const name = task.title || task.task_id;
  return store.mutate((api) => api.refreshEnvironment(task.task_id, task.generation), {
    success: (response) => `${name}: ${refreshOutcomeText(response?.outcome)}`,
    failure: `${name}: refresh rejected`,
  }).catch(() => {});
}

// ---------------------------------------------------------------------------
// Views

/** The changes, the warnings and the buttons of a proposal. */
export function Proposal({ overview, onBuild, onSkip, onLater }) {
  const { changes, warnings } = findingLines(overview);
  const label = buildLabel(overview);
  return html`<div class="task-image-proposal">
    ${changes.length > 0 && html`<ul class="entry-observers" aria-label="Changes">
      ${changes.map((line, index) => html`<li key=${index} class="mono">${line}</li>`)}
    </ul>`}
    ${warnings.length > 0 && html`<ul class="entry-observers" aria-label="Warnings">
      ${warnings.map((line, index) => html`<li key=${index} class="role-attention">${line}</li>`)}
    </ul>`}
    ${overview.docker_unavailable
      ? html`<p class="role-problem small-text">Docker is not available: start Docker, then use Check now.</p>`
      : null}
    <div class="buttons">
      ${!overview.docker_unavailable && html`<button class="primary small" aria-label=${label} onClick=${onBuild}>${label}</button>`}
      <button class="small" aria-label="Skip these versions" onClick=${onSkip}>Skip these versions</button>
      ${onLater && html`<button class="small" aria-label="Later" onClick=${onLater}>Later</button>`}
    </div>
  </div>`;
}

/** How the last build ended, with the stopped tasks to refresh. */
export function BuildResult({ result, onRefresh }) {
  if (!result) return null;
  const tasks = result.stale_tasks ?? [];
  const head = {
    published: [`Published ${result.image ?? ''}. New tasks use it.`, 'live'],
    stale: ['The build was dropped.', 'attention'],
    not_published: ['The image is built, but it was not published.', 'attention'],
    failed: ['The build failed.', 'problem'],
  }[result.outcome] ?? ['', 'muted'];
  return html`<div class="task-image-result">
    <p class=${`role-${head[1]} small-text`}>${head[0]}</p>
    ${result.message && html`<p class="small-text">${result.message}</p>`}
    ${tasks.length > 0 && html`
      <p class="small-text">These stopped tasks run an older image. Refresh the environment of each to use the new one:</p>
      <ul class="entry-observers" aria-label="Tasks on an older image">
        ${tasks.map((task) => html`<li key=${task.task_id} class="observer-head">
          <span>${task.title || task.task_id}</span>
          <button class="small" aria-label=${`Refresh environment of ${task.title || task.task_id}`}
            onClick=${() => onRefresh(task)}>Refresh environment</button>
        </li>`)}
      </ul>`}
  </div>`;
}

/**
 * The proposal over the shell: shown when the last check proposes a build
 * (until **Later**), while a build runs, and after a build until closed.
 */
export function TaskImageBanner({ store, state }) {
  const overview = state.taskImage;
  if (!overview || state.taskImageOff) return null;
  const result = overview.last_build;
  const freshResult = result && result.finished_at !== state.taskImageSeenBuild;
  if (overview.running === 'build') {
    return html`<aside class="task-image-banner" aria-label="Task image" role="status">
      <strong>Task image</strong><p class="small-text">Building the task image…</p>
    </aside>`;
  }
  if (freshResult) {
    return html`<aside class="task-image-banner" aria-label="Task image">
      <div class="observer-head"><strong>Task image</strong>
        <button class="icon" aria-label="Close" onClick=${() => store.set({ taskImageSeenBuild: result.finished_at })}>✕</button></div>
      <${BuildResult} result=${result} onRefresh=${(task) => refreshTask(store, task)} />
    </aside>`;
  }
  if (!showsProposal(overview, state.taskImageLater)) return null;
  return html`<aside class="task-image-banner" aria-label="Task image">
    <strong>A new task image is available</strong>
    <${Proposal} overview=${overview} onBuild=${() => buildTaskImage(store)} onSkip=${() => skipTaskImage(store)}
      onLater=${() => store.set({ taskImageLater: overview.checked_at })} />
  </aside>`;
}

/** The section of the "Task image" dialog: the facts, **Check now** and the proposal. */
export function TaskImageSection({ store, overview, error }) {
  if (!overview) {
    return html`<p class=${error ? 'role-problem' : 'muted'}>${error ?? 'loading…'}</p>`;
  }
  const record = overview.record;
  const running = overview.running;
  return html`<div class="task-image-section">
    <dl class="facts">
      <dt>published</dt><dd class="mono">${record ? `${record.reference ?? 'of a kind this narsor-web does not know'} (generation ${record.generation})` : 'nothing yet'}</dd>
      ${record && html`<dt>published at</dt><dd>${dateTime(record.published_at)}</dd>`}
      <dt>target</dt><dd>${targetText(overview.target)}</dd>
      <dt>last check</dt><dd>${overview.checked_at ? dateTime(overview.checked_at) : 'no check has run yet'}</dd>
      ${overview.pending_publication && html`<dt>waiting</dt><dd class="role-attention">a build waits for publication; narsor-web sends it at its next check</dd>`}
    </dl>
    <div class="observer-head">
      <button disabled=${Boolean(running)} aria-label="Check the task image now" onClick=${() => checkTaskImage(store)}>Check now</button>
      <span class="muted small-text">${running === 'check' ? 'checking…' : running === 'build' ? 'building…' : 'compares the versions with the published task image at once'}</span>
    </div>
    ${error && html`<p class="role-problem small-text">${error}</p>`}
    ${!running && overview.proposal && html`<${Proposal} overview=${overview}
      onBuild=${() => buildTaskImage(store)} onSkip=${() => skipTaskImage(store)} />`}
    ${!running && !overview.proposal && findingLines(overview).warnings.map((line, index) => html`<p key=${index} class="role-attention small-text">${line}</p>`)}
    ${!running && !overview.proposal && overview.target?.kind !== 'none' && overview.checked_at && html`<p class="muted small-text">Nothing to build.</p>`}
    <${BuildResult} result=${overview.last_build} onRefresh=${(task) => refreshTask(store, task)} />
  </div>`;
}
