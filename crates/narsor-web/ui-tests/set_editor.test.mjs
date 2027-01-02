// Checks of the editor of a catalog set on the catalogue page: which sets can be edited, what a refusal
// shows, that a secret value never stays, that one request runs at a time, and that a changed ref needs a
// new read before the set is saved.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { errorFrom } from '../ui/js/api.js';
import {
  cancelEditor, catalogueOf, editField, editPath, editReason, editValue, editorOf, openEditor, readSet, saveSet, sendSecret,
} from '../ui/js/catalogue.js';
import { Store } from '../ui/js/store.js';
import { SetsPane, editorActions } from '../ui/js/ui/catalogue.js';
import { SetEditor } from '../ui/js/ui/set_editor.js';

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

/** The text a person reads, spaces collapsed. */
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

const buttonsOf = (node) => Object.fromEntries(
  elementsOf(node).filter((item) => item.type === 'button').map((item) => [textOf(item).trim(), item.props]),
);
const byId = (node, id) => elementsOf(node).find((item) => item.props?.id === id);
const passwordInputs = (node) => elementsOf(node).filter((item) => item.type === 'input' && item.props.type === 'password');
const rowsOf = (node, section) => elementsOf(elementsOf(node).find((item) => item.props?.['aria-label'] === section))
  .filter((item) => item.type === 'li');

/** A store with the stubbed `api`, and no timers. */
function liveStore(api) {
  const store = new Store({ catalogue: async () => ({}), ...api }, { clock: { now: () => 0, setTimeout: () => 0, clearTimeout: () => {} } });
  store.schedule = () => {};
  return store;
}

const form = (patch = {}) => ({
  prefix: 'team', url: 'https://git.example/team/sets.git', ref: 'main', file: 'narsor-set.yaml', credentials: [], local_files: {}, ...patch,
});
const NEW_SET = { form: form({ prefix: '', url: '', ref: undefined, file: '' }), is_new: true, stamp: 'empty' };
const EXISTING_SET = { form: form(), is_new: false, stamp: 'stamp-1' };
const openSet = async (prefix) => (prefix ? EXISTING_SET : NEW_SET);

const slot = (name, patch = {}) => ({
  component: 'claude-home', slot: name, target: `.claude/${name}`, optional: false, path: null, problem: null, ...patch,
});
const READ = {
  name: 'team',
  slots: [slot('agents'), slot('skills', { optional: true })],
  secrets: [
    { name: 'gitlab-token', runtime: 'runner', items: ['component/claude-home'], has_value: false },
    { name: 'deploy-key', runtime: 'automation', items: [], has_value: true },
    { name: 'mirror-key', runtime: 'runner', items: [], has_value: null },
  ],
};

const page = (store) => SetEditor({ editor: editorOf(store), actions: editorActions(store) });
const refusal = (status, body) => errorFrom(status, JSON.stringify(body));

test('edit set is disabled on local and on a removed set, with the reason', () => {
  const sources = [
    { choice: 'own', label: 'local', is_registered: true },
    { choice: 'team', label: 'team', is_registered: true },
    { choice: 'gone', label: 'gone', is_registered: false },
  ];
  const paneOn = (selected) => {
    const source = sources.find((item) => item.choice === selected);
    return SetsPane({ sources, selected, onSelect: () => {}, sets: { onNew: () => {}, onEdit: () => {}, editReason: editReason(source) } });
  };

  const onLocal = paneOn('own');
  const onGone = paneOn('gone');
  const onTeam = paneOn('team');

  assert.equal(buttonsOf(onLocal)['Edit set'].disabled, true);
  assert.match(textOf(onLocal), /local is your own folder/);
  assert.equal(buttonsOf(onGone)['Edit set'].disabled, true);
  assert.match(textOf(onGone), /no longer in catalog-sets\.yaml/);
  assert.equal(buttonsOf(onTeam)['Edit set'].disabled, false);
  assert.equal(buttonsOf(onTeam)['New set'].disabled, undefined);
  assert.doesNotMatch(textOf(onTeam), /Edit set:/);
});

test('the prefix is read-only for an existing set', async () => {
  const asked = [];
  const existing = liveStore({ openSet: async (prefix) => { asked.push(prefix); return openSet(prefix); } });
  const fresh = liveStore({ openSet });

  await openEditor(existing, 'team');
  await openEditor(fresh);

  assert.deepEqual(asked, ['team']);
  assert.equal(byId(page(existing), 'set-prefix').props.readOnly, true);
  assert.equal(byId(page(existing), 'set-prefix').props.value, 'team');
  assert.equal(byId(page(fresh), 'set-prefix').props.readOnly, false);
});

test('a field problem shows at its field and the values stay', async () => {
  const store = liveStore({
    openSet,
    readSet: async () => READ,
    saveSet: async () => {
      throw refusal(422, {
        code: 'catalog_fields',
        message: 'the set is refused',
        fields: [
          { field: 'credentials', reason: '`bad name` is not a valid secret name' },
          { field: 'local_files.claude-home.agents', reason: '~/missing.md does not exist' },
          { field: 'catalog-sets.yaml', reason: 'the file cannot be parsed' },
        ],
      });
    },
  });
  await openEditor(store, 'team');
  await readSet(store);
  editPath(store, 'claude-home', 'agents', '~/missing.md');
  editField(store, 'credentials', 'bad name');

  await saveSet(store);
  const shown = page(store);

  assert.match(textOf(byId(shown, 'set-credentials-help')), /`bad name` is not a valid secret name/);
  assert.equal(byId(shown, 'set-credentials').props['aria-invalid'], 'true');
  assert.equal(byId(shown, 'set-url').props['aria-invalid'], undefined);
  assert.match(textOf(rowsOf(shown, 'Linked files')[0]), /claude-home agents: ~\/missing\.md does not exist/);
  assert.match(textOf(shown), /catalog-sets\.yaml: the file cannot be parsed/);
  assert.equal(byId(shown, 'set-credentials').props.value, 'bad name');
  assert.equal(byId(shown, 'set-url').props.value, 'https://git.example/team/sets.git');
  assert.equal(byId(shown, 'slot-claude-home agents').props.value, '~/missing.md');
  assert.equal(editorOf(store).pending, null);
  assert.notEqual(catalogueOf(store.state).editor, null);
});

test('each secret row shows has a value or no value, and the value input is a password input with no value after send', async () => {
  const sent = [];
  const store = liveStore({
    openSet,
    readSet: async () => READ,
    setSecret: async (runtime, name, value) => {
      sent.push([runtime, name, value]);
      if (name === 'deploy-key') throw refusal(409, { code: 'secret_refused', message: 'kubectl create secret generic deploy-key' });
      return { runtime, name, store: 'kubernetes' };
    },
  });
  await openEditor(store, 'team');
  await readSet(store);
  const rows = () => rowsOf(page(store), 'Secrets').map(textOf);

  assert.match(rows()[0], /gitlab-token.*no value/);
  assert.match(rows()[1], /deploy-key.*has a value/);
  assert.match(rows()[2], /mirror-key.*unknown/);
  const inputs = passwordInputs(page(store));
  assert.equal(inputs.length, 3);
  assert.ok(inputs.every((input) => input.props.autocomplete === 'off'));

  editValue(store, 'runner/gitlab-token', 'hunter2');
  editValue(store, 'automation/deploy-key', 'deploy-secret-9');
  assert.equal(passwordInputs(page(store))[0].props.value, 'hunter2');
  await sendSecret(store, READ.secrets[0]);
  await sendSecret(store, READ.secrets[1]);

  assert.deepEqual(sent, [['runner', 'gitlab-token', 'hunter2'], ['automation', 'deploy-key', 'deploy-secret-9']]);
  assert.match(rows()[0], /gitlab-token.*has a value/);
  assert.match(rows()[1], /kubectl create secret generic deploy-key/);
  assert.ok(passwordInputs(page(store)).every((input) => input.props.value === ''));
  assert.doesNotMatch(JSON.stringify(catalogueOf(store.state)), /hunter2|deploy-secret-9/);
});

test('a second save while the first request runs sends nothing', async () => {
  let saves = 0;
  let answer;
  const asked = [];
  const store = liveStore({
    openSet,
    readSet: async () => READ,
    saveSet: () => new Promise((done) => { saves += 1; answer = done; }),
    catalogue: async (without, only) => { asked.push(only); return {}; },
  });
  await openEditor(store, 'team');
  await readSet(store);
  const save = buttonsOf(page(store)).Save;

  const first = save.onClick();
  const busy = buttonsOf(page(store)).Save;
  save.onClick();
  busy.onClick();
  answer({ prefix: 'team', warnings: [] });
  await first;

  assert.equal(saves, 1);
  assert.equal(busy.disabled, true);
  assert.equal(busy['aria-busy'], 'true');
  const { editor, selected, limit } = catalogueOf(store.state);
  assert.equal(editor, null);
  assert.equal(selected, 'team');
  assert.equal(limit, 'team');
  assert.ok(asked.includes('team'));
});

test('a changed ref disables save until the next read, and the typed paths stay', async () => {
  const reads = [];
  const saves = [];
  const store = liveStore({
    openSet,
    readSet: async (sent) => { reads.push(sent); return reads.length === 1 ? READ : { ...READ, slots: [...READ.slots, slot('rules')] }; },
    saveSet: async (sent) => { saves.push(sent); return { prefix: 'team', warnings: [] }; },
  });
  await openEditor(store, 'team');
  await readSet(store);
  editPath(store, 'claude-home', 'agents', '~/agents.md');
  assert.equal(buttonsOf(page(store)).Save.disabled, false);

  editField(store, 'ref', 'v2');
  const stale = page(store);
  await buttonsOf(stale).Save.onClick();

  assert.equal(reads.length, 1, 'typing does not read');
  assert.equal(buttonsOf(stale).Save.disabled, true);
  assert.match(textOf(stale), /Read the set file again/);
  assert.equal(saves.length, 0);

  await buttonsOf(stale)['Read the set file'].onClick();
  const fresh = page(store);

  assert.equal(reads[1].ref, 'v2');
  assert.deepEqual(reads[1].local_files, { 'claude-home': { agents: '~/agents.md' } });
  assert.equal(byId(fresh, 'slot-claude-home agents').props.value, '~/agents.md');
  assert.ok(byId(fresh, 'slot-claude-home rules'));
  assert.equal(buttonsOf(fresh).Save.disabled, false);
  await buttonsOf(fresh).Save.onClick();
  assert.equal(saves.length, 1);
});

test('save needs a read of the present values: none yet, changed credentials, or an edit while the read ran', async () => {
  let answer;
  const saves = [];
  const store = liveStore({
    openSet,
    readSet: () => new Promise((done) => { answer = done; }),
    saveSet: async (sent) => { saves.push(sent); return { prefix: 'team', warnings: [] }; },
  });
  await openEditor(store, 'team');

  assert.equal(buttonsOf(page(store)).Save.disabled, true);
  assert.equal(buttonsOf(page(store)).Save.title, 'Read the set file first.');
  const reading = readSet(store);
  editField(store, 'ref', 'v2');
  answer(READ);
  await reading;
  assert.equal(buttonsOf(page(store)).Save.title, 'Read the set file again.', 'the answer is for the old ref');

  const again = readSet(store);
  answer(READ);
  await again;
  assert.equal(buttonsOf(page(store)).Save.disabled, false);
  editField(store, 'credentials', 'gitlab-token');
  assert.equal(buttonsOf(page(store)).Save.disabled, true);
  await saveSet(store);
  assert.equal(saves.length, 0);
});

test('a save that ends after cancel still tells the saved set, selects it and reads it', async () => {
  let answer;
  const asked = [];
  const store = liveStore({
    openSet,
    readSet: async () => READ,
    saveSet: () => new Promise((done) => { answer = done; }),
    catalogue: async (without, only) => { asked.push(only); return {}; },
  });
  await openEditor(store, 'team');
  await readSet(store);

  const saving = saveSet(store);
  cancelEditor(store);
  answer({ prefix: 'team', warnings: [] });
  await saving;

  const { editor, selected, limit } = catalogueOf(store.state);
  assert.equal(editor, null);
  assert.equal(selected, 'team');
  assert.equal(limit, 'team');
  assert.ok(asked.includes('team'));
  assert.match(store.state.notification.text, /set team saved/);
});

test('the fetch waits for the consent, and the set file is read when the owner agrees', async () => {
  const waiting = {
    id: 'fetch:team', kind: 'fetch_repository', source: 'team', item: 'https://git.example/team/sets.git', blocks_approval: false,
    texts: [{ name: 'repository', text: 'Git connects with your own access.' }],
  };
  const calls = [];
  const store = liveStore({
    openSet,
    readSet: async () => { calls.push('read'); return calls.includes('consent') ? READ : { waiting }; },
    consentSet: async (sent, id) => { calls.push('consent'); assert.equal(id, 'fetch:team'); },
  });
  await openEditor(store, 'team');

  await readSet(store);
  const asking = page(store);
  await buttonsOf(asking)['Agree'].onClick();

  assert.match(textOf(asking), /Git connects with your own access/);
  assert.deepEqual(calls, ['read', 'consent', 'read']);
  assert.ok(rowsOf(page(store), 'Secrets').length > 0);
  assert.equal(editorOf(store).waiting, null);
});

test('cancel closes the editor and an answer that comes later is dropped', async () => {
  let answer;
  const store = liveStore({ openSet, readSet: () => new Promise((done) => { answer = done; }) });
  await openEditor(store, 'team');

  const reading = readSet(store);
  cancelEditor(store);
  answer(READ);
  await reading;

  assert.equal(catalogueOf(store.state).editor, null);
});
