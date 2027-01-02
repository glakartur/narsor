// Checks of the catalogue page: which actions each state offers, what an
// approval sends, that a running job is found again, and that text from
// files and scripts stays text.
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { Api, ApiError } from '../ui/js/api.js';
import {
  catalogueNotice, catalogueOf, change, choose, folderNoteText, limit, readCatalogue, select, withContext,
} from '../ui/js/catalogue.js';
import { Store } from '../ui/js/store.js';
import {
  ActionsPane, ApprovedCatalogue, CatalogueView, DetailsPane, SetsPane,
} from '../ui/js/ui/catalogue.js';

const MARKUP = '<img src=x onerror=alert(1)>';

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

const proposal = (patch = {}) => ({
  id: 'sha256:one', has_changes: true, is_up_to_date: false, images: [], upstream: [], secrets: [], unused_components: [],
  waiting: [], problems: [], blockers: [], local_files: [], local_file_warnings: [],
  sources: [{ choice: 'own', label: 'own folder', is_selected: true, items: [] }],
  ...patch,
});
const overview = (patch = {}) => ({
  instance: 'd41fac05', address: 'https://narsor.example.com', folder: '/home/me/narsor', has_folder: true, has_items: true, lacks_catalogue: false,
  left_out: [], active: { number: 4, digest: 'sha256:4', activated_at: '2026-12-22T09:12:00Z' }, can_restore: false,
  base: { state: 'current', number: 4 }, conflicts: [], proposal: proposal(), is_checking: false, ...patch,
});
const NOTHING_LEFT_OUT = [];
const view = (patch, more = {}) => CatalogueView({
  catalogue: { overview: overview(patch), shown: NOTHING_LEFT_OUT, without: NOTHING_LEFT_OUT, error: null, busy: false },
  actions: {}, ...more,
});
const job = (patch = {}) => ({ step: 'images', output: ['Step 1'], output_lines: 1, can_cancel: true, result: null, ...patch });
const CHECK = 'Check for new versions';

test('each state of the catalogue offers only the actions that are possible in it', () => {
  const unsent = { built_at: '2026-12-22T10:00:00Z', base: 4, refusal: null, folder_differs: true, sources: [] };
  const conflict = { item: 'workflow/build', files: [{ path: 'workflows/build.yaml', base: 'a', own: 'b', other: null }] };
  const cases = [
    ['a new address', { new_address: { known: 'https://old', now: 'https://new' }, proposal: undefined, unsent }, ['Accept the new address']],
    ['a version not sent', { unsent }, [CHECK, 'Send', 'Discard', 'Later']],
    ['one that cannot be sent', { unsent: { ...unsent, refusal: 'version 5 is active now' } }, [CHECK, 'Discard', 'Later']],
    ['no folder', { has_folder: false, has_items: false, lacks_catalogue: true, base: { state: 'none' }, proposal: undefined },
      [CHECK, 'Create an example', 'Download the approved catalogue']],
    ['no folder and no catalogue', { active: null, has_folder: false, has_items: false, lacks_catalogue: true, base: { state: 'none' }, proposal: undefined },
      [CHECK, 'Create an example']],
    ['a conflict', { conflicts: [conflict], base: { state: 'newer', number: 3 }, proposal: proposal({ blockers: ['resolve it first'] }) },
      [CHECK, 'Use my version']],
    ['a newer version', { base: { state: 'newer', number: 3 }, proposal: proposal({ blockers: ['merge it first'] }) }, [CHECK, 'Merge']],
    ['changes', { can_restore: true }, [CHECK, 'Restore the previous version…', 'Approve…']],
    ['no change', { proposal: proposal({ has_changes: false, is_up_to_date: true, blockers: ['there is nothing to approve'] }) }, [CHECK]],
    ['a running approval', { job: job() }, [CHECK, 'Cancel']],
    ['one that is being sent', { job: job({ step: 'sending', can_cancel: false }) }, [CHECK]],
  ];
  for (const [name, patch, expected] of cases) {
    assert.deepEqual(Object.keys(buttonsOf(view(patch))), expected, name);
  }
  // Without a change there can still be a reason that the owner must know.
  const blocked = textOf(view({ proposal: proposal({ has_changes: false, blockers: ['no controller has reported', 'there is nothing to approve'] }) }));
  assert.match(blocked, /An approval is not possible now no controller has reported/);
  assert.match(textOf(view({ unsent })), /A send takes the version you approved, not the present files/);
  assert.match(textOf(view({ last_check: { at: '2026-12-22T10:00:00Z', problems: ['the git host needs an answer'] } })), /narsor-cli catalog check/);
});

test('each image is named by its runtime, the runtime of a set with its prefix', () => {
  const images = [
    { runtime: 'runner', name: 'runtime-runner', build: null },
    { runtime: 'team/runner', name: 'team/runtime-runner', build: 'the base image changed' },
  ];
  const text = textOf(view({ proposal: proposal({ images }) }));
  assert.match(text, /runtime-runner: the approved image stays/);
  assert.match(text, /team\/runtime-runner: a new image: the base image changed/);
});

test('the local files of set components are listed with their state, and unused mappings are warned', () => {
  const slot = (name, local_path, state) => ({
    set: 'team', component: 'team/claude-home', slot: name, target: `.claude/${name}`, local_path, state,
  });
  const card = (patch) => elementsOf(view({ proposal: proposal(patch) }))
    .find((element) => element.props?.['aria-label'] === 'Local files of set components');

  const listed = card({ local_files: [slot('agents', '~/.claude/AGENTS.md', 'mapped'), slot('skills', null, 'missing')] });
  assert.match(textOf(listed), /team\/claude-home agents → \.claude\/agents: ~\/\.claude\/AGENTS\.md \(mapped\)/);
  assert.match(textOf(listed), /team\/claude-home skills → \.claude\/skills: no mapping \(missing\)/);
  const warned = card({ local_file_warnings: ['`sets.team.local_files.claude-home.agnets`: no slot'] });
  assert.match(textOf(warned), /agnets/);
  assert.equal(card({}), undefined);
});

const approved = (sets) => ({
  instance_id: 'd41fac05',
  history: [{ id: { number: 7, manifest_digest: 'sha256:7' }, activated_at: '2026-12-22T09:12:00Z' }],
  active: { content: { sets } },
});

test('passthrough lists the approved sets with their commits and no actions', () => {
  const status = approved({
    ops: { repository: 'https://git.example/ops/sets.git', commit: 'abc123' },
    team: { repository: 'https://git.example/team/sets.git', ref: 'main', commit: 'def456' },
  });
  const onLocal = ApprovedCatalogue({ status, selected: 'own', onSelect: () => {} });
  const onTeam = ApprovedCatalogue({ status, selected: 'team', onSelect: () => {} });
  const onOps = ApprovedCatalogue({ status, selected: 'ops', onSelect: () => {} });

  assert.match(textOf(onLocal), /local .* ops .* team/);
  assert.match(textOf(onLocal), /version 7 of/);
  assert.match(textOf(onTeam), /repository https:\/\/git\.example\/team\/sets\.git ref main commit def456/);
  assert.match(textOf(onOps), /ref the default branch commit abc123/);
  assert.match(textOf(onLocal), /approval runs in narsor-web or the TUI on the computer that has the catalogue folder/i);
  for (const page of [onLocal, onTeam]) {
    assert.deepEqual(buttonsOf(page), {});
    assert.doesNotMatch(textOf(page), /New set|Edit set/);
    assert.ok(!elementsOf(page).some((element) => element.props?.['aria-label'] === 'Actions'));
  }
});

test('passthrough keeps a set named own apart from the local row', () => {
  const status = approved({ own: { repository: 'https://git.example/own/sets.git', commit: 'abc123' } });
  const page = (selected) => ApprovedCatalogue({ status, selected, onSelect: () => {} });
  const selectedRows = (node) => elementsOf(node).filter((element) => element.props?.['aria-selected'] === true);

  const onLocal = page('own');
  const onSet = page('set:own');

  assert.deepEqual(selectedRows(onLocal).map((row) => textOf(row).trim()), ['local']);
  assert.match(textOf(onLocal), /version 7 of/);
  assert.deepEqual(selectedRows(onSet).map((row) => textOf(row).trim()), ['own']);
  assert.match(textOf(onSet), /commit abc123/);
});

const source = (patch = {}) => ({
  choice: 'own', label: 'local', mark: 'up_to_date', is_registered: true, items: [], conflicts: [], secrets: [],
  consents: [], problems: [], never_fetched: false,
  config: { kind: 'own', folder: '/home/me/narsor', address: 'https://narsor.example.com' }, ...patch,
});
const teamSource = (patch = {}) => source({
  choice: 'team', label: 'team', mark: 'needs_attention', approved_commit: 'abc123',
  config: {
    kind: 'set', repository: 'https://git.example/team/sets.git', git_ref: null, file: 'narsor-set.yaml',
    credentials: ['deploy-key'], secret: 'fetch-token', local_files: [],
  },
  ...patch,
});

test('the sets pane lists each source with its mark', () => {
  const sources = [source(), teamSource(), source({ choice: 'ops', label: 'ops', mark: 'conflict' })];
  const text = textOf(SetsPane({ sources, selected: 'team', onSelect: () => {}, onLimit: () => {} }));
  assert.match(text, /✓ local up to date .*! team needs attention .*✖ ops conflict/);
});

test('the details show the job after an action and the set after a row click', async () => {
  const store = liveStore({ catalogue: async () => overview({ job: job(), sources: [source(), teamSource()] }) });
  store.set({ connection: { state: 'live' } });
  store.refresh = () => {};
  await readCatalogue(store);
  const details = () => textOf(DetailsPane({ catalogue: catalogueOf(store.state) }));

  await change(store, async () => 'started', {});
  const afterAction = details();
  select(store, 'team');
  const afterClick = details();

  assert.match(afterAction, /Preparing the images/);
  assert.match(afterAction, /Step 1/);
  assert.match(afterClick, /https:\/\/git\.example\/team\/sets\.git/);
  assert.doesNotMatch(afterClick, /Step 1/);
});

test('the details show secret names and no value', () => {
  const catalogue = { overview: overview({ sources: [teamSource()] }), selected: 'team', showsOperation: false };
  const text = textOf(DetailsPane({ catalogue }));
  assert.match(text, /credentials deploy-key/);
  assert.match(text, /fetch secret fetch-token/);
  assert.match(text, /ref the default branch/);
});

test('a limit sends only the set and names it, and all actions restore the selection', async () => {
  const asked = [];
  const store = liveStore({
    catalogue: async (without, only) => { asked.push([without, only]); return overview({ sources: [source(), teamSource()] }); },
  });
  await choose(store, 'own', false);

  await limit(store, 'team');
  const limited = catalogueOf(store.state);
  const head = textOf(ActionsPane({ catalogue: limited, actions: {} }));
  await limit(store, null);

  assert.deepEqual(asked.at(-2), [[], 'team']);
  assert.deepEqual(asked.at(-1), [['own'], null]);
  assert.match(head, /Actions · team/);
  assert.match(head, /Approve team…|Check team for new versions/);
  assert.match(head, /All actions/);
});

test('a limited pane says that the box of a left-out set is for the approval of every source', () => {
  const sources = [{ choice: 'team', label: 'team', is_selected: false, items: [] }];
  const catalogue = {
    overview: overview({ sources: [source(), teamSource()], proposal: proposal({ sources }) }),
    shown: [], without: ['team'], limit: 'team', shownLimit: 'team', error: null, busy: false,
  };

  const text = textOf(ActionsPane({ catalogue, actions: {} }));

  assert.match(text, /Left out of the approval of every source.*“Approve team” approves this source in any case/);
});

test('the question belongs to the proposal that was shown, and closes when the content changes', () => {
  const waiting = [{ id: 'c1', kind: 'run_scripts', source: 'team', item: 'component/team/lint', blocks_approval: true, texts: [{ name: 'install.sh', text: 'install lint\n' }] }];
  const asked = view({ proposal: proposal({ waiting }) }, { confirming: 'sha256:one' });
  assert.match(textOf(asked), /install lint/);
  assert.match(textOf(asked), /You also agree to run the scripts/);
  assert.ok(buttonsOf(asked).Approve);

  const changed = view({ proposal: proposal({ id: 'sha256:two' }) }, { confirming: 'sha256:one' });
  assert.match(textOf(changed), /The content changed/);
  assert.equal(buttonsOf(changed).Approve, undefined);

  // Another selection is not compared yet: the page shows the old one.
  const old = CatalogueView({
    catalogue: { overview: overview(), shown: [], without: ['own'], error: null, busy: false }, actions: {}, confirming: 'sha256:one',
  });
  assert.equal(buttonsOf(old).Approve.disabled, true);
});

test('text of files, scripts, git and the server is shown as text, never as markup', () => {
  const line = { kind: 'added', text: MARKUP };
  const file = { path: MARKUP, change: 'added', is_script: true, becomes_executable: null, lines: [line] };
  const item = { item: MARKUP, change: 'added', warnings: [MARKUP], secrets: [], files: [file] };
  const pages = [
    view({
      job: job({ output: [MARKUP], result: { result: 'failed', message: MARKUP, problems: [], is_kept: false } }),
      last_check: { at: '2026-12-22T10:00:00Z', problems: [MARKUP] },
      proposal: proposal({
        sources: [{ choice: 'own', label: MARKUP, is_selected: true, items: [item] }],
        waiting: [{ id: 'c', kind: 'run_scripts', source: MARKUP, item: MARKUP, blocks_approval: true, texts: [{ name: MARKUP, text: MARKUP }] }],
        upstream: [{ choice: 'runtime-runner', changes: [MARKUP], unread: [MARKUP], is_selected: true, is_skipped: false }],
        local_files: [{ set: 'team', component: MARKUP, slot: MARKUP, target: MARKUP, local_path: MARKUP, state: 'problem' }],
        local_file_warnings: [MARKUP],
      }),
    }),
    view({ conflicts: [{ item: MARKUP, files: [{ path: MARKUP, base: MARKUP, own: MARKUP, other: MARKUP }] }] }),
    DetailsPane({
      catalogue: {
        overview: overview({ job: job({ output: [MARKUP], result: { result: 'failed', message: MARKUP, problems: [], is_kept: false } }) }),
        showsOperation: true,
      },
    }),
    DetailsPane({
      catalogue: {
        overview: overview({
          sources: [teamSource({ label: MARKUP, problems: [MARKUP], consents: [MARKUP], secrets: [MARKUP], conflicts: [MARKUP] })],
        }),
        selected: 'team',
      },
    }),
    ApprovedCatalogue({ status: approved({ team: { repository: MARKUP, ref: MARKUP, commit: MARKUP } }), selected: 'team', onSelect: () => {} }),
  ];
  for (const page of pages) {
    const elements = elementsOf(page);
    assert.ok(textOf(page).includes(MARKUP));
    assert.ok(!elements.some((element) => element.type === 'img' || element.props?.dangerouslySetInnerHTML));
  }
});

/** A store with a live connection whose timers the test runs. */
function liveStore(api) {
  const store = new Store(api, { clock: { now: () => 0, setTimeout: () => 0, clearTimeout: () => {} } });
  store.timed = {};
  store.schedule = (name, ms, fn) => { store.timed[name] = fn; };
  return store;
}

test('a new page follows the job that runs, and reads everything again at its end', async () => {
  let end = null;
  let reads = 0;
  const store = liveStore({
    catalogue: async () => { reads += 1; return overview({ job: job({ result: end }) }); },
    catalogueJob: async () => job({ result: end, output: ['Step 1', 'Step 2'] }),
  });

  await readCatalogue(store);
  assert.equal(catalogueNotice(catalogueOf(store.state).overview).text, 'approval runs');
  await store.timed.catalogue();
  assert.deepEqual(catalogueOf(store.state).overview.job.output, ['Step 1', 'Step 2']);
  assert.equal(reads, 1);

  end = { result: 'approved', version: { number: 5 } };
  await store.timed.catalogue();
  assert.equal(reads, 2);
  assert.match(store.state.notification.text, /Version 5 is active/);
});

test('a page asks only for the status while a check runs, and reads everything once at its end', async () => {
  let isChecking = true;
  let reads = 0;
  const store = liveStore({
    catalogue: async () => { reads += 1; return overview({ is_checking: isChecking }); },
    catalogueStatus: async () => ({ is_checking: isChecking }),
  });

  await readCatalogue(store);
  await store.timed.catalogue();
  await store.timed.catalogue();
  assert.equal(reads, 1);

  isChecking = false;
  await store.timed.catalogue();
  assert.equal(reads, 2);
  assert.equal(catalogueOf(store.state).overview.is_checking, false);
});

test('an older answer never replaces the one for the present selection', async () => {
  const answers = [];
  const store = liveStore({ catalogue: (without) => new Promise((done) => { answers.push(() => done(overview({ folder: without.join() || 'all' }))); }) });
  const first = readCatalogue(store);
  const second = choose(store, 'team', false);
  answers[1]();
  await second;
  answers[0]();
  await first;
  const { overview: shown, shown: selection } = catalogueOf(store.state);
  assert.equal(shown.folder, 'team');
  assert.deepEqual(selection, ['team']);
});

test('an action that comes while another one runs is refused with a notice', async () => {
  const store = liveStore({ catalogue: async () => overview() });
  store.set({ connection: { state: 'live' } });
  store.refresh = () => {};
  let end;
  const first = change(store, () => new Promise((done) => { end = done; }), {});
  let ran = false;
  assert.equal(await change(store, async () => { ran = true; }, {}), undefined);
  assert.equal(ran, false);
  assert.match(store.state.notification.text, /still running/);
  end('done');
  assert.equal(await first, 'done');
  assert.equal(catalogueOf(store.state).busy, false);
});

test('a narsor-web without the approval turns it off for the tab', async () => {
  const store = liveStore({ catalogue: async () => { throw new ApiError({ status: 404, kind: 'not_found' }); } });
  await readCatalogue(store);
  assert.equal(catalogueOf(store.state).off, true);
  assert.deepEqual(store.timed, {});
});

test('the approval sends the proposal, the selection and the consents that were shown', async () => {
  const sent = [];
  const api = new Api('http://narsor.test/', 'token', async (url, init) => {
    sent.push([init.method, new URL(url).pathname + new URL(url).search, init.body && JSON.parse(init.body)]);
    return { status: 202, text: async () => '' };
  });
  await api.catalogue(['own', 'team']);
  await api.approve('sha256:one', ['team'], ['c1']);
  await api.catalogue([], 'team');
  await api.approve('sha256:two', [], ['c2'], 'team');
  await api.checkCatalogue('team');
  await api.removeRepository('app');
  assert.deepEqual(sent, [
    ['GET', '/gateway/v1/catalog?without=own%2Cteam', undefined],
    ['POST', '/gateway/v1/catalog/approve', { proposal: 'sha256:one', without: ['team'], consents: ['c1'] }],
    ['GET', '/gateway/v1/catalog?only=team', undefined],
    ['POST', '/gateway/v1/catalog/approve', { proposal: 'sha256:two', only: 'team', consents: ['c2'] }],
    ['POST', '/gateway/v1/catalog/check?source=team', {}],
    ['DELETE', '/gateway/v1/catalog/repositories/app', undefined],
  ]);
});

test('the note of a new task names the first changed items', () => {
  assert.equal(folderNoteText(null), null);
  assert.match(folderNoteText({ state: 'not_approved' }), /no approved catalogue/);
  assert.match(folderNoteText({ state: 'changed', items: ['a', 'b', 'c', 'd'] }), /\(a, b, c and 1 more\)/);
});

test('a comparison keeps every changed line and counts the equal ones it leaves out', () => {
  const same = (count) => Array.from({ length: count }, (_, n) => ({ kind: 'same', text: `${n}` }));
  const added = { kind: 'added', text: 'x' };
  const shown = withContext([...same(5), added, ...same(10)]);
  assert.deepEqual(shown.map((line) => line.skipped ?? line.text), [2, '2', '3', '4', 'x', '0', '1', '2', 7]);
});
