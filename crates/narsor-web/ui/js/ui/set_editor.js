// The editor of a catalog set on the catalogue page, in three parts:
//
// | part | what it holds |
// | --- | --- |
// | Repository and set file | prefix (read only for an existing set), address, ref, set file, credentials, and the action that reads the set file |
// | Linked files | each slot that a component of the set declares, with the path on this computer |
// | Secrets | each secret that the set needs, whether it has a value, and a masked input to send one |
//
// The state and the requests are in `catalogue.js`. A refusal of a field shows at that field and the
// typed values stay. Nothing is written before Save.

import { html } from '../lib.js';
import { saveReason, secretKey } from '../catalogue.js';
import { Consent } from './catalogue.js';

const SECRET_STATES = { true: 'has a value', false: 'no value' };
const UNKNOWN_SECRET = 'unknown: this computer cannot see whether it has a value';
const RUNTIME_WORDS = { runner: 'the runner', automation: 'the automation' };

/** A text input with its label and the problem of the field. */
function Field({ id, label, value, problem = null, help = null, readOnly = false, onInput }) {
  return html`<div class="field">
    <label for=${id}>${label}</label>
    <input id=${id} type="text" spellcheck="false" autocomplete="off" value=${value} readOnly=${readOnly}
      aria-invalid=${problem ? 'true' : undefined} aria-describedby=${`${id}-help`}
      onInput=${(event) => onInput(event.currentTarget.value)} />
    <div id=${`${id}-help`} class="field-help">${problem
      ? html`<span class="role-problem">${problem}</span>`
      : help && html`<span class="muted">${help}</span>`}</div>
  </div>`;
}

/** The problems of the last refusal that no field on the page shows. */
function unplacedProblems(editor) {
  const shown = new Set(['prefix', 'url', 'ref', 'file', 'credentials']);
  for (const slot of editor.read?.slots ?? []) shown.add(`local_files.${slot.component}.${slot.slot}`);
  return Object.entries(editor.problems).filter(([field]) => !shown.has(field));
}

/**
 * The editor of `editor` (see `catalogue.js`). `actions`: `edit(name, value)`, `editPath(component, slot, path)`,
 * `editValue(key, value)`, `read`, `agree`, `sendSecret(secret)`, `save`, `cancel`.
 */
export function SetEditor({ editor, actions }) {
  if (editor.loading) return html`<section class="card set-editor" aria-label="Set editor"><p class="muted" role="status">opening the set editor…</p></section>`;
  const { fields, problems, pending, read, waiting, stale } = editor;
  const reading = pending === 'read';
  const reason = saveReason(editor);
  const unplaced = unplacedProblems(editor);
  return html`<section class="card set-editor" aria-label="Set editor">
    <strong>${editor.isNew ? 'New set' : `Edit set ${fields.prefix}`}</strong>
    ${editor.error && html`<p class="role-problem" role="alert">${editor.error}</p>`}
    ${unplaced.length > 0 && html`<ul class="violations" role="alert">${unplaced.map(([field, reasonText]) => html`<li key=${field}>${field}: ${reasonText}</li>`)}</ul>`}

    <section class="set-part" aria-label="Repository and set file">
      <h3>Repository and set file</h3>
      <${Field} id="set-prefix" label="Prefix" value=${fields.prefix} problem=${problems.prefix} readOnly=${!editor.isNew}
        help=${editor.isNew ? null : 'The prefix of an existing set cannot change.'} onInput=${(value) => actions.edit('prefix', value)} />
      <${Field} id="set-url" label="Address" value=${fields.url} problem=${problems.url}
        help="An https:// or SSH address, without a login or a token." onInput=${(value) => actions.edit('url', value)} />
      <${Field} id="set-ref" label="Ref" value=${fields.ref} problem=${problems.ref}
        help="A branch, a tag or a commit. Empty: the default branch." onInput=${(value) => actions.edit('ref', value)} />
      <${Field} id="set-file" label="Set file" value=${fields.file} problem=${problems.file}
        help="The path of the set file in the repository." onInput=${(value) => actions.edit('file', value)} />
      <${Field} id="set-credentials" label="Credentials" value=${fields.credentials} problem=${problems.credentials}
        help="Names of task secrets, with spaces or commas between them." onInput=${(value) => actions.edit('credentials', value)} />
      <div class="buttons">
        <button disabled=${Boolean(pending)} aria-busy=${reading ? 'true' : undefined} onClick=${actions.read}>Read the set file</button>
      </div>
      ${waiting && html`<${Consent} waiting=${waiting}>
        <div class="buttons"><button class="primary" disabled=${Boolean(pending)} aria-busy=${reading ? 'true' : undefined}
          aria-label=${`Agree: ${waiting.item}`} onClick=${actions.agree}>Agree</button></div>
      </${Consent}>`}
    </section>

    ${read && html`<${LinkedFiles} editor=${editor} actions=${actions} />
      <${SecretRows} editor=${editor} actions=${actions} />`}
    ${!read && !waiting && html`<p class="muted small-text">Read the set file to see its linked files and its secrets.</p>`}

    <div class="buttons">
      <button class="primary" disabled=${Boolean(pending) || Boolean(reason)} title=${reason ?? ''}
        aria-busy=${pending === 'save' ? 'true' : undefined} onClick=${actions.save}>Save</button>
      <button onClick=${actions.cancel}>Cancel</button>
    </div>
    ${stale && html`<p class="role-attention small-text" role="status">${reason} The address, the ref, the set file or the credentials changed after the last read.</p>`}
  </section>`;
}

/** The slots of the set components. The path of a row that the last read did not see is not checked yet. */
function LinkedFiles({ editor, actions }) {
  const { read, localFiles, problems, stale } = editor;
  return html`<section class=${`set-part${stale ? ' stale' : ''}`} aria-label="Linked files">
    <h3>Linked files</h3>
    ${read.slots.length === 0 && html`<p class="muted small-text">The set declares no slot.</p>`}
    <ul class="set-rows">${read.slots.map((slot) => {
      const name = `${slot.component} ${slot.slot}`;
      const path = localFiles[slot.component]?.[slot.slot] ?? '';
      // The text of the read belongs to the path that it read.
      const problem = problems[`local_files.${slot.component}.${slot.slot}`]
        ?? (path === (slot.path ?? '') ? slot.problem : null);
      return html`<li key=${name} class="set-row">
        <label for=${`slot-${name}`}><span class="mono">${name}</span> → <span class="mono">${slot.target}</span>
          <span class="muted small-text">${slot.optional ? 'optional' : 'required'}</span></label>
        <input id=${`slot-${name}`} type="text" spellcheck="false" autocomplete="off" value=${path} placeholder="no file"
          aria-invalid=${problem ? 'true' : undefined} onInput=${(event) => actions.editPath(slot.component, slot.slot, event.currentTarget.value)} />
        ${problem && html`<span class="role-problem small-text">${name}: ${problem}</span>`}
      </li>`;
    })}</ul>
    ${stale && html`<p class="muted small-text">These slots come from an earlier read.</p>`}
  </section>`;
}

/** The secrets of the set. The value goes to the instance at once and never stays on this page. */
function SecretRows({ editor, actions }) {
  const { read, values, secretProblems, pending, stale } = editor;
  return html`<section class=${`set-part${stale ? ' stale' : ''}`} aria-label="Secrets">
    <h3>Secrets</h3>
    ${read.secrets.length === 0 && html`<p class="muted small-text">The set needs no secret.</p>`}
    <ul class="set-rows">${read.secrets.map((secret) => {
      const key = secretKey(secret);
      const value = values[key] ?? '';
      return html`<li key=${key} class="set-row">
        <span><code>${secret.name}</code> for ${RUNTIME_WORDS[secret.runtime] ?? secret.runtime}
          ${secret.items.length > 0 && html`<span class="muted small-text">(${secret.items.join(', ')})</span>`}:
          <strong>${SECRET_STATES[secret.has_value] ?? UNKNOWN_SECRET}</strong></span>
        <div class="set-secret">
          <input type="password" autocomplete="off" spellcheck="false" aria-label=${`Value of ${secret.name}`} value=${value}
            onInput=${(event) => actions.editValue(key, event.currentTarget.value)} />
          <button disabled=${Boolean(pending) || stale || value === ''} aria-busy=${pending === `secret:${key}` ? 'true' : undefined}
            aria-label=${`Send the value of ${secret.name}`} onClick=${() => actions.sendSecret(secret)}>Send</button>
        </div>
        ${secretProblems[key] && html`<span class="role-problem small-text pre-line">${secret.name}: ${secretProblems[key]}</span>`}
      </li>`;
    })}</ul>
    ${stale && html`<p class="muted small-text">These secrets come from an earlier read.</p>`}
  </section>`;
}
