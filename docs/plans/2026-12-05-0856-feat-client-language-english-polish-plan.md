---
title: "Client language: English in the CLI, the TUI and the web UI - Plan"
type: feat
date: 2026-12-05
topic: client-language-english-polish
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Client language: English in the CLI, the TUI and the web UI - Plan

## Goal Capsule

- **Objective:** Every text that Narsor itself writes for a person in `narsor-cli`, in the terminal interface and in the browser interface is English. There is no language setting and no Polish version.
- **Means:** The Polish texts of the three clients, and the Polish texts that the server and the step runners write for them, are replaced in place by English texts (KD2, KD3, KTD1). There is no language setting, no `--lang` flag and no translation layer (KD4, A21).
- **Product authority:** the request of 2026-12-05, as the person changed it after Q5: "translate everything into English; the configuration and the Polish language are dropped". This change replaces the English–Polish choice and the configuration switch of the request, and the answers to Q1 (server language) and Q2 (`global.language`). The answers to Q3, Q4 and Q5 still hold: those texts are English already. Each point that the person did not settle is an assumption in Key Decisions or in the Key Technical Decisions, also posted as a resolved `[A<n>]` thread on the pull request; an `(A<n>)` mark in this document names that thread.
- **Open blockers:** none.
- **Execution profile:** Deep. One pull request with all units (U2–U8). No project rule asks for a separate PR or a person's review of each PR.
- **Stop conditions:** stop and ask on the pull request when a text that the plan classifies as translatable turns out to be a key that another component matches (KTD5), or when a change would need a new field in the client–server protocol (KD3).
- **Who finishes:** `ce-work` implements the units on the branch `narsor/ce-20261205-085342` and updates the draft pull request.

---

## Product Contract

Product Contract preservation: changed by the person after Q5 — English only; the language setting, Polish and the per-language behaviour are removed (A20). Removed with them: R2, R3, R4, KD6, KD10, F1 and F2 in their old form, AE3, KTD3, KTD10, A16, A19 and U1. R5, R12, R13 and R14 keep their IDs with a new statement. Clarified from KD1: R12 names the controller-written details that KD1 leaves as they are (A18).

### Summary

All Narsor texts that a person reads in `narsor-cli`, the TUI and the web UI become English, together with the server and runner texts that these clients show. Narsor gets no language setting and no `--lang` flag.

### Problem Frame

Today the language of Narsor is a mix, and nobody chose it. Most TUI labels are Polish (`src/tui/keymap.rs`, 49 of 77 files under `src/tui` hold Polish text), some newer ones are English (the help bar, the notifications of new keys). The web UI is Polish (`<html lang="pl">`, dates formatted as `pl-PL`). The CLI writes English. The server writes Polish texts that the clients show as they are: the action offers (`Zmień krok`, the descriptions in `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`), refusal reasons (`zadanie jest zakończone` in `crates/narsor-engine/src/orchestration/model.rs`), the entry-limit question (`crates/narsor-exec/src/engine/runner/step/run_loop.rs`) and the answer panel labels (`crates/narsor-protocol/src/panel/`).

Earlier plans settled the language one change at a time ("text that this work adds is English", "the new section titles are in Polish"), so each screen can mix the two. A person who does not read Polish cannot use the TUI or the web UI, and the code base holds Polish product text against the repository rule "write everything in English".

### Key Decisions

- KD1. **"All frontends" means the three person-facing clients:** `narsor-cli`, `narsor` (the TUI) and `narsor-web` (the browser UI), plus the server and runner texts that they show. Server and controller binaries' console output, logs, agent prompts and texts that observers post to GitHub or GitLab stay as they are. Rationale: these are the places a person reads Narsor's own words; the rest is for operators or for agents. Governs R1, R12.
- KD2. **English is the only language.** Decided by the person after Q5: the language setting and Polish are dropped. Narsor gets no configuration key for the language, and a configuration file that sets one fails with the existing unknown-key error. Not taken (by the person): the English–Polish choice with `global.language` that Q2 had settled. Governs R1, R5.
- KD3. **The server and the step runners write their person-facing texts in English.** The client–server protocol does not change: requests carry no language, and the server sends finished text as today. Q1 (how a client's language reaches the server) no longer applies. Governs R10.
- KD4. **No `--lang` flag.** The person dropped it on Q1, and KD2 leaves nothing to choose. Governs R5.
- KD5. **`--help`, usage text, argument errors of the command-line parser, configuration errors and the `config show` table stay as they are.** They are English already (Q3, Q4). Governs R7.
- KD7. **Text that a person or an agent wrote is shown as written:** workflow YAML (state names, descriptions, option labels, gate questions), agent output, chat messages and task parameters. Fixed texts that the server or a runner stored before the change are also shown as stored (A22). Only Narsor's own words change. Not taken: re-translating stored history (Narsor cannot translate free text, and stored records keep no message codes). Governs R11.
- KD8. **The web page states English to the browser** (`<html lang="en">`) and formats dates in English with a 24-hour clock, as today (A21). Governs R9.
- KD9. **Current Polish readers lose the Polish TUI and web UI.** The person chose English only. The upgrade notes say that the TUI and the web UI are now English and that no setting restores Polish. Governs R14.

### Requirements

**Language**

- R1. All person-facing text that Narsor writes in `narsor-cli`, `narsor` and the browser UI of `narsor-web` is English, within the scope of KD1.
- R5. No setting or flag chooses the language: the configuration has no language key, and `narsor-cli` and `narsor` have no `--lang` (KD2, KD4).

**What changes**

- R6. In the CLI, every human-readable message, table header, status word, warning and error that Narsor writes is English.
- R7. In the CLI, machine-readable output keeps its form: JSON keys, enum values, exit codes and the layout that scripts parse; the fixed wire keys of KTD5 keep their current values (KD5).
- R8. In the TUI and in the web UI, every label, menu entry, key description, help text, notification, placeholder, empty-state text and error message that Narsor writes is English.
- R9. Dates, times, plural forms of nouns and number formats are English in all three clients; the web page states its language to the browser (KD8).
- R10. Texts that the server and the step runners write for a person — action names and descriptions, refusal reasons, panel questions and labels, entry-limit and other step messages — are English, for every client and in `--json` output too (KD3).
- R11. Text written by a person or an agent, and fixed texts stored before this change, are shown as stored (KD7, A22).

**Completeness**

- R12. A screen or command output that Narsor fully controls shows no Polish text. The only exceptions are the texts of R11, the fixed wire keys of KTD5 in `--json` output, and diagnostic details that the controller writes, which KD1 leaves as they are (A18).
- R13. The test suite fails when a Polish text appears on a main screen of a client or in the web UI files (A23).
- R14. The user documentation quotes the English labels, and the upgrade notes tell current Polish readers that the TUI and the web UI are now English with no setting to restore Polish (KD9).

### Key Flows

- F1. A Polish reader upgrades
  - **Trigger:** the person upgrades Narsor and starts the TUI.
  - **Outcome:** the TUI, the web UI and the CLI are English, and the action descriptions and refusal reasons from the local server are English too. Workflow texts that the person wrote in Polish stay Polish (R11). The upgrade notes tell them that no setting restores Polish.
  - **Covered by:** R1, R5, R8, R10, R11, R14
- F2. A new client with an older server
  - **Trigger:** a person connects a new TUI to a controller that still runs a version from before the change.
  - **Outcome:** the TUI's own labels are English; the offers and refusal reasons that the old server sends stay Polish until the server upgrades. Answers still reach the right fields, because the wire keys did not change (KTD5).
  - **Covered by:** R7, R8, R10

### Acceptance Examples

- AE1. **Covers R1, R8.** Given no configuration file, when the person starts `narsor`, then every label of the task list and of the help window is English.
- AE2. **Covers R5.** When the person runs `narsor-cli --lang pl task list`, it fails with a usage error, because the flag does not exist; when the configuration file sets `global.language: pl`, the client stops with the unknown-key error.
- AE4. **Covers R10.** Given a finished task, when a person asks to refresh its environment from any client, then the refusal reason is English.
- AE5. **Covers R7, R10.** When a script runs `narsor-cli queue list --json`, then the keys and enum values are the same as before the change, and only the person-facing text values change from Polish to English.
- AE6. **Covers R11.** Given a workflow whose gate question is written in Polish, when a client shows the gate, then the question stays Polish and the labels around it are English.

### Scope Boundaries

- Any language other than English, a language setting, a `--lang` flag, a language switch inside the TUI or the web page, and detection of the browser or terminal language (`LANG`) (KD2, KD4).
- Server and controller binaries' own console output and logs, agent prompts, texts that observers post to pull requests, and the documentation under `docs/` other than the user documentation of R14 (KD1). The person-facing texts that the server and the runners write for clients are in scope (R10).
- Translating workflow YAML, agent output or stored history, and rewriting stored records (KD7, A22).
- Renaming the fixed wire keys of KTD5.
- Polish comments in code and scripts, for example in `dist/install.sh` (A20).

#### Deferred to Follow-Up Work

- Merging the two help models of the TUI (residual finding #174) before or after translation; this work translates both as they are.
- Renaming the Polish wire keys of KTD5 to English, with a compatibility period for clients of the old version.
- English comments in `dist/install.sh`, which the `AGENTS.md` rule asks for.

### Dependencies / Assumptions

- The repository rule "write everything in English" (`AGENTS.md`) covers code, identifiers, comments and docs. After this work it covers person-facing product texts too; U8 adds one line to `AGENTS.md` that says so and names the KTD5 keys as the only Polish allowed.
- The client–server protocol does not change for this work.
- This plan replaces the earlier one-off language rules: `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md` (R12, A9) and `docs/brainstorms/2026-12-04-tui-contextual-help-window-requirements.md` (R14, R15). Those documents stay as history.

### Outstanding Questions

**Resolve Before Planning**

None. The person changed the requirements after Q5 (KD2). The questions asked on the pull request have answers, and the change decides what remains of them:

- Q1. How does the language of a client reach the server for the texts of R10? **No longer applies:** the server writes English for every client (KD3). The answer to drop `--lang` stays (KD4).
- Q2. What are the name and the values of the configuration key? **No longer applies:** there is no language key (KD2).
- Q3. Does this work translate `--help`, usage text and parser errors? **Holds:** they are English and stay as they are (KD5).
- Q4. Do configuration errors and the `narsor-cli config show` table stay English? **Holds** (KD5).
- Q5. Do the reasons that step runners write stay as written? **Holds:** runners write these reasons in English already, for example `entry limit reached (3/3)` and `Step 'review' chosen by <user>.`, and many of them embed agent, harness or conductor text. They stay as written (KTD6).

**Answered during planning**

- How the texts are stored and how the web UI gets them: KTD1, KTD7.
- The wording of the new English texts: KTD2.

### Sources / Research

- Server texts shown by clients: `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`, `crates/narsor-engine/src/orchestration/model.rs` (`environment_refresh_refusal`, `operator_command_refusal`, `archived_timeline`), `crates/narsor-protocol/src/panel/`, `crates/narsor-protocol/src/controller/task/actions.rs`, `crates/narsor-protocol/src/controller/task/summary.rs` (`QueueReason::describe`), `crates/narsor-model/src/domain/environment.rs` (`RefOrigin::describe`).
- Fixed texts that runners write: `crates/narsor-exec/src/engine/runner/step/run_loop.rs` (entry-limit instruction), `crates/narsor-exec/src/engine/actions/mod.rs` (timeout reason), `crates/narsor-protocol/src/display.rs` (`NO_REASON`), `crates/narsor-exec/src/engine/runner/step/gate_context.rs`.
- Web UI: static ES modules compiled into `narsor-web` with `include_dir!` (`crates/narsor-web/src/lib.rs`, `crates/narsor-web/ui/index.html`, `crates/narsor-web/ui/js/text.js`); `pl-PL` dates in `ui/js/text.js`, `ui/js/model.js`, `ui/js/ui/settings.js` and `ui/js/ui/tabs/info.js`; Polish plural helpers in `src/tui/mod.rs` and `crates/narsor-web/ui/js/model.js`.
- User docs that quote Polish labels: `docs/user/tui.md`, `docs/user/web.md`, `docs/user/conductor.md`, `docs/user/agents.md`, `docs/user/local-docker.md`, `docs/operations/updates.md`.
- Earlier one-off language rules: `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md` (R12, A9), `docs/brainstorms/2026-12-04-tui-contextual-help-window-requirements.md` (R14, R15).
- Server offer words are produced in `narsor-engine`, and the clients only draw them: `docs/solutions/design-patterns/tui-panel-actions-from-server-offer-2026-11-13.md`.
- All integration test modules run in one process, and a new test file needs a `mod` line in `tests/integration/main.rs`: `docs/solutions/conventions/single-integration-test-crate-and-lean-target-2026-11-01.md` (KTD8).

---

## Planning Contract

### Key Technical Decisions

- KTD1. **English literals replace Polish literals in place, with no translation layer (A21).** A Polish string in Rust or JavaScript becomes an English string at the same place. There is no `Language` type, no text pair and no dictionary file. The Polish plural rule (`plural()` in `src/tui/mod.rs` and its copy in `crates/narsor-web/ui/js/model.js`) becomes the English one/other rule. Not taken: a translation layer that holds only English (cost with no requirement behind it; a second language later is a new change); `fluent` or `rust-i18n` (same reason).
- KTD2. **Existing English wording is kept; only Polish texts get new wording (A21).** New wording reuses the terms that the English parts already use, for example `Tasks`, `History`, `Automations`, `Repositories` for the views. Mixed texts such as `"show Taski"` become clean English. Not taken: a terminology review of the existing English texts (scope growth with no requirement behind it).
- KTD4. **Every string that the server puts into a response for a person is in one of four classes (A10).**

  | Class | Texts | Rule |
  |---|---|---|
  | Person-facing server text | action offers (`tasks/actions.rs`), `action_unavailable` and `operator_command_refused` reasons (`orchestration/model.rs`), `environment_refresh_refusal`, `QueueReason::describe`, `RefOrigin::describe`, panel labels, descriptions and context (`panel::define` and its builder), the archived-storage reason, and the messages of every `ProtocolError` that a client flow can reach (task, chat, queue, repository, settings commands) | English; a Polish text becomes English |
  | Fixed wire text | panel field names that clients find by name, the `{{komentarz}}` placeholder, `EXHAUSTION_REASON_PREFIX`, `UNSPECIFIED_LOSS`, error codes, enum values | Never changed; clients show their own English label (KTD5) |
  | Machine-facing English | `ProtocolError` messages of endpoints that only runners, controllers, observer workers or key rotation call | Stay as they are (KD1) |
  | Controller-written detail | details that the controller reports and the server stores, such as workload-loss and exhaustion details after the fixed prefix (`crates/narsor-controller-runtime/src/controller.rs`) | Shown as written (KD1, R12) |

  The inventory covers the whole server side, `crates/narsor-engine/src/`, `crates/narsor-model/src/` and the routes of `crates/narsor-server/src/api/`, and follows every code path that puts a `String` into a response DTO. A search for Polish letters misses Polish words without them (`komentarz`, `brak uzasadnienia`, `z workflow`), so the inventory also reads each such path.
- KTD5. **Fixed wire keys keep their current values, and each client shows an English label for them (A11).** The panel field names `MESSAGE_FIELD` (`Wiadomość dla agenta`), `COMMENT_TO_AGENT`, `PATTERN_FIELD`, `EXTRA_VARIABLES_FIELD` (`variables (klucz=wartość)`) and `COMMENT_FIELD` (`komentarz`) are both the label shown and the key that `deliver` uses (`crates/narsor-protocol/src/panel/`, `crates/narsor-web/ui/js/panel.js:9-13`). The offer field `komentarz` and its `{{komentarz}}` placeholder (`crates/narsor-protocol/src/controller/task/actions.rs`) work the same way. They keep their current Polish values on the wire, also in `--json`. A function next to the field-name constants in `narsor-protocol` maps each known key to an English label; the TUI and the CLI use it at every place that shows a field name, including error messages that embed it. The web UI cannot call Rust code: `ui/js/panel.js`, which already repeats the key constants, gets the same map with the same English wording. Workflow-defined field names are not mapped (KD7). Not taken: renaming the keys to English (a client of the old version breaks against a new server, and the reverse — F2; this changes a public contract, deferred); an additive `label` field (a protocol change that KD3 rules out).
- KTD6. **Step runners write their fixed texts in English.** The runners write three fixed Polish texts today: the entry-limit instruction of a pending input (`runner/step/run_loop.rs`), the timeout reason (`engine/actions/mod.rs`, also agent input in step memory, now English like the agent prompts) and the `NO_REASON` placeholder `brak uzasadnienia` (`crates/narsor-protocol/src/display.rs`, written by `runner/step/gate_context.rs` and shown by `panel/answer.rs`). They become English literals. No language reaches the runners, so the credential-scrubbing allow-list and the Kubernetes admission policy do not change. No code parses these texts; a search found them only in tests and fixtures. The reasons that runners write into output problems, manual transitions and workflow events are English already and stay as written (Q5). An instruction that a conductor or an agent wrote (`runner/step/attempt.rs`, `decision.message`) is agent text (KD7). Records stored before the change keep their Polish texts (A22); the archived-storage reason and the panel labels are built when the server reads a record, so old records show them in English too.
- KTD7. **The web UI keeps its texts in its modules, in English (A21).** Polish strings in `crates/narsor-web/ui/index.html`, `ui/js/*.js` and `ui/js/ui/*.js` become English in place. `index.html` states `lang="en"`, and its boot and `<noscript>` texts are English. The `pl-PL` date calls become `en-GB`, which keeps the 24-hour clock and the day-before-month order of today. Not taken: `en-US` (12-hour clock and month-first dates change how every time reads); a dictionary file (KTD1).
- KTD8. **Existing tests change their Polish assertions to the new English texts, and one English sweep per client guards R12 (A23).** 38 files under `tests/` (about 1,500 Polish characters) and the unit tests in the crates assert today's Polish texts; each assertion moves to the English text that replaces it, in the same change as the text. Fixture data that stands for text a person or an agent wrote stays Polish where the test proves KD7. Recorded server output is not such data: `tests/fixtures/panel_definitions.json` holds the panels that the server built before this change, and the TUI tests load it instead of calling `panel::define`, so U2 records it again in English and the sweeps do not exclude it. New tests: one sweep per client that renders the main screens or command outputs and fails on any Polish letter or known Polish word outside fixture data and the KTD5 keys; for the web UI, a Rust test that scans the embedded UI files. Not taken: deleting tests that assert Polish (loses coverage of the behaviour that they check).
- KTD9. **The CLI's own texts are English already.** `narsor-cli` changes only through the shared helpers of U4 and the server texts of U2. Its confirmation prompts stay `[y/N]`. No script in the repository parses a human CLI line (checked with a search of `dist/`, `deploy/` and `examples/`).

### High-Level Technical Design

Where each Polish text goes and what stays fixed:

```mermaid
flowchart TB
  SRV["narsor-server: offers, refusals, panel labels, queue messages, person-facing errors"] -->|English| CLIENTS["narsor-cli, narsor (TUI), browser page"]
  RUN["step runners: entry-limit instruction, timeout reason, NO_REASON"] -->|English, new records| STORED["stored records"]
  OLD["records from before the change"] -->|shown as stored| STORED
  STORED --> SRV
  WEB["narsor-web: index.html lang=en, English modules"] --> CLIENTS
  KEYS["fixed wire keys: panel field names, komentarz, exhaustion prefix"] -->|unchanged on the wire| LABELS["English client labels"]
  LABELS --> CLIENTS
```

### Assumptions

- A17. The TUI problem log (the `D` key, `src/tui/task_app/problems.rs`) stays English: it is a file for bug reports, not a screen. Conductor proposal texts that the runner writes (`crates/narsor-exec/src/conductor/response.rs`) are stored chat history (KD7). Text that `narsor-cli daemon stop` relays from the server's console is server console output (KD1).
- A20. The person's change "translate everything into English" covers the scope of KD1 and the user documentation that quotes its labels (R14). It does not cover Polish code comments, for example in `dist/install.sh`, or the historical Polish documents under `docs/`, which `AGENTS.md` keeps as they are. Not taken: also translating the Polish code comments in this work (they are not frontend text; the follow-up is listed).
- A21. No translation layer: English literals replace Polish literals in place, the plural helper becomes English, and the web UI formats dates with `en-GB` (KTD1, KTD2, KTD7). Not taken: a layer or dictionaries that hold only English (cost with no requirement); `en-US` dates (12-hour clock).
- A22. Fixed texts that a runner stored before the change (the entry-limit instruction of a waiting input, the timeout reason, `brak uzasadnienia` in a gate context) are shown as stored. Not taken: a server-side mapping of the old Polish literals to English (code that stays for a case that ends when the waiting inputs are answered); a migration that rewrites stored records (it changes stored history and is hard to undo).
- A23. Tests change their Polish assertions to the new English texts, and English sweeps guard R12 and R13 (KTD8). Not taken: deleting the tests that assert Polish.
- A24. The web UI keeps its own copy of the English labels for the KTD5 keys in `ui/js/panel.js`, with the wording of U4, as it already copies the keys (KTD5). The recorded panels in `tests/fixtures/panel_definitions.json` are recorded again in English (U2, KTD8). Not taken: generating the JS labels from Rust at build time (a new build step in `narsor-web` for five labels); a test that compares the two copies (cost with no requirement behind it); making the TUI tests call `panel::define` instead of the fixture (the fixture exists so that TUI tests do not need the code that builds panels).

### Sequencing

U2 and U3 change the server and the runners; U4 builds the shared client pieces; U5 and U6 depend on U4, and U6 also on U2; U7 depends on U4 only for the wording of the field-name labels; U8 comes last. All units ship in one pull request. U1, the language setting, was removed with the setting (KD2).

---

## Implementation Units

### U2. Server texts in English

- **Goal:** every person-facing server text of KTD4 is English.
- **Requirements:** R1, R10, R12; KD3; KTD2, KTD4, KTD5.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`, `.../tasks/summary.rs`, `.../tasks/panel.rs`
  - `crates/narsor-engine/src/orchestration/model.rs` (`environment_refresh_refusal`, `operator_command_refusal`), `crates/narsor-engine/src/controller_protocol/service/operator/commands.rs`
  - `crates/narsor-protocol/src/panel/` (`answer.rs`, `permission.rs`, `action.rs`, `entry_limit.rs`, `mod.rs`; field names stay fixed), `crates/narsor-protocol/src/controller/task/summary.rs` (`QueueReason::describe`), `crates/narsor-protocol/src/controller/relay.rs` (`STORAGE_DELETED_AT_ARCHIVE`)
  - `crates/narsor-model/src/domain/environment.rs` (`RefOrigin::describe`)
  - Person-facing `ProtocolError` sites under `crates/narsor-engine/src/` and in `crates/narsor-server/src/api/routes.rs` and `crates/narsor-server/src/api/routes/control.rs` (KTD4 inventory)
  - Tests: the test module of `tasks/actions.rs`, `crates/narsor-protocol/src/panel/tests.rs`, `tests/integration/orchestration.rs` (refusal table), `tests/integration/task_app_support/mod.rs`, `tests/fixtures/panel_definitions.json` (31 recorded `{form, def}` panels)
- **Approach:**
  1. Walk every path of KTD4 and replace each Polish text with English wording (KTD2), together with the assertions that check it (KTD8).
  2. Keep the KTD5 keys unchanged; add a test that asserts their wire values.
  3. Record `tests/fixtures/panel_definitions.json` again: each `def` becomes the English output of `panel::define` for its `form`. The `form` parts, the KTD5 field names and the texts that a workflow or an agent wrote stay as recorded (KTD8).
- **Patterns to follow:** the existing pure-function shape of `tasks/actions.rs`.
- **Test scenarios:**
  - Covers AE4. A finished task: the environment-refresh refusal is the English sentence.
  - A pausing task: the operator-command refusal is English.
  - The panel of a gate has English labels, and its message field keeps the name `Wiadomość dla agenta`.
  - Covers AE5. A queue summary serialized as JSON has the same keys and enum values as before; only the message text is English.
  - The timeline of an archived task shows the English archived-storage reason.
- **Verification:** a search for Polish letters and known Polish words in `crates/narsor-engine/src`, `crates/narsor-protocol/src` and `crates/narsor-model/src` outside tests and the KTD5 keys finds nothing.

### U3. Runner texts in English

- **Goal:** the fixed texts that runners write for a person are English in new records.
- **Requirements:** R10, R11, R12; KTD6; A22.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-exec/src/engine/runner/step/run_loop.rs`, `crates/narsor-exec/src/engine/actions/mod.rs`, `crates/narsor-protocol/src/display.rs`, `crates/narsor-exec/src/engine/runner/step/gate_context.rs`
  - Tests: the test modules of these files, `crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs` tests, `tests/integration/tui_render.rs` (the `brak uzasadnienia` cases)
- **Approach:**
  1. Replace the three fixed texts of KTD6 with English literals; keep the stored fields and their shape.
  2. Leave the reasons that runners write in English as they are (Q5).
- **Test scenarios:**
  - An entry-limit input of a new run carries the English instruction with the entry count and the limit.
  - A step that times out gets the English reason with the seconds.
  - A gate with an empty reason shows the English placeholder; a real reason that contains the same words stays unchanged.
  - A pending input stored with the old Polish entry-limit instruction is shown as stored (A22).
- **Verification:** no runner code reads a language; the stored pending input of a new run deserializes in the old shape.

### U4. Shared client texts and labels for fixed keys

- **Goal:** the text code that the CLI and the TUI share is English, and fixed wire keys get English labels.
- **Requirements:** R6, R8, R9, R12; KTD1, KTD5.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-protocol/src/panel/` (`deliver` errors), `crates/narsor-protocol/src/controller/task/actions.rs` (`TaskActionSend::resolve` errors), a field-label function next to the field-name constants
  - `src/cli/task_text.rs`, `src/cli/control_text.rs`, `src/cli/queue_text.rs`, `src/client/chat_entry_text.rs`, `src/client/task_usage_text.rs`, `src/client/usage_text.rs`, `src/client/state_rows.rs`
  - `src/tui/mod.rs` (`plural()` becomes the English rule)
  - Tests: `tests/integration/cli_*_text.rs`, unit tests in `crates/narsor-protocol/src/panel/tests.rs`
- **Approach:**
  1. Add the label function for the KTD5 keys and use it at every display site of a field name.
  2. Replace the Polish texts of the shared helpers; age words use the English plural.
- **Test scenarios:**
  - The label of `Wiadomość dla agenta` is `Message to the agent`; an unknown field name passes through unchanged.
  - `deliver` with an empty required field returns an English error with the English label of the field.
- **Verification:** the existing English CLI text tests pass unchanged.

### U5. CLI output in English

- **Goal:** no human line of `narsor-cli` is Polish.
- **Requirements:** R5, R6, R7, R12; KD5; KTD9.
- **Dependencies:** U4.
- **Files:**
  - `src/cli/` (a check of all command modules; `src/cli/mod.rs` holds a Polish test fixture of a stored entry-limit instruction that stays, A22)
  - Tests: `tests/integration/cli_*.rs`, a new CLI sweep test declared in `tests/integration/main.rs`
- **Approach:**
  1. Search `src/cli/` for Polish texts that the shared helpers do not cover and replace them.
  2. Leave `--json`, `--help`, parser errors, configuration errors and `config show` as they are (KD5).
- **Test scenarios:**
  - Covers AE5. `queue list --json` output keeps its keys and enum values.
  - Covers AE2. `narsor-cli --lang pl task list` is a usage error, and a configuration file with `global.language` gives the unknown-key error.
- **Verification:** the English sweep of the main commands against a test server finds no Polish letter or known Polish word outside fixture data.

### U6. TUI in English

- **Goal:** every TUI text is English.
- **Requirements:** R8, R9, R12, R13; KTD1, KTD2, KTD5, KTD8.
- **Dependencies:** U4; U2 for the English panel definitions that the TUI tests load.
- **Files:**
  - `src/tui/keymap.rs` (`BINDINGS`, scope names), `src/tui/` views, forms, notifications and help (about 1,000 literals; the largest areas are the keymap, the task-detail tabs, actions and forms, and the answer panel)
  - `src/tui/task_app/actions.rs` (`refusal_reason`, `failure_reason`), `src/tui/task_app/repositories.rs` (`field_of_refusal`), `src/tui/task_app/list.rs`, `src/tui/task_app/detail.rs`, `src/tui/chooser.rs`, `src/tui/stepped.rs`
  - Tests: `tests/integration/tui_state.rs`, `tests/integration/tui_render.rs`, `tests/integration/tui_mouse.rs`, `tests/integration/tui_panel.rs`, `src/tui/stepped.rs`
- **Approach:**
  1. Replace the literals area by area, and move the assertions of each area to the English texts in the same step (KTD8).
  2. Code that picks a style or a behaviour by comparing a shown text, such as `label_role` in `src/tui/task_app/list.rs` (the `nie wysłano` label is a problem), decides from the state that produced the text.
- **Test scenarios:**
  - Covers AE1. The task list and the help window render with English labels only.
  - Covers AE6. A gate whose question is written in Polish: the question stays Polish, and the labels around it are English.
  - A task that was not sent shows its label with the problem style.
- **Verification:** the English sweep over the main views (task list, task detail tabs, answer panel, history, repositories, automations, help) finds no Polish letter or known Polish word outside fixture data.

### U7. Web UI in English

- **Goal:** the browser page is English.
- **Requirements:** R8, R9, R12, R13; KD8; KTD5, KTD7.
- **Dependencies:** U4, for the wording of the field-name labels only.
- **Files:**
  - `crates/narsor-web/ui/index.html`, `crates/narsor-web/ui/js/*.js` and `crates/narsor-web/ui/js/ui/*.js` (about 450 texts; the `pl-PL` date calls; the plural helper in `model.js`)
  - Tests: a new Rust test in `crates/narsor-web` that scans the embedded UI files, `tests/integration/web_ui.rs`, `crates/narsor-web/ui-tests/*.test.mjs`
- **Approach:**
  1. Replace the texts in place with KTD2's wording rule; `ui/js/panel.js` gets a map from the KTD5 keys to the English labels of U4, with the same wording (KTD5).
  2. Set `lang="en"` and the English boot and `<noscript>` texts in `index.html`; change the date calls to `en-GB`.
- **Test scenarios:**
  - `GET /ui/` returns `lang="en"` and the English boot text.
  - The scan of the embedded UI files finds no Polish letter or known Polish word outside the KTD5 keys.
- **Verification:** `tests/integration/web_ui.rs` checks English strings where it checked Polish ones inside `queues.js`; the Node tests pass where Node is installed.

### U8. Documentation and repository rules

- **Goal:** people know that Narsor is English only, and contributors know that product texts are English.
- **Requirements:** R14; KD9.
- **Dependencies:** U2–U7.
- **Files:** `docs/user/tui.md`, `docs/user/web.md`, `docs/user/cli.md`, `docs/user/conductor.md`, `docs/user/agents.md`, `docs/user/local-docker.md`, `docs/operations/updates.md`, `AGENTS.md`
- **Approach:**
  1. Replace the quoted Polish labels with the English ones, and add an upgrade note that the TUI and the web UI are now English with no setting to restore Polish.
  2. In `AGENTS.md`, add that person-facing product texts are English, and that the KTD5 wire keys are the only Polish allowed in product code.
- **Test expectation:** none -- documentation only.
- **Verification:** a search for Polish letters in `docs/user/` finds only quotes of workflow or user text.

---

## Verification Contract

| Gate | Command | Applies to |
|---|---|---|
| Build | `cargo build --workspace --bins` | all units |
| Tests (what CI runs) | `cargo test --workspace` | all units |
| Web UI tests (not in CI) | `node --test crates/narsor-web/ui-tests/*.mjs` | U7, when Node is installed |
| Manual smoke | run `narsor`, `narsor-cli task list` and `narsor-web` after `narsor-cli daemon stop`, and read the main screens | U5–U7 |

The `#[ignore]`d process and cluster tests are not needed for this change.

---

## Definition of Done

- `cargo test --workspace` passes, including the English sweeps of U5 and U6 and the UI file scan of U7.
- A search for Polish letters and known Polish words in `src/`, in `crates/*/src/` and in `crates/narsor-web/ui/` outside tests finds only the KTD5 wire keys (R12, R13).
- The fixed wire keys of KTD5 have their current values.
- Narsor has no language setting and no `--lang` flag (R5).
- The docs of U8 are updated.
- No dead-end or experimental code from abandoned approaches remains in the diff.
