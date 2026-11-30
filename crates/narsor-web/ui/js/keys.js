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

const EVERY_PAGE_KEYS = {
  '?': 'help',
  u: 'refresh',
};

/**
 * The action `event` (a `keydown`, or any object with `key` and the
 * modifier flags) asks for on `page`; `null` when the key does nothing
 * there. Keys with `Ctrl`, `Alt` or `Meta` are left to the browser.
 */
export function pageKeyAction(event, page) {
  if (event.ctrlKey || event.metaKey || event.altKey) return null;
  const own = page === 'tasks' ? TASKS_KEYS : {};
  return own[event.key] ?? EVERY_PAGE_KEYS[event.key] ?? null;
}
