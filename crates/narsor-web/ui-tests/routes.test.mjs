// Checks of the view pages: each view has an address that brings it back
// (`routeOf`/`hashOf`), old queue links still work, a page keeps its last
// selection, and the page keys follow the TUI (`keys.js`).
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { pageKeyAction } from '../ui/js/keys.js';
import { Store, hashOf, routeOf } from '../ui/js/store.js';

test('every view address round-trips through the route', () => {
  const views = [
    ['#/tasks', { page: 'tasks', selectedTaskId: null }],
    ['#/task/task%201/events', { page: 'tasks', selectedTaskId: 'task 1', tab: 'events' }],
    ['#/history', { page: 'history' }],
    ['#/automations', { page: 'automations', queue: null }],
    ['#/automations/mr%20review', { page: 'automations', queue: 'mr review' }],
    ['#/repositories', { page: 'repositories' }],
  ];
  for (const [hash, state] of views) {
    const route = routeOf(hash);
    assert.equal(route.page, state.page, hash);
    const back = { ...state, selectedTaskId: route.taskId ?? null, tab: route.tab, queue: route.queue ?? null };
    assert.equal(hashOf(back), hash);
  }
});

test('old queue links open the automations page, any other address the tasks', () => {
  assert.deepEqual(routeOf('#/queues/mr%20review'), { page: 'automations', queue: 'mr review' });
  assert.deepEqual(routeOf('#/queues'), { page: 'automations', queue: null });
  for (const hash of ['', '#/', '#/nonsense', '#token=abc', '#/task/']) {
    assert.deepEqual(routeOf(hash), { page: 'tasks', taskId: null, tab: null }, hash);
  }
});

test('a view shows its last selection when its address names none', () => {
  const store = new Store({});
  store.openRoute(routeOf('#/task/task-1/info'), ['conversation', 'info']);
  store.openRoute(routeOf('#/automations/mr'));
  store.openRoute(routeOf('#/tasks'));
  assert.equal(hashOf(store.state), '#/task/task-1/info');
  store.openRoute(routeOf('#/task/task-2/bogus'), ['conversation', 'info']);
  assert.equal(hashOf(store.state), '#/task/task-2/info', 'an unknown tab keeps the current one');
});

test('page keys: + and - move a queued task, Shift+N is the only new-task key', () => {
  const key = (k, page = 'tasks', mods = {}) => pageKeyAction({ key: k, ...mods }, page);
  assert.equal(key('+'), 'moveUp');
  assert.equal(key('-'), 'moveDown');
  assert.equal(key('N'), 'newTask');
  assert.equal(key('ArrowDown'), 'next');
  for (const removed of ['j', 'k', 'g', 'G', 'J', 'K', 'n', 'h', 'L', 'H', 'R', 'Q', 'Escape']) {
    assert.equal(key(removed), null, removed);
  }
  assert.equal(key('+', 'automations'), null, 'task keys work on the tasks page only');
  assert.equal(key('?', 'history'), 'help');
  assert.equal(key('N', 'tasks', { ctrlKey: true }), null);
});

test('page keys: Enter and Space on a focused control keep its native activation', () => {
  const on = (control) => ({ closest: (selector) => (control && selector.includes('button') ? {} : null) });
  const key = (k, target) => pageKeyAction({ key: k, target }, 'tasks');
  assert.equal(key('Enter', on(true)), null, 'Enter opens the view menu, not the details');
  assert.equal(key(' ', on(true)), null);
  assert.equal(key('Enter', on(false)), 'openDetails', 'a list row is not a control');
  assert.equal(key(' ', on(false)), 'nextWaiting');
  assert.equal(key('ArrowDown', on(true)), 'next', 'other keys still work on a control');
});
