---
title: Catalogue Main View - Plan
type: feat
date: 2026-12-26
topic: catalogue-main-view
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Catalogue Main View - Plan

## Goal Capsule

- **Objective:** In the TUI, the owner works with the catalogue in a full view, the same as Tasks, History and Automations. In the TUI and in the web, diffs show removed and added lines on red and green backgrounds, so they are easy to read.
- **Means:** Make Catalogue a TUI main view (KTD1, KTD3). Add one shared TUI diff renderer fed by marked text rows (KTD2, KTD4) and one shared web diff style (KTD6). Add a padding helper and write it down as a TUI rule for future views (KTD5).
- **Product authority:** GitHub issue #286 and the scoping dialogue of 2026-12-26. The Product Contract wins on behavior; the KTDs win on mechanism.
- **Execution profile:** one pull request, units U1 to U7 in dependency order. Rust workspace; `cargo test --workspace` is the gate.
- **Stop conditions:** stop and report if the `narsor-cli catalog` text output changes (R8), or if leaving the Catalogue view stops or restarts an approval that runs (R3).
- **Who finishes:** the implementing agent lands all units, including the docs (U7), in the same PR. No push or merge without the owner.

---

## Product Contract

Product Contract preservation: Product Contract unchanged. The two questions deferred to planning are answered by KTD2 and KTD6.

### Summary

Catalogue changes from a pop-up window to the fifth TUI main view (`Alt+5`). Its content stands one blank column and one blank row away from the frame. The acceptance question and its key options have blank rows around them. Every catalogue diff in the TUI and the web uses a red background for removed lines and a green background for added lines, from one shared component on each side.

### Problem Frame

The catalogue window today sits over the body with a 120-column cap and its own key row. The owner reads long diffs in it, but removed and added lines differ only by their `-`/`+` sign in the TUI and by text colour in the web. The text touches the frame at the top and bottom, and the question stands directly under the text. Issue #286 asks for the same full-view behaviour as the other views and for diffs that are easy to read.

### Requirements

**Catalogue as a main view**

- R1. Catalogue is a main view after Repositories: in the views part of the view menu and on `Alt+5`. It is no longer an installation item. It is listed and reachable only when the TUI has a catalogue client, as today.
- R2. The Catalogue view takes the whole body, the same as Automations and Repositories. The header shows `Catalogue`, and its keys are in the bottom bar (no key row inside the frame).
- R3. Esc and view switching behave as in Repositories. Leaving the view does not stop an approval that runs, and the view shows the same state when it opens again.
- R4. The present behaviour of the catalogue does not change: entries, questions, background reads, the check, the approval, the mouse wheel and the scroll markers.

**Shared diff look**

- R5. The TUI has one shared diff renderer: a removed line has a red background, an added line has a green background, and a context line stays as it is. Lines keep their `-`/`+` sign, so the diff is also readable without colour.
- R6. Every diff that the TUI catalogue shows uses the renderer of R5: the proposal, the restore preview, conflicts and unsent changes.
- R7. In the web, `.line-removed` and `.line-added` get a red and a green background in place of the coloured text. Every web catalogue diff uses these classes. The colours come from theme variables and stay readable in the light and dark themes.
- R8. The `narsor-cli catalog` text output does not change.

**Space between content and frame**

- R9. The content of the Catalogue view stands one blank column away from the left and right frame and one blank row away from the top and bottom frame.
- R10. In the acceptance view (an open question), the question and its key options have one blank row above and below them. They never touch the text above them or the frame.
- R11. The spacing of R9 comes from one shared TUI helper. The rule ("content never touches a frame; use the shared helper") is written down as a TUI convention for future views, in `docs/solutions/conventions/` and in the doc comment of the helper.

**Documentation**

- R12. `docs/user/tui.md` lists Catalogue as a view with `Alt+5`, and the view menu description no longer lists it as an installation item. The `docs_links` test passes.

### Acceptance Examples

- AE1. **Covers R1.** Given a TUI with a catalogue client, when the owner presses `Alt+5`, the Catalogue view opens and the header shows `Catalogue`. Given a TUI without a catalogue client, `Alt+5` does nothing and the menu does not list Catalogue.
- AE2. **Covers R3.** Given an approval that runs, when the owner switches to Tasks and back with `Alt+5`, the approval still runs and the view shows its progress.
- AE3. **Covers R5, R6.** Given a proposal with one removed and one added line, the rendered buffer has the removed row on a red background and the added row on a green background, and the context row has no background.
- AE4. **Covers R9, R10.** Given an open approval question, the rendered buffer has a blank row between the text and the question, a blank row between the key options and the bottom frame, and a blank column between the content and each side frame.

### Scope Boundaries

- Padding in Tasks, History, Automations and Repositories. They follow the rule of R11 only when they change later.
- Coloured diffs in `narsor-cli` output.
- New catalogue actions or changes to what the catalogue texts say.
- Changes to the web page layout. It is already a full page.

Considered and not built:

- A width cap for the Catalogue view. R2 asks for the whole body, like Repositories. Evidence that would change this: owners report that very wide rows are hard to read.
- A background for diff rows without colour (`NO_COLOR`). The `-`/`+` sign carries the meaning (R5). Evidence that would change this: a no-colour user cannot tell the rows apart.

#### Deferred to Follow-Up Work

- Use the padding helper of U3 in Tasks, History, Automations and Repositories when each of them changes next.
- Coloured diffs in `narsor-cli catalog diff` when the output is a terminal.

### Key Decisions

- **Catalogue is a real main view, not a body-wide window.** It matches "just like Tasks, History and Automations". Governs R1–R4. (session-settled: user-directed — chosen over a window that fills the body: the issue asks for the same behaviour as the other views)
- **The diff background applies to the TUI and the web. The `narsor-cli` text stays plain.** CLI output can go to a pipe or a file. Governs R5–R8. (session-settled: user-directed — chosen over TUI only: "the same experience while showing all diffs")
- **The padding applies only to the Catalogue view now, but it is a written TUI rule for future views.** This keeps the other views unchanged and lets new views follow the rule. Governs R9–R11. (session-settled: user-directed — chosen over padding all main views now)

### Dependencies / Assumptions

- Catalogue gets `Alt+5`. No other binding uses `Alt+5` today (verified in `src/tui/keymap.rs`: only `Alt+0…4` and `Alt+Enter` are bound).
- "Available key options at acceptance view" means the key options that the question shows in the body (for example yes or no). The bottom bar shows the keys too, as in the other views.
- The red and green backgrounds use the roles of the existing `Styles` theme. When the terminal has no colour, the `-`/`+` sign carries the meaning.

### Sources / Research

- `src/tui/task_app/catalogue.rs` — today's window (`render`, `row_style`, `LongText`, `wrap`, `window_text`, `question_of`, `sync_catalogue_dialog`, `open_catalogue`, `on_catalogue_key`).
- `src/tui/task_app/mod.rs` — `MainView`, `View`, `KeptViews`, `switch_view`, `stash_view`, `show_kept`, `reload_view`, `key_context`, `takes_whole_body`.
- `src/tui/task_app/view_menu.rs` — `MenuItem::ALL`, `FIRST_AFTER_SEPARATOR`, `open_view_menu`, `go_to_view`.
- `src/tui/keymap.rs` — `Context::Catalogue`, `Context::CatalogueConfirm`, the `Alt+digit` bindings, `hint_line`, `everywhere_label`.
- `src/tui/task_app/layout.rs` — `render_view`, `render_bar`. `src/tui/task_app/actions.rs` — `Overlay::Catalogue`. `src/tui/task_app/mouse.rs`, `src/tui/task_app/background.rs` (`is_loading`).
- `src/tui/style.rs` — `Styles::popup` (horizontal padding only), `Role::Added`, `Role::Removed`, `field_editing` (a background pattern).
- `src/cli/catalog_text.rs` — the shared catalogue texts; `with_context` writes the `-`/`+` diff rows.
- `crates/narsor-web/ui/js/ui/catalogue.js` (`File`), `crates/narsor-web/ui/styles.css` — the web diff classes.
- `docs/solutions/design-patterns/tui-row-background-from-semantic-flag-after-render-2026-10-30.md` — carry a flag, not text; paint the background after render; test with an offset area.
- `docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md` — one predicate for "Catalogue is available".
- `docs/plans/2026-12-23-2336-feat-approve-catalogue-from-laptop-plan.md` — the plan that added the catalogue window.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **Catalogue is a `MainView` and a `View` variant; the dialog state waits in a `KeptViews` slot.** `MainView::Catalogue` joins `MainView::ALL` as index 4 (`Alt+5`) and `takes_whole_body`. `View::Catalogue(Box<CatalogueDialog>)` replaces `Overlay::Catalogue`. When the owner leaves, `stash_view` puts the dialog (text, scroll, cursor, open question) into `KeptViews::catalogue`; `show_kept` gives it back or makes a new one. The catalogue state (`TaskApp::catalogue`) and its background jobs never live in the view, so a switch cannot stop an approval (R3). Catalogue has no `OpeningKind`: like Tasks, it never waits for a first read, because the dialog already shows "The state is being read…" (today's `open_catalogue`). `reload_view(Catalogue)` does what `open_catalogue` does now: sync the dialog and start a read. A kept question stays safe because that read runs `close_old_question` when its answer is back.
- KTD2. **The catalogue texts carry a line kind per row; the TUI does not find diff rows by their text.** `catalog_text` builds the texts that contain diffs (`proposal`, `unsent`, `restore`, `conflict_texts`) as rows marked with `narsor_catalog_client::LineKind` (`Same` for every row that is not a removed or added line). The existing `String` functions join those rows, so the CLI output stays byte for byte the same (R8). Rejected: classify a row by its `    - ` / `    + ` prefix. The approval output (`job_text`) and problem reasons can contain such rows, and the documented learning says a renderer must not find a meaning by its text.
- KTD3. **One predicate decides whether Catalogue is available.** A `TaskApp` method answers "this TUI has a catalogue client". The view menu filter, `go_to_view` (`Alt+5`) and `switch_view` all use it, so no path can open a view that the menu hides (AE1). The menu separator is drawn before the first item that is not a view, found in the filtered list, not at the fixed index `MainView::ALL.len()`. Without the client, the old fixed index would put the separator in the wrong row.
- KTD4. **The shared TUI diff renderer paints the background after the text is drawn.** A new module `src/tui/diff.rs` takes the visible rows with their `LineKind` and the area they were drawn in, and sets the background on each removed or added row with `Buffer::set_style`, across the content area only: from the first to the last content column inside the padding of KTD5. The padding columns stay blank with no background (R9). A wrapped row keeps the kind of its source line. The colours come from new `Styles` methods next to `Role::Removed` and `Role::Added`: a dark red and a dark green background, so the terminal's own text colour stays readable. Without colour they give no background. This follows the row-background learning (flag in the model, paint after render, offset-safe rectangles).
- KTD5. **The padding helper is a `Styles` method that adds one column and one row of padding to a frame.** It returns the block with uniform padding of 1, so `Block::inner` gives the padded content area. Its doc comment states the rule of R11. The Catalogue view uses it; `Styles::popup` and the other views stay unchanged (scope).
- KTD6. **The web backgrounds come from two new theme variables per theme.** `--line-removed-bg` and `--line-added-bg` are set in the light `:root` and in the dark `prefers-color-scheme` block of `styles.css`: a light red and a light green tint in the light theme, a dark red and a dark green tint in the dark theme. `.line-removed` and `.line-added` use them as `background` and keep `var(--text)` as the text colour, so contrast stays high in both themes.
- KTD7. **The Catalogue bar lists the labelled keys of its context, then `? help`.** `keymap::hint_line` keeps its rule (the view menu key and `? help`) for every other context. For `Context::Catalogue` and `Context::CatalogueConfirm` it lists every key that carries a label, which is what the in-frame key row showed until now. In `Context::Catalogue`, `Esc` changes from "close" to the view menu, with the label `menu`, as in Repositories (R3). `Esc` in a question still answers no.

### High-Level Technical Design

The view lifecycle after the change. The approval job belongs to `TaskApp::catalogue` and runs in the background in every state.

```mermaid
stateDiagram-v2
  [*] --> Hidden
  Hidden --> Shown: Alt+5 or menu item, client present (KTD3)
  Shown --> Kept: switch to another view (stash_view)
  Kept --> Shown: Alt+5 or menu item (show_kept + reload_view)
  Shown --> Shown: Esc opens the view menu on Catalogue
  state Shown {
    [*] --> Entries
    Entries --> Question: entry that changes something
    Question --> Entries: y, n, Esc, or the shown content changed
  }
```

The layout inside the padded Catalogue frame (top to bottom):

| Rows | Without a question | With a question |
|---|---|---|
| Top frame | title, loading marker, `▲ more` | the question heading, `▲ more` |
| Padding row | blank | blank |
| Text | scrolled text, diff rows painted (KTD4) | the text that the question is about |
| Separator row | blank | blank |
| Lower part | the entries (chooser) | the question, then the key options row (`y yes`, `n/Esc no`) |
| Padding row | blank | blank |
| Bottom frame | `▼ more` when text is below | `▼ more` when text is below |

### Assumptions

- **`▼ more` moves from the row under the text to the bottom frame, mirroring `▲ more` on the top frame.** This keeps a blank row between the text and the question at every scroll position (AE4) without one more row of height. Not taken: keep `▼ more` on its own row and add a blank row under it — it costs a text row in small terminals. Not taken: drop the marker — R4 keeps the scroll markers.
- **The bottom bar shows the labelled keys of the Catalogue contexts (KTD7).** The confirmed scope says "its keys in the bottom bar" and the in-frame key row goes away (R2). Not taken: only `Esc menu` and `? help`, as in Repositories — the `Enter`, `PgDn` and `y`/`n` keys would then be visible only in `?` help.
- **The key options row stays in the body under the question.** The confirmed scope names "its key options" in the acceptance view, and the question texts have no `y`/`n` in them. The row is `keymap::modal_hint_line(Context::CatalogueConfirm, …)`, as today.
- **The Catalogue view has no width cap.** R2 asks for the whole body. Not taken: keep the 120-column cap of the window — the view would not look like the other main views.
- **A question that is open when the owner leaves stays open when the view comes back.** R3 asks for the same state. The read that `reload_view` starts closes it only when the shown content changed (today's `close_old_question`). Not taken: close the question on leave — it loses what the owner was reading.
- **The report of the last action stays when the view comes back.** Today `open_catalogue` clears it on every open. It is cleared only when a new dialog is made. Not taken: clear it on every return — R3 asks for the same state.
- **Conflicts get no coloured rows.** `conflict_texts` shows three complete texts (`|` rows), not `-`/`+` rows. Their rows go through the renderer with the kind `Same` (R6 holds; nothing to colour). Not taken: invent a diff of the three texts — that is a new catalogue text (out of scope).
- **The theme colours.** TUI: dark red and dark green backgrounds from the 256-colour palette, close to `Role::Removed` and `Role::Added`. Web: the variables of KTD6. Not taken: the bright `Color::Red` / `Color::Green` as background — the default text colour is hard to read on them.
- **The `?` help "everywhere" block lists `Alt+5 Catalogue` only when the TUI has a catalogue client, if the help builder can use the predicate of KTD3 without a new parameter path; otherwise it lists it always.** A listed key that does nothing is harmless. The implementer picks the form that does not add plumbing.
- **The `PLACE` text ("Catalogue in the view menu") stays.** It is still true, and the scope excludes text changes.

### Sequencing

```mermaid
flowchart TB
  U1[U1 Marked catalogue text] --> U2[U2 Shared TUI diff renderer]
  U3[U3 Padding helper and rule] --> U5
  U2 --> U5[U5 Catalogue view render]
  U4[U4 Catalogue as a main view] --> U5
  U5 --> U7[U7 Documentation]
  U6[U6 Web diff backgrounds] --> U7
```

### Risks

| Risk | Mitigation |
|---|---|
| The CLI text changes when `catalog_text` moves to marked rows (R8). | The `String` functions are made from the same rows; existing `cli_catalog` tests and a U1 equality test guard the output. |
| The menu separator lands in the wrong row when Catalogue is hidden. | KTD3; U4 test without a client. |
| Tests that use `Overlay::Catalogue`, `app.overlay()` or the old `Esc closes` behaviour break. | U4 updates the helpers `open` and `opened` in `tests/integration/tui_state.rs` and every test that pressed `Esc` to close the window. |
| The diff background paints the wrong cells when the panel does not start at column 0. | U2 tests at an offset area (learning). |

---

## Implementation Units

### U1. Marked catalogue text rows

- **Goal:** The catalogue texts with diffs give each row a `LineKind`, and the CLI text stays the same.
- **Requirements:** R6, R8; KTD2.
- **Dependencies:** none.
- **Files:**
  - `src/cli/catalog_text.rs` (modify)
  - `tests/integration/cli_catalog.rs` (existing tests guard R8; no new test there)
  - `src/cli/catalog_text.rs` `#[cfg(test)]` module (new tests)
- **Approach:**
  1. Add a small marked-text type in `catalog_text`: an ordered list of rows, each a `LineKind` and a string, with a join to `String`.
  2. `with_context`, `file_text`, `item_text`, `sources` push rows into it. `with_context` marks removed and added rows; every other row is `Same`.
  3. Add marked variants of `proposal`, `unsent`, `restore` and `conflict_texts`. The existing `String` functions call them and join, so callers of the CLI do not change.
- **Patterns to follow:** the present structure of `catalog_text.rs` (one function per section).
- **Test scenarios:**
  - A proposal with one removed and one added line in a file gives exactly those two rows as `Removed` and `Added`; the file header, the `… N equal lines` row and the context rows are `Same`.
  - A context line whose own text starts with `- ` (for example a YAML list item) stays `Same`.
  - The joined marked proposal equals the `String` that `proposal` returned before the change, for the same input (guards R8).
- **Verification:** `cli_catalog` tests pass without a change to their expected texts.

### U2. Shared TUI diff renderer

- **Goal:** One TUI component paints removed rows red and added rows green, used by every catalogue diff.
- **Requirements:** R5, R6; KTD4.
- **Dependencies:** U1.
- **Files:**
  - `src/tui/diff.rs` (create; tests in its `#[cfg(test)]` module)
  - `src/tui/mod.rs` (declare the module)
  - `src/tui/style.rs` (two background methods next to `Role::Removed` / `Role::Added`)
- **Approach:**
  1. The renderer takes the rows that a frame shows, each with its `LineKind`, and the area they were drawn in. After the text is drawn, it sets the background on each removed or added row with `Buffer::set_style` across the width of the content area it is given (KTD4); the caller passes the area inside the padding.
  2. Wrapping keeps the kind: every screen row of a wrapped source line has the kind of that line.
  3. `Styles` gives a removed and an added background; with `no_color` both are the default style.
- **Patterns to follow:** `docs/solutions/design-patterns/tui-row-background-from-semantic-flag-after-render-2026-10-30.md`; `Styles::field_editing` for a background with a no-colour form.
- **Test scenarios** (render into a `TestBackend` at an area that does not start at (0, 0)):
  - A removed, a context and an added row: the removed row's cells have the removed background, the added row's cells the added background, the context row's cells no background; the text colour of each cell is unchanged.
  - A removed line that wraps over two screen rows: both rows have the removed background.
  - With `Styles::new(true)` (no colour): no row has a background, and the `-` and `+` signs are in the buffer.
- **Verification:** the unit tests pass; no cell outside the area is changed.

### U3. Padding helper and the TUI rule

- **Goal:** One helper gives a frame one blank column and one blank row around its content, and the rule is written down for future views.
- **Requirements:** R9, R11; KTD5.
- **Dependencies:** none.
- **Files:**
  - `src/tui/style.rs` (the helper, with the rule in its doc comment)
  - `docs/solutions/conventions/tui-content-never-touches-a-frame-2026-12-26.md` (create; frontmatter `module: tui`, `problem_type: convention`, `applies_when` a new or changed TUI view or window draws content in a frame)
- **Approach:**
  1. The helper adds uniform padding of 1 to a `Block`; callers take the content area from `Block::inner`.
  2. The doc comment says: content never touches a frame; use this helper for every new or changed framed view.
  3. The convention document states the rule, the helper's name, the one view that uses it now (Catalogue) and that the other main views adopt it when they change. It links the row-background learning for diff rows.
- **Test expectation:** none -- the helper has no logic of its own; U5's AE4 render test proves the spacing in the buffer.
- **Verification:** the convention document has valid frontmatter, and its links pass `docs_links` if it is linked from a checked document.

### U4. Catalogue as a main view

- **Goal:** Catalogue opens with `Alt+5` or the view menu as the fifth main view, keeps its state when left, and does not stop an approval.
- **Requirements:** R1, R2, R3, R4; KTD1, KTD3, KTD7.
- **Dependencies:** none (U5 changes the drawing).
- **Files:**
  - `src/tui/task_app/mod.rs` (`MainView`, `View`, `ViewKind`, `KeptViews`, `switch_view`, `stash_view`, `show_kept`, `reload_view`, `view_is_kept`, `main_view`, `key_context`, module docs `Alt+1…5`)
  - `src/tui/task_app/catalogue.rs` (`catalogue_dialog` reads the view; `open_catalogue` becomes the first show; `on_catalogue_key` drops its `Esc` close; the predicate of KTD3)
  - `src/tui/task_app/view_menu.rs` (`MenuItem::ALL` without `MenuItem::Catalogue`, `View(MainView::Catalogue)` after Repositories, separator by KTD3, the attention marker on the view item, `go_to_view` uses the predicate, module docs)
  - `src/tui/task_app/actions.rs` (remove `Overlay::Catalogue` and its arms)
  - `src/tui/task_app/mouse.rs` (route the wheel and clicks of `View::Catalogue` to `CatalogueDialog::on_mouse`)
  - `src/tui/task_app/layout.rs` (`render_view` arm; `render_bar` uses the KTD7 bar)
  - `src/tui/task_app/background.rs` (`is_loading` comment: "while its view is shown")
  - `src/tui/keymap.rs` (`Alt+5` → `GoToView(4)` in `Global` and `ViewMenu`, `GO_TO_CATALOGUE`, `everywhere_label`, `Esc` → `ViewMenu` with label `menu` in `Context::Catalogue`, `hint_line` per KTD7, the view-menu strings without "Catalogue" among the installation items)
  - `tests/integration/tui_state.rs` (module `task_app_catalogue`)
  - `tests/integration/tui_render.rs` (module `task_app_catalogue_render`)
- **Approach:**
  1. Add the variants and the slot of KTD1. `view_is_kept(Catalogue)` is true when the client exists, so `switch_view` shows it at once.
  2. Every place that matched `Overlay::Catalogue` now matches `View::Catalogue`. `stash_view` already clears overlays, so a quit question over the view behaves as before. `on_overlay_key` caught `Action::Help` and `Action::Quit` before it called `on_catalogue_key`; the `View::Catalogue` key arm must do the same with `keymap::lookup(dialog.context(), key)` (`help_open`, `on_quit`), as `repositories.rs` and `queues.rs` do. Otherwise `?` and `q` do nothing in the view.
  3. `key_context` returns the dialog's context while the view is shown, before the history and panel checks, the same as `repositories_context`.
  4. Update the test helpers: `open` presses `Alt+5`; tests that pressed `Esc` to close the window now press `Alt+1` or expect the view menu.
- **Patterns to follow:** Repositories (`View::Repositories`, `KeptViews::repositories`, `on_repositories_mouse`, `repositories_context`).
- **Test scenarios:**
  - Covers AE1. `tests/integration/tui_state.rs` `alt_5_opens_the_catalogue_only_with_a_client`: with a client, `Alt+5` makes `main_view()` `MainView::Catalogue` and `catalogue_dialog()` is `Some`; without a client, `Alt+5` leaves `main_view()` on Tasks and the menu items do not contain `MenuItem::View(MainView::Catalogue)`. Replaces `only_an_interface_with_a_client_lists_the_catalogue`.
  - Covers AE1. `tests/integration/tui_render.rs` `the_catalogue_view_has_its_name_in_the_header_and_its_keys_in_the_bar`: after `Alt+5`, the header row contains `Catalogue`, the bar row contains `Esc` `menu`, `Enter` and `? help`, and no row inside the frame contains `Enter choose`.
  - Covers AE2. `tests/integration/tui_state.rs` `an_approval_goes_on_while_the_owner_is_in_another_view`: hold builds, approve, wait for `Step 1`, press `Alt+1`, check `is_approving()`, press `Alt+5`; the dialog text shows the output and the only entry is "Cancel the approval". Extends `one_approval_runs_at_a_time_and_quitting_asks_before_it_stops_the_build` in place of its `Esc` + `open` steps, if that is shorter.
  - `tests/integration/tui_state.rs` `the_catalogue_view_comes_back_as_it_was_left`: move the cursor to the second entry and scroll the text, open a question, press `Alt+4` and `Alt+5`; the cursor, the scroll position and the question are the same.
  - `tests/integration/tui_state.rs` `esc_on_the_catalogue_opens_the_view_menu_on_it`: `Esc` opens the view menu with `View(MainView::Catalogue)` selected; in a question, `Esc` answers no as `n` does (the question closes, nothing changes) and the menu stays closed; `q` in the view opens the view menu on Quit, and `?` opens the help.
  - `tests/integration/tui_render.rs` `the_view_menu_separator_follows_the_views_without_a_catalogue`: without a client, the separator row is directly under `Repositories` and above `Harness`. (Extend `the_view_menu_marks_a_catalogue_that_waits_and_the_form_says_why` for the with-client case: the `!` marker is on the Catalogue view item.)
- **Verification:** every test of `task_app_catalogue` and `task_app_catalogue_render` passes; no `Overlay::Catalogue` remains.

### U5. Catalogue view render with padding and diff colours

- **Goal:** The Catalogue view draws over the whole body in a padded frame, with diff rows painted by the shared renderer and blank rows around the question.
- **Requirements:** R2, R5, R6, R9, R10; KTD2, KTD4, KTD5.
- **Dependencies:** U1, U2, U3, U4.
- **Files:**
  - `src/tui/task_app/catalogue.rs` (`render`, `LongText`, `wrap` callers, `window_text`, `question_of`, `CatalogueDialog::ask`; remove `MAX_WIDTH` and the window's bottom key row, the one that shows `Enter choose`; the key options row under an open question stays, as the Assumptions state)
  - `tests/integration/tui_render.rs` (module `task_app_catalogue_render`, plus a buffer helper that keeps cell styles)
- **Approach:**
  1. `window_text` and `question_of` build marked rows: their own sentences and the job output as `Same`, the diff texts from U1's marked variants.
  2. `LongText` keeps the kind per wrapped row. `CatalogueDialog::text()` still returns the joined text, so the existing tests that read it keep working.
  3. `render` draws a panel with the U3 helper over the whole area, then the layout of the High-Level Technical Design table, then calls the U2 renderer for the visible text rows.
  4. `row_style` stays for headings and warnings; it no longer decides anything about diff rows.
- **Patterns to follow:** `repositories::render` (whole-body panel); the row-background learning for the paint step.
- **Test scenarios** (a draw helper that returns the `Buffer`, not only the symbols):
  - Covers AE3. `the_diff_rows_of_a_proposal_are_red_and_green`: approve a filled folder, change one line of a workflow file, open the view; the row that starts with `- ` plus the old line has the removed background, the `+` row the added background, a context row of the same file no background, and the padding cells left and right of the removed row have no background.
  - Covers AE4. `an_open_question_stands_apart_from_the_text_and_the_frame`: open the Approve question at 80×24; the row above the question row is blank inside the frame, the row under the key options row is blank and the next row is the bottom frame, and in every content row the column after the left frame and the column before the right frame are blank.
  - `the_owner_can_read_everything_before_the_answer_in_a_small_terminal` (existing) still passes with the updated expectations: `Enter` is now found in the bar, ` y ` and `n/Esc no` in the body, `▼ more` on the bottom frame.
- **Verification:** the render tests pass at 80×24 and at a wide size; `tui_english_sweep` passes for the view and its question.

### U6. Web diff backgrounds

- **Goal:** In the web, removed and added lines have a red and a green background, readable in both themes.
- **Requirements:** R7; KTD6.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-web/ui/styles.css` (variables in both `:root` blocks; `.line-removed`, `.line-added`)
  - `crates/narsor-web/ui/js/ui/catalogue.js` (only if the background must cover the whole row; see Approach)
  - `tests/integration/web_ui.rs` (new test)
- **Approach:**
  1. Add `--line-removed-bg` and `--line-added-bg` to the light and the dark theme.
  2. `.line-removed` and `.line-added` set `background` from them and `color: var(--text)`.
  3. Every web catalogue diff already uses `File` in `catalogue.js` (proposal, restore, unsent); conflicts show complete texts and need nothing. Whether the row background reaches the full width of the `<pre>` is decided at implementation by viewing the page; it must not add blank rows.
- **Test scenarios:**
  - `tests/integration/web_ui.rs` `the_diff_lines_have_a_red_and_a_green_background`: the served `/ui/styles.css` has a `.line-removed` rule with `background: var(--line-removed-bg)` and a `.line-added` rule with `background: var(--line-added-bg)`, and each variable is defined twice (light and dark theme).
- **Verification:** the test passes; a look at the catalogue page in a light and a dark browser theme shows readable rows.

### U7. Documentation

- **Goal:** The user documentation describes Catalogue as the fifth view.
- **Requirements:** R12; R11 (link to the convention).
- **Dependencies:** U4, U5, U6.
- **Files:**
  - `docs/user/tui.md`
  - `docs/user/web.md` (only if it describes the colours of the differences; today it does not, so no change is expected)
- **Approach:**
  1. Views table: add `| *Catalogue* | `Alt+5` | What of your catalogue folder waits for an approval, and the approval. See [The catalogue](#the-catalogue). |`; the row is there only with a catalogue client.
  2. View menu sentence: list *Harness*, *Limit*, *Help* and *Quit* as the other items; Catalogue is among the views.
  3. "Bar" bullet: the Catalogue view shows its keys there.
  4. "The catalogue" section: "*Catalogue* (view menu)" becomes "The *Catalogue* view (`Alt+5`)"; "The window" becomes "The view"; "close the window" becomes "leave the view"; removed lines have a red background and added lines a green background, and each keeps its `-` / `+` sign. Add: leaving the view does not stop an approval.
  5. Follow `docs/dev/writing-docs.md`: one place per topic, update every old description.
- **Test expectation:** `docs_links` passes (`tests/integration/docs_links.rs`).
- **Verification:** no remaining text in `docs/user/` calls Catalogue a window or an installation item of the view menu.

---

## Verification Contract

| Gate | Command | Proves |
|---|---|---|
| Workspace tests | `cargo test --workspace --locked` | every unit's tests, `cli_catalog` (R8) and `docs_links` |
| Integration subset during work | `cargo test --test integration -- task_app_catalogue cli_catalog web_ui docs_links tui_english_sweep` | U1, U4, U5, U6, U7 scenarios |
| Unit tests during work | `cargo test -p narsor --lib tui::diff cli::catalog_text` | U1, U2 |
| Build of all binaries | `cargo build --workspace --bins` | CLI, TUI and web compile together |

`#[ignore]`d tests (real Kubernetes, real `claude`) are not needed for this change.

---

## Definition of Done

- AE1 to AE4 are covered by passing tests named in U4 and U5; the web background test of U6 passes.
- The `narsor-cli catalog` output is unchanged: the `cli_catalog` tests pass without a change to their expected texts.
- No `Overlay::Catalogue`, `MenuItem::Catalogue` or `MAX_WIDTH` of the old window remains; no diff row is found by its text in the TUI.
- The padding helper has the rule in its doc comment, and `docs/solutions/conventions/tui-content-never-touches-a-frame-2026-12-26.md` exists.
- `docs/user/tui.md` is updated as in U7, and `docs_links` passes.
- `cargo test --workspace` passes.
- No dead code from abandoned approaches remains in the diff.
