import { html, useEffect, useRef, useState } from '../lib.js';
import { counters, slots } from '../model.js';
import { VIEWS, connectionText, hashOf, staleLabel } from '../store.js';
import { harnessText, usageGroups } from '../text.js';
import { catalogueNotice, catalogueOf } from '../catalogue.js';

export function Header({ state, now, onHelp, onSignOut, onDialog }) {
  const { connection, tasks } = state;
  const conn = connectionText(connection, now);
  const age = staleLabel(connection, now);
  const list = tasks ?? [];
  const slot = slots(list);
  const { questions, problems } = counters(list);
  const usage = usageGroups(state.usage, now);
  const notice = catalogueNotice(catalogueOf(state).overview);
  return html`
    <header class="topbar">
      <div class="topbar-left">
        <img class="brand-icon" src="img/narsor-icon.svg" alt="" width="24" height="24" /><span class="brand">narsor</span>
        <span class="muted conn-name">${connection.name}</span>
        <span class=${`conn role-${conn.role}`} role="status" aria-live="polite">
          <span aria-hidden="true">${conn.icon}</span> ${conn.text}
        </span>
        ${age && html`<span class="muted">· ${age}</span>`}
        <${ViewMenu} state=${state} onDialog=${onDialog} onHelp=${onHelp} />
      </div>
      <div class="topbar-right">
        ${notice && html`<a class=${`chip role-${notice.role}`} title="Open the Catalogue page" href="#/catalogue">${notice.text}</a>`}
        <button class="chip" title="Default harness" onClick=${() => onDialog('harness')}>${harnessText(state.harness, state.harnessPending)}</button>
        ${slot && html`<button class="chip" title="Task limit" onClick=${() => onDialog('limit')}>slots ${slot.used}${slot.limit !== null ? `/${slot.limit}` : ''}</button>`}
        <span class=${`chip counter ${questions ? 'role-attention' : 'role-done'}`} title="Waiting for an answer">? ${questions}</span>
        <span class=${`chip counter ${problems ? 'role-problem' : 'role-done'}`} title="Have a problem">! ${problems}</span>
        <button class="icon" title="Keyboard shortcuts (?)" aria-label="Keyboard shortcuts" onClick=${onHelp}>⌨</button>
        <button class="icon" title="Sign out (remove the token from the tab)" aria-label="Sign out" onClick=${onSignOut}>⏻</button>
      </div>
      ${usage.length > 0 && html`
        <div class="usage" aria-label="Usage limits">
          ${usage.map((group) => html`
            <span class="usage-group">
              <strong>${group.name}</strong>
              ${group.limits.map((limit) => html`<span class=${limit.role ? `role-${limit.role}` : ''}>${limit.role ? '! ' : ''}${limit.text}</span>`)}
              ${group.age && html`<span class="muted">${group.age}</span>`}
            </span>`)}
        </div>`}
    </header>`;
}

/**
 * The name of the current view as a button that drops down the views
 * (links, so each has its address and back/forward work) and the
 * installation items: the harness, the limit and the help. Arrows move in
 * the list, `Enter` chooses, `Esc` or a click outside closes it.
 */
function ViewMenu({ state, onDialog, onHelp }) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef(null);
  const buttonRef = useRef(null);
  const listRef = useRef(null);
  const name = VIEWS.find(([page]) => page === state.page)?.[1] ?? VIEWS[0][1];
  const items = () => [...(listRef.current?.querySelectorAll('[role="menuitem"]') ?? [])];

  const close = (returnFocus) => {
    setOpen(false);
    if (returnFocus) buttonRef.current?.focus();
  };

  // On opening, the focus goes to the current view; a press outside closes.
  useEffect(() => {
    if (!open) return undefined;
    (items().find((item) => item.getAttribute('aria-current') === 'page') ?? items()[0])?.focus();
    const onPointer = (event) => { if (!rootRef.current?.contains(event.target)) close(false); };
    document.addEventListener('pointerdown', onPointer);
    return () => document.removeEventListener('pointerdown', onPointer);
  }, [open]);

  const onKeyDown = (event) => {
    if (!open) return;
    // The page keys stay off while the menu is open.
    event.stopPropagation();
    const list = items();
    const index = list.indexOf(document.activeElement);
    const focus = (at) => { event.preventDefault(); list[(at + list.length) % list.length]?.focus(); };
    switch (event.key) {
      case 'ArrowDown': focus(index + 1); break;
      case 'ArrowUp': focus(index < 0 ? -1 : index - 1); break;
      case 'Home': focus(0); break;
      case 'End': focus(-1); break;
      case 'Escape': event.preventDefault(); close(true); break;
      case 'Tab': close(false); break;
      default: break;
    }
  };

  const choose = (run) => () => { close(false); run?.(); };
  return html`<div class="view-menu" ref=${rootRef} onKeyDown=${onKeyDown}>
    <button class="view-button" ref=${buttonRef} aria-haspopup="menu" aria-expanded=${open ? 'true' : 'false'}
      aria-controls="view-menu-list" onClick=${() => (open ? close(false) : setOpen(true))}>
      ${name} <span aria-hidden="true">▾</span>
    </button>
    ${open && html`<ul class="view-menu-list" id="view-menu-list" role="menu" aria-label="Views" ref=${listRef}>
      ${VIEWS.map(([page, label]) => html`<li role="none" key=${page}>
        <a role="menuitem" href=${hashOf({ ...state, page })} aria-current=${page === state.page ? 'page' : undefined}
          onClick=${choose()}>${label}</a></li>`)}
      <li role="separator"></li>
      <li role="none"><button role="menuitem" onClick=${choose(() => onDialog('harness'))}>Harness</button></li>
      <li role="none"><button role="menuitem" onClick=${choose(() => onDialog('limit'))}>Limit</button></li>
      <li role="none"><button role="menuitem" onClick=${choose(onHelp)}>Help</button></li>
    </ul>`}
  </div>`;
}
