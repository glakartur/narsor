// The page keys: which action a key press asks for on each view. The TUI's
// rules where they make sense in a browser: arrows only for movement,
// `+`/`-` move a queued task, `Shift+N` starts a new task. The views, the
// harness and the limit are reached from the view menu in the header, and
// `Esc` only closes dialogs and that menu (they handle it themselves).

const TASKS_KEYS = {
  ArrowDown: 'next',
  ArrowUp: 'previous',
  ' ': 'nextWaiting',
  '/': 'filter',
  z: 'hideDone',
  Enter: 'openDetails',
  N: 'newTask',
  '.': 'actions',
  '[': 'previousTab',
  ']': 'nextTab',
  '+': 'moveUp',
  '-': 'moveDown',
  Home: 'jumpStart',
  End: 'jumpEnd',
};

// History: the same movement keys over the shown (searched, sorted) rows.
const HISTORY_KEYS = {
  ArrowDown: 'next',
  ArrowUp: 'previous',
  Enter: 'openDetails',
  '/': 'filter',
};

const PAGE_KEYS = { tasks: TASKS_KEYS, history: HISTORY_KEYS };

const EVERY_PAGE_KEYS = {
  '?': 'help',
  u: 'refresh',
};

// Elements whose own `Enter`/`Space` activation must win over the page keys.
const CONTROLS = 'button, a[href], [role="menuitem"], summary';

/**
 * Whether `event` is an `Enter` or `Space` press on an interactive control
 * (a button, a link, a menu item), which the browser activates itself.
 */
export function activatesControl(event) {
  if (event.key !== 'Enter' && event.key !== ' ') return false;
  return Boolean(event.target?.closest?.(CONTROLS));
}

/**
 * The action `event` (a `keydown`, or any object with `key` and the
 * modifier flags) asks for on `page`; `null` when the key does nothing
 * there. Keys with `Ctrl`, `Alt` or `Meta`, and `Enter`/`Space` on a
 * focused control, are left to the browser.
 */
export function pageKeyAction(event, page) {
  if (event.ctrlKey || event.metaKey || event.altKey) return null;
  if (activatesControl(event)) return null;
  const own = PAGE_KEYS[page] ?? {};
  return own[event.key] ?? EVERY_PAGE_KEYS[event.key] ?? null;
}
