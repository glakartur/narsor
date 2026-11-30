---
date: 2026-11-30
topic: main-views-and-view-menu
---

# Main views and the view menu

## Summary

Narsor gets four peer main views: **Taski**, **Historia**, **Automatyzacje**
and **Repozytoria**. The top bar of the TUI always shows the name of the
current view. `Esc` on the root list of a view, or `Alt+0` from any place that does not take text,
drops down a small menu just below that name, while the current view keeps
running and refreshing underneath. The menu lists the views and, below a
separator, installation-level items: Harness, Limit, Pomoc, Wyjście. At the
same time the TUI keymap follows one rule everywhere: **one action, one key**
— movement by arrow keys only, no aliases. The web UI gets the same views as
pages with their own addresses, switched by links from a drop-down on the
view name.

---

## Problem Frame

Today the TUI has one real screen, the task list with details. History,
repositories and automations (queues) are overlays opened by `H`, `R` and `A`
on top of it, and `Esc` always returns to the task list. They are treated as
add-ons to Taski, not as places of their own: the header looks the same in all
of them, so nothing says where the user is, and there is no common pattern to
add the next view (settings, workflows, daemon control are already in sight).
The web UI repeats the asymmetry in another form: Kolejki is a page, while
Historia and Repozytoria are dialogs.

The keymap has grown the same way. Many actions have two or more keys (`n` and
`N`, `A` and `O`, `C` and `h`, `M` and `P`, `+`/`-` and `Ctrl+↑/↓`, `j`/`k` and
the arrows), vim keys mix with arrows, and installation settings (harness,
limit) take single letters in the task list. The help and the shortcut bar are
longer than they need to be, and letters are not free for the views' own
actions.

---

## Key Flows

- F1. Switch view with `Esc`
  - **Trigger:** The user is on the root list of a view (e.g. the task list)
    and presses `Esc`.
  - **Steps:** The menu drops down below the view name with the cursor on the
    current view. `↑`/`↓` move the cursor. `Enter` opens the selected view or
    item. The view below stays live the whole time.
  - **Outcome:** The selected view is shown in the state it was left in.
  - **Escape path:** `Esc` closes the menu and leaves everything as it was.
  - **Covered by:** R1–R8
- F2. Quick quit
  - **Trigger:** The user presses `q` outside a text field.
  - **Steps:** The menu opens with the cursor on Wyjście. A second `q` (or
    `Enter`) quits the TUI.
  - **Outcome:** The TUI closes; the daemon keeps running.
  - **Escape path:** `Esc` closes the menu; any other movement leaves the
    menu open without quitting.
  - **Covered by:** R9

---

## Requirements

**Views**
- R1. The TUI has four peer main views: Taski, Historia, Automatyzacje
  (today's queues and automations) and Repozytoria. The set is open to more
  views later.
- R2. Each view keeps its own state (selection, open level, tab, scroll) when
  the user leaves it, and shows it again on return.
- R3. "Nowy task" stays an action inside Taski (`Shift+N`), not a view.

**Top bar and menu**
- R4. The top bar always shows the name of the current view, with a mark that
  it opens a menu (e.g. `▾ Taski`). When the header shortens on a narrow
  terminal, the view name is the last thing to go.
- R5. The menu is a small drop-down placed directly below the view name. The
  rest of the screen keeps showing the current view and keeps refreshing; it
  does not take keys while the menu is open.
- R6. The menu lists, in order: the views; a separator; Harness, Limit,
  Pomoc, Wyjście. The cursor starts on the current view (except R9).
- R7. In the menu: `↑`/`↓` move, `Enter` opens the selected item, `Esc`
  closes the menu with no change. Choosing the current view only closes the
  menu.
- R8. The menu opens with `Esc` on the root list of any view, and with
  `Alt+0` from any place that does not take text. `Alt+1`…`Alt+4` open the
  views directly. `Esc` deeper in a view keeps going back one level (field →
  details → list); only on the root list does it open the menu.
- R9. `q` outside a text field opens the menu with the cursor on Wyjście; a
  second `q` or `Enter` quits. This replaces today's "press q again"
  confirmation.
- R10. Harness and Limit in the menu open today's harness chooser and limit
  control; Pomoc opens the help (same as `?`).

**Keymap: one action, one key**
- R11. Every action has exactly one key in a given context; all aliases go.
- R12. Movement uses the arrow keys only, plus `Home`/`End` and
  `PgUp`/`PgDn`. `j`/`k`/`h`/`l` and `g`/`G` are removed everywhere.
- R13. Resulting keys: `Esc`/`Alt+0` menu, `Alt+1…4` views, `q`→`q` quit,
  `?` help, `F5` mouse on/off, `Shift+N` new task, `+`/`-` move a queued task
  up/down (up = runs earlier).
- R14. Removed keys: `H`, `R`, `A`, `O` (views), `C`, `h` (harness), `L`
  (limit), `M`, `P` (mouse), `n` (new task), `Ctrl+↑/↓` (queue move),
  `j`/`k`/`h`/`l`, `g`/`G`.
- R15. The shortcut bar and the help show the new keys. The bar on the root
  list of every view shows `Esc menu`.

**Web UI**
- R16. Each view is a page with its own address (e.g. `#/tasks`,
  `#/history`, `#/automations`, `#/repositories`). Historia and Repozytoria
  stop being dialogs.
- R17. The header shows the current view name as a button that drops down
  links to the views and the installation items (harness, limit, help). There
  is no Wyjście item in the web UI.
- R18. In the web UI `Esc` only closes dialogs and the drop-down; it does not
  open the menu. There are no `Alt+digit` shortcuts, and the letter shortcuts
  to views (`H`, `R`, `Q`) are removed.
- R19. Moving a queued task in the web UI uses `+`/`-` instead of
  `Shift+J`/`Shift+K`, as in the TUI.

---

## Acceptance Examples

- AE1. **Covers R5, R7.** Given Taski with a running task followed in the
  details, when the user opens the menu, the details keep updating under the
  menu; when the user presses `Esc`, the menu closes and the selection and
  follow are unchanged.
- AE2. **Covers R2, R7.** Given the user selected NAR-7 in Historia and moved
  to Taski, when they choose Historia in the menu, Historia shows NAR-7
  selected on the same tab.
- AE3. **Covers R8.** Given the details of a task are open on *Przebieg* and
  the step conversation has the keys, when the user presses `Esc` three
  times: first back to the timeline, then to the task list, then the menu
  opens.
- AE4. **Covers R8.** Given the cursor is in the conductor chat input, when
  the user presses `Alt+0`, nothing opens (the field keeps the key); after
  `Esc` leaves the field, `Alt+0` opens the menu.
- AE5. **Covers R9.** Given the task list, when the user presses `q`, the
  menu opens on Wyjście; `q` again quits; `Esc` instead closes the menu and
  the TUI stays.
- AE6. **Covers R11, R12.** Given the task list, when the user presses `j`,
  `n` or `h`, nothing happens.

---

## Success Criteria

- A user who opens any view can tell from the top bar which view it is, and
  reaches every other view and the installation items from one menu without
  knowing any letter shortcut.
- The help lists one key per action, and no key from R14 does anything.
- The TUI and the web UI offer the same four views under the same names.
- A planner can implement this without inventing the menu contents, the `Esc`
  rules, the key list or the web navigation.

---

## Scope Boundaries

- Settings, workflow management, and daemon stop/restart as menu items —
  deferred. Daemon control works only against a local daemon today and needs
  its own design for remote connections.
- A dashboard ("Pulpit") with a summary of all views — deferred.
- Counters or status summaries in the menu — not wanted.
- Permanent tabs for all views in the top bar — rejected in favour of the
  menu.
- New capabilities inside the existing views (Historia, Automatyzacje and
  Repozytoria keep their current behavior; only how they are reached and
  their standing change).

---

## Key Decisions

- Menu under the view name instead of permanent tabs: the top bar stays
  short and the menu takes future items, including non-view actions (Wyjście
  and later settings or daemon control). The cost is that other views are not
  visible while the menu is closed.
- The current view stays live under the menu: the screen is not wasted and
  no extra preview pane is needed.
- `Esc` is the main path; `Alt+digit` is only an accelerator, because GNOME
  Terminal and Konsole use `Alt+digit` to switch their own tabs. `Ctrl+digit`
  was rejected: without the kitty keyboard protocol `Ctrl+3` arrives as `Esc`
  and `Ctrl+2` as NUL.
- `?` stays for help; `F1` was rejected because GNOME Terminal and
  xfce4-terminal take `F1` for their own help by default.
- Harness and Limit move into the menu: they are installation settings, not
  actions on a task.
- Mouse toggle moves to `F5`: rarely used, so a less obvious key is fine.
- Arrow-only movement and no aliases, across the whole TUI, ship together
  with the views: the new menu would otherwise be the only arrow-only place.
- Web UI parity is in the model (same views, same names, `+`/`-`), not in the
  switching mechanism: links instead of `Esc`, no `Alt+digit` because
  browsers on Linux use it to switch tabs.

---

## Dependencies / Assumptions

- `Alt+digit` reaches the TUI as a modified digit in common terminals and in
  tmux when the terminal does not take it; unverified across terminals.
- The opening of a view whose data is not read yet keeps today's loading
  behavior (`Esc` gives the previous view back).

---

## Outstanding Questions

### Deferred to Planning

- [Affects R8][Technical] Which contexts count as "taking text" for `Alt+0`
  and `q` (chat input, filter, form fields, answer panel).
- [Affects R12][Technical] Whether any context used `h`/`l` or `g`/`G` for
  something other than movement and needs a new key under R11.
- [Affects R4][Technical] Where the view name sits in the header's shortening
  order and how it renders on the narrowest terminal.
- [Affects R16][Technical] How existing web addresses (`#/queues/<queue>`,
  `#/task/<id>/<tab>`) map onto the new view pages.
