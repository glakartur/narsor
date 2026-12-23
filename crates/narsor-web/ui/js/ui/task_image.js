// The image checks of a local narsor-web (`/gateway/v1/task-image` and
// `/gateway/v1/automation-image`), one per runtime: the proposal over the
// shell (the changes, **Build** or **Publish new version**, **Skip these
// versions**, **Later**), its section of the "Runtime images" dialog with
// **Check now**, and after a publication the outdated stopped tasks with
// **Refresh environment**.
//
// The routes exist only when narsor-web runs with `web.token: server` and
// `web.image_check` on; a `404` turns the runtime off for the tab. A runtime
// that the instance does not define is not shown.
// The server sends the changes, the warnings and the target as lines of
// text. Component names, versions, digests and warnings come from scripts
// and registries: every one is rendered as text, never as markup.

import { html } from '../lib.js';
import { refreshOutcomeText } from '../panel.js';
import { dateTime } from '../text.js';

/** How often the overview is read; while a check or build runs, faster. */
export const TASK_IMAGE_POLL_MS = 60_000;
export const TASK_IMAGE_RUNNING_POLL_MS = 2000;

/** The runtimes: their routes, and their names as in the TUI. */
export const RUNTIMES = [
  { id: 'runner', route: 'task-image', title: 'Runner image', users: 'New tasks use it.' },
  { id: 'automation', route: 'automation-image', title: 'Automation image', users: 'Automation scripts use it.' },
];

/** The runtimes the interface shows something about. */
export const shownImages = (state) =>
  RUNTIMES.filter(({ id }) => state.taskImages?.[id]?.overview?.defined);

/** Whether the proposal is shown over the shell. */
export function showsProposal(overview, laterAt) {
  if (!overview?.proposal || overview.running) return false;
  return laterAt === undefined || laterAt !== overview.checked_at;
}

// ---------------------------------------------------------------------------
// Reads and actions (state in the store: `taskImages`, by runtime id
// `{ overview, error, off, checking, later, seenBuild }`)

function patchImage(store, { id }, patch) {
  const images = store.state.taskImages ?? {};
  store.set({ taskImages: { ...images, [id]: { ...images[id], ...patch } } });
}

/** Reads the overview of each runtime and schedules the next reads. */
export const readTaskImages = (store) =>
  Promise.all(RUNTIMES.map((runtime) => readTaskImage(store, runtime)));

/** Reads one overview and schedules its next read; a `404` turns it off. */
export async function readTaskImage(store, runtime) {
  if (store.stopped || store.state.taskImages?.[runtime.id]?.off) return;
  let next = TASK_IMAGE_POLL_MS;
  try {
    const overview = await store.api.taskImage(runtime.route);
    patchImage(store, runtime, { overview, error: null });
    if (overview?.running) next = TASK_IMAGE_RUNNING_POLL_MS;
  } catch (error) {
    if (error?.kind === 'not_found') {
      patchImage(store, runtime, { overview: null, off: true });
      return;
    }
    patchImage(store, runtime, { error: error?.message ?? String(error) });
  }
  store.schedule(runtime.route, next, () => readTaskImage(store, runtime));
}

async function act(store, runtime, run, texts) {
  try {
    const overview = await store.mutate((api) => run(api, runtime.route), {
      success: `${runtime.title}: ${texts.success}`,
      failure: `${runtime.title}: ${texts.failure}`,
    });
    if (overview) patchImage(store, runtime, { overview });
    if (overview?.running) store.schedule(runtime.route, TASK_IMAGE_RUNNING_POLL_MS, () => readTaskImage(store, runtime));
    return overview;
  } catch {
    return undefined; /* shown */
  }
}

/**
 * The answer comes only when the check has ended, so a read runs meanwhile
 * and shows that it runs. Until the answer a second click starts nothing.
 */
export async function checkTaskImage(store, runtime) {
  if (store.state.taskImages?.[runtime.id]?.checking) return undefined;
  patchImage(store, runtime, { checking: true });
  store.schedule(runtime.route, TASK_IMAGE_RUNNING_POLL_MS, () => readTaskImage(store, runtime));
  try {
    return await act(store, runtime, (api, route) => api.checkTaskImage(route), { success: 'checked', failure: 'not checked' });
  } finally {
    patchImage(store, runtime, { checking: false });
  }
}
export const buildTaskImage = (store, runtime) =>
  act(store, runtime, (api, route) => api.buildTaskImage(route), { success: 'build started', failure: 'build not started' });
export const skipTaskImage = (store, runtime) =>
  act(store, runtime, (api, route) => api.skipTaskImage(route), { success: 'these versions are skipped', failure: 'versions not skipped' });

function refreshTask(store, task) {
  const name = task.title || task.task_id;
  return store.mutate((api) => api.refreshEnvironment(task.task_id, task.generation), {
    success: (response) => `${name}: ${refreshOutcomeText(response?.outcome)}`,
    failure: `${name}: refresh rejected`,
  }).catch(() => {});
}

// ---------------------------------------------------------------------------
// Views

/**
 * The changes, the warnings and the buttons of a proposal. When a build
 * would be refused now, it says why and offers **Check now** instead.
 */
export function Proposal({ overview, onBuild, onSkip, onLater, onCheck }) {
  const changes = overview.changes ?? [];
  const warnings = overview.warnings ?? [];
  const blocker = overview.build_blocker;
  const label = overview.publishes_only ? 'Publish new version' : 'Build';
  return html`<div class="task-image-proposal">
    ${changes.length > 0 && html`<ul class="entry-observers" aria-label="Changes">
      ${changes.map((line, index) => html`<li key=${index} class="mono">${line}</li>`)}
    </ul>`}
    ${warnings.length > 0 && html`<ul class="entry-observers" aria-label="Warnings">
      ${warnings.map((line, index) => html`<li key=${index} class="role-attention">${line}</li>`)}
    </ul>`}
    ${blocker && html`<p class="role-problem small-text">${blocker}</p>`}
    <div class="buttons">
      ${!blocker && html`<button class="primary small" aria-label=${label} onClick=${onBuild}>${label}</button>`}
      ${blocker && onCheck && html`<button class="primary small" aria-label="Check now" onClick=${onCheck}>Check now</button>`}
      <button class="small" aria-label="Skip these versions" onClick=${onSkip}>Skip these versions</button>
      ${onLater && html`<button class="small" aria-label="Later" onClick=${onLater}>Later</button>`}
    </div>
  </div>`;
}

/** How the last build ended, with the stopped tasks to refresh. */
export function BuildResult({ result, runtime, onRefresh }) {
  if (!result) return null;
  const tasks = result.stale_tasks ?? [];
  const head = {
    published: [`Published ${result.image ?? ''}. ${runtime.users}`, 'live'],
    stale: ['The build was dropped.', 'attention'],
    not_published: ['The image is built, but it was not published.', 'attention'],
    failed: ['The build failed.', 'problem'],
  }[result.outcome] ?? ['', 'muted'];
  return html`<div class="task-image-result">
    <p class=${`role-${head[1]} small-text`}>${head[0]}</p>
    ${result.message && html`<p class="small-text">${result.message}</p>`}
    ${tasks.length > 0 && html`
      <p class="small-text">These stopped tasks still use the older runtime. Refresh the environment of each to use the new one:</p>
      <ul class="entry-observers" aria-label="Tasks on the older runtime">
        ${tasks.map((task) => html`<li key=${task.task_id} class="observer-head">
          <span>${task.title || task.task_id}</span>
          <button class="small" aria-label=${`Refresh environment of ${task.title || task.task_id}`}
            onClick=${() => onRefresh(task)}>Refresh environment</button>
        </li>`)}
      </ul>`}
  </div>`;
}

/** What each runtime shows over the shell, one under the other. */
export function TaskImageBanners({ store, state }) {
  const banners = shownImages(state)
    .map((runtime) => TaskImageBanner({ store, runtime, image: state.taskImages[runtime.id] }))
    .filter(Boolean);
  return banners.length > 0 ? html`<div class="task-image-banners">${banners}</div>` : null;
}

/**
 * The proposal of a runtime: shown when the last check proposes a build
 * (until **Later**), while a build runs, and after a build until closed.
 */
function TaskImageBanner({ store, runtime, image }) {
  const { overview, later, seenBuild } = image;
  const { id, title } = runtime;
  const result = overview.last_build;
  if (overview.running === 'build') {
    return html`<aside key=${id} class="task-image-banner" aria-label=${title} role="status">
      <strong>${title}</strong><p class="small-text">Building the image…</p>
    </aside>`;
  }
  if (result && result.finished_at !== seenBuild) {
    return html`<aside key=${id} class="task-image-banner" aria-label=${title}>
      <div class="observer-head"><strong>${title}</strong>
        <button class="icon" aria-label="Close" onClick=${() => patchImage(store, runtime, { seenBuild: result.finished_at })}>✕</button></div>
      <${BuildResult} result=${result} runtime=${runtime} onRefresh=${(task) => refreshTask(store, task)} />
    </aside>`;
  }
  if (!showsProposal(overview, later)) return null;
  return html`<aside key=${id} class="task-image-banner" aria-label=${title}>
    <strong>${title}: a new version is available</strong>
    <${Proposal} overview=${overview} onBuild=${() => buildTaskImage(store, runtime)} onSkip=${() => skipTaskImage(store, runtime)}
      onCheck=${() => checkTaskImage(store, runtime)} onLater=${() => patchImage(store, runtime, { later: overview.checked_at })} />
  </aside>`;
}

/** The section of a runtime in the "Runtime images" dialog: the facts, **Check now** and the proposal. */
export function TaskImageSection({ store, runtime, image }) {
  const { overview, error } = image;
  const record = overview.record;
  const running = overview.running;
  return html`<section class="task-image-section" aria-label=${runtime.title}>
    <strong>${runtime.title}</strong>
    <dl class="facts">
      <dt>published</dt><dd class="mono">${record ? `${record.reference ?? 'of a kind this narsor-web does not know'} (generation ${record.generation})` : 'nothing yet'}</dd>
      ${record && html`<dt>published at</dt><dd>${dateTime(record.published_at)}</dd>`}
      <dt>target</dt><dd>${overview.target?.text}</dd>
      <dt>last check</dt><dd>${overview.checked_at ? dateTime(overview.checked_at) : 'no check has run yet'}</dd>
      ${overview.pending_publication && html`<dt>waiting</dt><dd class="role-attention">a build waits for publication; narsor-web sends it at its next check</dd>`}
    </dl>
    <div class="observer-head">
      <button disabled=${Boolean(running)} aria-label=${`${runtime.title}: check now`} onClick=${() => checkTaskImage(store, runtime)}>Check now</button>
      <span class="muted small-text">${running === 'check' ? 'checking…' : running === 'build' ? 'building…' : 'compares the versions with the published image at once'}</span>
    </div>
    ${error && html`<p class="role-problem small-text">${error}</p>`}
    ${!running && overview.proposal && html`<${Proposal} overview=${overview}
      onBuild=${() => buildTaskImage(store, runtime)} onSkip=${() => skipTaskImage(store, runtime)} />`}
    ${!running && !overview.proposal && (overview.warnings ?? []).map((line, index) => html`<p key=${index} class="role-attention small-text">${line}</p>`)}
    ${!running && !overview.proposal && overview.target?.kind !== 'none' && overview.checked_at && html`<p class="muted small-text">Nothing to build.</p>`}
    <${BuildResult} result=${overview.last_build} runtime=${runtime} onRefresh=${(task) => refreshTask(store, task)} />
  </section>`;
}
