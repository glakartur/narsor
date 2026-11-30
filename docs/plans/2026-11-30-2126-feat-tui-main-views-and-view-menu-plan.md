---
title: "feat: Main views and the view menu (TUI and web UI)"
type: feat
status: completed
date: 2026-11-30
origin: docs/brainstorms/2026-11-30-main-views-and-view-menu-requirements.md
---

# feat: Main views and the view menu (TUI and web UI)

## Summary

The overlays History, Repositories and Queues in `src/tui/task_app` become
persistent peer views next to Taski, each with a state that survives leaving
it. A new modal **view menu** drops down under the view name in the header; it
follows the existing TUI modal contract and replaces today's quit
confirmation. `src/tui/keymap.rs` stays the single source for handling, bar
and help, and is cleaned to one key per action (arrows only, no aliases),
explicitly reversing the alias decisions of the two earlier keymap plans. The
web UI gets hash-routed pages for the four views, a `hashchange` listener, a
drop-down on the view name in the header and the same key cleanup. User docs
change in the same pull request.

---

## Problem Frame

Today only Taski is a real screen; the other views are overlays that drop
their state on `Esc`, the header does not name the view, and many actions
have two or more keys. See origin for the full frame
(docs/brainstorms/2026-11-30-main-views-and-view-menu-requirements.md).

---

## Requirements

Carried from origin: R1–R19 (views, top bar and menu, keymap, web UI).

Plan-time additions confirmed with the user:

- R20. Repozytoria and Automatyzacje take the whole body area (no task list
  on the left, no `Tab` to it), like Historia already does.
- R21. Conductor "dalsze wpisy" (`LoadMore`, today `l`) moves to `m`.
- R22. `Ctrl+↑/↓` goes in every context (list, details, action menu); `+`/`-`
  is the only queue-move key.
- R23. The web UI gets the same cleanup: arrows only (no `j/k/g/G`), harness
  and limit only from the menu (no `h`/`L`), new task only `Shift+N` (no
  `n`).
- R24. When drafts exist, the menu shows today's quit-confirmation draft
  warning as a line under Wyjście.
- R25. Mouse: a click on the view name opens or closes the menu; a click on
  a menu item chooses it.

**Origin flows:** F1 (switch view with `Esc`), F2 (quick quit).
**Origin acceptance examples:** AE1 (R5, R7), AE2 (R2, R7), AE3 (R8), AE4
(R8), AE5 (R9), AE6 (R11, R12).

---

## Scope Boundaries

- No new behavior inside Historia, Automatyzacje, Repozytoria (only how they
  are reached, their persistence and their area).
- Settings, workflows, daemon control, a dashboard, counters in the menu —
  deferred or rejected in origin.
- No change to the server, the API or the protocol.
- Decision records in `docs/dev/architecture.md` (D54 `h`, D65 `L`) are
  history; they are not rewritten.

### Deferred to Follow-Up Work

- Capture the view-menu modal and the Alt/Esc terminal limits as a
  `docs/solutions/` learning after the change lands (`/ce-compound`).

---

## Context & Research

### Relevant Code and Patterns

- `src/tui/task_app/mod.rs` — `View`/`ViewKind` (≈373/391), `TaskApp.view`,
  `previous_focus`, `enter_view`/`leave_view`/`start_opening`/`on_opened`/
  `cancel_opening`, `on_key` (quit at ≈953, mouse/dump at ≈936), `Request`.
  `leave_view` does `mem::replace(view, View::Tasks)` and drops the boxed
  view state; only NewTask survives via `new_task_memory`.
- `src/tui/task_app/history.rs`, `repositories.rs`, `queues.rs` — each has
  its own `Action::Back` → `close_view()`; each sets `self.focus` itself.
- `src/tui/task_app/layout.rs` — `areas()`, `header_lines`/`header_left`/
  `header_right` with `Fit` shortening, `render_bar` (hard-coded bars for
  quit and Opening), `overlay_area`.
- `src/tui/task_app/actions.rs` — `Overlay` enum, `on_overlay_key` (`?` and
  `q` first), `render`, `popup()`/`framed()` (`Clear` + popup block),
  `render_quit_confirmation` with `has_drafts`.
- `src/tui/task_app/harness.rs`, `limit.rs` — harness via
  `start_opening(OpeningKind::Harness)` (silently does nothing outside
  Taski today); limit via `start_limit_read` → `Overlay::Limit`.
- `src/tui/keymap.rs` — `Context` (19 values), `Stack`/`LAYERED`/`scopes()`,
  `bind`/`bind_alias` (hidden), `lookup`, `key_of`, `hints`, `hint_line`,
  `help_entries` (joins keys of one action), `check_consistency` (duplicates
  and shadowing, two hard-coded exceptions), `Key::alt()` exists but unused,
  `Key::Digit` (plain 1–9 only, no clash with Alt+digit).
- `src/tui/task_app/problems.rs` `accepts_text()` — the gate for keys that
  must not fire in text (filter, Form, FormConfirm).
- `src/tui/task_app/mouse.rs` — routing by rectangles recorded in the last
  frame.
- `src/tui/task_app/new_task/mod.rs` — `key_of` callers building "press X"
  texts.
- Web: `crates/narsor-web/ui/js/store.js` (`routeOf`/`hashOf`,
  `openQueues`/`openTasks`, `state.page`), `ui/app.js` (routing effect,
  keyboard handler ≈90–143, dialogs ≈161–165), `ui/header.js` (buttons),
  `ui/settings.js` (History, Repositories, ArchivedTask, Harness, Limit
  dialogs), `ui/help.js` (`KEYS`), `ui-tests/queues.test.mjs` (route tests).
- Tests: `tests/integration/tui_state.rs` (module `foundations::key_map`
  asserts the current keys: `LIST_KEYS`, alias tests, `home_and_end…`),
  `tui_render.rs` (`TestBackend` `draw()`), `tui_mouse.rs`, `tui_queues.rs`,
  `task_app_support/mod.rs`.

### Institutional Learnings

- `docs/solutions/design-patterns/tui-modal-confirmation-keyboard-contract.md`
  — a modal owns all input, the bar shows only its keys, it does not stack
  with another modal, it renders on the too-small path, and closing it
  restores the previous state.
- `docs/solutions/design-patterns/tui-form-engine-events-and-cursor-style.md`
  — Form/FormConfirm inherit no global key; a modified key is never their
  Enter.
- `docs/solutions/ui-bugs/tui-confirmation-popup-closed-by-background-refresh-2026-10-26.md`
  — a background rebuild must decide explicitly to keep an open popup.
- `docs/solutions/design-patterns/tui-bracketed-paste-into-text-fields-2026-10-18.md`
  — `on_paste` routes in the same order as `on_key`; a new layer goes into
  both.
- `docs/solutions/ui-bugs/tui-rule-over-last-header-row-and-stale-cell-in-rule-2026-11-11.md`
  — reset cells before painting; add a low-frame render test for header
  decorations.
- `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md` (A3)
  and `docs/plans/2026-11-29-0113-refactor-tui-task-list-key-removals-plan.md`
  (KTD4) — aliases were kept for habits and for terminals that do not send
  `+`/`-`; unbound `key_of` yields an empty key in "press X" texts.
- `docs/plans/2026-11-26-2227-feat-tui-mouse-scroll-and-click-plan.md` — the
  keyboard stays complete; mouse does nothing on the too-small screen.
- `docs/plans/2026-11-13-002-feat-web-ui-interfejs-przegladarkowy-plan.md` —
  web: full keyboard, visible focus, ARIA roles, drafts survive closing.

### External References

- None. Local patterns are strong.

---

## Key Technical Decisions

- **KTD1. Views are kept, not rebuilt.** `TaskApp` holds one slot per main
  view (History, Repositories, Queues; Taski is the base list+details). The
  "current view" is an index into these. Leaving a view no longer drops its
  box; reopening a view whose slot is filled shows it at once and starts a
  background refresh. The first open of an empty slot keeps today's
  `Opening` path. NewTask stays a sub-view of Taski (R3) and keeps
  `new_task_memory`.
- **KTD2. The view menu is a modal layer, not an `Overlay` variant.** It sits
  above overlays in key routing, paste routing, the bar and rendering (modal
  contract). It is anchored under the view name (its own rect, not
  `popup()`), drawn after the body so the view stays live under it (AE1),
  and also drawn on the too-small path. Background refreshes never close it.
- **KTD3. The menu replaces the quit confirmation.** `q` (outside text)
  opens the menu on Wyjście; `q` or `Enter` there quits; `Esc` closes. The
  hard-coded quit bar in `render_bar` and `render_quit_confirmation` go; the
  draft warning moves under Wyjście (R24).
- **KTD4. Menu items reuse existing entry points.** Views go through the
  view switch (KTD1); Harness through `start_opening(Harness)` /
  `open_harness`, Limit through `start_limit_read`, Pomoc through the help
  toggle. Harness opening must work from any view (fixes today's silent
  no-op outside Taski).
- **KTD5. `Esc` on a view's root list opens the menu.** The current
  `Action::Back` rows on the root contexts (List with focus on list,
  History list, Repositories list, Queues list) become `Action::ViewMenu`.
  Deeper levels keep `Back`. `Esc` during `Opening` still cancels the
  opening (back to the previous view).
- **KTD6. New global actions.** `ViewMenu` (`Alt+0`), `GoToView(n)`
  (`Alt+1…4`), `Quit` (`q`, now opening the menu), `ToggleMouse` (`F5`),
  `Help` (`?`). They are Global rows, so Form/FormConfirm skip them by the
  existing mechanism; the handler also checks `accepts_text()` like the
  mouse/dump shortcuts do. Hints show `Alt+0` only as a secondary hint;
  `Esc menu` is the visible one (R15), because Alt+digit is not guaranteed
  (GNOME Terminal/Konsole tabs, tmux ESC-prefix).
- **KTD7. One action, one key — reversal recorded.** All `bind_alias` rows
  are removed; on List the arrows and `Home`/`End` become the visible rows.
  Every context that had `g`/`G` gets `Home`/`End`. This reverses A3 of the
  2026-11-28 plan and the arrow-alias choice of the 2026-11-29 removals plan,
  by the owner's decision in origin. `check_consistency` gains a check that
  no action has two keys in one stack (the rule is then enforced, not only
  followed). `bind_alias` itself is deleted if no row is left.
- **KTD8. Full body for Repozytoria and Automatyzacje (R20).** `areas()`
  gives these views the list+details region as one area; their `Tab`-to-list
  handling and the `focus == Details` gating for their contexts go away.
- **KTD9. Header.** `header_left` gets the view name with `▾` after the
  connection status; it is never cut by `Fit` (other parts shorten first);
  its rect is recorded for the mouse and for anchoring the menu.
- **KTD10. Web views as pages.** `state.page` takes `tasks | history |
  automations | repositories`; `routeOf`/`hashOf` learn `#/history`,
  `#/automations[/<queue>]`, `#/repositories`; `#/queues…` maps to
  `#/automations…` for old links. A `hashchange` listener drives the store
  (back/forward work). History and Repositories move from dialogs to page
  components reusing their current bodies; ArchivedTask stays a dialog over
  the Historia page. Harness and Limit stay dialogs, opened from the menu.

---

## High-Level Technical Design

*This illustrates the intended approach and is directional guidance for
review, not implementation specification.*

Key routing order after the change (same order for paste):

```
help open?            -> any key closes help
view menu open?       -> menu keys only (↑ ↓ Enter Esc q, Alt+1..4)
filter / text field?  -> text (Global rows skipped)
overlay open?         -> overlay keys (? first)
current view context  -> view rows; root Esc = ViewMenu
Global                -> Alt+0, Alt+1..4, q, ?, F5, D
```

```mermaid
stateDiagram-v2
    [*] --> Taski
    Taski --> Menu: Esc on list / Alt+0 / q (cursor on Wyjście)
    Historia --> Menu: Esc on list / Alt+0 / q
    Automatyzacje --> Menu: Esc on queue list / Alt+0 / q
    Repozytoria --> Menu: Esc on list / Alt+0 / q
    Menu --> Taski: Enter
    Menu --> Historia: Enter (Opening if slot empty)
    Menu --> Automatyzacje: Enter
    Menu --> Repozytoria: Enter
    Menu --> PreviousView: Esc
    Menu --> HarnessLimitOrHelp: Enter on Harness / Limit / Pomoc
    Menu --> [*]: q or Enter on Wyjście
```

---

## Implementation Units

### U1. Persistent peer views

**Goal:** History, Repositories and Queues survive leaving; any view can be
entered from any view; Repozytoria and Automatyzacje take the whole body.

**Requirements:** R1, R2, R20; AE2.

**Dependencies:** none.

**Files:**
- `src/tui/task_app/mod.rs` (view slots, switch, `start_opening`/`on_opened`
  from any view, `leave_view`)
- `src/tui/task_app/history.rs`, `repositories.rs`, `queues.rs` (close →
  switch, focus assignments)
- `src/tui/task_app/background.rs` (refresh of a kept view)
- `src/tui/task_app/layout.rs` (`areas()` for full-body views, R20)
- `src/tui/queues/mod.rs`, `src/tui/task_app/mouse.rs` (area per view)
- `tests/integration/tui_state.rs`, `tests/integration/tui_queues.rs`,
  `tests/integration/tui_render.rs`

**Approach:** Introduce the view slots of KTD1 and a single "switch to view"
operation used by the menu, `Alt+1…4` and the old open requests. A filled
slot shows at once and refreshes in the background; refresh results merge
into the kept state without resetting selection. Opening from a non-Taski
view no longer returns early. Remove the "finish the current form" warning
for view keys (they no longer exist as letters). Repositories and Queues
render into the combined body area.

**Patterns to follow:** existing `new_task_memory` keep/restore; `open_ticket`
staleness check in `on_opened`.

**Test scenarios:**
- Covers AE2. Select NAR-7 on *Info* in Historia, switch to Taski, switch
  back → Historia shows NAR-7 on *Info* without the loading marker.
- A background refresh of a kept Historia that no longer contains the
  selected entry → selection falls to the nearest entry, no panic.
- Switch to Repozytoria from Historia (not via Taski) → Repozytoria opens
  (regression for the early return).
- Esc during the first Opening of Automatyzacje from Historia → back to
  Historia, not Taski.
- Render: Repozytoria at split width uses the full body (no task list
  column).

**Verification:** Every view reachable from every view; state kept across
switches; no task list beside Repozytoria/Automatyzacje.

### U2. Header view name and the view menu

**Goal:** The header names the current view; the menu drops down under it and
drives view switching, Harness, Limit, Pomoc and Wyjście.

**Requirements:** R4–R10, R24; F1, F2; AE1, AE3, AE4, AE5.

**Dependencies:** U1.

**Files:**
- `src/tui/task_app/view_menu.rs` (new: menu state, keys, render)
- `src/tui/task_app/mod.rs` (menu layer in `on_key` and `on_paste`, quit
  flow, `key_context`)
- `src/tui/task_app/layout.rs` (view name in `header_left`, `Fit` order,
  menu render after body and on the too-small path, `render_bar`)
- `src/tui/task_app/actions.rs` (remove `render_quit_confirmation`; reuse
  `has_drafts`)
- `src/tui/task_app/harness.rs`, `limit.rs` (open from menu in any view)
- `src/tui/keymap.rs` (Context for the menu; `ViewMenu`, `GoToView` actions)
- `tests/integration/tui_state.rs`, `tests/integration/tui_render.rs`

**Approach:** Menu state = open flag + cursor. Items: the four views,
separator, Harness, Limit, Pomoc, Wyjście; cursor starts on the current view,
or on Wyjście when opened by `q`. `↑`/`↓` skip the separator and stop at the
ends; `Enter` acts; `Esc` closes; `q` on Wyjście quits; choosing the current
view closes. The menu takes all keys while open; the body keeps rendering
and refreshing below. Under Wyjście, when `has_drafts`, one warning line.
The bar shows only the menu keys while it is open.

**Patterns to follow:** modal contract learning; `framed()` styling; the
low-frame header test from the header-rule learning.

**Test scenarios:**
- Covers AE1. With a followed running task, open the menu, deliver a
  refresh → details content changes under the menu; `Esc` → menu closed,
  selection and follow unchanged.
- Covers AE3. Details on *Przebieg* with the step conversation focused: `Esc`
  ×3 → timeline, list, menu open.
- Covers AE4. Conductor chat input focused: `Alt+0` → menu not open, text
  unchanged; after `Esc` out of the field, `Alt+0` → menu open.
- Covers AE5. On the list `q` → menu open with cursor on Wyjście; `q` →
  quit requested. Separately `q` then `Esc` → menu closed, no quit.
- Enter on the current view closes the menu with no reload.
- Enter on Harness from Historia → harness chooser opens (any view).
- With a new-task draft, the menu shows the draft warning under Wyjście.
- Render: header at minimum width still shows the view name; the menu is
  drawn under the name, and on the too-small screen.
- Paste while the menu is open is ignored (not sent to the view below).

**Verification:** F1 and F2 work as in origin; no other modal stacks with the
menu; the quit confirmation popup no longer exists.

### U3. Keymap: one action, one key

**Goal:** Apply R11–R15 and R21–R22 in `src/tui/keymap.rs` and enforce them.

**Requirements:** R11–R15, R21, R22; AE6.

**Dependencies:** U2 (new actions exist).

**Files:**
- `src/tui/keymap.rs` (rows, `check_consistency`, module docs)
- `src/tui/task_app/mod.rs` (dispatch of `ToggleMouse` on `F5`, removed
  actions' request mapping), `src/tui/task_app/tabs/conductor.rs`
  (`LoadMore` on `m`)
- `src/tui/task_app/layout.rs` (`MOUSE_OFF_MARK` text), `src/tui/mod.rs`
  (mouse texts)
- `src/tui/task_app/new_task/mod.rs` and other `key_of` callers
- `tests/integration/tui_state.rs` (`foundations::key_map` and scattered key
  tests), `tests/integration/tui_mouse.rs`

**Approach:** Remove every `j`/`k`/`h`/`l`/`g`/`G` row (movement) and make
the arrows the visible rows; add `Home`/`End` to Panel, History, Axis and
HistoryAxis where `g`/`G` were; remove the alias rows `n`, `O`, `h`, `P`;
remove every `Ctrl+↑/↓` row in every context (list aliases, Details and the
action menu); the list arrows, `Home` and `End` become plain `bind` rows;
remove `H`, `R`, `A`, `C`, `L`, `M`;
`LoadMore` → `m`; `ToggleMouse` → `F5`. Keep `Ctrl+J` (newline), `n` as Cancel
in Confirm, `Shift+N` new task, `+`/`-`. Extend `check_consistency` with "an
action has at most one key in a stack". Audit every `key_of` caller for an
empty result.

**Patterns to follow:** keymap as the single source for handling, bar and
help (2026-11-28 plan).

**Test scenarios:**
- Covers AE6. On the list, `j`, `n`, `h`, `g`, `H`, `C`, `L`, `M` do nothing
  (no request, no state change).
- A table test over every main context: `↑`/`↓` move, `Home`/`End` jump.
- `check_consistency` passes, and fails for a synthetic stack with two keys
  for one action (guard test).
- Help lists each action with one key (no `j/↓` style joins).
- `F5` toggles the mouse; `M` does not.
- Conductor: `m` loads more entries; `l` does nothing.
- Queue move: `+`/`-` move a queued task in list and details; `Ctrl+↑` does
  nothing.
- Every `key_of` caller's text names a non-empty key.

**Verification:** No key from R14 does anything; consistency check enforces
R11.

### U4. Mouse for the header and the menu

**Goal:** Click on the view name toggles the menu; click on an item chooses
it.

**Requirements:** R25.

**Dependencies:** U2.

**Files:**
- `src/tui/task_app/mouse.rs`, `src/tui/task_app/layout.rs` (record rects),
  `src/tui/task_app/view_menu.rs`
- `tests/integration/tui_mouse.rs`

**Approach:** Record the view-name rect and the item rects in the frame
geometry; route clicks before the body. A click outside the open menu
closes it without acting on the body.

**Test scenarios:**
- Click on the view name → menu opens; again → closes.
- Click on Historia item → Historia shown.
- Click outside the open menu → menu closed, body selection unchanged.
- Too-small screen: clicks do nothing.

**Verification:** Every menu action reachable by mouse and by keyboard.

### U5. Web UI: views as pages

**Goal:** Four views as hash-routed pages with back/forward.

**Requirements:** R16, R18 (`Esc` scope); AE2 analogue for web.

**Dependencies:** none (parallel to U1–U4).

**Files:**
- `crates/narsor-web/ui/js/store.js` (pages, `routeOf`/`hashOf`, open
  functions)
- `crates/narsor-web/ui/js/ui/app.js` (page switch, `hashchange` listener,
  dialogs)
- `crates/narsor-web/ui/js/ui/settings.js` (History and Repositories bodies
  as page components; ArchivedTask dialog over Historia)
- `crates/narsor-web/ui/js/ui/queues.js` (title Automatyzacje)
- `crates/narsor-web/ui/styles.css`
- `crates/narsor-web/ui-tests/queues.test.mjs`, new
  `crates/narsor-web/ui-tests/routes.test.mjs`

**Approach:** Extend the route model (KTD10); map `#/queues…` to
`#/automations…`; listen to `hashchange` so browser navigation switches
pages; keep per-page state in the store so a page shows its last selection
on return. `Esc` closes only dialogs and the drop-down.

**Test scenarios:**
- `routeOf`/`hashOf` round-trip for `#/tasks`, `#/history`,
  `#/automations`, `#/automations/<q>`, `#/repositories`, `#/task/<id>/<tab>`.
- `#/queues/<q>` resolves to the automations page with that queue.
- Unknown hash → tasks page.

**Verification:** Each view has an address; browser back/forward switch
views; History and Repositories are no longer dialogs.

### U6. Web UI: view drop-down and key cleanup

**Goal:** Header drop-down on the view name; keys match the TUI.

**Requirements:** R17, R18, R19, R23.

**Dependencies:** U5.

**Files:**
- `crates/narsor-web/ui/js/ui/header.js` (drop-down replaces the
  Kolejki/Historia/Repozytoria buttons; Harness, Limit, Pomoc items)
- `crates/narsor-web/ui/js/ui/app.js` (keyboard handler)
- `crates/narsor-web/ui/js/ui/help.js` (`KEYS`)
- `crates/narsor-web/ui-tests/` (new or extended test for the key map if the
  handler is testable; otherwise none)

**Approach:** The view name is a button with `aria-haspopup`/`aria-expanded`
and a list of links (views) and buttons (Harness, Limit, Pomoc); no Wyjście.
Keyboard: arrows move in the drop-down, `Enter` chooses, `Esc` closes. In
the page handler remove `H`, `R`, `Q`, `h`, `L`, `n`, `j`, `k`, `g`, `G`;
`J`/`K` → `+`/`-`; keep `Shift+N`. Update help keys and chip titles that
name keys.

**Test scenarios:**
- If the key handler is extracted to a pure mapping: `+` moves a queued
  task up, `-` down; `j`, `H`, `n` map to nothing; `Shift+N` opens new task.
- Otherwise `Test expectation: none -- manual check in the browser`, listed
  in Verification.

**Verification:** Manual: drop-down operable by keyboard and mouse, focus
visible, ARIA states correct; removed keys do nothing.

### U7. Documentation

**Goal:** User and dev docs describe the views, the menu and the new keys.

**Requirements:** Success criteria (help/docs match keys).

**Dependencies:** U2, U3, U6.

**Files:**
- `docs/user/tui.md`, `docs/user/web.md`
- `docs/user/observers.md`, `docs/user/conductor.md`, `docs/user/agents.md`,
  `docs/user/configuration.md`, `docs/operations/remote-backends.md`
  (single key mentions)
- Module docs: `src/tui/task_app/mod.rs` (overlay model), `src/tui/keymap.rs`

**Approach:** Replace key mentions with the new keys or "menu → X"; note the
`Alt+digit` terminal caveat once in `docs/user/tui.md`.

**Test expectation:** none -- documentation only.

**Verification:** `grep` for old keys in `docs/user` finds no stale mention.

---

## System-Wide Impact

- **Operators' habits:** every vim key and alias stops working at once.
  Release notes / PR description must list the key changes.
- **Terminals:** `Alt+digit` may be taken by the terminal; `Esc` remains the
  guaranteed path. `+`/`-` without the `Ctrl+↑/↓` fallback may fail in rare
  terminals (accepted).
- **Web links:** old `#/queues…` links keep working via mapping.
- **No server/API change.**

---

## Risks & Dependencies

| Risk | Mitigation |
|---|---|
| `Esc` arriving as the prefix of `Alt+0` (no kitty protocol, tmux) opens the menu by mistake | Crossterm parses ESC+digit as Alt within its timeout; manual check in tmux; worst case the menu opens, which is harmless |
| Keeping view state alive leaks stale data after a refresh | Refresh merges into the kept state with staleness tickets, tested in U1 |
| Large test churn in `tui_state.rs` key tests | Do U3 as its own commit; replace per-key assertions with table tests |
| Menu closed by a background rebuild | Explicit keep rule (refresh learning) and AE1 test |

---

## Open Questions

### Resolved During Planning

- Text contexts for `Alt+0`/`q`: `accepts_text()` plus Form/FormConfirm not
  inheriting Global.
- `h`/`l`/`g`/`G` with non-movement meaning: only `l` (`LoadMore` → `m`);
  `h` was a harness alias.
- Header shortening: the view name is never cut (KTD9).
- Old web addresses: `#/queues…` mapped to `#/automations…`; `#/task/…`
  unchanged.

### Deferred to Implementation

- Exact place of the view name in the `Fit` order on the narrowest width —
  settle with the render test.
- Whether `bind_alias` disappears entirely or stays unused — depends on the
  final row audit.
- Whether the web key handler can be extracted for a unit test (U6).

---

## Sources & References

- Origin: docs/brainstorms/2026-11-30-main-views-and-view-menu-requirements.md
- Related plans: docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md,
  docs/plans/2026-11-29-0113-refactor-tui-task-list-key-removals-plan.md,
  docs/plans/2026-11-26-2227-feat-tui-mouse-scroll-and-click-plan.md
