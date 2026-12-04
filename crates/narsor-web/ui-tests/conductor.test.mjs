// Checks of the *Dyrygent* tab: which chat thread a message goes to.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { NEW_CHAT, chatCommand, entryText, kindLabel } from '../ui/js/ui/tabs/conductor.js';

const THREADS = [
  { id: 'main', title: '', created_at: '2026-11-28T10:00:00Z', last_activity: '2026-11-28T10:00:00Z' },
  { id: 't-7', title: 'Why did the build fail?', created_at: '2026-11-28T11:00:00Z', last_activity: '2026-11-28T11:05:00Z' },
];

test('a message goes to the chosen thread, and to the main thread when the runner lists no threads', () => {
  const cases = [
    ['main', THREADS, { kind: 'conductor_chat', text: 'hi' }],
    ['t-7', THREADS, { kind: 'conductor_chat', text: 'hi', thread_id: 't-7' }],
    ['t-7', [], { kind: 'conductor_chat', text: 'hi' }],
    [NEW_CHAT, undefined, { kind: 'conductor_chat', text: 'hi' }],
  ];
  for (const [choice, threads, expected] of cases) {
    const { body, created } = chatCommand('hi', choice, threads);
    assert.deepEqual(body, expected, `${choice} with ${threads?.length ?? 0} threads`);
    assert.equal(created, null);
  }
});

test('a new chat starts a thread with an id the tab can choose next', () => {
  const { body, created } = chatCommand('hi', NEW_CHAT, THREADS);
  assert.ok(created && created !== 'main' && created !== NEW_CHAT);
  assert.deepEqual(body, { kind: 'conductor_chat', text: 'hi', thread_id: created, new_thread: true });
});

test('a new chat sent again with the same text reuses its thread and key until the view lists it', () => {
  const first = chatCommand('hi', NEW_CHAT, THREADS);
  const pending = { id: first.created, text: 'hi', key: first.key };
  assert.ok(first.key);

  assert.deepEqual(chatCommand('hi', NEW_CHAT, THREADS, pending), first, 'a retry after no answer');

  const listed = [...THREADS, { ...THREADS[1], id: first.created }];
  for (const [text, threads, why] of [['hello', THREADS, 'other text'], ['hi', listed, 'the thread is listed']]) {
    const next = chatCommand(text, NEW_CHAT, threads, pending);
    assert.notEqual(next.created, first.created, why);
    assert.notEqual(next.key, first.key, why);
  }
});

test('an operation shows its clamp, a notice its text, and an unknown kind does not fail', () => {
  const operation = {
    kind: 'operation',
    text: 'set_step_profile: applied. step review starts on model medium',
    payload: {
      operation: 'set_step_profile', status: 'applied', message: 'm',
      changes: [{ step: 'review', from: { model: 'medium' }, to: { model: 'medium' }, requested: { model: 'large' }, clamped: true }],
    },
  };
  assert.equal(entryText(operation), 'set_step_profile: applied\n  review: tier medium -> large (clamped to medium)');
  assert.equal(entryText({ kind: 'operation', text: 'old text', payload: null }), 'old text');
  assert.equal(entryText({ kind: 'notice', text: 'A new session started.' }), 'A new session started.');
  assert.equal(entryText({ kind: 'unknown', text: 'from a newer server' }), 'from a newer server');
  assert.deepEqual(['message', 'notice', 'operation', 'unknown', 'a_future_kind'].map(kindLabel),
    ['', 'notice', 'operation', 'unknown entry kind', 'unknown entry kind']);
});
