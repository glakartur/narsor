// Checks of the task image proposal: what it lists, which buttons it
// offers, and that text from scripts stays text.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { Api } from '../ui/js/api.js';
import {
  BuildResult, Proposal, RUNTIMES, TASK_IMAGE_RUNNING_POLL_MS, TaskImageBanners, checkTaskImage, showsProposal,
} from '../ui/js/ui/task_image.js';

/** Every text of a vnode tree (with labels), spaces collapsed. */
function textOf(node) {
  const walk = (item) => {
    if (item === null || item === undefined || typeof item === 'boolean') return '';
    if (typeof item === 'string' || typeof item === 'number') return String(item);
    if (Array.isArray(item)) return item.map(walk).join('');
    if (typeof item.type === 'function') return walk(item.type(item.props));
    return ` ${walk(item.props?.children)} `;
  };
  return walk(node).replace(/\s+/g, ' ');
}

/** Every element of a vnode tree, function components expanded. */
function elementsOf(node) {
  const found = [];
  const walk = (item) => {
    if (item === null || item === undefined || typeof item !== 'object') return;
    if (Array.isArray(item)) { item.forEach(walk); return; }
    if (typeof item.type === 'function') { walk(item.type(item.props)); return; }
    found.push(item);
    walk(item.props?.children);
  };
  walk(node);
  return found;
}

const buttonLabels = (node) =>
  elementsOf(node).filter((item) => item.type === 'button').map((item) => item.props['aria-label']);

const proposal = (patch = {}) => ({
  target: { kind: 'local', user: '1000:1000' },
  checked_at: '2026-12-19T09:00:00Z',
  changes: ['glab 1.52.0 → 1.53.0'],
  warnings: ['claude: version unknown (the script ran longer than 60 s)'],
  proposal: true,
  publishes_only: false,
  defined: true,
  build_blocker: null,
  running: null,
  ...patch,
});

const handlers = { onBuild: () => {}, onSkip: () => {}, onLater: () => {}, onCheck: () => {} };
const [runner, automation] = RUNTIMES;

test('a proposal lists the changes and warnings and offers Build, Skip and Later', () => {
  const node = Proposal({ overview: proposal(), ...handlers });

  const text = textOf(node);
  assert.match(text, /glab 1\.52\.0 → 1\.53\.0/);
  assert.match(text, /claude: version unknown \(the script ran longer than 60 s\)/);
  assert.deepEqual(buttonLabels(node), ['Build', 'Skip these versions', 'Later']);
});

test('a proposal that cannot be built now says why and offers Check now instead of Build', () => {
  const blocker = 'A catalog set asks for secrets that you have not accepted yet.';
  const node = Proposal({ overview: proposal({ build_blocker: blocker }), ...handlers });

  assert.ok(textOf(node).includes(blocker));
  assert.deepEqual(buttonLabels(node), ['Check now', 'Skip these versions', 'Later']);
});

test('each defined runtime has its own proposal, and its buttons act on it only', async () => {
  const sent = [];
  const api = { buildTaskImage: async (route) => { sent.push(route); } };
  const store = { mutate: (run) => run(api) };
  const banners = (automationDefined) => TaskImageBanners({
    store,
    state: {
      taskImages: {
        runner: { overview: proposal() },
        automation: { overview: proposal({ defined: automationDefined }) },
      },
    },
  });

  assert.doesNotMatch(textOf(banners(false)), /Automation image/);
  assert.match(textOf(banners(true)), /Runner image: .*Automation image: /);
  const builds = elementsOf(banners(true)).filter((item) => item.props?.['aria-label'] === 'Build');
  await builds[1].props.onClick();
  assert.deepEqual(sent, [automation.route]);
});

test('a check that runs is shown before it ends, and a second click starts no other', async () => {
  const checks = [];
  const scheduled = [];
  const api = {
    checkTaskImage: () => new Promise((resolve) => { checks.push(resolve); }),
    taskImage: async () => proposal({ running: 'check' }),
  };
  const store = {
    api,
    state: { taskImages: { runner: { overview: proposal() } } },
    set(patch) { this.state = { ...this.state, ...patch }; },
    mutate: (run) => run(api),
    schedule: (name, ms, read) => { scheduled.push({ name, ms, read }); },
  };

  const first = checkTaskImage(store, runner);
  await checkTaskImage(store, runner);

  assert.equal(checks.length, 1);
  assert.deepEqual([scheduled[0].name, scheduled[0].ms], [runner.route, TASK_IMAGE_RUNNING_POLL_MS]);
  await scheduled[0].read();
  assert.equal(store.state.taskImages.runner.overview.running, 'check');

  checks[0](proposal());
  await first;
  const next = checkTaskImage(store, runner);
  assert.equal(checks.length, 2, 'the next check can start');
  checks[1](proposal());
  await next;
});

test('a ready image is offered as a new version to publish', () => {
  const node = Proposal({ overview: proposal({ publishes_only: true }), ...handlers });

  assert.equal(buttonLabels(node)[0], 'Publish new version');
});

test('markup in a version or a task title is rendered as text', () => {
  const evil = '<img src=x onerror=alert(1)>';
  const node = Proposal({
    overview: proposal({ changes: [`glab 1.52.0 → ${evil}`] }),
    ...handlers,
  });
  const result = BuildResult({
    result: { outcome: 'published', image: 'id', stale_tasks: [{ task_id: 't1', title: evil, generation: 2 }], finished_at: 'x' },
    runtime: runner,
    onRefresh: () => {},
  });

  for (const tree of [node, result]) {
    assert.ok(textOf(tree).includes(evil), 'the text is kept as it is');
    const elements = elementsOf(tree);
    assert.ok(elements.every((item) => item.type !== 'img'), 'no element is made from the text');
    assert.ok(elements.every((item) => !item.props?.dangerouslySetInnerHTML), 'no raw markup');
  }
});

test('after a publication each outdated stopped task can refresh its environment', () => {
  const refreshed = [];
  const node = BuildResult({
    result: { outcome: 'published', image: 'sha256:abc', stale_tasks: [{ task_id: 't1', title: 'Fix login', generation: 7 }], finished_at: 'x' },
    runtime: runner,
    onRefresh: (task) => refreshed.push(task.task_id),
  });
  const button = elementsOf(node).find((item) => item.type === 'button');

  button.props.onClick();

  assert.match(textOf(node), /Fix login Refresh environment/);
  assert.deepEqual(refreshed, ['t1']);
});

test('Later hides the proposal until the next check', () => {
  const overview = proposal();
  assert.equal(showsProposal(overview, undefined), true);
  assert.equal(showsProposal(overview, overview.checked_at), false);
  assert.equal(showsProposal({ ...overview, checked_at: '2026-12-20T09:00:00Z' }, overview.checked_at), true);
});

test('the actions post to the gateway routes without a body', async () => {
  const sent = [];
  const fetch = async (url, init) => {
    sent.push({ path: new URL(url).pathname, method: init.method, body: init.body });
    return { status: 200, text: async () => '{}' };
  };
  const api = new Api('http://127.0.0.1:8484/', 'session', fetch);

  await api.checkTaskImage(runner.route);
  await api.buildTaskImage(automation.route);
  await api.skipTaskImage(runner.route);

  assert.deepEqual(sent, [
    { path: '/gateway/v1/task-image/check', method: 'POST', body: undefined },
    { path: '/gateway/v1/automation-image/build', method: 'POST', body: undefined },
    { path: '/gateway/v1/task-image/skip', method: 'POST', body: undefined },
  ]);
});
