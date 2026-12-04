---
title: "feat: TUI contextual help window"
type: feat
status: completed
date: 2026-12-04
origin: docs/brainstorms/2026-12-04-tui-contextual-help-window-requirements.md
---

# feat: TUI contextual help window

## Summary

The `?` help of the TUI becomes a centered window sized to its content. It
lists only the keys that act at the focus and on the shown tab, with no
shadowed key, in two parts: "here" (a navigation section and an actions
section, titled with the place) and a compact "everywhere" block of the global
keys under a separator. When the content is taller than the body, the window
takes the full height and scrolls with `↑`/`↓`/`PgUp`/`PgDn`, with markers for
more content above or below.

---

## Problem Frame

See origin: `docs/brainstorms/2026-12-04-tui-contextual-help-window-requirements.md`.
Today `render_help_entries` (`src/tui/keymap.rs`) fills the whole body between
the header and the bar, lists every row of every scope of the stack (so a key
a layer shadows shows twice), lists the keys of the *Dyrygent* and *Stan*
tabs on every tab, and gives the nine global keys the same space as the local
ones, in four sections (`View`, `Task`, `Task management`, `Other`).

---

## Requirements

Carried from the origin document (R-IDs and AE-IDs unchanged):

- R1. List only keys that act at the focus: a key that an earlier scope of the stack takes is not listed again.
- R2. Keys of one details tab only (conductor chat keys, state re-read) are listed only while that tab is shown.
- R3. No filter by task state (`+/-`, retry sending stay listed).
- R4. Keep the RAW conversation exclusions and the mouse key's current on/off meaning.
- R5. Two parts; the upper "here" part has a navigation section and an actions section, each titled with the place (`Przebieg — nawigacja`).
- R6. The lower "everywhere" part: global keys, several `key label` pairs per line, under a separator.
- R7. No "everywhere" part where the place does not inherit the global keys (forms, form confirmation, view menu).
- R8. Paired opposite keys share one row (`↑/↓`, `[/]`, `+/-`, `PgUp/PgDn`, `Home/End`, `←/→`).
- R9. A section with no keys is not shown.
- R10. Centered window, sized to its content.
- R11. In a section the key column is right-aligned and descriptions left-aligned.
- R12. Overflow: full available height, scroll with arrows and `PgUp`/`PgDn`, markers for more above/below.
- R13. Any other key closes the help; `q` still passes through to quit.
- R14. Description language unchanged.
- R15. New section titles and part labels in Polish.
- R16. Remove the `zakładka Dyrygent:` / `zakładka Stan:` prefixes.

Acceptance examples AE1–AE6 of the origin are covered by the test scenarios
below.

---

## Scope Boundaries

From origin, unchanged:

- Filtering by task state (queued or not, sent or not, a decision selected or not).
- Translating descriptions to one language.
- The `? help` hint in the bottom bar and the view menu's bottom bar.
- Help in the web interface.
- Two-column layout of sections on wide screens.

### Deferred to Follow-Up Work

- Mouse wheel scrolling of the help window (the mouse is held while help is open, `Hold::Everything`; unchanged).
- `Home`/`End` inside the help window (R12 names only arrows and `PgUp`/`PgDn`).

---

## Context & Research

### Relevant Code and Patterns

- `src/tui/keymap.rs` — `BINDINGS`, `Context`, `Stack::scopes` (lookup order: layer, `Reading` under `AgentConversation`, base, `Global`), `lookup`, `check_consistency`, `help_entries*`, `Section`/`section_of`, `with_mouse_state`, `render_help_entries`.
- `src/tui/task_app/layout.rs` — `render_at` draws help over `overlay_area(areas.outer)`; the too-small path returns early without drawing help.
- `src/tui/task_app/mod.rs` — `help_open`, `on_key` (closes help on any key, lets `Quit` through), `key_context`, `detail_keys(base, tab, step)`, `DetailTab` with `title()`.
- `src/tui/task_app/history.rs` — `history_context` (history details use `history.tab`).
- `Action::Help` sets `help_open` in `mod.rs`, `history.rs`, `queues.rs`, `repositories.rs`, `view_menu.rs`, `new_task/mod.rs`, `actions.rs`, `panel/app.rs`.
- `src/tui/style.rs` — `Styles::popup` (bordered block with padding), `key_cap()`, `Role::Focus`.
- Tests: `tests/integration/tui_state.rs` (`foundations::key_map`, help tests near the conductor and state tabs) and `tests/integration/tui_render.rs` (`the_help_overlay_comes_from_the_key_map`, `help_hides_a_section_that_has_no_keys_in_the_stack`).

### Institutional Learnings

- `docs/solutions/design-patterns/tui-modal-confirmation-keyboard-contract.md`: a modal that takes keys must render on every layout path, including the too-small one. Today help takes keys on a too-small screen but is not drawn; this plan draws it there too.

### Findings that settle origin's deferred questions

- **Why `r` of the step conversation may shadow `r` of the details.** `check_consistency` has a named exception: `AgentConversation`/`StepConversation` rows may shadow `Details` rows (and `AgentConversation` may shadow `Reading`). `lookup` already takes the first match, so only the layer's `r` acts. The check is correct; only help was wrong in listing the shadowed row. Decision: keep the check, fix help (KTD1).
- **The details know the tab.** `detail_keys` builds the layer from `DetailTab`; `DetailState.tab` and `history.tab` are readable when help renders.

---

## Key Technical Decisions

- **KTD0. API boundary.** `help_entries(stack)` and `hints(stack)` keep today's behavior (the bars of the menu, the confirmations and the panel read them, and they stay unchanged). A new entry point (for example `help_content(stack, tab, raw, mouse_captured)`) is the only input of the window, and it applies KTD1–KTD5. `raw_conversation_help_entries`, `with_mouse_state` and `render_help_entries` go when nothing calls them any more.
- **KTD1. Help lists what `lookup` reaches.** The new entry point collects rows in scope order over the **full** `BINDINGS` and drops a row whose key an earlier collected row already has. This is the same rule `lookup` uses and `actions_with_more_keys` already applies, so help can never disagree with the handling. Only **after** that are the post-filters applied: the RAW-hidden actions (`Expand`, `RawEntry`, `RawAll`), `RawAll` under `AgentConversation`, and rows whose tab tag differs from the shown tab. This order matters: in a RAW conversation the layer's `r` (`RawEntry`) still shadows the details' `r` (`RetrySend`), as `on_key` does, so `r` is not listed at all. The consistency check is not changed. `Key::Digit` and the newline rows follow the same rule.
- **KTD2. Tab tag as a function, not a binding field.** A `tab_of(action)`-style function in `keymap.rs` (mirror of `section_of`) maps `Compose`, `UndoDecision`, `LoadMore`, `PrevChat`, `NextChat` to the conductor tab and `RereadState` to the state tab; every other action is "any tab". `keymap.rs` gets its own small tab tag enum so it does not depend on `task_app::DetailTab`; the app maps `DetailTab` to it. Rationale: no change to ~150 `bind(...)` rows, no new layer contexts, the consistency check is unaffected, and the binding stays the single source of keys.
- **KTD3. Two sections replace four.** `Section` becomes `Navigation` and `Actions`. Rows from `Context::Global` never go to a section (KTD4); the mapping below applies to every other row, including the view menu's own `q` and `Alt+1…4` (that context has no `Global` scope). Rule: *navigation* changes what is seen or where the focus/cursor is, and includes leaving the current place (`Back`, `Cancel`, `LeaveStep`) and picking an item (`Pick`, `Step`); *actions* change the task, the server or the app, or open a tool (`ActionMenu`, `NewTask`). Mapping:
  - Navigation: `ViewMenu`, `GoToView`, `Down`, `Up`, `Top`, `Bottom`, `PageDown`, `PageUp`, `NextWaiting`, `Open`, `Filter`, `Follow`, `FollowTask`, `ToggleDone`, `PrevTab`, `NextTab`, `SwitchFocus`, `Expand`, `RawEntry`, `RawAll`, `NextConversationView`, `ToggleAxisRows`, `EnterStep`, `LeaveStep`, `NewerStep`, `OlderStep`, `Back`, `Cancel`, `PrevPending`, `NextPending`, `NextField`, `PrevField`, `Step`, `Pick`, `PrevChat`, `NextChat`, `LoadMore`.
  - Actions: `ActionMenu`, `NewTask`, `MoveUp`, `MoveDown`, `OpenLink`, `Comment`, `Submit`, `Newline`, `ClearDraft`, `Confirm`, `Accept`, `Compose`, `UndoDecision`, `RereadState`, `RetrySend`, `AddRepository`, `RemoveRepository`, `Quit`, `Help`, `DumpProblems`, `ToggleMouse`.
  - The global rows (`Help`, `Quit`, `ViewMenu` via `Alt+0`, `GoToView`, `DumpProblems`, `ToggleMouse` in `Context::Global`) never go to a section; they form the "everywhere" block. In the view menu, which does not inherit the global keys, its own `q` and `Alt+1…4` fall into its sections by this mapping.
- **KTD4. "Everywhere" = rows from `Context::Global` with a short label.** A function in `keymap.rs` gives each global action its compact Polish label, the mouse one by state: `?` pomoc, `q` wyjście, `Alt+0` menu widoków, `Alt+1` Taski, `Alt+2` Historia, `Alt+3` Automatyzacje, `Alt+4` Repozytoria, `D` zrzut logów, `F5` `włącz mysz` / `wyłącz mysz`. The binding `label` (used by the bars) is not touched. The block is absent when the stack has no `Global` scope (R7 follows from `inherits_global`). The separator line carries the part label `wszędzie` and is drawn only when both parts have content. Packing: a `key label` pair never breaks across lines; one space between key and label, two spaces between pairs; pairs fill lines greedily up to the inner width.
- **KTD5. Pairs from a table.** A pair table in `keymap.rs` lists the opposite actions, first key first: (`Up`,`Down`), (`PrevField`,`NextField`), (`PrevTab`,`NextTab`), (`PrevPending`,`NextPending`), (`MoveUp`,`MoveDown`), (`PageUp`,`PageDown`), (`Top`,`Bottom`), (`NewerStep`,`OlderStep`), (`PrevChat`,`NextChat`). When both entries are listed for the same context, they merge into one row at the position of the earlier of the two: keys `a/b`, description `desc_a / desc_b` (text unchanged, R14); when both descriptions are equal, it is shown once. Examples: `↑/↓  poprzedni krok / następny krok`, `[/]  poprzednia zakładka / następna zakładka`, `+/-  przesuń zadanie w kolejce o jedno miejsce wyżej / przesuń zadanie w kolejce o jedno miejsce niżej` (wraps, KTD7). `Step` (`←`/`→`, only in `Form`) and `SwitchFocus` (`Tab`/`Shift+Tab`) are one action with two keys and already merge; for them the same rule applies to the two descriptions (join, or show once when equal). In the agent conversation `←`/`→` are `NewerStep`/`OlderStep` (the `AgentConversation` layer), which shadow `PrevChat`/`NextChat` of `Reading`; there is no `Step` in that stack.
- **KTD6. Data in `keymap.rs`, window in a new module.** `keymap.rs` builds a help content model (sections of entries plus the global pairs) from a stack, the tab tag, the RAW flag and the mouse state. A new `src/tui/help_window.rs` lays it out and draws it: the place title comes from the caller. The app module computes the place name (it knows the view and `DetailTab::title`). This keeps `keymap.rs` free of layout code and of `task_app` types.
- **KTD7. Window geometry.** All bounds are on the **outer** window width (borders and the popup's horizontal padding included): outer width = natural content width + borders + padding, clamped to 40..=96, and never wider than the body; a body narrower than 40 gets the body width. The inner width is derived from the outer width. The background is not dimmed. Descriptions wrap inside the window, continuation lines indented to the description column, so the line count is exact for scrolling. Height = lines + borders; above the body height it becomes the body height and scrolls. The window is centered in the body, the area outside it is not cleared (success criterion: the TUI shows around it). One key column width for the whole "here" part, so both sections share the alignment line (R11).
- **KTD8. Scroll keys in the key map.** A new `Context::Help` (does not inherit global) with `↑`/`↓`/`PgUp`/`PgDn` → `Up`/`Down`/`PageUp`/`PageDown`. `on_key` looks the key up in it while help is open: a scroll action changes `help_scroll` and keeps the help; any other key closes it, and `Quit` still passes through as today. Scroll keys never close the help, even when everything fits (they do nothing then). Rationale: handlers match actions, not raw keys (keymap module contract), and the consistency check covers the new context.
- **KTD9. Scroll state.** `TaskApp` gets a scroll offset, reset to 0 when the help closes (the one close path in `on_key`). The render clamps it to the maximum offset of the current content and writes the clamped value back, so `↓` at the end does not accumulate. Markers: `▲ więcej` right-aligned on the top border (the title `Help` stays left) when the offset is above 0, `▼ więcej` right-aligned on the bottom border when content remains below; a marker that does not fit the border is left out. `↑`/`↓` move one line, `PgUp`/`PgDn` move the visible line count minus one (at least one). All arithmetic saturates: with no visible inner line the window draws its border only and the maximum offset is 0. The offset is valid after a render; tests that check "more `↓` change nothing" render after each key.
- **KTD10. Place names (Polish).** List `Lista zadań`; details by layer: `Axis` `Przebieg`, `StepConversation` `Przebieg: rozmowa kroku`, `AgentConversation` `Rozmowa`, `Reading` the tab title (`Zdarzenia`, `Dyrygent`, `Stan`, `Info`); history details prefix `Historia: ` (`Historia: Przebieg`, `Historia: Info`); `History` `Historia`; `Panel` `Panel odpowiedzi`; `Menu` `Menu akcji`; `Confirm` `Potwierdzenie`; `Form` `Formularz`; `FormConfirm` `Potwierdzenie formularza`; `Repositories` `Repozytoria`; `Queues` `Automatyzacje`; `QueueDetail` `Kolejka`; `ViewMenu` `Menu widoków`; `Help` `Pomoc`. Section titles: `<place> — nawigacja`, `<place> — akcje`. The window title stays `Help` (R14: only text the new structure needs changes). The opening view (`View::Opening`, shown before the first read, whose `key_context()` is the plain stack `Context::Global`) is not the task list: its content has no "here" part and shows only the "everywhere" block, with no separator. The help cannot open while the view menu is open (`on_key` routes every key to the menu first, and the menu's *Pomoc* closes the menu before it opens the help), so the `ViewMenu` content is checked at the key map level only.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```text
layout::render_at (also on the too-small path)
  └─ if help open:
       place  = app.help_place()            // stack + tab tag + place name + raw flag
       content = keymap::help_content(place.stack, place.tab, raw, mouse_captured)
                 ├─ rows in scope order over full BINDINGS,
                 │  drop shadowed keys                             (R1, KTD1)
                 ├─ then: drop RAW-hidden actions                  (R4)
                 ├─ then: drop rows whose tab tag ≠ shown tab     (R2, KTD2)
                 ├─ Global rows → everywhere pairs (short labels)  (R6, R7, KTD4)
                 ├─ others → Navigation / Actions                  (R5, KTD3)
                 └─ merge opposite pairs                           (R8, KTD5)
       max = help_window::render(frame, body, place.name, content, app.help_scroll())
       app.clamp_help_scroll(max)                                  (KTD9)

TaskApp::on_key while help open:
  lookup(Context::Help, key) = Up/Down/PageUp/PageDown → scroll, keep open
  otherwise → close, reset scroll; Quit still continues        (R13)
```

---

## Implementation Units

### U1. Help lists only reachable keys of the shown tab

**Goal:** The flat help entries follow `lookup` (no shadowed key) and can be filtered by the shown tab; the tab prefixes go.

**Requirements:** R1, R2, R3, R4, R16; AE1, AE2, AE3, AE4.

**Dependencies:** none.

**Files:**
- Modify: `src/tui/keymap.rs`
- Test: `tests/integration/tui_state.rs`

**Approach:**
- Add the new help entry point (KTD0): collect over the full table, skip a row whose key an earlier collected row already has, then apply the post-filters (KTD1). `help_entries` and `hints` are not changed.
- Add the tab tag enum and the action → tab function (KTD2); the new entry point takes an optional shown tab and drops rows whose tag differs. With no shown tab given, tagged rows are dropped too: the tab keys only exist where a tab is shown.
- Remove the `zakładka Dyrygent: ` and `zakładka Stan: ` prefixes from the five descriptions (R16).
- Keep `raw_conversation_help_entries` exclusions and `with_mouse_state` (R4) working through the new entry point.

**Patterns to follow:** `section_of` for the action → tag function; `actions_with_more_keys` for "a row whose key an earlier row takes is never reached".

**Test scenarios:**
- Covers AE1. Agent conversation over details on the *Rozmowa* tab: `v`, `f`, `←`, `→`, `r` each appear once, with the conversation actions (`NextConversationView`, `Follow` of `AgentConversation`, `NewerStep`, `OlderStep`, `RawEntry`).
- Covers AE2. Step conversation over details: `r` appears once as `RawEntry`; `RetrySend` is absent.
- R1 with R4: in the RAW projection of the step conversation and of the agent conversation, `r` is not listed at all (neither `RawEntry` nor `RetrySend`).
- Covers AE3. Reading over details on *Przebieg*-less tabs: with the *Zdarzenia* tab, `c`, `u`, `m`, `Ctrl+R`, `←`, `→` are absent; with *Dyrygent*, `c`, `u`, `m` are present and no description contains `zakładka`; with *Stan*, `Ctrl+R` is present and `c` absent.
- Covers AE4. Details on any tab without a layer shadowing `+`: `+` and `-` are listed (no state filter).
- Property: for every stack of `Stack::all()` and every tab, each listed key resolves through `lookup` to the listed action (no help row disagrees with the handling).
- Update the existing tests that expected the prefixed descriptions (`c`/`u`/`m` contain `Dyrygent`, `Ctrl+R` contains `Stan`, in `tests/integration/tui_state.rs`) to check the new entry point with the right tab and that the prefix is gone.

**Verification:** No stack lists one key twice; the consistency test still passes.

---

### U2. Help content model: two sections, everywhere block, pairs

**Goal:** `keymap.rs` produces the structured content the window draws.

**Requirements:** R5, R6, R7, R8, R9, R15; AE5.

**Dependencies:** U1.

**Files:**
- Modify: `src/tui/keymap.rs`
- Test: `tests/integration/tui_state.rs`

**Approach:**
- Replace `Section` with `Navigation` and `Actions` and remap `section_of` (KTD3).
- Content = "here" sections (ordered Navigation, then Actions; empty ones omitted, R9) built from the non-`Global` entries, plus the "everywhere" list of `(key, short label)` from `Global` entries (KTD4); empty when the stack has no `Global` scope.
- Merge opposite pairs from the pair table within one context (KTD5).
- Add a consistency rule (or a test over `BINDINGS`): every `Global` binding has a short label, every pair in the pair table has both actions bound in at least one common context.

**Patterns to follow:** `MORE_KEYS_ALLOWED` as a small named table with reasons.

**Test scenarios:**
- Happy path: task list content has a Navigation section with `↑/↓`, `Home/End`, `z`, `/`, `f` and an Actions section with `.`, `N`, `+/-`; the everywhere block has `?`, `q`, `Alt+0`, `Alt+1`…`Alt+4`, `D`, `F5` with their short labels.
- Covers AE5. Form and form confirmation and view menu (key map level): the everywhere block is empty; the view menu's own `q` and `Alt+1…4` are in its sections.
- Opening view (`Context::Global` stack): no "here" sections, the everywhere block only.
- Pairs: axis over details lists `↑/↓` and `Home/End` as single rows with `desc / desc`; agent conversation lists `←/→` once; a context with only one of a pair (history list `Down`/`Up` both present → merged; a hypothetical table with only `Down` → not merged) — use `help_entries_in`-style injection of a table for the single-member case.
- Mouse: the `F5` short label reads `wyłącz mysz` when captured and `włącz mysz` when not.
- Update `list_help_has_four_sections` to the two sections.

**Verification:** Every stack of `Stack::all()` yields content where no key appears twice across both parts.

---

### U3. Help window: centered, sized, aligned, scrollable

**Goal:** Draw the content as a centered window with right-aligned keys, wrapped descriptions, a separator with the everywhere block, and scroll markers; return the maximum scroll offset.

**Requirements:** R10, R11, R12 (drawing), R15.

**Dependencies:** U2.

**Files:**
- Create: `src/tui/help_window.rs`
- Modify: `src/tui/mod.rs` (module declaration), `src/tui/keymap.rs` (remove `render_help_entries`)
- Test: `tests/integration/tui_render.rs`

**Approach:**
- Build the full line list first (titles `<place> — nawigacja` / `<place> — akcje`, rows with the key right-aligned in one column width for the "here" part, wrapped descriptions with indented continuation, a blank line between sections, a `── wszędzie ──` separator, then the global pairs packed greedily into lines of the inner width, keys in `key_cap` style).
- Geometry per KTD7; draw `Clear` only on the window rect; use `Styles::popup("Help", Role::Focus)`.
- Slice the lines by the scroll offset (clamped); draw `▲ więcej` / `▼ więcej` on the top/bottom border when applicable; return the maximum offset.

**Patterns to follow:** `Styles::popup`, the overlay drawing in `src/tui/task_app/actions.rs` and `src/tui/form/confirm.rs` for centered popups.

**Test scenarios:**
- Happy path (120×40, task list): the window is narrower than the body and centered (equal margins ±1), cells outside it keep the list drawn under it; titles read `Lista zadań — nawigacja` and `Lista zadań — akcje`; the separator `wszędzie` follows them.
- R11: in one section the last character of every key is in the same column and every description starts two columns after it.
- Covers AE6 (drawing). Content taller than a 20-row body: the window takes the body height, `▼ więcej` shows and `▲ więcej` does not; at the maximum offset `▼ więcej` is gone and `▲ więcej` shows.
- Narrow body (drawn directly into a 30-column area): the window takes the area width and long descriptions wrap without losing text.
- A tiny area (inner height 0): only the border draws, no panic, maximum offset 0.
- Replace `the_help_overlay_comes_from_the_key_map` and `help_hides_a_section_that_has_no_keys_in_the_stack` with the new section titles.

**Verification:** The rendered help shows the TUI around it on a normal terminal and stays inside the body on any size.

---

### U4. App wiring: place, tab, scroll keys, too-small path

**Goal:** The app passes the place and tab to the help, scrolls with the key map's help keys, and draws the help on every layout path.

**Requirements:** R2, R4, R10, R12, R13; AE6.

**Dependencies:** U1, U2, U3.

**Files:**
- Modify: `src/tui/keymap.rs` (`Context::Help` and its four rows, `Context::ALL`, `name`)
- Modify: `src/tui/task_app/mod.rs` (scroll offset, help place/tab, `on_key` help branch)
- Modify: `src/tui/task_app/history.rs` (history tab for the help place)
- Modify: `src/tui/task_app/layout.rs` (call the window, clamp scroll, draw on the too-small path)
- Test: `tests/integration/tui_render.rs`, `tests/integration/tui_state.rs`

**Approach:**
- Add `Context::Help` per KTD8 with these explicit edits: add it to `Context::ALL` (now 20), give it a `name()`, and add it to the deny-list in `inherits_global` (a deny-list: a missed edit would silently inherit the global keys). It is not a layer, so `Stack::all()` and `check_consistency` cover it; the content loops over `Stack::all()` include it with the place name `Pomoc`.
- A help-place method on `TaskApp` returns the stack (`key_context()`), the shown tab tag (from `detail.tab` for task details, `history.tab` for history details, none elsewhere), the place name (KTD10) and the RAW flag (`active_agent_transcript_mode`).
- In `on_key`'s help branch: scroll actions from `lookup(Context::Help, key)` change the offset and return; anything else closes and resets the offset, `Quit` continuing as today. `D` and `F5` keep working before it, as today.
- In `render_at`, draw the help with the window module and clamp the offset with its result; also draw it on the too-small path (learning: a modal that takes keys renders on every path), in `overlay_area(areas.outer)`, before `view_menu::render`.

**Test scenarios:**
- Covers AE6. A terminal at or above the minimum size (60×20) but shorter than the help content (e.g. the agent conversation or the answer panel at 120×22; check that the content line count is above the body height first), rendering after each key: `↓` moves the content and keeps the help open; after enough `↓` the `▼ więcej` marker is gone and more `↓` change nothing; `x` closes the help; reopening starts at the top.
- R13: `q` with help open closes it and opens the exit confirmation (existing test keeps passing).
- R2 through the app: on the *Dyrygent* tab the rendered help lists `c` and `u`; after `]` to *Stan* it lists `Ctrl+R` and not `c`.
- The too-small screen (e.g. 50×12) with help open draws the help window, and keys still scroll or close it.
- `Context::Help`: `check_consistency` passes, and `Stack::from(Context::Help).scopes()` is only `Help`.

**Verification:** `cargo test --workspace` passes; manual run shows the window in the agent conversation, the conductor tab and a form.

---

### U5. User documentation

**Goal:** `docs/user/tui.md` describes the new help.

**Requirements:** success criteria (owner finds the keys of the current tab).

**Dependencies:** U4.

**Files:**
- Modify: `docs/user/tui.md`

**Approach:** Replace the four-section paragraph under **Keys** with the two-part description (here: navigation and actions titled with the place; everywhere: global keys in a compact block, absent in forms and the view menu; window scrolls with arrows and `PgUp`/`PgDn`, any other key closes). Keep the key table; drop "zakładka Dyrygent" wording if present.

**Test expectation:** none -- documentation only.

**Verification:** The doc names no section that no longer exists (`View`, `Task`, `Task management`, `Other`).

---

## System-Wide Impact

- **Interaction graph:** Only the TUI. `hints` (bars of the action menu, the confirmation, the form confirmation, the panel) keeps reading `help_entries`, which does not change (KTD0), so the bars are unchanged. The only text change they can see is the removed tab prefixes, which are on rows without a bar label.
- **Unchanged invariants:** `lookup`, the bindings' keys and actions, `check_consistency` rules for existing contexts, bar hints, the web interface.
- **API surface parity:** none (TUI only).

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| Tab filter hides a key that works on a tab not tagged | Only the six actions handled under the conductor/state branches in `on_key` are tagged; U1's property test checks each listed key resolves via `lookup`. |
| Section mapping disputed by the owner | KTD3 states the rule and full list; changing one action's section is a one-line edit. |
| Many existing help tests assert old section names | U2/U3 rewrite them in the same unit that changes the behavior. |

---

## Sources & References

- **Origin document:** `docs/brainstorms/2026-12-04-tui-contextual-help-window-requirements.md`
- Related code: `src/tui/keymap.rs`, `src/tui/task_app/layout.rs`, `src/tui/task_app/mod.rs`
- Learning: `docs/solutions/design-patterns/tui-modal-confirmation-keyboard-contract.md`
