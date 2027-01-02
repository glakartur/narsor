// The approval of the catalogue in a local narsor-web: its state in the store
// (`catalogue`), the reads that keep it fresh, and what follows from an
// overview. The approval itself runs in narsor-web, so a page that opens
// later sees the same job.
//
// `catalogue` is `{ off, overview, shown, without, limit, shownLimit,
// selected, showsOperation, error, busy }`: `without` are the choices the
// owner left out, `shown` those the overview was read with. `limit` is the
// source that the Actions pane is limited to: the read takes it alone, and
// `without` stays for later. `shownLimit` is the limit of the read. While
// they differ, the differences on the page are not the ones an approval
// would take. `selected` is the row of the Sets pane. `showsOperation`: the
// owner used an action since the last click on a row, so the Details pane
// shows the running approval or the report. `off`: this narsor-web has no
// approval (its passthrough mode).

/** How often the overview is read, and what is asked faster: whether a check still runs, and the running job. */
export const CATALOGUE_POLL_MS = 60_000;
export const CHECK_POLL_MS = 3000;
export const JOB_POLL_MS = 1000;

const TIMER = 'catalogue';
const NOTHING = {
  off: false, overview: null, shown: [], without: [], limit: null, shownLimit: null, selected: 'own',
  showsOperation: false, error: null, busy: false,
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
