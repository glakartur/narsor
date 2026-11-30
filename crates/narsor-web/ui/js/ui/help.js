import { html, useEffect, useRef } from '../lib.js';

const KEYS = [
  ['↓ / ↑', 'następne / poprzednie zadanie'],
  ['Spacja', 'następne czekające na Ciebie'],
  ['/', 'filtr'],
  ['z', 'ukryj zakończone'],
  ['Enter', 'otwórz szczegóły (wąski ekran)'],
  ['Shift+N', 'nowe zadanie'],
  ['.', 'akcje zadania'],
  ['[ / ]', 'poprzednia / następna zakładka'],
  ['Home / End', 'początek / koniec rozmowy (Rozmowa, Przebieg)'],
  ['+ / -', 'wyżej / niżej w kolejce'],
  ['u', 'odśwież teraz'],
  ['?', 'ta pomoc'],
  ['Esc', 'zamknij okno albo menu widoków'],
];

export function Help({ onClose }) {
  const ref = useRef(null);
  useEffect(() => { ref.current?.focus(); }, []);
  return html`
    <div class="overlay" onClick=${onClose}>
      <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="help-title" tabindex="-1" ref=${ref}
        onClick=${(event) => event.stopPropagation()}>
        <h2 id="help-title">Skróty klawiszowe</h2>
        <dl class="keys">
          ${KEYS.map(([key, text]) => html`<dt><kbd>${key}</kbd></dt><dd>${text}</dd>`)}
        </dl>
        <p class="muted small-text">Widoki (Taski, Historia, Automatyzacje, Repozytoria), harness i limit: menu pod nazwą widoku w nagłówku.</p>
        <button class="primary" onClick=${onClose}>Zamknij</button>
      </div>
    </div>`;
}
