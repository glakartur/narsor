// The sign-in form: the operator pastes a token. What token depends on how
// `narsor-web` runs (`GET /gateway/v1/info`):
//
// - `server`: narsor-web holds the server's token; the browser needs the
//   session token of narsor-web (`narsor-web --open` puts it in the address,
//   or it is in the file `web-session` of the state directory);
// - `passthrough`: the browser presents the server's own token (an OIDC
//   access token of the installation owner; no OIDC in the browser yet).

import { html, useEffect, useState } from '../lib.js';
import { assignedText } from './claim.js';

const REASONS = {
  unauthorized: 'The token is not valid or it has expired. Paste a new token.',
  forbidden: 'This account is not the owner of the installation. Use the owner token.',
};

/**
 * The text of `reason`: a key of `REASONS`, an owner rule the token does
 * not match (`{ kind: 'assigned', claim, value }`), or a text as it is.
 */
export function reasonText(reason) {
  if (reason && typeof reason === 'object' && reason.kind === 'assigned') return assignedText(reason);
  return REASONS[reason] ?? String(reason);
}

function useMode() {
  const [mode, setMode] = useState(null);
  useEffect(() => {
    fetch(new URL('../gateway/v1/info', window.location.href), { cache: 'no-store', credentials: 'omit' })
      .then((response) => (response.ok ? response.json() : null))
      .then((info) => setMode(info?.token ?? null), () => setMode(null));
  }, []);
  return mode;
}

function Guide({ mode }) {
  if (mode === 'server') {
    return html`
      <details class="guide" open>
        <summary>Where to get a token</summary>
        <section>
          <h3>The narsor-web session token</h3>
          <ol>
            <li>Run <code>narsor-web --open</code>. It opens this page with the token. You do not need to paste anything.</li>
            <li>Or copy the content of the <code>web-session</code> file from the state directory (by default <code>~/.narsor/web-session</code>) and paste it above.</li>
          </ol>
          <p class="hint">narsor-web creates a new session token at each start. The server token stays in narsor-web. It does not go to the browser.</p>
        </section>
      </details>`;
  }
  return html`
    <details class="guide" open=${mode === 'passthrough'}>
      <summary>Where to get a token</summary>
      <section>
        <h3>The server access token</h3>
        <ol>
          <li>Paste the access token (OIDC) of the installation owner. The identity provider of your organization issues it. Get the token from the administrator of the installation.</li>
          <li>An easier way: run <code>narsor-web</code> on your computer with <code>web_upstream</code> set to the address of the server. Then the token stays in narsor-web, and the browser gets only a session token.</li>
        </ol>
        <p class="hint">The access token expires. Then this page comes back here and asks for a new token.</p>
      </section>
    </details>`;
}

export function SignIn({ reason, onToken }) {
  const [token, setToken] = useState('');
  const submit = (event) => {
    event.preventDefault();
    const value = token.trim().replace(/^Bearer\s+/i, '');
    if (value) onToken(value);
  };
  return html`
    <main class="signin">
      <form class="signin-card" onSubmit=${submit}>
        <img class="signin-logo" src="img/narsor-logo.svg" alt="Narsor" width="232" height="64" />
        ${reason && html`<p class="alert role-problem" role="alert">${reasonText(reason)}</p>`}
        <label for="token">Access token</label>
        <input id="token" type="password" autocomplete="off" spellcheck="false" autofocus
          placeholder="paste the token"
          value=${token} onInput=${(event) => setToken(event.currentTarget.value)} />
        <button type="submit" class="primary" disabled=${!token.trim()}>Connect</button>
        <p class="hint">The token stays only in this browser tab. Closing the tab removes it.</p>
        <${Guide} mode=${useMode()} />
      </form>
    </main>`;
}
