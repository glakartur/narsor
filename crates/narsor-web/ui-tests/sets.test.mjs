// Checks of the catalog sets page: the sets of the approved catalogue.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { hashOf, routeOf } from '../ui/js/store.js';
import { SetList } from '../ui/js/ui/sets.js';

/** Every text of a vnode tree, spaces collapsed. */
function textOf(node) {
  const walk = (item) => {
    if (item === null || item === undefined || typeof item === 'boolean') return '';
    if (typeof item !== 'object') return String(item);
    if (Array.isArray(item)) return item.map(walk).join('');
    if (typeof item.type === 'function') return walk(item.type(item.props));
    return ` ${walk(item.props?.children)} `;
  };
  return walk(node).replace(/\s+/g, ' ');
}

test('the page lists each approved set with its repository, ref and commit', () => {
  const text = textOf(SetList({
    sets: {
      ops: { repository: 'https://git.example/ops/sets.git', commit: 'abc123' },
      team: { repository: 'https://git.example/team/sets.git', ref: 'main', commit: 'def456' },
    },
  }));
  assert.match(text, /ops repository https:\/\/git\.example\/ops\/sets\.git ref the default branch commit abc123/);
  assert.match(text, /team repository https:\/\/git\.example\/team\/sets\.git ref main commit def456/);
  assert.match(textOf(SetList({ sets: {} })), /has no catalog sets/);
});

test('the page has its own address', () => {
  assert.deepEqual(routeOf('#/catalog-sets'), { page: 'sets' });
  assert.equal(hashOf({ page: 'sets' }), '#/catalog-sets');
});
