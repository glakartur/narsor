import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  branchField, branchReader, buildLaunch, cloneDraftFor, cloneNotices, cloneVersionNote, formFields, inputValues, problemOf, repositoryField,
} from '../ui/js/newtask.js';

const repositories = [{ id: 'narsor', default_branch: 'main' }, { id: 'docs', default_branch: 'master' }];
const workflow = {
  name: 'feature',
  version: 3,
  workspaces: [{ name: 'code' }, { name: 'docs', base_branch: 'develop' }],
  inputs: [
    { name: 'ticket_id', type: 'string', required: true },
    { name: 'count', type: 'integer', required: true, default: 2 },
    { name: 'dry_run', type: 'boolean' },
    { name: 'description', type: 'text' },
  ],
};

test('problems: required, length, integer, select', () => {
  const fields = Object.fromEntries(formFields(workflow, repositories).map((field) => [field.name, field]));
  assert.match(problemOf(fields.ticket_id, ' '), /is required/);
  assert.match(problemOf(fields.Ticket, 'x'.repeat(16)), /at most 15/);
  assert.match(problemOf(fields.count, '2.5'), /whole number/);
  assert.match(problemOf(fields.dry_run, 'yes'), /allowed value/);
  assert.equal(problemOf(fields.Title, ''), null);
});

test('input values are typed; a blank one takes its default or is left out', () => {
  assert.deepEqual(
    inputValues(workflow.inputs, { ticket_id: ' ABC-1 ', count: '', dry_run: 'true', description: '' }),
    { ticket_id: 'ABC-1', count: 2, dry_run: true },
  );
});

test('buildLaunch makes the launch or reports problems', () => {
  const fields = formFields(workflow, repositories);
  assert.ok(buildLaunch(workflow, fields, {}).problems.ticket_id);
  const { launch } = buildLaunch(workflow, fields, { ticket_id: 'A-1', Ticket: ' NAR-1 ', [branchField('code')]: 'feat/x' });
  assert.deepEqual(launch, {
    workflow_id: 'feature',
    workflow_version: 3,
    inputs: { ticket_id: 'A-1', count: 2, dry_run: false },
    workspaces: {
      code: { repository: 'narsor', branch: 'feat/x', commit: null },
      docs: { repository: 'narsor', branch: 'develop', commit: null },
    },
    ticket: 'NAR-1',
  });
});

test('a workflow without repositories registered takes a free repository line', () => {
  const [, , repo] = formFields({ name: 'w', version: 1, workspaces: [{ name: 'code' }] }, []);
  assert.equal(repo.type, 'text');
  assert.equal(repo.required, true);
});

const cloneDraft = (overrides = {}) => ({
  source_task_id: 'task-1',
  source_workflow_version: 3,
  launch: {
    workflow_id: 'feature',
    workflow_version: 3,
    inputs: { ticket_id: 'ABC-1', count: 5, dry_run: true },
    workspaces: { code: { repository: 'docs', branch: 'fix/x' }, docs: { repository: 'narsor' } },
    ticket: 'ABC-1',
    title: 'Fix the bug',
  },
  notices: ["input 'old' is no longer declared by the workflow; left out"],
  ...overrides,
});

test('a clone draft fills ticket, title, inputs and workspaces; the launch round-trips', () => {
  const fields = formFields(workflow, repositories, cloneDraft());
  const initial = Object.fromEntries(fields.map((field) => [field.name, field.initial]));
  assert.equal(initial.Ticket, 'ABC-1');
  assert.equal(initial.Title, 'Fix the bug');
  assert.equal(initial[repositoryField('code')], 'docs');
  assert.equal(initial[branchField('code')], 'fix/x');
  // No branch in the draft: the workspace's base branch, as a new form.
  assert.equal(initial[repositoryField('docs')], 'narsor');
  assert.equal(initial[branchField('docs')], 'develop');
  assert.equal(initial.ticket_id, 'ABC-1');
  assert.equal(initial.count, '5');
  assert.equal(initial.dry_run, 'true');
  assert.equal(initial.description, '');
  const { launch } = buildLaunch(workflow, fields, {});
  assert.deepEqual(launch.inputs, { ticket_id: 'ABC-1', count: 5, dry_run: true });
  assert.equal(launch.workspaces.code.repository, 'docs');
  // A draft is for its own workflow only.
  const draft = cloneDraft();
  assert.equal(cloneDraftFor('feature', draft), draft);
  assert.equal(cloneDraftFor('bugfix', draft), null);
  assert.equal(cloneDraftFor(null, draft), null);
});

test('the version note names both versions only when they differ', () => {
  const newer = cloneDraft({ launch: { ...cloneDraft().launch, workflow_id: 'fix-bug', workflow_version: 5 } });
  assert.equal(cloneVersionNote(newer), 'The new task uses fix-bug v5; the source task ran v3.');
  assert.equal(cloneVersionNote(cloneDraft()), null);
  assert.equal(cloneVersionNote(cloneDraft({ source_workflow_version: null })), null);
  assert.deepEqual(cloneNotices(cloneDraft()), ["input 'old' is no longer declared by the workflow; left out"]);
});

test('the branches of a set repository are listed on this computer or not at all', () => {
  const known = [...repositories, { id: 'team/app' }];
  assert.equal(branchReader('narsor', known, true), 'branches');
  assert.equal(branchReader('https://git.example/a.git', known, true), 'branches');
  assert.equal(branchReader('team/app', known, true), 'setBranches');
  assert.equal(branchReader('team/app', known, false), null);
});
