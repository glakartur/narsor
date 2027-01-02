// The catalogue page: three panes, as in the TUI.
//
// | pane | what it shows |
// | --- | --- |
// | Sets | `local`, then each catalog set, each with one mark |
// | Details | the selected source; after an action, the running approval or its report, until a row is clicked |
// | Actions | the actions of the approval, in the order in which `narsor-cli catalog approve` asks: a new address, a version that was not sent, an empty folder, conflicts, a merge, and then one approval. Limited to one source, only that source's actions with its own approval and check |
//
// Names, scripts and messages come from files, git and scripts. narsor-web
// makes hidden characters visible in them but leaves markup as it is: every
// one is rendered as text, never as HTML.
//
// The Sets pane has the buttons New set and Edit set, which open the editor of a catalog set in place of
// the panes (`set_editor.js`). Edit set is disabled, with the reason, for `local` and for a set that
// catalog-sets.yaml no longer has.
//
// In the passthrough mode the page shows the sets of the approved catalogue
// and no action: an approval runs git and scripts, which belongs on the
// owner's computer.

import { html, useState } from '../lib.js';
import {
  agreeFetch, cancelEditor, catalogueOf, change, choose, editField, editPath, editReason, editValue, followCheck, isOld,
  isRunning, jobResultText, limit, neededConsents, openEditor, readSet, saveSet, select, sendSecret, withContext,
} from '../catalogue.js';
import { dateTime } from '../text.js';
import { ReadState, useLoaded } from './read.js';
import { SetEditor } from './set_editor.js';

const SIGNS = { same: ' ', removed: '-', added: '+' };
const CHANGE_WORDS = { added: 'new', changed: 'changed', removed: 'removed' };
const CHECK = 'Check for new versions';

/** The mark of a source: its glyph, its colour role and its text. */
const MARKS = {
  conflict: { glyph: '✖', role: 'problem', text: 'conflict' },
  needs_attention: { glyph: '!', role: 'attention', text: 'needs attention' },
  new_version: { glyph: '↑', role: 'live', text: 'new version' },
  up_to_date: { glyph: '✓', role: 'done', text: 'up to date' },
};

export function Catalogue({ store, state }) {
  const catalogue = catalogueOf(state);
  // The proposal of which the owner saw the question.
  const [confirming, setConfirming] = useState(null);
  const [restoring, setRestoring] = useState(null);
  const [report, setReport] = useState(null);
  // The version not sent that the owner decides on later.
  const [later, setLater] = useState(null);

  if (catalogue.off) return html`<${PassthroughCatalogue} store=${store} />`;

  const { overview, shown, limit: only } = catalogue;
  const limited = limitedSource(catalogue);
  const run = (action, success, failure) => change(store, action, { success, failure });
  const reported = async (title, action, failure) => {
    const done = await run(action, title, failure);
    if (done) setReport({ title, ...done });
  };
  const actions = {
    acceptAddress: () => run((api) => api.acceptAddress(overview.new_address), 'new address accepted', 'address not accepted'),
    check: (source = null) => {
      followCheck(store);
      const what = source ? `checked ${limited?.label ?? source} for new versions` : 'checked for new versions';
      return run((api) => api.checkCatalogue(source), what, 'not checked');
    },
    choose: (choice, isTaken) => choose(store, choice, isTaken),
    agree: (waiting) => run((api) => api.agree(shown, [waiting.id], only), 'consent recorded', 'consent not recorded'),
    skip: (view) => run((api) => api.skipUpstream(overview.proposal.id, shown, view.choice), 'these versions are skipped', 'versions not skipped'),
    ask: setConfirming,
    approve: async () => {
      const consents = neededConsents(overview.proposal).map((waiting) => waiting.id);
      await run((api) => api.approve(confirming, shown, consents, only), 'approval started', 'approval not started');
      setConfirming(null);
    },
    cancel: () => store.mutate((api) => api.cancelApproval(), {
      success: (answer) => (answer?.is_cancelled ? 'the approval stops' : 'too late: the version is being sent'),
      failure: 'not cancelled',
    }).catch(() => {}),
    send: () => run((api) => api.sendUnsent(overview.unsent.built_at), 'sending the version', 'version not sent'),
    discard: () => run((api) => api.discardUnsent(overview.unsent.built_at), 'version discarded', 'version not discarded'),
    later: () => setLater(overview.unsent.built_at),
    merge: () => reported('Merge', (api) => api.mergeCatalogue(), 'not merged'),
    download: () => reported('Download', (api) => api.downloadCatalogue(), 'not downloaded'),
    example: () => reported('Example', (api) => api.createExample(), 'no example written'),
    resolve: (conflict) => run((api) => api.resolveConflict(conflict.item), `${conflict.item}: your file is the one to approve`, 'conflict not closed'),
    preview: async () => {
      const preview = await run((api) => api.restorePreview(), null, 'no previous version');
      if (preview) setRestoring(preview);
    },
    closePreview: () => setRestoring(null),
    restore: async () => {
      await run((api) => api.restoreVersion(restoring.expected), (id) => `Version ${id.number} is active.`, 'not restored');
      setRestoring(null);
    },
    select: (choice) => select(store, choice),
    limit: (choice) => {
      setConfirming(null);
      return limit(store, choice);
    },
  };
  // `Esc` shows every action again, as in the TUI.
  const onKeyDown = (event) => {
    if (event.key === 'Escape' && only) {
      event.preventDefault();
      actions.limit(null);
    }
  };

  if (catalogue.editor) {
    return html`<main class="view-page catalogue-page" aria-label="Catalogue">
      <div class="view-body catalogue set-editor-page"><${SetEditor} editor=${catalogue.editor} actions=${editorActions(store)} /></div>
    </main>`;
  }
  const sources = overview?.sources ?? [];
  const chosen = sources.find((source) => source.choice === catalogue.selected);
  const sets = { onNew: () => openEditor(store), onEdit: () => openEditor(store, chosen.label), editReason: editReason(chosen) };

  return html`<main class="view-page catalogue-page" aria-label="Catalogue" onKeyDown=${onKeyDown}>
    <div class="panes catalogue-panes">
      <${SetsPane} sources=${sources} selected=${catalogue.selected} onSelect=${actions.select} onLimit=${actions.limit} sets=${sets} />
      <${DetailsPane} catalogue=${catalogue} report=${report} />
    </div>
    <${ActionsPane} catalogue=${catalogue} actions=${actions} confirming=${confirming}
      restoring=${restoring} later=${later} />
  </main>`;
}

/** What the buttons and inputs of the set editor do. */
export function editorActions(store) {
  return {
    edit: (name, value) => editField(store, name, value),
    editPath: (component, slot, path) => editPath(store, component, slot, path),
    editValue: (key, value) => editValue(store, key, value),
    read: () => readSet(store),
    agree: () => agreeFetch(store),
    sendSecret: (secret) => sendSecret(store, secret),
    save: () => saveSet(store),
    cancel: () => cancelEditor(store),
  };
}

/** The source that the Actions pane is limited to, as the last read shows it; `null`: none. */
function limitedSource({ overview, limit: only }) {
  if (!only) return null;
  return overview?.sources?.find((source) => source.choice === only) ?? { choice: only, label: only, is_registered: true };
}

/**
 * The sources, each with its mark. A click selects a row; `Enter` on a row limits the Actions pane
 * to it. Without `onLimit` (the passthrough mode) and without a mark a row has neither. `sets`
 * (`{ onNew, onEdit, editReason }`) adds the buttons of the set editor; the passthrough mode has none.
 */
export function SetsPane({ sources, selected, onSelect, onLimit = null, sets = null }) {
  const onKeyDown = (choice) => (event) => {
    if (event.key !== 'Enter') return;
    event.preventDefault();
    onSelect(choice);
    if (onLimit) onLimit(choice);
  };
  return html`<section class="pane list-pane" aria-label="Sets">
    <div class="pane-head">
      <h2 class="details-title">Sets</h2>
      ${sets && html`<div class="buttons">
        <button class="small" onClick=${sets.onNew}>New set</button>
        <button class="small" disabled=${Boolean(sets.editReason)} title=${sets.editReason ?? ''} onClick=${sets.onEdit}>Edit set</button>
      </div>`}
    </div>
    ${sets?.editReason && html`<p class="muted small-text set-reason">Edit set: ${sets.editReason}</p>`}
    <ul class="task-list" role="listbox" aria-label="Sources">
      ${sources.map((source) => {
        const mark = MARKS[source.mark];
        const isSelected = source.choice === selected;
        return html`<li key=${source.choice} role="option" tabIndex="0" aria-selected=${isSelected}
            class=${`task-row source-row${isSelected ? ' selected' : ''}`}
            onClick=${() => onSelect(source.choice)} onKeyDown=${onKeyDown(source.choice)}>
          <span class=${`state-icon${mark ? ` role-${mark.role}` : ''}`} aria-hidden="true">${mark?.glyph ?? ''}</span>
          <span class="task-text">
            <span class="task-title mono">${source.label}</span>
            ${mark && html`<span class="task-meta muted">${mark.text}</span>`}
          </span>
        </li>`;
      })}
    </ul>
  </section>`;
}

/** The selected source; after an action, the running approval or the report of the last one. */
export function DetailsPane({ catalogue, report = null }) {
  const { overview, error, selected, showsOperation } = catalogue;
  const job = overview?.job;
  const showsJob = Boolean(showsOperation && (job || report));
  const sources = overview?.sources ?? [];
  const source = sources.find((found) => found.choice === selected) ?? sources[0];
  const body = () => {
    if (showsJob) return html`<${Job} job=${job} /><${Report} report=${report} />`;
    if (source) return html`<${SourceDetails} source=${source} />`;
    if (error) return html`<p class="role-problem">${error}</p>`;
    return html`<p class="muted">${overview ? 'nothing to show before the new address is accepted' : 'loading…'}</p>`;
  };
  return html`<section class="pane details-pane" aria-label="Details">
    <div class="pane-head"><h2 class="details-title">${showsJob ? 'Approval' : source?.label ?? 'Details'}</h2></div>
    <div class="view-body catalogue">${body()}</div>
  </section>`;
}

/** One source alone: its configuration, then its state. It names secrets and never holds a value. */
function SourceDetails({ source }) {
  const { config } = source;
  const names = (list) => (list.length ? list.join(', ') : 'none');
  const facts = config.kind === 'set'
    ? html`<dt>repository</dt><dd class="mono">${config.repository}</dd>
      <dt>ref</dt><dd class="mono">${config.git_ref ?? 'the default branch'}</dd>
      <dt>set file</dt><dd class="mono">${config.file}</dd>
      <dt>credentials</dt><dd class="mono">${names(config.credentials)}</dd>
      <dt>fetch secret</dt><dd class="mono">${config.secret ?? 'none'}</dd>
      ${config.local_files.map((mapping) => html`<dt key=${`dt ${mapping}`}>local file</dt><dd key=${mapping} class="mono">${mapping}</dd>`)}`
    : html`<dt>folder</dt><dd class="mono">${config.folder}</dd><dt>address</dt><dd>${config.address}</dd>`;
  const check = source.last_check;
  const lists = [
    ['Conflicts', source.conflicts, 'role-problem'],
    ['Waits for your consent', source.consents, 'role-attention'],
    ['Secrets that need a value', source.secrets, ''],
    ['Problems', source.problems, 'role-problem'],
  ];
  const changes = { choice: source.choice, label: 'Changes of an approval', commit: source.commit, items: source.items };
  return html`<section class="card" aria-label=${`Source ${source.label}`}>
      <strong>${source.label} <span class=${`role-${MARKS[source.mark]?.role ?? 'done'}`}>${MARKS[source.mark]?.text ?? ''}</span></strong>
      <dl class="facts compact">
        ${facts}
        ${source.approved_commit && html`<dt>approved commit</dt><dd class="mono">${source.approved_commit}</dd>`}
        <dt>last check</dt><dd>${check ? dateTime(check.at) : 'never checked for new versions'}</dd>
      </dl>
      ${!source.is_registered && html`<p class="role-attention small-text">This set is no longer in catalog-sets.yaml: an approval of it removes it.</p>`}
      ${source.never_fetched && html`<p class="role-attention small-text">Never fetched: check it for new versions first.</p>`}
    </section>
    ${lists.filter(([, list]) => list.length > 0).map(([title, list, role]) => html`<section key=${title} class="card" aria-label=${title}>
      <strong>${title}</strong>
      <ul class="entry-observers">${list.map((entry) => html`<li key=${entry} class=${`pre-line ${role}`}>${entry}</li>`)}</ul>
    </section>`)}
    ${check?.problems.length > 0 && html`<section class="card" aria-label="Problems of the last check">
      <ul class="entry-observers">${check.problems.map((problem) => html`<li key=${problem} class="role-attention pre-line">${problem}</li>`)}</ul>
    </section>`}
    <${Sources} sources=${[changes]} />`;
}

/** The actions of the approval, with the head that limits them to one source or shows them all. */
export function ActionsPane({ catalogue, actions, confirming = null, restoring = null, later = null }) {
  const limited = limitedSource(catalogue);
  const selected = catalogue.overview?.sources?.find((source) => source.choice === catalogue.selected);
  return html`<section class="pane actions-pane" aria-label="Actions">
    <div class="pane-head">
      <h2 class="details-title">${limited ? `Actions · ${limited.label}` : 'Actions'}</h2>
      <div class="buttons">
        ${limited
          ? html`<button class="small" onClick=${() => actions.limit(null)}>All actions</button>`
          : selected && html`<button class="small" onClick=${() => actions.limit(selected.choice)}>Only ${selected.label}</button>`}
      </div>
    </div>
    <div class="view-body catalogue">
      <${CatalogueView} catalogue=${catalogue} actions=${actions} confirming=${confirming}
        restoring=${restoring} later=${later} limited=${limited} />
    </div>
  </section>`;
}

/** The passthrough mode: the approved catalogue, read only. */
function PassthroughCatalogue({ store }) {
  const [read] = useLoaded(() => store.api.approvedCatalogue(), 'once');
  const [selected, setSelected] = useState('own');
  return html`<main class="view-page catalogue-page" aria-label="Catalogue">
    <${ReadState} read=${read} />
    ${read.data && html`<${ApprovedCatalogue} status=${read.data} selected=${selected} onSelect=${setSelected} />`}
  </main>`;
}

/**
 * The sets of the approved catalogue with their commits, and the active version; no action. A set
 * has the choice text of the server: a set named `own` is `set:own`, so it is not the local row.
 */
export function ApprovedCatalogue({ status, selected, onSelect }) {
  const sets = status.active?.content.sets ?? {};
  const choiceOf = (prefix) => (prefix === 'own' ? `set:${prefix}` : prefix);
  const rows = [{ choice: 'own', label: 'local' }, ...Object.keys(sets).map((prefix) => ({ choice: choiceOf(prefix), label: prefix }))];
  const prefix = selected === 'own' ? null : selected.replace(/^set:/, '');
  const set = prefix === null ? undefined : sets[prefix];
  return html`<div class="panes catalogue-panes">
    <${SetsPane} sources=${rows} selected=${selected} onSelect=${onSelect} />
    <section class="pane details-pane" aria-label="Details">
      <div class="pane-head"><h2 class="details-title">${set ? prefix : 'local'}</h2></div>
      <div class="view-body catalogue">
        ${set
          ? html`<dl class="facts compact">
              <dt>repository</dt><dd class="mono">${set.repository}</dd>
              <dt>ref</dt><dd class="mono">${set.ref ?? 'the default branch'}</dd>
              <dt>commit</dt><dd class="mono">${set.commit}</dd>
            </dl>`
          : html`<${VersionOnly} status=${status} />`}
        <p class="muted small-text">An approval runs in narsor-web or the TUI on the computer that has the catalogue folder.</p>
      </div>
    </section>
  </div>`;
}

/** The active version alone, without any action. */
export function VersionOnly({ status }) {
  const active = status.history.at(-1);
  return html`<dl class="facts compact">
      <dt>instance</dt><dd class="mono">${status.instance_id}</dd>
      <dt>active</dt><dd>${active
        ? `version ${active.id.number} of ${dateTime(active.activated_at)} (${active.id.manifest_digest})`
        : 'no approved catalogue yet'}</dd>
    </dl>`;
}

/**
 * The actions from the state; `actions` are its buttons. With `limited` only the actions of that
 * source, and its own approval and check.
 */
export function CatalogueView({
  catalogue, actions, confirming = null, restoring = null, later = null, limited = null,
}) {
  const { overview, error, busy } = catalogue;
  if (!overview) return error ? html`<p class="role-problem">${error}</p>` : html`<p class="muted">loading…</p>`;
  const running = isRunning(overview.job);
  const locked = busy || running || overview.is_checking;
  const isOwn = !limited || limited.choice === 'own';
  const step = () => {
    if (running) return null;
    if (overview.new_address) return html`<${NewAddress} address=${overview.new_address} locked=${locked} actions=${actions} />`;
    if (overview.unsent && overview.unsent.built_at !== later) {
      return html`<${Unsent} unsent=${overview.unsent} locked=${locked} actions=${actions} />`;
    }
    if (restoring) return html`<${Restore} preview=${restoring} locked=${locked} actions=${actions} />`;
    if (overview.lacks_catalogue) return html`<${NoCatalogue} overview=${overview} locked=${locked} actions=${actions} />`;
    return html`
      ${isOwn && overview.conflicts.length > 0 && html`<${Conflicts} conflicts=${overview.conflicts} locked=${locked} actions=${actions} />`}
      ${isOwn && overview.conflicts.length === 0 && overview.base.state === 'newer' && html`<section class="card" aria-label="Merge">
        <strong>Another computer approved a newer version</strong>
        <p class="small-text">A merge writes the items that only the other computer changed into your folder. Your own changes stay, and an item that both changed becomes a conflict.</p>
        <div class="buttons"><button class="primary" disabled=${locked} onClick=${actions.merge}>Merge</button></div>
      </section>`}
      ${overview.proposal && html`<${Proposal} catalogue=${catalogue} locked=${locked} confirming=${confirming} actions=${actions} limited=${limited} />`}`;
  };
  return html`
    ${error && html`<p class="role-problem" role="alert">${error}</p>`}
    <${Facts} overview=${overview} locked=${locked} actions=${actions} limited=${limited} />
    ${running && html`<section class="card" aria-label="Approval">
      <p role="status">The approval runs: the details show its steps and its output.</p>
      ${overview.job.can_cancel && html`<div class="buttons"><button onClick=${actions.cancel}>Cancel</button></div>`}
    </section>`}
    ${step()}`;
}

/** The instance, the folder and its base: they stand above everything the owner confirms. */
function Facts({ overview, locked, actions, limited = null }) {
  const { active, base, last_check: check, new_address: moved } = overview;
  const bases = {
    none: 'none: this folder was not approved or downloaded here',
    current: `version ${base.number}, the active one`,
    newer: `version ${base.number}; another computer approved a newer one`,
    other_history: `version ${base.number}, which the server does not know: it has an older or another history`,
  };
  const problems = check?.problems ?? [];
  const isOwn = !limited || limited.choice === 'own';
  const canDownload = isOwn && !moved && active && base.state === 'none' && !overview.lacks_catalogue;
  const checkButton = () => {
    if (!limited) {
      return html`<button disabled=${locked} onClick=${() => actions.check()}>${overview.is_checking ? 'Checking…' : CHECK}</button>`;
    }
    const label = `Check ${limited.label} for new versions`;
    const reason = limited.is_registered ? '' : 'the set is no longer in catalog-sets.yaml';
    return html`<button disabled=${locked || !limited.is_registered} title=${reason}
      onClick=${() => actions.check(limited.choice)}>${overview.is_checking ? 'Checking…' : label}</button>`;
  };
  return html`<section class="card" aria-label="Instance and folder">
    <dl class="facts compact">
      <dt>instance</dt><dd class="mono">${overview.instance}</dd>
      <dt>address</dt><dd>${overview.address}</dd>
      <dt>active</dt><dd>${active ? `version ${active.number} of ${dateTime(active.activated_at)} (${active.digest})` : 'no approved catalogue yet'}</dd>
      <dt>folder</dt><dd class="mono">${overview.folder}${overview.has_folder ? '' : ' (does not exist)'}</dd>
      <dt>based on</dt><dd>${moved ? 'not read before you accept the new address' : bases[base.state]}</dd>
      ${!moved && html`<dt>last check</dt><dd>${check ? dateTime(check.at) : 'never checked for new versions'}</dd>`}
    </dl>
    ${problems.length > 0 && html`<ul class="entry-observers" aria-label="Problems of the last check">
        ${problems.map((problem) => html`<li key=${problem} class="role-attention pre-line">${problem}</li>`)}
      </ul>
      <p class="muted small-text">narsor-web cannot ask for a password, a passphrase or a new host key. When git needs one, run <code>narsor-cli catalog check</code> in a terminal.</p>`}
    ${!moved && html`<div class="buttons">
      ${checkButton()}
      ${canDownload && html`<button disabled=${locked} onClick=${actions.download}>Download the approved catalogue</button>`}
      ${!limited && overview.can_restore && html`<button disabled=${locked} onClick=${actions.preview}>Restore the previous version…</button>`}
    </div>`}
  </section>`;
}

/** The running approval, or how the last one of this narsor-web ended. Its cancellation is an action. */
export function Job({ job }) {
  if (!job) return null;
  const { result } = job;
  const steps = { images: 'Preparing the images…', sending: 'Sending the version. It cannot be cancelled any more.' };
  const isGood = result?.result === 'approved';
  return html`<section class="card" aria-label="Approval">
    <strong>${result ? 'Last approval' : 'The approval runs'}</strong>
    <p class=${result ? `role-${isGood ? 'live' : 'attention'}` : ''} role="status">${result ? jobResultText(result) : steps[job.step]}</p>
    ${result?.result === 'failed' && html`
      <${Problems} problems=${result.problems} />
      <p class="small-text">The previous version stays active.${result.is_kept ? ' The finished version is kept: you can send it again.' : ''}</p>`}
    ${job.output.length > 0 && html`<pre class="script-text" aria-label="Output">${job.output.join('\n')}</pre>`}
    ${!result && html`<p class="muted small-text">It goes on when you close this page.</p>`}
  </section>`;
}

/** What the last merge, download or example did in the folder. */
function Report({ report }) {
  if (!report) return null;
  const lines = [['written', report.written], ['removed', report.removed], ['kept as it was', report.kept], ['conflict, not changed', report.conflicts]]
    .flatMap(([word, paths]) => (paths ?? []).map((path) => `${word}: ${path}`));
  return html`<section class="card" aria-label=${report.title}>
    <strong>${report.title}</strong>
    ${report.has_old_format && html`<p class="role-attention">${report.runtime_file} has the format of an older Narsor, which is not read any more.</p>`}
    <ul class="entry-observers">${lines.length ? lines.map((line) => html`<li key=${line} class="mono">${line}</li>`) : html`<li>no file changed</li>`}</ul>
    <p class="muted small-text">${report.runtime_file
      ? 'Change it to what your tasks need, then approve it here. The instance uses nothing of the folder before that.'
      : 'No downloaded script runs on this computer before you agree to it.'}</p>
  </section>`;
}

function NewAddress({ address, locked, actions }) {
  return html`<section class="card" aria-label="New address">
    <strong class="role-attention">This computer knows the instance under another address</strong>
    <dl class="facts compact"><dt>known</dt><dd class="mono">${address.known}</dd><dt>now</dt><dd class="mono">${address.now}</dd></dl>
    <p class="small-text">Accept the new address only when you know why it changed.</p>
    <div class="buttons"><button disabled=${locked} onClick=${actions.acceptAddress}>Accept the new address</button></div>
  </section>`;
}

function Unsent({ unsent, locked, actions }) {
  return html`<section class="card" aria-label="Version not sent">
    <strong class="role-attention">An approved version was built and not sent</strong>
    <p class="small-text">Built ${dateTime(unsent.built_at)}, approved against ${unsent.base ? `version ${unsent.base}` : 'no approved catalogue'}.</p>
    ${unsent.refusal && html`<p class="role-problem">It can only be discarded: ${unsent.refusal}</p>`}
    ${!unsent.refusal && unsent.folder_differs && html`<p class="small-text">Your folder changed after that. A send takes the version you approved, not the present files.</p>`}
    <div class="buttons">
      ${!unsent.refusal && html`<button class="primary" disabled=${locked} onClick=${actions.send}>Send</button>`}
      <button disabled=${locked} onClick=${actions.discard}>Discard</button>
      <button onClick=${actions.later}>Later</button>
    </div>
    <${Sources} sources=${unsent.sources} />
  </section>`;
}

function NoCatalogue({ overview, locked, actions }) {
  return html`<section class="card" aria-label="No catalogue">
    <strong>There is no catalogue in the folder</strong>
    <p class="small-text">Start with an example${overview.active ? ', or bring the approved catalogue to this computer' : ''}.</p>
    <div class="buttons">
      <button disabled=${locked} onClick=${actions.example}>Create an example</button>
      ${overview.active && html`<button class="primary" disabled=${locked} onClick=${actions.download}>Download the approved catalogue</button>`}
    </div>
  </section>`;
}

/** The three texts of each file that this folder and another computer changed. */
function Conflicts({ conflicts, locked, actions }) {
  const sides = [['before both changes', 'base'], ['your folder', 'own'], ['the active version', 'other']];
  return html`${conflicts.map((conflict) => html`<section key=${conflict.item} class="card" aria-label=${`Conflict ${conflict.item}`}>
    <strong class="role-problem">${conflict.item} changed here and on another computer</strong>
    ${conflict.files.map((file) => html`<div key=${file.path}>
      <span class="mono small-text">${file.path}</span>
      <div class="sides">${sides.map(([title, side]) => html`<div key=${side}>
        <span class="muted small-text">${title}</span>
        ${file[side] === null ? html`<p class="muted small-text">no file</p>` : html`<pre class="script-text">${file[side]}</pre>`}
      </div>`)}</div>
    </div>`)}
    <p class="small-text">Edit your file until it is what you want. Then close the conflict: your file, as it is now, is the one to approve.</p>
    <div class="buttons"><button disabled=${locked} aria-label=${`Use my version of ${conflict.item}`} onClick=${() => actions.resolve(conflict)}>Use my version</button></div>
  </section>`)}`;
}

function Restore({ preview, locked, actions }) {
  const { number, activated_at: at } = preview.previous;
  return html`<section class="card" aria-label="Restore">
    <strong>Restore the content of version ${number} of ${dateTime(at)}</strong>
    <p class="small-text">It becomes active again as a new version, with its images. Your folder does not change.</p>
    <${Sources} sources=${preview.sources} />
    <div class="buttons">
      <button class="primary" disabled=${locked} onClick=${actions.restore}>Restore version ${number}</button>
      <button onClick=${actions.closePreview}>Close</button>
    </div>
  </section>`;
}

/** Everything one approval does, and its one question at the end. */
function Proposal({ catalogue, locked, confirming, actions, limited = null }) {
  const { overview, without } = catalogue;
  const { proposal } = overview;
  const needed = neededConsents(proposal);
  // Limited to one source: only its own differences and consents, and no new versions of a runtime.
  const label = proposal.sources.find((source) => source.choice === limited?.choice)?.label;
  const sources = limited ? proposal.sources.filter((source) => source.choice === limited.choice) : proposal.sources;
  const others = proposal.waiting.filter((waiting) => !waiting.blocks_approval && (!limited || waiting.source === label));
  const upstream = limited ? [] : proposal.upstream.filter((view) => view.changes.length + view.unread.length > 0);
  // The differences on the page are those of an older selection.
  const old = isOld(catalogue);
  const asks = confirming === proposal.id;
  const approve = limited ? `Approve ${limited.label}` : 'Approve';
  const question = () => {
    if (proposal.is_up_to_date) return html`<p class="muted">There is nothing to approve.</p>`;
    if (proposal.blockers.length > 0) {
      return html`<strong class="role-problem">An approval is not possible now</strong>
        <ul class="violations">${proposal.blockers.map((blocker) => html`<li key=${blocker}>${blocker}</li>`)}</ul>`;
    }
    if (!asks) {
      return html`${confirming && html`<p class="role-attention" role="alert">The content changed. Look at the new differences before you approve.</p>`}
        <div class="buttons"><button class="primary" disabled=${locked || old} onClick=${() => actions.ask(proposal.id)}>${approve}…</button></div>`;
    }
    const scope = limited ? ` The other sources keep their approved version.` : '';
    return html`<p role="alert">Approve these changes for this instance (${overview.address})?${scope}${needed.length > 0 ? ' You also agree to run the scripts that are shown under “Your consent”.' : ''}</p>
      <div class="buttons">
        <button class="primary" disabled=${locked || old} onClick=${actions.approve}>${approve}</button>
        <button onClick=${() => actions.ask(null)}>Back</button>
      </div>`;
  };
  return html`
    <${Sources} sources=${sources} without=${without} locked=${locked} onChoose=${actions.choose} approve=${limited && approve} />
    ${upstream.map((view) => html`<section key=${view.choice} class="card" aria-label=${`New versions for ${view.choice}`}>
      <label><input type="checkbox" checked=${!without.includes(view.choice) && !view.is_skipped} disabled=${locked || view.is_skipped || view.changes.length === 0}
        onChange=${(event) => actions.choose(view.choice, event.currentTarget.checked)} /> <strong>New versions for ${view.choice}</strong>${view.is_skipped ? ' (skipped)' : ''}</label>
      <ul class="entry-observers">
        ${view.changes.map((line) => html`<li key=${line} class="mono">${line}</li>`)}
        ${view.unread.map((line) => html`<li key=${line} class="role-attention">not read: ${line}</li>`)}
      </ul>
      ${view.changes.length > 0 && !view.is_skipped && html`<div class="buttons">
        <button class="small" disabled=${locked || old} aria-label=${`Skip these versions for ${view.choice}`} onClick=${() => actions.skip(view)}>Skip these versions</button></div>`}
    </section>`)}
    ${proposal.images.length > 0 && html`<section class="card" aria-label="Images"><strong>Images</strong>
      <ul class="entry-observers">${proposal.images.map((image) => html`<li key=${image.runtime}>${image.name}: ${image.build ? `a new image: ${image.build}` : 'the approved image stays'}</li>`)}</ul></section>`}
    <${LocalFiles} slots=${proposal.local_files ?? []} warnings=${proposal.local_file_warnings ?? []} />
    <${Secrets} secrets=${proposal.secrets} />
    <${Lines} title="Components that no runtime names, without an effect" lines=${proposal.unused_components} />
    <${Lines} title="Not a part of the catalogue" lines=${overview.left_out.map((entry) => `${entry.path}: ${entry.reason}`)} />
    ${others.map((waiting) => html`<${Consent} key=${waiting.id} waiting=${waiting}>
      <div class="buttons"><button disabled=${locked || old} aria-label=${`Agree: ${waiting.item}`} onClick=${() => actions.agree(waiting)}>Agree</button></div>
    </${Consent}>`)}
    ${needed.map((waiting) => html`<${Consent} key=${waiting.id} waiting=${waiting}>
      <p class="muted small-text">The approval below gives this consent.</p>
    </${Consent}>`)}
    ${proposal.problems.length > 0 && html`<section class="card" aria-label="Problems"><strong class="role-problem">Problems of the catalogue</strong>
      <${Problems} problems=${proposal.problems} /></section>`}
    <section class="card" aria-label="Approve">${question()}</section>`;
}

/** Everything that a consent covers. */
export function Consent({ waiting, children }) {
  return html`<section class="card" aria-label=${`Consent ${waiting.item}`}>
    <strong class="role-attention">Your consent: ${waiting.item} (${waiting.source})</strong>
    <p class="small-text">${waiting.kind === 'fetch_repository'
      ? 'Git connects to this repository with your own access.'
      : 'Its version script runs on this computer with your rights, and its install script runs in the image build. These are all its files:'}</p>
    ${waiting.texts.map((text) => html`<div key=${text.name}><span class="mono small-text">${text.name}</span><pre class="script-text">${text.text}</pre></div>`)}
    ${children}
  </section>`;
}

/**
 * The differences by source. With `onChoose` each source can be left out. With `approve`, the
 * label of the approval of one source, the box is the choice for the approval of every source.
 */
function Sources({ sources, without = [], locked = false, onChoose = null, approve = null }) {
  const scope = (taken) => (taken
    ? `A part of the approval of every source. “${approve}” approves this source in any case.`
    : `Left out of the approval of every source: its approved version stays there. “${approve}” approves this source in any case.`);
  return html`${sources.map((source) => html`<section key=${source.choice} class="card" aria-label=${source.label}>
    ${onChoose
      ? html`<label><input type="checkbox" checked=${!without.includes(source.choice)} disabled=${locked}
          onChange=${(event) => onChoose(source.choice, event.currentTarget.checked)} /> <strong>${source.label}</strong></label>
        ${approve && html`<p class="muted small-text">${scope(!without.includes(source.choice))}</p>`}`
      : html`<strong>${source.label}</strong>`}
    ${source.commit && html`<span class="mono small-text">commit ${source.commit.before ?? 'none'} → ${source.commit.after ?? 'none'}</span>`}
    ${source.items.length === 0 && html`<p class="muted small-text">no change</p>`}
    ${source.items.map((item) => html`<${Item} key=${item.item} item=${item} />`)}
  </section>`)}`;
}

function Item({ item }) {
  return html`<div class="catalogue-item">
    <span><strong>${item.item}</strong> <span class="muted">${CHANGE_WORDS[item.change]}</span></span>
    ${item.warnings.map((warning) => html`<p key=${warning} class="role-attention small-text">${warning}</p>`)}
    ${item.secrets.map((secret) => html`<p key=${secret.name} class="small-text">secret <code>${secret.name}</code>: ${secret.before ?? 'not given'} → ${secret.after ?? 'not given'}</p>`)}
    ${item.files.map((file) => html`<${File} key=${file.path} file=${file} />`)}
  </div>`;
}

function File({ file }) {
  const mode = { true: ' (becomes executable)', false: ' (no longer executable)' }[file.becomes_executable] ?? '';
  return html`<details open>
    <summary><span class="mono small-text">${file.path}</span> <span class="muted small-text">${CHANGE_WORDS[file.change]}${file.is_script ? ', script' : ''}${mode}</span></summary>
    <pre class="script-text">${withContext(file.lines).map((line) => (line.skipped
      ? html`<span class="muted">… ${line.skipped} equal lines${'\n'}</span>`
      : html`<span class=${`line-${line.kind}`}>${`${SIGNS[line.kind]} ${line.text}\n`}</span>`))}</pre>
  </details>`;
}

/** The slots of the set components with the owner's local paths, and the mappings that no slot uses. */
function LocalFiles({ slots, warnings }) {
  if (slots.length === 0 && warnings.length === 0) return null;
  return html`<section class="card" aria-label="Local files of set components"><strong>Local files of set components</strong>
    <ul class="entry-observers">${slots.map((slot) => html`<li key=${`${slot.component} ${slot.slot}`}>${slot.component} ${slot.slot} → ${slot.target}: ${slot.local_path ?? 'no mapping'} <span
      class=${LOCAL_FILE_ROLES[slot.state] ?? ''}>(${LOCAL_FILE_STATES[slot.state] ?? slot.state})</span></li>`)}</ul>
    ${warnings.map((warning) => html`<p key=${warning} class="role-attention small-text">${warning}</p>`)}
  </section>`;
}

/** The text of each state of a slot, as the server names it. */
const LOCAL_FILE_STATES = {
  mapped: 'mapped', unmapped_optional: 'unmapped (optional)', missing: 'missing', problem: 'problem',
};
const LOCAL_FILE_ROLES = { missing: 'role-problem', problem: 'role-problem' };

function Secrets({ secrets }) {
  if (secrets.length === 0) return null;
  return html`<section class="card" aria-label="Secrets"><strong>Secrets that need a value from you</strong>
    ${secrets.map((need) => html`<p key=${`${need.runtime} ${need.name}`} class="small-text">
      <code>${need.name}</code> for ${need.runtime} (${need.items.join(', ')}) ${need.is_missing ? 'has no value' : 'is new; this computer cannot see whether it has a value'}.
      Store it: <code>${need.store}</code></p>`)}
  </section>`;
}

function Problems({ problems }) {
  return html`<ul class="violations">${problems.map((problem, index) => html`<li key=${index} class="pre-line">
    <span class="mono">${problem.file}</span> (${problem.source}${problem.item ? `, ${problem.item}` : ''}): ${problem.reason}</li>`)}</ul>`;
}

function Lines({ title, lines }) {
  if (lines.length === 0) return null;
  return html`<section class="card" aria-label=${title}><strong>${title}</strong>
    <ul class="entry-observers">${lines.map((line) => html`<li key=${line}>${line}</li>`)}</ul></section>`;
}
