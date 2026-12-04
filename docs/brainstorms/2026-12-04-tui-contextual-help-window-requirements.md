---
date: 2026-12-04
topic: tui-contextual-help-window
---

# TUI Contextual Help Window

## Summary

The TUI `?` help becomes a centered window sized to its content and scrolls when the content is too long. It lists only the keys that work at the focus and on the current tab, with no shadowed keys. The content has two parts: "here" (navigation, task actions) and a compact "everywhere" block with the global keys.

---

## Problem Frame

The help already filters keys by the key stack (layer, base, global), but the owner sees it as a "dump":

- **The same key appears twice with different meanings.** In the agent conversation the help lists two layers at once (conversation and reading), so `v`, `f`, `←`, `→` and `r` each appear twice. In a step conversation `r` appears as "show the entry source" and as "retry sending the task". Only one meaning works.
- **Keys of other tabs.** Every tab lists "zakładka Dyrygent: napisz…", "zakładka Dyrygent: cofnij decyzję", "zakładka Stan: odczytaj ponownie".
- **Weak sections.** "View" mixes cursor movement with view switching. The nine global keys (`?`, `q`, `Alt+0…4`, `D`, `F5`) take the same space as the local keys in every help. The agent conversation help has 38 rows.
- **Full-screen, left-aligned.** The window covers the whole body between the header and the bar. Keys and descriptions start at the left edge.

---

## Requirements

**Which keys the help lists**
- R1. The help lists only keys that act at the current focus: when a layer shadows a key of its base (or of another layer in the same stack), only the key that acts is listed.
- R2. Keys that act on one tab of the details only (for example the conductor chat keys, the state re-read) are listed only while that tab is shown.
- R3. The help does not check the task state: keys such as `+`/`-` (queue move) and "retry sending" stay listed wherever their context and tab allow them.
- R4. The current special cases stay: the RAW conversation view hides the expand and raw keys, and the mouse key shows its current on/off meaning.

**Structure**
- R5. The help has two parts. The upper part ("here") holds the keys of the focus place, split into a navigation section and a task actions section. Each title names the place (for example "Przebieg — nawigacja").
- R6. The lower part ("everywhere") holds the global keys in a compact block, several `key label` pairs per line, under a separator.
- R7. Where the place does not inherit global keys (forms, the view menu), the "everywhere" part is absent.
- R8. Paired keys of opposite actions share one row: `↑/↓`, `[/]`, `+/-`, `PgUp/PgDn`, `Home/End`, `←/→` where both act in the same context.
- R9. A section with no keys is not shown.

**Window**
- R10. The help is a window in the center of the screen, sized to its content, not the full body.
- R11. Inside a section the key column is right-aligned and the descriptions are left-aligned, so the two columns meet on one vertical line.
- R12. When the content is taller than the screen allows, the window takes the full available height and scrolls: arrows and `PgUp`/`PgDn` scroll, and a marker shows that there is more content above or below.
- R13. Any other key closes the help, as today; `q` still passes through to quit after closing.

**Text**
- R14. Description language stays as it is (mixed Polish and English is not changed in this work).
- R15. The new section titles and part labels are in Polish.
- R16. The "zakładka Dyrygent:" and "zakładka Stan:" prefixes are removed from descriptions, because R2 already limits those keys to their tab.

---

## Acceptance Examples

- AE1. **Covers R1.** Given the agent conversation of a task, when the operator opens help, `v`, `f`, `←`, `→` and `r` each appear once, with the conversation meaning.
- AE2. **Covers R1.** Given a step conversation, when the operator opens help, `r` appears once, as "show the entry source"; "retry sending the task" is not listed.
- AE3. **Covers R2, R16.** Given the details on the *Przebieg* tab, the help does not list `c`, `u`, `m` or `Ctrl+R`. On the *Dyrygent* tab it lists `c`, `u`, `m` without the "zakładka Dyrygent:" prefix.
- AE4. **Covers R3.** Given a task that is not queued, the help still lists `+/-`.
- AE5. **Covers R7.** Given a form has the focus, the help (if it opens) shows no "everywhere" block.
- AE6. **Covers R12, R13.** Given a terminal shorter than the help content, `↓` scrolls the help and the "more below" marker disappears at the end; any other key, for example `x`, closes the help.

---

## Success Criteria

- No help in any stack lists one key twice.
- The owner finds the keys of the current tab without reading keys of other tabs or the global keys.
- The help window shows the TUI behind it, around the window.
- A planner can implement the work without inventing the section split, the filtering rule or the overflow behavior.

---

## Scope Boundaries

- Filtering by task state (queued or not, sent or not, a decision selected or not).
- Translating descriptions to one language.
- The `? help` hint in the bottom bar and the view menu's bottom bar.
- Help in the web interface.
- Two-column layout of sections on wide screens.

---

## Key Decisions

- Filter by place and tab, not by state: it removes the duplicates and the other-tab noise with no per-action state rules to maintain.
- "Here / everywhere" split instead of a flat list of sections: the local keys come first, and the global keys stop taking equal space.
- Scroll instead of columns when the content is too tall: simpler, and it works at any width.
- Keep the language as is; only touch text where the new structure needs it (titles, redundant tab prefixes).

---

## Dependencies / Assumptions

- The key map stays the one source of truth for keys, the bar and help; the consistency check keeps passing.
- The details know which tab is shown, so the help can filter by tab (verified in concept: the current layers are already chosen by tab).

---

## Outstanding Questions

### Deferred to Planning

- [Affects R2][Technical] How a binding declares the tab it belongs to (a new tab tag on the binding, or new layers per tab).
- [Affects R1][Technical] Why the consistency check allows the step conversation `r` to shadow the details `r`, and whether the check should change or only the help filter.
- [Affects R5][Technical] Which current actions go to "navigation" and which to "task actions" (for example `Tab` focus switch, follow, filter, view menu `Esc` on a root list).
- [Affects R6][Technical] Short labels for the global keys in the compact block, since some bindings have no label today.
- [Affects R10][Technical] Minimum and maximum window width, and behavior on a very narrow terminal.
