// The approval of the catalogue in a local narsor-web: its state in the store
// (`catalogue`), the reads that keep it fresh, and what follows from an
// overview. The approval itself runs in narsor-web, so a page that opens
// later sees the same job.
//
// `catalogue` is `{ off, overview, shown, without, limit, shownLimit,
// selected, showsOperation, error, busy, editor }`: `without` are the choices the
// owner left out, `shown` those the overview was read with. `limit` is the
// source that the Actions pane is limited to: the read takes it alone, and
// `without` stays for later. `shownLimit` is the limit of the read. While
// they differ, the differences on the page are not the ones an approval
// would take. `selected` is the row of the Sets pane. `showsOperation`: the
// owner used an action since the last click on a row, so the Details pane
// shows the running approval or the report. `off`: this narsor-web has no
// approval (its passthrough mode). `editor` is the editor of a catalog set, or
// `null` (see "The set editor" below).

/** How often the overview is read, and what is asked faster: whether a check still runs, and the running job. */
export const CATALOGUE_POLL_MS = 60_000;
export const CHECK_POLL_MS = 3000;
export const JOB_POLL_MS = 1000;

const TIMER = 'catalogue';
const NOTHING = {
  off: false, overview: null, shown: [], without: [], limit: null, shownLimit: null, selected: 'own',
  showsOperation: false, error: null, busy: false, editor: null,
};

export const catalogueOf = (state) => state.catalogue ?? NOTHING;

const patch = (store, values) => store.set({ catalogue: { ...catalogueOf(store.state), ...values } });

export const isRunning = (job) => Boolean(job) && !job.result;

/** The number of the last read of each store: an older answer that comes later is dropped. */
const reads = new WeakMap();

/** Reads the overview and schedules the next read; a `404` turns the approval off for the tab. */
export async function readCatalogue(store) {
  const { off, without, limit } = catalogueOf(store.state);
  if (store.stopped || off) return;
  const read = (reads.get(store) ?? 0) + 1;
  reads.set(store, read);
  try {
    const overview = await store.api.catalogue(limit ? [] : without, limit);
    if (reads.get(store) !== read) return;
    patch(store, { overview, shown: without, shownLimit: limit, error: null });
    if (isRunning(overview.job)) {
      store.schedule(TIMER, JOB_POLL_MS, () => followJob(store));
      return;
    }
    if (overview.is_checking) {
      followCheck(store);
      return;
    }
  } catch (error) {
    if (reads.get(store) !== read) return;
    if (error?.kind === 'not_found') {
      patch(store, { off: true, overview: null });
      return;
    }
    patch(store, { error: error?.message ?? String(error) });
  }
  store.schedule(TIMER, CATALOGUE_POLL_MS, () => readCatalogue(store));
}

/**
 * Asks only whether the check still runs, and reads everything again at its end: an overview compares
 * the whole folder. A read that starts meanwhile takes over.
 */
export function followCheck(store) {
  store.schedule(TIMER, CHECK_POLL_MS, async () => {
    const read = reads.get(store);
    try {
      const { is_checking: isChecking } = await store.api.catalogueStatus();
      if (reads.get(store) !== read) return;
      if (!isChecking) {
        await readCatalogue(store);
        return;
      }
      const { overview } = catalogueOf(store.state);
      patch(store, { overview: { ...overview, is_checking: true } });
    } catch {
      if (reads.get(store) !== read) return; /* the connection state shows it; the check goes on */
    }
    followCheck(store);
  });
}

/** Reads only the job while it runs; at its end says how it ended and reads everything again. */
async function followJob(store) {
  try {
    const job = await store.api.catalogueJob();
    const { overview } = catalogueOf(store.state);
    patch(store, { overview: { ...overview, job } });
    if (!isRunning(job)) {
      if (job) store.notify(job.result.result === 'approved' ? 'success' : 'warning', jobResultText(job.result));
      await readCatalogue(store);
      return;
    }
  } catch { /* the connection state shows it; the job goes on */ }
  store.schedule(TIMER, JOB_POLL_MS, () => followJob(store));
}

/** Takes `choice` into the approval or leaves it out, and compares again. */
export function choose(store, choice, isTaken) {
  const { without } = catalogueOf(store.state);
  const others = without.filter((other) => other !== choice);
  patch(store, { without: isTaken ? others : [...others, choice].sort() });
  return readCatalogue(store);
}

/** Selects the row `choice` of the Sets pane: the Details pane shows that source. */
export function select(store, choice) {
  patch(store, { selected: choice, showsOperation: false });
}

/** Limits the Actions pane to the source `choice`, or with `null` shows every action again. */
export function limit(store, choice) {
  patch(store, { limit: choice, showsOperation: true });
  return readCatalogue(store);
}

/** Whether the differences on the page are those of another selection than the present one. */
export const isOld = ({ shown, without, shownLimit, limit: present }) => shown !== without || (shownLimit ?? null) !== (present ?? null);

/** Runs one action at a time and reads the state again. `undefined`: it was refused, and the notice says why. */
export async function change(store, run, texts) {
  if (catalogueOf(store.state).busy) {
    store.notify('warning', 'another catalogue action is still running: try again when it ends');
    return undefined;
  }
  patch(store, { busy: true, showsOperation: true });
  try {
    return await store.mutate(run, texts);
  } catch {
    return undefined; /* shown */
  } finally {
    patch(store, { busy: false });
    readCatalogue(store);
  }
}

// ---------------------------------------------------------------------------
// The set editor
//
// `editor` is `{ session, loading, isNew, stamp, fields, localFiles, read, waiting, stale, pending,
// problems, error, values, secretProblems }`:
// - `fields` are the typed texts `prefix`, `url`, `ref`, `file` and `credentials` (names with spaces or
//   commas between them); `localFiles` are the typed slot paths, `{ component: { slot: path } }`.
// - `read` is the last answer of the read, `{ name, slots, secrets }`; `waiting` is the consent that the
//   fetch waits for. `stale`: the prefix, the address, the ref, the file or the credentials changed after
//   the read (also while it ran), so its slots and secrets are not those of the form.
// - `pending` names the one request that is in flight (`read`, `save` or `secret:<runtime>/<name>`); while
//   it runs, no other request of the editor is sent.
// - `problems` are the reasons of the last refusal by field; `error` is any other failure.
// - `values` are the secret values that are typed and not yet sent. A value leaves the state when its
//   answer comes, and it is never stored or shown anywhere else.
// `session` tells an answer for a closed editor from one for the present editor: the first is dropped.

const REPOSITORY_FIELDS = ['prefix', 'url', 'ref', 'file'];
/** What a read depends on: a change of one of them makes its answer stale, as in the TUI. */
const READ_FIELDS = [...REPOSITORY_FIELDS, 'credentials'];
let sessions = 0;

export const editorOf = (store) => catalogueOf(store.state).editor;

/** The choice text of a set, as the server names it: a set named `own` is not the local row. */
export const choiceOfSet = (prefix) => (prefix === 'own' ? `set:${prefix}` : prefix);

/** Why the selected source cannot be edited, or `null`. */
export function editReason(source) {
  if (!source) return 'Select a set to edit.';
  if (source.choice === 'own') return 'local is your own folder: it is not a set of catalog-sets.yaml.';
  if (source.is_registered === false) return 'The set is no longer in catalog-sets.yaml: there is nothing to edit.';
  return null;
}

/** The key of a secret row. */
export const secretKey = (secret) => `${secret.runtime}/${secret.name}`;

const patchEditor = (store, session, values) => {
  const editor = editorOf(store);
  if (editor?.session !== session) return false;
  patch(store, { editor: { ...editor, ...values } });
  return true;
};

const credentialNames = (text) => text.split(/[\s,]+/).filter(Boolean);

/** The form that the routes take: the typed texts, and only the slot paths that are not empty. */
export function formOf(editor) {
  const { prefix, url, ref, file, credentials } = editor.fields;
  const localFiles = {};
  for (const [component, slots] of Object.entries(editor.localFiles)) {
    const mapped = Object.entries(slots).filter(([, path]) => path.trim() !== '');
    if (mapped.length > 0) localFiles[component] = Object.fromEntries(mapped.map(([slot, path]) => [slot, path.trim()]));
  }
  return {
    prefix: prefix.trim(), url: url.trim(), ...(ref.trim() ? { ref: ref.trim() } : {}), file: file.trim(),
    credentials: credentialNames(credentials), local_files: localFiles,
  };
}

/** The values of `form` that its read depends on. */
const readKey = (form) => JSON.stringify(READ_FIELDS.map((name) => form[name] ?? null));

/** Why the editor cannot save now, or `null`. */
export function saveReason(editor) {
  if (editor.loading) return 'The editor is opening.';
  if (!editor.read) return 'Read the set file first.';
  if (editor.stale) return 'Read the set file again.';
  return null;
}

/** Opens the editor for the set `prefix`, or for a new set. */
export async function openEditor(store, prefix = null) {
  if (editorOf(store)) return;
  sessions += 1;
  const session = sessions;
  patch(store, { editor: { session, loading: true } });
  try {
    const { form, is_new: isNew, stamp } = await store.api.openSet(prefix);
    patchEditor(store, session, {
      loading: false, isNew, stamp,
      fields: {
        prefix: form.prefix ?? '', url: form.url ?? '', ref: form.ref ?? '', file: form.file ?? '',
        credentials: (form.credentials ?? []).join(', '),
      },
      localFiles: structuredClone(form.local_files ?? {}),
      read: null, waiting: null, stale: false, pending: null, problems: {}, error: null, values: {}, secretProblems: {},
    });
  } catch (error) {
    if (patchEditor(store, session, {})) patch(store, { editor: null });
    failed(store, error, 'the set editor did not open');
  }
}

/** Closes the editor and writes nothing. A secret value that was sent stays on the instance. */
export function cancelEditor(store) {
  patch(store, { editor: null });
}

/** A typed change of a field. A change of what the read used marks its answer as stale. */
export function editField(store, name, value) {
  const editor = editorOf(store);
  if (!editor || editor.loading || editor.fields[name] === value) return;
  const { [name]: _, ...problems } = editor.problems;
  patchEditor(store, editor.session, {
    fields: { ...editor.fields, [name]: value },
    problems,
    ...(READ_FIELDS.includes(name) && editor.read ? { stale: true } : {}),
    ...(REPOSITORY_FIELDS.includes(name) && editor.waiting ? { waiting: null } : {}),
  });
}

/** A typed path of a slot; an empty one clears the mapping. */
export function editPath(store, component, slot, path) {
  const editor = editorOf(store);
  if (!editor || editor.loading) return;
  const { [`local_files.${component}.${slot}`]: _, ...problems } = editor.problems;
  patchEditor(store, editor.session, {
    localFiles: { ...editor.localFiles, [component]: { ...editor.localFiles[component], [slot]: path } },
    problems,
  });
}

/** A typed secret value: it stays in the state until the answer of its request. */
export function editValue(store, key, value) {
  const editor = editorOf(store);
  if (editor && !editor.loading) patchEditor(store, editor.session, { values: { ...editor.values, [key]: value } });
}

/** Runs one request of the editor, and none while another one is in flight. */
async function exclusive(store, pending, run) {
  const editor = editorOf(store);
  if (!editor || editor.loading || editor.pending) return undefined;
  const { session } = editor;
  patchEditor(store, session, { pending, error: null, problems: {} });
  try {
    return await run(editor, session);
  } finally {
    patchEditor(store, session, { pending: null });
  }
}

/** What a refusal of a request of the editor says: the fields, or the text. `null`: the session is over. */
function refusal(error) {
  if (error?.code === 'catalog_fields') {
    const problems = {};
    for (const { field, reason } of error.fields) problems[field] = problems[field] ? `${problems[field]} ${reason}` : reason;
    return Object.keys(problems).length > 0 ? { problems } : { error: error.message };
  }
  if (error?.code === 'catalog_changed') {
    return { error: 'catalog-sets.yaml changed on the disk after the editor opened, so nothing was saved. Your values are still here: copy them, close the editor and open it again.' };
  }
  return { error: error?.message ?? String(error) };
}

function failed(store, error, failure) {
  if (error?.kind === 'unauthorized' || error?.kind === 'forbidden') store.onFailure(error);
  else if (failure) store.notify('error', `${failure} — ${error?.message ?? error}`);
}

/** Puts the outcome of a failed request into the editor; a failure of the session itself is the notice. */
function settleFailure(store, session, error) {
  if (error?.kind === 'unauthorized' || error?.kind === 'forbidden') {
    failed(store, error);
    return;
  }
  patchEditor(store, session, refusal(error));
}

/**
 * Reads the set file at the ref. It asks for the consent first when the fetch needs one. An answer for
 * values that the owner changed while the read ran is stale: it is not that of the present form.
 */
async function readRequest(store, editor, session) {
  const sent = formOf(editor);
  try {
    const answer = await store.api.readSet(sent, editor.isNew);
    const present = editorOf(store);
    const moved = present?.session === session && readKey(formOf(present)) !== readKey(sent);
    if (answer.waiting) patchEditor(store, session, moved ? { waiting: null } : { waiting: answer.waiting, read: null, stale: false });
    else patchEditor(store, session, { read: answer, waiting: null, stale: moved, secretProblems: {} });
  } catch (error) {
    settleFailure(store, session, error);
  }
}

/** The explicit action: it is never sent for a keystroke. */
export function readSet(store) {
  return exclusive(store, 'read', (editor, session) => readRequest(store, editor, session));
}

/** The owner agrees to the fetch; the set file is read again at once. */
export function agreeFetch(store) {
  return exclusive(store, 'read', async (editor, session) => {
    if (!editor.waiting) return;
    try {
      await store.api.consentSet(formOf(editor), editor.waiting.id);
    } catch (error) {
      settleFailure(store, session, error);
      return;
    }
    await readRequest(store, editor, session);
  });
}

/** Sends the typed value of a secret; the value leaves the state when the answer comes. */
export function sendSecret(store, secret) {
  const key = secretKey(secret);
  return exclusive(store, `secret:${key}`, async (editor, session) => {
    const value = editor.values[key];
    if (!value) return;
    let outcome;
    try {
      await store.api.setSecret(secret.runtime, secret.name, value);
      outcome = { ok: true };
    } catch (error) {
      if (error?.kind === 'unauthorized' || error?.kind === 'forbidden') failed(store, error);
      outcome = { message: error?.message ?? String(error) };
    }
    const present = editorOf(store);
    if (present?.session !== session) return;
    const { [key]: _, ...values } = present.values;
    const { [key]: __, ...secretProblems } = present.secretProblems;
    patchEditor(store, session, {
      values,
      secretProblems: outcome.ok ? secretProblems : { ...secretProblems, [key]: outcome.message },
      read: outcome.ok && present.read
        ? { ...present.read, secrets: present.read.secrets.map((row) => (secretKey(row) === key ? { ...row, has_value: true } : row)) }
        : present.read,
    });
  });
}

/**
 * Saves the entry. Then the set is selected and the Actions pane is limited to it: Check and Approve. The
 * file is written also when the owner closed the editor while the save ran, so a saved set is told and
 * read with or without the editor.
 */
export function saveSet(store) {
  return exclusive(store, 'save', async (editor, session) => {
    if (saveReason(editor)) return;
    try {
      const { prefix, warnings = [] } = await store.api.saveSet(formOf(editor), editor.isNew, editor.stamp);
      if (editorOf(store)?.session === session) patch(store, { editor: null });
      const choice = choiceOfSet(prefix);
      const reading = limit(store, choice);
      select(store, choice);
      store.notify(warnings.length > 0 ? 'warning' : 'success',
        `set ${prefix} saved; check it and approve it${warnings.length > 0 ? ` — ${warnings.join(' ')}` : ''}`);
      await reading;
    } catch (error) {
      settleFailure(store, session, error);
    }
  });
}

// ---------------------------------------------------------------------------
// What an overview says

/** The consents that one confirmation gives with the approval: their complete texts are on the page. */
export const neededConsents = (proposal) => proposal.waiting.filter((waiting) => waiting.blocks_approval);

/** The new versions the owner did not skip. */
const openUpstream = (proposal) => proposal.upstream.filter((view) => view.changes.length > 0 && !view.is_skipped);

/** What the header says about the catalogue: `{ text, role }`, or `null` when nothing waits. */
export function catalogueNotice(overview) {
  if (!overview) return null;
  const { proposal } = overview;
  const attention = (text) => ({ text, role: 'attention' });
  if (isRunning(overview.job)) return { text: 'approval runs', role: 'live' };
  if (overview.new_address) return attention('the instance has a new address');
  if (overview.unsent) return attention('approved version not sent');
  if (overview.conflicts.length > 0) return attention('catalogue conflicts');
  if (overview.base.state === 'newer') return attention('newer catalogue to merge');
  if (proposal?.waiting.length > 0) return attention('waits for consent');
  if (proposal && openUpstream(proposal).length > 0) return attention('new versions');
  if (!overview.active) return attention('no approved catalogue');
  if (proposal?.has_changes) return attention('catalogue changes without an approval');
  return null;
}

/** How an approval ended. */
export function jobResultText(result) {
  switch (result.result) {
    case 'approved': return `Version ${result.version.number} is active.`;
    case 'superseded':
      return `Version ${result.version.number} was active, and version ${result.active.number} is active now: another computer approved it.`;
    case 'cancelled': return 'The approval was cancelled. Nothing was sent.';
    default: return `The approval failed: ${result.message}`;
  }
}

/** The note of the new-task form about the folder; `null`: nothing to say. */
export function folderNoteText(note) {
  switch (note?.state) {
    case 'not_approved':
      return 'The instance has no approved catalogue, so this task uses nothing of your folder.';
    case 'changed': {
      const names = note.items.slice(0, 3).join(', ');
      const more = note.items.length > 3 ? ` and ${note.items.length - 3} more` : '';
      return `Your folder has changes without an approval (${names}${more}). This task uses the approved catalogue.`;
    }
    default: return null;
  }
}

/** The equal lines that are shown around a changed one. */
const CONTEXT = 3;

/** The changed lines with some equal ones around them; `{ skipped }` counts the others. */
export function withContext(lines) {
  const near = (at) => lines.slice(Math.max(0, at - CONTEXT), at + CONTEXT + 1).some((line) => line.kind !== 'same');
  const shown = [];
  lines.forEach((line, at) => {
    if (near(at)) shown.push(line);
    else if (shown.at(-1)?.skipped) shown.at(-1).skipped += 1;
    else shown.push({ skipped: 1 });
  });
  return shown;
}
