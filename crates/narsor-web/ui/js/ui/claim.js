// The first step after the interface connects: `GET /auth/v1/whoami` says
// whether this token is the owner. An instance without an owner and
// without an owner rule asks for the claim code of the administrator; a
// token that does not match the owner rule, or an instance with another
// owner, goes back to the sign-in form with the reason.

import { html, useState } from '../lib.js';

export const CLAIM_REFUSED =
  'The code is wrong or no longer valid (it changes when the server restarts). Ask the administrator for the current code.';

/**
 * What to show after `whoami`: `{ step: 'app' }`, `{ step: 'claim' }` or
 * `{ step: 'signin', reason }`. `whoami` is `null` when the call failed for
 * a reason other than the token: the application then starts and shows
 * that failure itself.
 */
export function startStep(whoami) {
  if (!whoami || whoami.owner !== false) return { step: 'app' };
  const rule = whoami.owner_rule;
  if (rule) {
    return { step: 'signin', reason: { kind: 'assigned', claim: rule.claim, value: rule.your_value ?? null } };
  }
  if (whoami.claimed === false) return { step: 'claim' };
  return { step: 'signin', reason: 'forbidden' };
}

/** The text of an owner rule the token does not match. */
export function assignedText({ claim, value }) {
  const yours = value == null
    ? `Your token has no ${claim} claim.`
    : `Your ${claim} is ${value}.`;
  return `This instance is assigned to another identity. ${yours} Send it to the administrator.`;
}

/** The text of a failed claim. */
export function claimErrorText(error) {
  if (error?.kind === 'forbidden') return CLAIM_REFUSED;
  return `The claim did not go through: ${error?.message || 'unknown error'}. Try again.`;
}

export function Claim({ api, onClaimed, onAuth, onSignOut }) {
  const [code, setCode] = useState('');
  const [problem, setProblem] = useState(null);
  const [sending, setSending] = useState(false);
  const submit = async (event) => {
    event.preventDefault();
    const value = code.trim();
    if (!value || sending) return;
    setSending(true);
    setProblem(null);
    try {
      await api.claim(value);
      onClaimed();
    } catch (error) {
      setSending(false);
      if (error?.kind === 'unauthorized') onAuth('unauthorized');
      else setProblem(claimErrorText(error));
    }
  };
  return html`
    <main class="signin">
      <form class="signin-card" onSubmit=${submit}>
        <img class="signin-logo" src="img/narsor-logo.svg" alt="Narsor" width="232" height="64" />
        <p>This instance has no owner yet. Enter the claim code to become its owner.</p>
        ${problem && html`<p class="alert role-problem" role="alert">${problem}</p>`}
        <label for="claim-code">Claim code</label>
        <input id="claim-code" type="password" autocomplete="off" spellcheck="false" autofocus
          placeholder="paste the code"
          value=${code} onInput=${(event) => setCode(event.currentTarget.value)} />
        <button type="submit" class="primary" disabled=${sending || !code.trim()}>${sending ? 'claiming…' : 'Claim'}</button>
        <p class="hint">Get the code from the administrator of the installation. The code changes when the server restarts.</p>
        <button type="button" onClick=${onSignOut}>Use another token</button>
      </form>
    </main>`;
}
