// Checks of the catalog sets page: what the list shows, that "Update now"
// asks for the right set, and when the page keeps reading the list.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { Api } from '../ui/js/api.js';
import { hashOf, routeOf } from '../ui/js/store.js';
import { SetList, updatePending } from '../ui/js/ui/sets.js';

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

/** The buttons of a vnode tree by their label. */
function buttonsOf(node) {
  const buttons = {};
  const walk = (item) => {
    if (item === null || item === undefined || typeof item !== 'object') return;
    if (Array.isArray(item)) { item.forEach(walk); return; }
    if (typeof item.type === 'function') { walk(item.type(item.props)); return; }
    if (item.type === 'button') buttons[item.props['aria-label']] = item.props;
    walk(item.props?.children);
  };
  walk(node);
  return buttons;
}

const team = {
  prefix: 'team', name: 'Team workflows', url: 'https://git.example/team/sets.git', ref: 'main',
  commit: '0123456789abcdef0123456789abcdef01234567', updated_at: '2026-12-19T09:00:00Z',
  last_attempt_at: '2026-12-19T09:30:00Z', requested: false, updating: false,
  problems: ['the fetch failed: authentication required'],
};
const ops = {
  prefix: 'ops', url: 'https://git.example/ops/sets.git', requested: false, updating: false, problems: [],
};

test('the page lists each set with its commit, last update and problems', () => {
  const text = textOf(SetList({
    list: { sets: [team, ops], problems: ['sets[2]: the prefix is registered twice'] },
    onUpdate: () => {},
  }));
  assert.match(text, /team Team workflows problem/);
  assert.match(text, / 0123456789ab last update/, "the commit is shortened");
  assert.match(text, /the fetch failed: authentication required/);
  assert.match(text, /ops no copy/);
  assert.match(text, /ref the default branch/);
  assert.match(text, /last update never updated/);
  assert.match(text, /Problems of catalog-sets.yaml \(1\) sets\[2\]: the prefix is registered twice/);
});

test('"Update now" of one set posts its prefix; the one of all sets posts none; "Check now" posts a check', async () => {
  const posted = [];
  const fetch = async (url, init) => {
    posted.push({ path: new URL(url).pathname, method: init.method, body: JSON.parse(init.body) });
    return { status: 202, text: async () => JSON.stringify({ sets: [], problems: [] }) };
  };
  const api = new Api('http://narsor.test/', 'token', fetch);
  const buttons = buttonsOf(SetList({
    list: { sets: [team, ops] },
    onUpdate: (prefix) => api.updateCatalogSets(prefix),
    onCheck: () => api.checkCatalogSets(),
  }));

  await buttons['Update team now'].onClick();
  await buttons['Update all sets now'].onClick();
  await buttons['Check catalog-sets.yaml now'].onClick();

  assert.deepEqual(posted, [
    { path: '/control/v1/catalog-sets/update', method: 'POST', body: { prefix: 'team' } },
    { path: '/control/v1/catalog-sets/update', method: 'POST', body: {} },
    { path: '/control/v1/catalog-sets/check', method: 'POST', body: {} },
  ]);
});

test('the page reads again while a set is requested or updating, and its buttons wait', () => {
  assert.equal(updatePending({ sets: [team, ops] }), false);
  const updating = { ...team, updating: true };
  assert.equal(updatePending({ sets: [updating, ops] }), true);
  assert.equal(updatePending({ sets: [{ ...ops, requested: true }] }), true);

  const buttons = buttonsOf(SetList({ list: { sets: [updating, ops] }, onUpdate: () => {} }));
  assert.equal(buttons['Update team now'].disabled, true);
  assert.equal(buttons['Update ops now'].disabled, false);
  assert.equal(buttons['Update all sets now'].disabled, true);
  assert.ok(!buttons['Check catalog-sets.yaml now'].disabled, 'a check does not wait for an update');
});

test('the page has its own address', () => {
  assert.deepEqual(routeOf('#/catalog-sets'), { page: 'sets' });
  assert.equal(hashOf({ page: 'sets' }), '#/catalog-sets');
});
