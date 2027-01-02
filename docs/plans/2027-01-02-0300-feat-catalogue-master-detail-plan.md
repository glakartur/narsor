---
title: Catalogue View Master-Detail Layout - Plan
type: feat
date: 2027-01-02
topic: catalogue-master-detail
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Catalogue View Master-Detail Layout - Plan

## Goal Capsule

- **Objective:** The owner sees the configuration and the state of each catalog set, and of their own catalogue, in one place. From that place they can approve or check one set without changing the others. This applies in the TUI and in the web UI.
- **Product authority:** GitHub issue #321 and the scope the owner confirmed on 2027-01-02. Issue #322 (the set editor behind `N` and `E`) is separate and not active scope.
- **Means:** one per-source view in `narsor-catalog-client` that the TUI and the web page both draw (KTD1, KTD2), a selection-based limit for per-set approval (KTD3), and a scoped check with a per-source record (KTD4, KTD5).
- **Stop conditions:** stop and ask when the overview JSON would need a removed or renamed field, or when a per-set approval would need a new blocker rule. Both are outside the confirmed scope.
- **Execution profile:** one pull request. No project rule asks for a split, and no part must reach production before the rest.
- **Who finishes:** the implementing agent carries U1–U8 to a passing `cargo test --workspace`, the Node UI tests and `docs_links`; a person reviews the pull request.
- **Open blockers:** none.

## Product Contract

### Summary

The Catalogue view gets three panels: **Sets** (master), **Details**, and **Actions**. The layout is the same in the TUI and the web UI. Enter on a set limits the Actions panel to that set, with a new "Approve <set>" and "Check <set> for new versions". The web page `#/catalog-sets` is merged into `#/catalogue`.

### Problem Frame

Today the TUI view is one long text with a list of entries under it. While an approval runs, its output replaces the whole text. In the web UI, `#/catalogue` is one column of cards, and the sets are on a separate read-only page. The owner cannot see the configuration and the state of one set together, and cannot act on one set without excluding all the others by hand with the `[x]/[ ]` choices.

### Layout

```text
┌ Sets ────────┬ Details ─────────────────────────────┐
│ > local  ✓   │ configuration and state of the        │
│   set-a  ↑   │ selected set                          │
│   set-b  !   │ — or the state of the operation       │
│              │   while the Actions panel has focus   │
├ Actions ─────┴───────────────────────────────────────┤
│ all actions, or only those of the set after Enter     │
└──────────────────────────────────────────────────────┘
```

### Key Decisions

- **Per-set approval uses the existing selection.** "Approve <set>" is an approval whose selection takes only that source. The result is still one new version of the whole catalogue. The other sources keep their approved version. Governs R10. (session-settled: user-approved — chosen over approval only per set, and over approval only for the whole catalogue: it reuses `Selection` and keeps today's `[x]/[ ]` flow.)
- **Per-set check is in this work.** The check engine gets a source filter and keeps the last check for each source. Governs R11, R12. (session-settled: user-directed — chosen over a follow-up issue.)
- **Approval stays on the owner's computer.** The web page in `passthrough` mode is read only. The approval runs git and the owner's scripts where `narsor-web` runs, so it must not run on a host next to the server. Governs R15. (session-settled: user-approved — chosen over an empty page and over a panel of unavailable actions.)

### Requirements

**Sets panel (master)**

- R1. The Sets panel lists `local` (the owner's own catalogue) as the first row, then each set of `catalog-sets.yaml` in file order.
- R2. Each row has one short state mark. The order of priority is: conflict, then needs attention, then new version, then up to date. "Needs attention" covers: a consent is missing, a secret needs a value, the registration has a problem, or the last check of the set has a problem.
- R3. A set that is in the approved catalogue but no longer in `catalog-sets.yaml` is listed too, so the owner sees what an approval removes.

**Details panel**

- R4. For a set, the Details panel shows its configuration: repository, ref (or "the default branch"), set file, the names of its credentials and fetch secret, and its local-file mappings. For `local`, it shows the folder and the instance address.
- R5. The Details panel shows the state of the selected source: the approved commit, a new commit or changed items, conflicts, the secrets that need a value, the missing consents, registration problems, and the time and problems of its last check.
- R6. The Details panel shows no secret value. It shows only secret names.
- R7. While an operation runs or has a report, and the Actions panel has focus, the Details panel shows the step, the output and the result of the operation. This is the content that fills the whole view today. The differences use the shared diff component (#286).

**Actions panel**

- R8. Without a limit, the Actions panel lists every action that the view has today, in today's order. This includes Approve with the `[x]/[ ]` choices. No action is lost.
- R9. Enter on a set limits the Actions panel to that set, and the panel title names the set. Esc removes the limit. The limited panel lists the set's own actions first: take or leave the set, consent to fetch it, consent to its scripts, resolve the conflicts of its items. Then it lists "Approve <set>" and "Check <set> for new versions". For `local`, the own actions are the own-folder actions (resolve, merge, download, create an example).
- R10. "Approve <set>" approves only that source, with the same confirmation, blockers and needed consents as today's Approve for that selection.
- R11. "Check <set> for new versions" fetches only that set and reads no tool versions. "Check local for new versions" fetches no set and reads only the new versions of the tools and base images.
- R12. Each source keeps the time and the problems of its own last check. The whole-catalogue check and the background check still check everything, and they update every source.

**TUI**

- R13. Focus moves between the three panels with the same keys as in the Tasks view. The keys `N` and `E` are reserved in the view (issue #322) and do nothing else.
- R14. The view follows the shared rules of #286: full window, space between the frame and the content, and the shared diff component.

**Web UI**

- R15. In `server` mode, the Catalogue page has the same three parts, content and actions as the TUI. In `passthrough` mode, it shows Sets and Details from the approved catalogue (repository, ref and commit for each set). It shows no Actions panel and has a note that approval runs in `narsor-web` or the TUI on the owner's computer.
- R16. `#/catalog-sets` redirects to `#/catalogue`. The separate Catalog sets page and its menu entry are removed.

**Documentation**

- R17. `docs/user/tui.md`, `docs/user/web.md` and `docs/user/catalogue.md` describe the new layout, the per-set approval and the per-set check. No description of the old layout or of the Catalog sets page remains. The `docs_links` test passes.

### Acceptance Examples

- AE1. **Covers R2.** Given `set-a` has a new commit and a missing fetch consent, when the view opens, then the row of `set-a` shows "needs attention", not "new version".
- AE2. **Covers R9, R10.** Given `local` and `set-a` both have changes, when the owner presses Enter on `set-a` and chooses "Approve set-a" and confirms, then the new active version has the changes of `set-a`, and the items of `local` stay as they were approved.
- AE3. **Covers R9.** Given the Actions panel is limited to `set-a`, when the owner presses Esc, then the panel lists all actions again and its title names no set.
- AE4. **Covers R11, R12.** Given two sets, when the owner runs "Check set-b for new versions", then only `set-b` is fetched, the last-check time of `set-b` changes, and the time of `set-a` does not change.
- AE5. **Covers R7.** Given an approval runs, when the owner moves the focus to the Actions panel, then the Details panel shows its step and output. When the owner moves the focus back to Sets, the Details panel shows the selected set again.
- AE6. **Covers R15, R16.** Given `narsor-web` in `passthrough` mode, when a browser opens `#/catalog-sets`, then it lands on `#/catalogue`, which shows the sets of the approved catalogue with their commits and no Actions panel.
- AE7. **Covers R6.** Given a set with a credential that has a value, when its details are shown, then only the credential name is shown.

### Scope Boundaries

- The set editor (`N` new set, `E` edit set) is issue #322.
- Approval in `passthrough` mode stays out of scope. It would run git and scripts on the server host.
- CLI: no new `--set` option on `narsor-cli catalog check`. `narsor-cli catalog approve --without` already covers per-set approval.
- The background check stays a whole-catalogue check.
- Per-runtime choices for new tool versions ("new versions for <runtime>", "Skip these versions") stay in the unlimited Actions panel. They are not bound to a set.

### Dependencies / Assumptions

- The catalogue overview has no per-set configuration today (`crates/narsor-catalog-client/src/overview.rs`, `Overview`). A per-source view is added as a new field. The JSON of `/gateway/v1/catalog` changes only by adding fields.
- "Approve <set>" also leaves out the new tool versions. It takes only the set's source.
- A conflict in the owner's folder still blocks "Approve <set>" when today's engine blocks that selection. This work does not change the blockers.
- The per-source last check is local client state of the owner's computer. It is not sent to the server.

### Outstanding Questions

**Deferred to Planning**

- The exact TUI key for each focus move: reuse the Tasks-view bindings in `src/tui/keymap.rs`.
- How to migrate the local state from one `last_check` to a last check for each source: keep reading the old shape.
- The mark glyphs and their colours in the TUI and the web UI: follow the existing style roles.

### Sources / Research

- `src/tui/task_app/catalogue.rs`: today's TUI view, its entries (`entries`, `proposal_entries`) and jobs.
- `crates/narsor-web/ui/js/ui/catalogue.js`, `crates/narsor-web/ui/js/ui/sets.js`, `crates/narsor-web/ui/js/catalogue.js`: the web pages and the store.
- `crates/narsor-catalog-client/src/client.rs` (`check`, `approve`) and `crates/narsor-catalog-client/src/choice.rs` (`Selection`).
- `crates/narsor-model/src/domain/catalog_set.rs` (`RegisteredSet`): the registration fields.
- `crates/narsor-web/src/main.rs`: the approval service exists only in `server` mode.
- `docs/solutions/conventions/tui-content-never-touches-a-frame-2026-12-26.md`.
- `docs/plans/2026-12-26-0151-feat-catalogue-main-view-plan.md`: the plan of today's view.

Product Contract preservation: Product Contract unchanged.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **One per-source view, built in `narsor-catalog-client`.** `Overview` gets a new field `sources` with one `SourceView` per row of the Sets panel: `local`, then each set of `catalog-sets.yaml` in file order, then each approved set that is no longer registered (R1, R3). Each entry carries its configuration (R4), its state (R5), its last check (R12) and its mark (R2). The TUI and `narsor-web` draw this view and compute nothing of their own. Reason: the mark and the "needs attention" reasons are one predicate, and two copies would drift (`docs/solutions/design-patterns/offer-and-consumer-must-share-one-predicate-comment-after-loss-2026-11-22.md`). The JSON of `/gateway/v1/catalog` only gains fields, because `OverviewView` flattens `Overview` (`crates/narsor-web/src/catalog.rs`).
- KTD2. **The per-source state does not depend on the owner's selection.** Today `Proposal.sources` compares the active version with the draft of the selection, so a source left out shows no changes (`crates/narsor-catalog-client/src/differences.rs`, `compare`). `refresh` therefore compares the active version once more with a composition that takes every source and no upstream change, and builds `SourceView` from that comparison. When the selection already takes every source and no upstream change, it reuses the draft it has. `Facts::read` needs a staged tree, so the extra comparison stages too; `refresh` runs it before the draft of the selection, and `approve` drafts again on its own, so the approval never uses this tree.
- KTD3. **The limit of the Actions panel is a selection.** `Selection::only(choice, overview)` (new, public) leaves out every other source and every upstream change. While the panel is limited to a set, the client reads the overview for that selection, and the Approve entry becomes "Approve <set>" with today's question, blockers, needed consents and proposal id (R10). The owner's own `[x]/[ ]` selection is kept apart and comes back on Esc. The take row of the limited panel changes the owner's selection, not the limit. Rejected: a second "approve one set" path in the client, because `approve` already takes any `Selection` and applies the blockers to it. The web page does not rebuild this selection in JavaScript: it sends `only=<choice>` and the gateway calls `Selection::only` (KTD12), so both clients use one rule.
- KTD4. **The check takes a scope.** `CheckScope` is `All`, `Own` or `Set(prefix)`. `check_scope(scope, prompts)` is new; `check(prompts)` stays and means `All`, so `narsor-cli` and the background check do not change (R12). `Own` reads upstream versions for every kept runtime and fetches no set. `Set(prefix)` fetches only that set and reads no upstream version (R11). A set that is not registered, or has a registration problem, is refused with the registration problem as the reason.
- KTD5. **A per-source record next to the old one.** `InstanceState` gets `checks: BTreeMap<String, LastCheckState>`, keyed `own` or `set:<prefix>`. `last_check` stays the record of the last whole check: `is_due` and `Overview.last_check` still read it, so a per-set check does not delay the background check. A whole check writes `last_check` and an entry for `own` and for each registered set, and removes entries of sets that are no longer registered. A scoped check writes only its own entry. When a source has no entry but `last_check` exists (a state file of the previous version), its view takes the time of `last_check` and the problems that name it: problems that start with `the catalog set '<prefix>'` go to that set, the rest go to `local`. `InstanceState` is `#[serde(default)]` without `deny_unknown_fields`, so an older client still reads the new file (see `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`).
- KTD6. **The check keeps problems by source.** `fetch_sets` gives its problems by prefix. Problems of `catalog-sets.yaml` itself and problems of the upstream read belong to `own`. The whole list still goes to `last_check.problems` in today's text and order, so `narsor-cli catalog status` and the web "last check" line do not change.
- KTD7. **Conflicts belong to `local`.** `Overview.conflicts` are merge conflicts of files in the owner's folder (`client.rs`, `conflicts`). So the conflict mark and the "Resolve" actions are on the `local` row and in the limited panel of `local`. The limited panel of a set lists "Resolve" only for a conflict whose item belongs to that set (R9), which today does not occur. A conflict still blocks "Approve <set>" when today's `draft::blockers` blocks that selection.
- KTD8. **Secrets name their sources.** `SecretNeed` gets an additive field `sources: Vec<Choice>`, the sources of the items that name the secret. The Details panel lists the secret names of the selected source from it. No value is read or sent (R6).
- KTD9. **TUI focus reuses the Tasks and History keys.** `Tab` and `Shift+Tab` move the focus Sets → Details → Actions → Sets and back, as in History and the Tasks answer panel. `Enter` on a set limits the Actions panel and moves the focus there, as `Enter` opens a task. `Esc` in Details goes back to Sets. `Esc` in the Actions panel removes the limit; without a limit it goes back to Sets. `Esc` in Sets opens the view menu, as today. The limit stays on its set while the owner moves the selection in Sets: Details follows the selection, and the Actions title keeps naming the limited set. `Enter` on another set moves the limit to that set. Three key contexts replace `Context::Catalogue`: `CatalogueSets`, `CatalogueDetails` and `CatalogueActions`; `CatalogueConfirm` stays. Because `on_view_keys` takes `Action::ViewMenu` before the view, only `CatalogueSets` binds `Esc` to `ViewMenu`. No catalogue view context binds `n`, `N`, `e` or `E` (R13). `CatalogueConfirm` keeps `n` for "no".
- KTD10. **What the Details panel shows.** With the focus in Sets or Details: the `SourceView` of the selected row. With the focus in the Actions panel: the operation (a failure, the job step and output, or the report), when there is one (R7); otherwise the text of today's view for the current read (header, conflicts, proposal with its diff, blockers, check text), so that the owner sees what Approve or "Approve <set>" takes. The diff rows keep `src/tui/diff.rs` (R14).
- KTD11. **The web page detects the mode as today.** A `404` on `/gateway/v1/catalog` sets `catalogue.off` (`crates/narsor-web/ui/js/catalogue.js`, `readCatalogue`). With `off`, the page reads `GET /control/v1/catalogue` and builds the Sets rows from `active.content.sets` (R15). No new mode flag is added.
- KTD12. **The web check and the web limit are query parameters.** `POST /gateway/v1/catalog/check?source=own|<choice>` runs a scoped check; without `source` it checks everything, as today. `GET /gateway/v1/catalog?only=<choice>` and `POST /gateway/v1/catalog/approve` with `only` build the selection with `Selection::only` (KTD3); `only` and `without` together are a `400`. The values use the text form of `Choice`, as `?without=` does. Without the new parameters every route behaves as today.

### High-Level Technical Design

Data flow. Both clients draw one view; only the check and the limit call new client code.

```mermaid
flowchart TB
  state["state.json<br/>last_check + checks (KTD5)"] --> refresh
  folder["owner's folder<br/>catalog-sets.yaml"] --> refresh
  active["active version"] --> refresh
  refresh["CatalogueClient::refresh(selection)"] --> overview["Overview<br/>+ sources: Vec&lt;SourceView&gt; (KTD1, KTD2)"]
  overview --> tui["TUI Catalogue view<br/>Sets / Details / Actions"]
  overview --> web["narsor-web #/catalogue<br/>server mode"]
  tui -- "Check set-b" --> scoped["check_scope(Set(set-b)) (KTD4)"]
  web -- "POST /check?source=set-b (KTD12)" --> scoped
  scoped --> state
  bg["background check / narsor-cli check"] -- "check() = All" --> state
```

Focus and limit in the TUI (KTD3, KTD9).

```mermaid
stateDiagram-v2
  [*] --> Sets
  Sets --> Details: Tab
  Details --> Actions: Tab
  Actions --> Sets: Tab
  Sets --> Actions: Shift+Tab
  Details --> Sets: Shift+Tab / Esc
  Actions --> Details: Shift+Tab
  Sets --> ActionsLimited: Enter on a set
  ActionsLimited --> Actions: Esc (limit removed)
  Actions --> Sets: Esc (no limit)
  Sets --> ViewMenu: Esc
```

Mark of a row (R2), computed once in `narsor-catalog-client`:

| Check, in order | Mark | TUI glyph and role |
| --- | --- | --- |
| an open conflict in the source (only `local`, KTD7) | conflict | `✖` Problem |
| a missing consent, a secret that needs a value, a registration problem, a set never fetched, or a problem of its last check | needs attention | `!` Attention |
| a new commit or changed items in the all-sources comparison (KTD2) | new version | `↑` Live |
| none of the above | up to date | `✓` Done |

### Assumptions

- **The per-source last check lives in `state.json` as a new map, and the old `last_check` stays.** Not taken: replacing `last_check` with the map, because `is_due`, `narsor-cli catalog status` and the web "last check" line read it, and an older client would lose its record. Not taken: a separate file, because `StateStore::update` already locks `state.json`.
- **"Approve <set>" and the limited panel are one selection (KTD3).** Not taken: a separate read only for the question, because the Details panel would then show one proposal and the question another.
- **The Actions-focus Details panel shows today's view text when no operation exists (KTD10).** The scope says what Details shows while an operation runs; it does not say what it shows without one. Not taken: keeping the selected source, because then no panel would show the images, upstream versions and blockers that Approve takes.
- **"Check local" reads upstream versions for every kept runtime, set runtimes included.** R11 says it reads "only the new versions of the tools and base images", and the Scope Boundaries keep per-runtime tool choices unbound to a set. Not taken: only the own runtimes, because a set runtime's tool versions would then have no scoped check at all.
- **A set that was never fetched is "needs attention".** It blocks its approval (`draft.rs`, `never_fetched`). Not taken: "new version", because there is nothing fetched to approve.
- **An approved set that is no longer registered shows "new version" when an approval would remove it,** and its Details say that an approval removes it. Its configuration comes from the registration of the active version.
- **Conflicts belong to `local` (KTD7).** The limited panel of a set lists a "Resolve" entry for each conflict whose item belongs to that set, as R9 asks. Today every conflict is a file of the owner's folder, so in practice these entries appear only in the limited panel of `local`.
- **`N` and `E` are unbound, not bound to a no-op action.** The key map check (`check_consistency`) and the help stay clean, and #322 binds them later.
- **Narrow TUI windows.** At 100 columns or more, Sets (28 columns) and Details stand side by side above the Actions panel, as `layout::areas_of` splits the Tasks view. Below 100 columns, the upper area shows Sets while Sets has the focus and Details otherwise. The Actions panel stays at the bottom with today's height rule (preferred height, at most half).
- **Web limit control.** A click on a row selects it. `Enter` on a focused row, or the button "Only <set>" in the Actions panel head, limits the panel; `Esc` or the button "All actions" removes it. The web has no focus cycle of its own.
- **Web layout.** Sets and Details reuse `.panes`, `.pane`, `.pane-head`, `.list-pane` and `.details-pane`; the Actions panel is a new pane under them. Narrow screens reuse the `.details-open` pattern. The web diff stays the `Sources`/`Item`/`File` component of `ui/catalogue.js`.
- **Passthrough `local` row.** It shows the instance and the active version (today's `VersionOnly` content).

### Scope Boundaries (planning)

Considered and not built:

- A cache of the all-sources comparison between reads (KTD2). The catalogue is at most `MAX_CATALOGUE_BYTES` and the read is local. Build it only if a measured read becomes slow.
- A migration that rewrites old `state.json` files. The fallback in KTD5 reads them, and the next whole check writes the new map.
- A lock against a scoped and a whole check at the same time. `run_check` already takes the job lock through `begin()`, so a second check is refused as `Busy`.

### Deferred to Follow-Up Work

- The set editor `N`/`E` (#322).
- A `--set` option on `narsor-cli catalog check`.
- A per-set background check.
- Per-runtime tool-version choices in the limited panel.
- The frame rule of #286 for Tasks, History, Automations and Repositories.

### Risks

| Risk | Mitigation |
| --- | --- |
| The per-source differences repeat diff text that `Proposal.sources` also carries. | The catalogue is at most `MAX_CATALOGUE_BYTES`, and the page polls every 60 s from the owner's own computer. Accept the size; revisit only if a read becomes slow. |
| The proposal of a limited read is approved after the owner changed the limit. | `approve` already refuses a proposal id that does not match (`Error::Changed`). U5 keeps that path. |
| Old problem strings are attributed by their text prefix (KTD5). | Only for state files of the previous version, and only until the next whole check. |
| Removing the Catalog sets page breaks bookmarks. | `#/catalog-sets` redirects (R16), like `#/queues`. |

### System-Wide Impact

- `narsor-cli` behaviour does not change. It reads `Overview` and `check()` as today.
- `narsor-web` in `passthrough` mode adds no route and no write (`the_passthrough_mode_has_no_catalogue_route_and_passes_no_write_on` stays true).
- The TUI key map loses `Context::Catalogue` and gains three contexts; the help and the bar follow from the table.

---

## Implementation Units

### U1. Scoped check and per-source record

- **Goal:** the check can run for `own` or for one set, and each source keeps the time and problems of its last check.
- **Requirements:** R11, R12; AE4.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-catalog-client/src/client.rs` (`check`, `check_if_due`, `run_check`, `fetch_sets`, `read_upstream`, `last_check_view`)
  - `crates/narsor-catalog-client/src/state.rs` (`InstanceState`, `LastCheckState`)
  - `crates/narsor-catalog-client/src/lib.rs` (export `CheckScope`)
  - Tests: `tests/integration/catalogue_images.rs`, `crates/narsor-catalog-client/src/state.rs` (unit tests)
- **Approach:**
  1. Add `CheckScope` and `check_scope` (KTD4). `check` calls it with `All`.
  2. Give `fetch_sets` a filter and a result by source (KTD6).
  3. Skip `read_upstream` for `Set(_)`; skip `fetch_sets` for `Own`.
  4. Write `last_check` only for `All`; write `checks` per KTD5.
- **Patterns to follow:** the `LocalFetcher` fetch counter and the `Engine.checked` record in `tests/integration/catalogue_approval.rs`.
- **Test scenarios:**
  - `catalogue_images.rs` — `a_check_of_one_set_fetches_only_that_set_and_moves_only_its_time`. Covers AE4. Two consented sets; `check_scope(Set("set-b"))`; asserts one fetch of `set-b`, none of `set-a`, no upstream read, the `set-b` entry time is newer, the `set-a` entry and `last_check` are unchanged.
  - `catalogue_images.rs` — `a_check_of_the_own_catalogue_reads_tool_versions_and_fetches_no_set`. Asserts no fetch, one upstream read, only the `own` entry changes.
  - `catalogue_images.rs` — `a_whole_check_records_every_source_and_keeps_the_old_record`. Asserts `last_check` is written with today's problem text, and entries exist for `own` and each registered set; a set's fetch problem is in its own entry and not in `own`.
  - `catalogue_images.rs` — `a_check_of_an_unregistered_set_is_refused`. Asserts the refusal names the set and nothing is fetched.
  - `state.rs` — extend `a_state_file_of_the_previous_version_loads_and_writes_the_same_keys` with a file that has only `last_check`: it loads, and the per-source view of `set-a` gets its time and only the problem that names `set-a`.
- **Verification:** the scenarios pass; `an_automatic_check_is_due_once_per_interval` still passes unchanged.

### U2. Per-source view in the overview

- **Goal:** `Overview.sources` gives every row of the Sets panel with its configuration, state, last check and mark.
- **Requirements:** R1–R6, R12; AE1, AE7.
- **Dependencies:** U1.
- **Files:**
  - `crates/narsor-catalog-client/src/overview.rs` (`SourceView`, `SourceConfig`, `SourceMark`, `Overview.sources`)
  - `crates/narsor-catalog-client/src/client.rs` (`refresh`)
  - `crates/narsor-catalog-client/src/draft.rs` and `compose.rs` (the all-sources comparison, KTD2)
  - `crates/narsor-catalog-client/src/secrets.rs` (`SecretNeed.sources`, KTD8)
  - `crates/narsor-catalog-client/src/choice.rs` (`Selection::only`, KTD3)
  - `crates/narsor-catalog-client/src/lib.rs` (exports)
  - Tests: `tests/integration/catalogue_approval.rs`, `crates/narsor-catalog-client/src/choice.rs` (unit test)
- **Approach:**
  1. Order the rows: `local`, the folder's registrations in file order, then prefixes only in the active version (R1, R3).
  2. `SourceConfig` for a set: repository, ref (none = the default branch), file, credential names, fetch-secret name, local-file mappings, from `RegisteredSet`. For `local`: folder and address.
  3. State from the all-sources comparison: approved commit, new commit, changed items with their differences; from the full draft: waiting consents whose `source` is the row, secrets by `SecretNeed.sources`, problems by `ProblemView.source`, never fetched; conflicts for `local` (KTD7).
  4. `last_check` from `checks` with the fallback of KTD5.
  5. The mark by the table in the High-Level Technical Design.
- **Patterns to follow:** `SourceDifferences` and `Shown` for every text the page shows; `#[serde(skip_serializing_if = "Vec::is_empty")]` as the other optional `Overview` fields.
- **Test scenarios:**
  - `catalogue_approval.rs` — `a_set_with_a_new_commit_and_a_missing_consent_needs_attention`. Covers AE1. Registers `set-a` with a new fetched commit and no fetch consent; asserts the `set-a` row has mark `needs_attention` and lists the missing consent.
  - `catalogue_approval.rs` — `the_sets_panel_lists_local_then_the_file_order_then_removed_sets`. Folder registers `set-b`, `set-a`; the active version also has `set-c`; asserts the order `own`, `set-b`, `set-a`, `set-c`, and `set-c` is not registered and has mark `new_version`.
  - `catalogue_approval.rs` — `a_left_out_source_still_shows_its_changes`. Selection without `own`; asserts the `own` row still lists its changed items and mark `new_version`.
  - `catalogue_approval.rs` — `the_details_of_a_set_name_its_credentials_and_never_a_value`. Covers AE7. A set with a credential and a fetch secret that have values in the owner's secret store; asserts the names are in the JSON of the overview and the values are nowhere in it.
  - `catalogue_approval.rs` — `a_conflict_marks_only_the_own_catalogue`. Asserts `own` has mark `conflict` and a set with a new commit has `new_version`.
  - `choice.rs` — `only_one_source_leaves_out_every_other_source_and_every_upstream_change`. Asserts `includes` is true only for the kept choice.
- **Verification:** the scenarios pass; today's `overview` JSON fields are byte-identical for a fixture without sets, apart from the new `sources` key.

### U3. Web gateway: scoped check

- **Goal:** the web page can run "Check <set>" and "Check local", and read and approve one set, in `server` mode.
- **Requirements:** R11, R15.
- **Dependencies:** U1.
- **Files:**
  - `crates/narsor-web/src/catalog.rs` (`check` handler and a `CheckQuery`; `only` on `OverviewQuery` and on the approve request; the module's route table comment)
  - Tests: `tests/integration/web_ui.rs`
- **Approach:** parse `source` and `only` as `Choice` text (`own` or a set); any other choice is a `400` with the reason (KTD12). Without them the handlers behave as today.
- **Patterns to follow:** `OverviewQuery` and its `QueryRejection` handling.
- **Test scenarios:**
  - `web_ui.rs` — `a_check_of_one_set_from_the_page_fetches_only_that_set`. `POST /gateway/v1/catalog/check?source=set-b`; asserts one fetch of `set-b` and the `set-b` last-check time in the next overview.
  - `web_ui.rs` — `a_check_for_a_runtime_is_refused`. `?source=runtime-runner`; asserts `400` and nothing is fetched.
  - `web_ui.rs` — `a_limited_read_takes_no_new_tool_version`. With an upstream change waiting, `GET ?only=set-a`; asserts the proposal takes no upstream change and has the same id as `refresh(Selection::only(set-a))`.
- **Verification:** `catalogue_routes()` and the passthrough test still pass.

### U4. TUI: three panels, focus and Details

- **Goal:** the Catalogue view has the Sets, Details and Actions panels, and the focus moves between them with the Tasks-view keys.
- **Requirements:** R1, R2, R4–R8, R13, R14; AE5.
- **Dependencies:** U2.
- **Files:**
  - `src/tui/task_app/catalogue.rs` (`CatalogueDialog`: focus, selected row, Details text per KTD10; `render`)
  - `src/tui/keymap.rs` (contexts `CatalogueSets`, `CatalogueDetails`, `CatalogueActions`; remove `Catalogue`)
  - `src/tui/task_app/help.rs` (`place_name`)
  - `src/tui/task_app/mod.rs` (`key_context`), `src/tui/task_app/mouse.rs` (`on_catalogue_mouse`: click selects a row or focuses a panel)
  - `src/cli/catalog_text.rs` (text of a `SourceView`)
  - Tests: `tests/integration/tui_state.rs` (module `task_app_catalogue`), `tests/integration/tui_render.rs` (module `task_app_catalogue_render`), `src/tui/keymap.rs` tests
- **Approach:**
  1. Frames: `styles.padded(styles.panel(title, focused))` for each panel, as `egress::render` does; content from `Block::inner` (`docs/solutions/conventions/tui-content-never-touches-a-frame-2026-12-26.md`).
  2. Sets rows: mark glyph in its role, then the label.
  3. Details: a `LongText` per KTD10, painted with `diff::paint`.
  4. Actions: today's `Chooser` and question, unchanged in content (R8).
  5. Narrow windows per the Assumptions.
- **Patterns to follow:** `Styles::panel` focus frames; History's Tab handling in `src/tui/task_app/history.rs`.
- **Test scenarios:**
  - `tui_state.rs` — `tab_moves_the_focus_through_sets_details_and_actions_and_back`. Asserts the focus after `Tab` ×3 and `Shift+Tab` ×3, and `Esc` in Details returns to Sets.
  - `tui_state.rs` — `the_details_follow_the_operation_only_while_the_actions_have_the_focus`. Covers AE5. Starts an approval; with focus in Actions the Details text has the job step and output; after `Tab` to Sets it has the selected set's repository.
  - `tui_state.rs` — `every_action_of_the_old_view_is_in_the_actions_panel`. Walks the fixtures of `a_second_computer_downloads_merges_and_closes_a_conflict` and `a_new_set_version_waits_for_the_owner_and_never_becomes_active_alone`; asserts the entries and their order equal today's list.
  - `keymap.rs` tests — `the_catalogue_view_keeps_n_and_e_free`. Asserts `lookup` gives no action for `n`, `N`, `e`, `E` in the three catalogue view contexts; `the_table_is_consistent` still passes.
  - `tui_render.rs` — update `the_owner_can_read_everything_before_the_answer_in_a_small_terminal`: at 80×24 the Sets panel, the Actions panel and "▼ more" are visible and every Details line is reachable.
  - `tui_render.rs` — `the_sets_show_one_mark_each_and_the_focused_frame`. Asserts the glyphs of a conflict, needs-attention and up-to-date row, and the `▸` title on the focused panel only.
  - `tui_render.rs` — keep `the_diff_rows_of_a_proposal_are_red_and_green` and `an_open_question_stands_apart_from_the_text_and_the_frame` passing on the new layout.
- **Verification:** the listed tests pass; `alt_5_opens_the_catalogue_only_with_a_client` and `esc_on_the_catalogue_opens_the_view_menu_and_in_a_question_answers_no` pass with the focus in Sets.

### U5. TUI: limit, "Approve <set>", "Check <set>"

- **Goal:** `Enter` on a set limits the Actions panel to that set with its own approval and check; `Esc` removes the limit.
- **Requirements:** R9, R10, R11; AE2, AE3.
- **Dependencies:** U1, U2, U4.
- **Files:**
  - `src/tui/task_app/catalogue.rs` (`Catalogue.limit`, the effective selection, `entries` for a limit, `Entry::CheckSource`, `start_check` with a scope)
  - Tests: `tests/integration/tui_state.rs` (module `task_app_catalogue`)
- **Approach:**
  1. `limit: Option<Choice>` on `Catalogue`; the read uses `Selection::only` while it is set (KTD3).
  2. Limited entries: the set's own actions (take/leave against the owner's selection, its consents, for `local` the own-folder actions and Resolve), then "Approve <set>" and "Check <set> for new versions".
  3. The panel title names the set; `Esc` clears the limit and reads again.
  4. For an approved set that is no longer registered, "Check <set> for new versions" is listed as unavailable with the reason that the set is no longer in `catalog-sets.yaml` (KTD4 refuses it); "Approve <set>" stays, and removes the set.
- **Test scenarios:**
  - `tui_state.rs` — `approving_one_set_keeps_the_own_catalogue_as_approved`. Covers AE2. `local` and `set-a` both changed; `Enter` on `set-a`, choose "Approve set-a", `y`; asserts the new active version has the `set-a` change and the own item as in the previous version.
  - `tui_state.rs` — `esc_removes_the_limit_and_the_title_names_no_set`. Covers AE3. Asserts all entries return and the Actions title has no set name.
  - `tui_state.rs` — `checking_one_set_from_the_limited_panel_fetches_only_that_set`. Asserts one fetch, the report text names the set.
  - `tui_state.rs` — `a_limited_approval_keeps_the_blockers_of_its_selection`. With an open conflict, "Approve set-a" is unavailable with the conflict blocker as reason.
  - `tui_state.rs` — `a_removed_set_can_be_approved_away_but_not_checked`. Limit to a set that is only in the active version; asserts "Check" is unavailable with the reason and "Approve" is available.
- **Verification:** the listed tests pass.

### U6. Web page in server mode

- **Goal:** `#/catalogue` in `server` mode has the Sets, Details and Actions panels with today's actions and the limit.
- **Requirements:** R7–R11, R15.
- **Dependencies:** U2, U3.
- **Files:**
  - `crates/narsor-web/ui/js/ui/catalogue.js` (`CatalogueView` split into `SetsPane`, `DetailsPane`, `ActionsPane`)
  - `crates/narsor-web/ui/js/catalogue.js` (store: `selected`, `limit`, effective `without`, scoped `check`)
  - `crates/narsor-web/ui/js/api.js` (`check(source)`)
  - `crates/narsor-web/ui/styles.css` (the Actions pane)
  - Tests: `crates/narsor-web/ui-tests/catalogue.test.mjs`, `tests/integration/web_ui.rs`
- **Approach:** the limit sends `only=<choice>` on the read and the approval (KTD12) and computes no `without` list. The web has no focus, so "the Actions panel has focus" (R7) means: from the owner's last use of an action until they select a row in Sets. In that time Details shows the running job or its report; otherwise it shows the selected `SourceView`.
- **Patterns to follow:** `Sources`/`Item`/`File` for differences; `.task-row.selected` for rows; every text through the existing text helpers (`embedded_interface_texts_are_english`).
- **Test scenarios:**
  - `catalogue.test.mjs` — `the_sets_pane_lists_each_source_with_its_mark`. Renders an overview fixture with `sources`; asserts order and mark text.
  - `catalogue.test.mjs` — `a_limit_sends_only_the_set_and_names_it`. Asserts the overview read has `only=set-a` and no `without`, and the Actions head names the set; "All actions" restores the owner's `without`.
  - `catalogue.test.mjs` — `the_details_show_the_job_after_an_action_and_the_set_after_a_row_click`. Covers AE5 for the web. Starts an approval from the Actions pane; asserts Details has the job step; after a click on a row it has that set's repository.
  - `catalogue.test.mjs` — `the_details_show_secret_names_and_no_value`. Covers AE7.
  - `catalogue.test.mjs` — update `each state offers only the possible actions` to find every action in the Actions pane.
  - `web_ui.rs` — extend `an_approval_takes_only_what_the_page_showed` with a limited payload: approving `set-a` alone leaves the own item as approved.
- **Verification:** `node --test crates/narsor-web/ui-tests/*.mjs` and the `web_ui` tests pass.

### U7. Web passthrough, redirect and removal of the Catalog sets page

- **Goal:** passthrough shows read-only Sets and Details; `#/catalog-sets` lands on `#/catalogue`; the Catalog sets page is gone.
- **Requirements:** R15, R16; AE6.
- **Dependencies:** U6.
- **Files:**
  - `crates/narsor-web/ui/js/ui/catalogue.js` (passthrough panes from `approvedCatalogue()`, the note)
  - `crates/narsor-web/ui/js/store.js` (`VIEWS`, `routeOf`: `catalog-sets` → catalogue, `hashOf`)
  - `crates/narsor-web/ui/js/ui/app.js`, `ui/help.js`
  - Delete `crates/narsor-web/ui/js/ui/sets.js` and `crates/narsor-web/ui-tests/sets.test.mjs`
  - Tests: `crates/narsor-web/ui-tests/routes.test.mjs`, `crates/narsor-web/ui-tests/catalogue.test.mjs`, `tests/integration/web_ui.rs`
- **Approach:** follow the `queues` alias in `routeOf`. Move the set list rendering of `SetList` into the passthrough Sets pane.
- **Test scenarios:**
  - `routes.test.mjs` — `old catalog set links open the catalogue`. Covers AE6. `routeOf('#/catalog-sets')` is `{page:'catalogue'}` and no route hashes to `#/catalog-sets`.
  - `catalogue.test.mjs` — replace `passthrough shows the active version and has no button` with `passthrough_lists_the_approved_sets_with_their_commits_and_no_actions`. Covers AE6. Asserts each set's repository, ref and commit, the note, and no Actions pane or button.
  - `catalogue.test.mjs` — move `text never markup` off `SetList` to the passthrough pane.
  - `web_ui.rs` — replace `the_catalog_sets_page_is_served_and_the_old_routes_are_unknown` with `the_catalog_sets_address_leads_to_the_catalogue`: `app.js` has no `sets.js` import, `store.js` maps `catalog-sets` to the catalogue, and `sets.js` is not served.
- **Verification:** the menu lists no Catalog sets entry; all listed tests pass.

### U8. Documentation

- **Goal:** every user document describes the new layout, the per-set approval and the per-set check, and nothing describes the old view or the Catalog sets page.
- **Requirements:** R17.
- **Dependencies:** U4–U7.
- **Files:**
  - `docs/user/tui.md` — "## The catalogue": the three panels, the focus keys, the limit, the mark table, the entry table with "Approve <set>" and "Check <set> for new versions"; `N`/`E` not described.
  - `docs/user/web.md` — "### The Catalogue page": the panes, the limit, the scoped check, the mode table (passthrough: Sets and Details, the note); remove "### Catalog sets"; the views count (":102", ":126") and the views table row; a line about `#/catalog-sets` next to the `#/queues` note.
  - `docs/user/catalogue.md` — "### Updates and status": the per-set check and approval; replace the Catalog sets row (its link `web.md#catalog-sets` would break `docs_links`).
  - `docs/dev/components.md` — the `narsor-web` row: the scoped `POST /check`.
  - Checked and unchanged: `docs/user/configuration.md` (the anchor `web.md#the-catalogue-page` stays), `docs/user/task-image.md`, `docs/user/cli.md` (CLI unchanged), `docs/dev/architecture.md` D36/D107, `docs/install/linux.md`, `docs/operations/updates.md` (a past upgrade step that names old clients).
- **Approach:** follow `docs/dev/writing-docs.md`: one place per topic, tables for the marks and the keys.
- **Test scenarios:** Test expectation: none -- documentation; `tests/integration/docs_links.rs` (`relative_links_and_anchors_resolve`) proves the links and anchors.
- **Verification:** `docs_links` passes; a search of `docs/user`, `docs/install` and `docs/operations` for "Catalog sets" and `#catalog-sets` finds only the past upgrade step in `docs/operations/updates.md`.

---

## Verification Contract

| Gate | Command | Proves |
| --- | --- | --- |
| Rust tests | `cargo test --workspace --locked` | U1–U5, U6/U7 server-side tests, `docs_links` (AC 9) |
| Web UI tests | `node --test crates/narsor-web/ui-tests/*.mjs` | U6, U7 (not run by cargo or CI, see `docs/dev/building-and-testing.md`) |
| Build | `cargo build --workspace --bins` | the binaries next to each other for the integration tests |

No `#[ignore]`d test is needed: the fakes in `tests/integration/catalogue_approval.rs` cover git, the engine and the server.

Acceptance criteria of the scope → tests:

| Scope acceptance criterion | Test |
| --- | --- |
| 1. new commit + missing consent → needs attention (AE1) | U2 `a_set_with_a_new_commit_and_a_missing_consent_needs_attention` |
| 2. Approve set-a keeps local as approved (AE2) | U5 `approving_one_set_keeps_the_own_catalogue_as_approved` |
| 3. Esc removes the limit (AE3) | U5 `esc_removes_the_limit_and_the_title_names_no_set` |
| 4. Check set-b fetches only set-b (AE4) | U1 `a_check_of_one_set_fetches_only_that_set_and_moves_only_its_time`, U3 `a_check_of_one_set_from_the_page_fetches_only_that_set` |
| 5. Details show the operation only with Actions focus (AE5) | U4 `the_details_follow_the_operation_only_while_the_actions_have_the_focus`, U6 `the_details_show_the_job_after_an_action_and_the_set_after_a_row_click` |
| 6. passthrough redirect, sets with commits, no Actions (AE6) | U7 `old catalog set links open the catalogue`, `passthrough_lists_the_approved_sets_with_their_commits_and_no_actions` |
| 7. credential names, never values (AE7) | U2 `the_details_of_a_set_name_its_credentials_and_never_a_value`, U6 `the_details_show_secret_names_and_no_value` |
| 8. every action of today's view is reachable (R8) | U4 `every_action_of_the_old_view_is_in_the_actions_panel` |
| 9. `cargo test --workspace` and `docs_links` pass | the Rust tests gate |

---

## Definition of Done

- Every unit's test scenarios exist and pass; the Verification Contract gates pass.
- `Overview` JSON only gains fields; no field is renamed or removed.
- `Context::Catalogue` is gone, and no code, test or help text refers to it.
- `ui/js/ui/sets.js` and `ui-tests/sets.test.mjs` are deleted; no import of them remains.
- The documents of U8 are updated, and no old description of the two-part view or of the Catalog sets page remains.
- No abandoned-attempt code, commented-out code or unused helper is left in the diff.
