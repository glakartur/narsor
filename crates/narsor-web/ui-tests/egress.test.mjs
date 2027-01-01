// Checks of the task egress page and of the blocked attempts in the task's
// Info tab.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { ApiError } from '../ui/js/api.js';
import { Store, hashOf, routeOf } from '../ui/js/store.js';
import { EgressSettings, addOwnEntry, parseEntry } from '../ui/js/ui/egress.js';
import { BlockedAttempts } from '../ui/js/ui/tabs/info.js';

/** Every text of a vnode tree (with titles and labels), spaces collapsed. */
function textOf(node) {
  const walk = (item) => {
    if (item === null || item === undefined || typeof item === 'boolean') return '';
    if (typeof item === 'string' || typeof item === 'number') return String(item);
    if (Array.isArray(item)) return item.map(walk).join('');
    if (typeof item.type === 'function') return walk(item.type(item.props));
    const own = ['title', 'aria-label'].map((key) => item.props?.[key]).filter(Boolean).join(' ');
    return ` ${own} ${walk(item.props?.children)} `;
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
    found.push({ type: item.type, props: item.props, text: textOf(item) });
    walk(item.props?.children);
  };
  walk(node);
  return found;
}

function view(patch = {}) {
  return {
    enabled: true, required: false, effective_enabled: true, applies_to: 'kubernetes',
    own_entries: [{ host: 'api.example-model.com' }],
    set_entries: [{ set: 'team', entry: { host: 'pypi.org' } }],
    revision: 7,
    ...patch,
  };
}

const settings = (data) => EgressSettings({ view: data, busy: false, onToggle: () => {}, onRemove: () => {}, onAdd: () => {} });

test('set entries render without a remove button and with their prefix', () => {
  const elements = elementsOf(settings(view()));
  const rows = elements.filter((element) => element.type === 'li');
  // The exact text of the entry's code element, not a substring of the row.
  const rowOf = (target) => rows.find((row) => elementsOf(row.props.children)
    .some((element) => element.type === 'code' && element.text.trim() === target));
  const own = rowOf('api.example-model.com');
  const fromSet = rowOf('pypi.org');
  assert.match(fromSet.text, /team/);
  assert.ok(!elementsOf(fromSet.props.children).some((element) => element.type === 'button'), 'a set entry has no button');
  assert.ok(elementsOf(own.props.children).some((element) => element.type === 'button' && /Remove/.test(element.text)));
});

test('the toggle is disabled with "required" when required', () => {
  const toggle = (data) => elementsOf(settings(data)).find((element) => element.props?.id === 'egress-toggle');
  const required = toggle(view({ enabled: false, required: true }));
  assert.equal(required.props.disabled, true);
  assert.match(required.text, /required/);
  assert.notEqual(toggle(view()).props.disabled, true);

  assert.match(textOf(settings(view({ applies_to: 'local' }))), /The egress filter applies only to tasks on Kubernetes\./);
  assert.doesNotMatch(textOf(settings(view())), /applies only to tasks on Kubernetes/);
});

test('shorthand entries become the wire form, and the page has its own address', () => {
  assert.deepEqual(parseEntry(' git.internal.example:22,2222 '), { entry: { host: 'git.internal.example', ports: [22, 2222] } });
  assert.deepEqual(parseEntry('pypi.org'), { entry: { host: 'pypi.org' } });
  assert.deepEqual(parseEntry('10.2.0.0/16:5432'), { entry: { cidr: '10.2.0.0/16', ports: [5432] } });
  assert.ok(parseEntry('host:ssh').problem);
  assert.deepEqual(routeOf('#/task-egress'), { page: 'egress' });
  assert.equal(hashOf({ page: 'egress' }), '#/task-egress');
});

/** A store with a live connection that does not read the task list; `api` stands for the server. */
function liveStore(api) {
  const store = new Store(api, { clock: { now: () => 0, setTimeout: () => 0, clearTimeout: () => {} } });
  store.schedule = () => {};
  store.refresh = async () => {};
  store.set({ connection: { ...store.state.connection, state: 'live' } });
  return store;
}

test('adding an entry sends the new own list with the read revision', async () => {
  const sent = [];
  const store = liveStore({ setTaskEgress: async (body) => { sent.push(body); return view({ revision: 8 }); } });
  const result = await addOwnEntry(store, view({ enabled: false }), 'pypi.org:443,8443');
  assert.deepEqual(sent, [{
    enabled: false,
    own_entries: [{ host: 'api.example-model.com' }, { host: 'pypi.org', ports: [443, 8443] }],
    revision: 7,
  }]);
  assert.equal(result.saved.revision, 8);
});

test('a stale revision tells the user and asks for a reload; an invalid entry keeps the server message', async () => {
  const refuse = (error) => liveStore({ setTaskEgress: async () => { throw error; } });
  const stale = refuse(new ApiError({ status: 409, code: 'revision_conflict', kind: 'refused', message: 'stale' }));
  assert.deepEqual(await addOwnEntry(stale, view(), 'pypi.org'), { reload: true });
  assert.match(stale.state.notification.text, /changed in another place/);

  const invalid = refuse(new ApiError({ status: 400, code: 'invalid_egress_entry', kind: 'request', message: 'entry 2 (bad_host): not a host name' }));
  assert.deepEqual(await addOwnEntry(invalid, view(), 'bad_host'), { problem: 'entry 2 (bad_host): not a host name' });
});

test('the task info tab shows one row per blocked record with its count', () => {
  const record = (target, count) => ({
    task: 'task-1', target, port: 443, kind: 'tls', count,
    first_at: '2027-01-01T10:00:00Z', last_at: '2027-01-01T10:05:00Z',
  });
  const tree = BlockedAttempts({ read: { data: { records: [record('other.example.com', 3), record('<b>x</b>', 1)] }, error: null, loading: false } });
  const rows = elementsOf(tree).filter((element) => element.type === 'tr' && !element.text.includes('target'));
  assert.equal(rows.length, 2);
  assert.match(rows[0].text, /other\.example\.com 443 TLS 3/);
  assert.ok(textOf(tree).includes('<b>x</b>'), 'server text stays text');
  assert.ok(!elementsOf(tree).some((element) => element.props?.dangerouslySetInnerHTML));
  assert.match(textOf(BlockedAttempts({ read: { data: { records: [] }, error: null, loading: false } })), /no blocked attempts/);
});
