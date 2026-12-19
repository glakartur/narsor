// Checks of the task image proposal: what it lists, which buttons it
// offers, and that text from scripts stays text.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { Api } from '../ui/js/api.js';
import { BuildResult, Proposal, showsProposal } from '../ui/js/ui/task_image.js';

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
  findings: [
    { kind: 'component_changed', component: 'glab', from: '1.52.0', to: '1.53.0' },
    { kind: 'component_unknown', component: 'claude', warning: 'the script ran longer than 60 s' },
  ],
  warnings: [],
  proposal: true,
  docker_unavailable: false,
  running: null,
  ...patch,
});

const handlers = { onBuild: () => {}, onSkip: () => {}, onLater: () => {} };

test('a proposal lists the changes and warnings and offers Build, Skip and Later', () => {
  const node = Proposal({ overview: proposal(), ...handlers });

  const text = textOf(node);
  assert.match(text, /glab 1\.52\.0 → 1\.53\.0/);
  assert.match(text, /claude: version unknown \(the script ran longer than 60 s\)/);
  assert.deepEqual(buttonLabels(node), ['Build', 'Skip these versions', 'Later']);
});

test('without Docker the proposal says so instead of offering Build', () => {
  const node = Proposal({ overview: proposal({ docker_unavailable: true }), ...handlers });

  assert.match(textOf(node), /Docker is not available/);
  assert.deepEqual(buttonLabels(node), ['Skip these versions', 'Later']);
});

test('a ready image is offered as a new version to publish', () => {
  const node = Proposal({
    overview: proposal({ findings: [{ kind: 'publish_new_version', reference: 'team/image:1', to: `sha256:${'a'.repeat(64)}` }] }),
    ...handlers,
  });

  assert.equal(buttonLabels(node)[0], 'Publish new version');
});

test('markup in a version or a task title is rendered as text', () => {
  const evil = '<img src=x onerror=alert(1)>';
  const node = Proposal({
    overview: proposal({ findings: [{ kind: 'component_changed', component: 'glab', from: '1.52.0', to: evil }] }),
    ...handlers,
  });
  const result = BuildResult({
    result: { outcome: 'published', image: 'id', stale_tasks: [{ task_id: 't1', title: evil, generation: 2 }], finished_at: 'x' },
    onRefresh: () => {},
  });

  for (const tree of [node, result]) {
    assert.ok(textOf(tree).includes(evil), 'the text is kept as it is');
    const elements = elementsOf(tree);
    assert.ok(elements.every((item) => item.type !== 'img'), 'no element is made from the text');
    assert.ok(elements.every((item) => !item.props?.dangerouslySetInnerHTML), 'no raw markup');
  }
});

test('after a publication each stopped task on an older image can refresh its environment', () => {
  const refreshed = [];
  const node = BuildResult({
    result: { outcome: 'published', image: 'sha256:abc', stale_tasks: [{ task_id: 't1', title: 'Fix login', generation: 7 }], finished_at: 'x' },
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

  await api.checkTaskImage();
  await api.buildTaskImage();
  await api.skipTaskImage();

  assert.deepEqual(sent, [
    { path: '/gateway/v1/task-image/check', method: 'POST', body: undefined },
    { path: '/gateway/v1/task-image/build', method: 'POST', body: undefined },
    { path: '/gateway/v1/task-image/skip', method: 'POST', body: undefined },
  ]);
});
