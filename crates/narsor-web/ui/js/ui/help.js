import { html, useEffect, useRef } from '../lib.js';

const KEYS = [
  ['↓ / ↑', 'next / previous task'],
  ['Space', 'next task that waits for you'],
  ['/', 'filter'],
  ['z', 'hide finished tasks'],
  ['Enter', 'open details (narrow screen)'],
  ['Shift+N', 'new task'],
  ['.', 'task actions'],
  ['[ / ]', 'previous / next tab'],
  ['Home / End', 'start / end of the conversation (Conversation, Progress)'],
  ['+ / -', 'up / down in the queue'],
  ['u', 'refresh now'],
  ['?', 'this help'],
  ['Esc', 'close the dialog or the view menu'],
];

export function Help({ onClose }) {
  const ref = useRef(null);
  useEffect(() => { ref.current?.focus(); }, []);
  return html`
    <div class="overlay" onClick=${onClose}>
      <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="help-title" tabindex="-1" ref=${ref}
        onClick=${(event) => event.stopPropagation()}>
        <h2 id="help-title">Keyboard shortcuts</h2>
        <dl class="keys">
          ${KEYS.map(([key, text]) => html`<dt><kbd>${key}</kbd></dt><dd>${text}</dd>`)}
        </dl>
        <p class="muted small-text">Views (Tasks, History, Automations, Repositories, Catalogue), harness and limit: the menu under the view name in the header.</p>
        <p class="muted small-text">Catalogue: Enter on a set shows only its actions; Esc shows all actions again.</p>
        <button class="primary" onClick=${onClose}>Close</button>
      </div>
    </div>`;
}
