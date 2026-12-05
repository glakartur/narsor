---
title: "Client language: English and Polish in the CLI, the TUI and the web UI - Plan"
type: feat
date: 2026-12-05
topic: client-language-english-polish
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Client language: English and Polish in the CLI, the TUI and the web UI - Plan

## Goal Capsule

- **Objective:** A person who uses Narsor reads every text that Narsor itself writes for them in one language of their choice, English or Polish, in `narsor-cli`, in the terminal interface and in the browser interface. Without a choice, the language is English.
- **Means:** One language setting `global.language` in the configuration file (default English), and translated texts in all three clients and in the texts the server writes for them (KD2, KD3). The texts live in code as English–Polish pairs (KTD1); the server writes its texts in its own language (KTD4). There is no `--lang` flag (KD4).
- **Product authority:** the request of 2026-12-05 (the language switch in the configuration file with English as the default, `--lang` on the CLI, the TUI and the web UI on the configured language), and the answers of the person on the pull request: Q1 (the server writes its texts in its own configured language, and `--lang` is dropped), Q2 (`global.language` with `en` and `pl`), Q3 (`--help` stays English) and Q4 (configuration errors and `config show` stay English). Each point that neither settled is an assumption in Key Decisions or in the Key Technical Decisions, also posted as a resolved `[A<n>]` thread on the pull request; an `(A<n>)` mark in this document names that thread.
- **Open blockers:** none. The person answered Q1–Q4 on the pull request. Q5 (reasons that step runners write) is open; the plan proceeds on its recommended option, and only R12, KTD6 and U3 change if the answer differs.
- **Execution profile:** Deep. One pull request with all units (U1–U8). No project rule asks for a separate PR or a person's review of each PR.
- **Stop conditions:** stop and ask on the pull request when a text that the plan classifies as translatable turns out to be a key that another component matches (KTD5), or when a change would need a new field in the client–server protocol (KD3).
- **Who finishes:** `ce-work` implements the units on the branch `narsor/ce-20261205-085342` and updates the draft pull request.

---

## Product Contract

Product Contract preservation: clarified, no scope change — R1 and KD1 no longer name `narsor-cli tui` (no such command exists; the TUI is the `narsor` binary); F1 and R14 add the restart of the local server, without which F1's outcome does not hold; KD10 names the process that writes the server texts (KTD6). Changed by Q4: R7 and R12 also keep configuration errors and `config show` English; R6 and R13 point to these exceptions. Changed pending Q5: R12 also leaves the reasons that step runners write as they are. Clarified from KD1: R12 names the controller-written details that KD1 leaves as they are (A18).

### Summary

Narsor gets a language setting `global.language` with two values, `en` and `pl`, and `en` is the default. `narsor-cli`, the TUI and the web UI show their texts in the configured language. The texts that the server writes for a person (action names and descriptions, refusal reasons, questions of the answer panel) follow the language configured for the server, so all clients of one server get them in one language. There is no `--lang` flag.

### Problem Frame

Today the language of Narsor is a mix, and nobody chose it. Most TUI labels are Polish (`src/tui/keymap.rs`, 49 of 77 files under `src/tui` hold Polish text), some newer ones are English (the help bar, the notifications of new keys). The web UI is Polish (`<html lang="pl">`, dates formatted as `pl-PL`). The CLI writes English. The server writes Polish texts that the clients show as they are: the action offers (`Zmień krok`, the descriptions in `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`), refusal reasons (`zadanie jest zakończone` in `crates/narsor-engine/src/orchestration/model.rs`), the entry-limit question (`crates/narsor-exec/src/engine/runner/step/run_loop.rs`) and the answer panel labels (`crates/narsor-protocol/src/panel/`).

Earlier plans settled the language one change at a time ("text that this work adds is English", "the new section titles are in Polish"), so each screen can mix the two. A person who does not read Polish cannot use the TUI or the web UI, and a Polish reader gets English in the CLI and in parts of the TUI. There is no setting to choose.

### Key Decisions

- KD1. **"All frontends" means the three person-facing clients:** `narsor-cli`, `narsor` (the TUI) and `narsor-web` (the browser UI), plus the server texts that they show. Server and controller binaries, logs, agent prompts and texts that observers post to GitHub or GitLab stay as they are. Rationale: these are the places a person reads Narsor's own words; the rest is for operators or for agents. Not taken: translating agent prompts (it changes what agents do, not what a person reads). Governs R1, R12.
- KD2. **One setting `global.language` with the values `en` and `pl`, default `en`, in the `global` section** so that all clients read the same value from one file. It follows the existing per-setting cascade: the environment variable `NARSOR_GLOBAL__LANGUAGE`, then the file, then the built-in `en` (no flag, see KD4). Confirmed by the person on Q2 (option 1). Not taken: one key per client section (`tui.language`, `web.language`, `cli.language`), because three keys for one preference let the clients disagree; full locale tags (`en-US`, `pl-PL`), because two languages need no regions. Governs R2, R3, R4.
- KD3. **The server writes its person-facing texts in its own configured language, the same for every client.** Decided by the person on Q1 (option 3). The client–server protocol does not change: requests carry no language, and the server sends finished text as today. All clients of one server share the language of its texts. Not taken: each request names the client's language and the server answers in it (the person chose the smaller change); the server sends message codes with parameters and every client renders them (a larger protocol change, and the web UI would need its own copy of every server text). Governs R10.
- KD4. **No `--lang` flag.** Decided by the person on Q1: the request asked for `--lang` on the CLI, but with KD3 a flag could change only the client's own texts and not the server texts, so the person dropped it. Every client takes its language only from the setting of KD2. This replaces the earlier assumption that `--lang` is a global flag of `narsor-cli` (A2). Not taken: keeping `--lang` for the client's own texts only (one command output would then mix two languages). Governs R5.
- KD5. **`--help`, usage text, argument errors of the command-line parser, configuration errors and the `config show` table stay English in this work.** Confirmed by the person on Q3 (option 1); they stay English whatever the setting. The same applies to configuration errors and the `narsor-cli config show` table, decided by the person on Q4 (option 1). Rationale: parser texts are written before the configuration is read, and they cover every flag and command of two binaries; configuration errors come from shared code in `crates/narsor-shared/src/config/` that every binary, server binaries too, prints at start-up, often before the language itself is known, and `config show` prints setting keys, sources and binary names. Not taken: translating them now (a large share of the work for text that developers and operators mostly read; for configuration errors about 100 more messages and an English fallback when the language setting itself is broken). Governs R7, R12.
- KD6. **An unknown language value is an error that names the setting and the allowed values**, like other invalid settings. Not taken: a silent fallback to English, which hides a typo such as `lang: PL-pl`. Governs R4.
- KD7. **Text that a person or an agent wrote is shown as written:** workflow YAML (state names, descriptions, option labels, gate questions), agent output, chat messages, task parameters and texts the server already stored before the change. Only Narsor's own words change language. Not taken: re-translating stored history (Narsor cannot translate free text, and stored records keep no message codes). Governs R11.
- KD8. **The web UI uses the language of the `narsor-web` process that serves it**, not a choice in the browser. Rationale: the request says the web UI follows the configuration. Not taken: reading the browser's language, or a language switch in the page (both deferred). Governs R8.
- KD9. **English becomes the default even where the UI is Polish today.** The request asks for English as the default. A person who reads the TUI or the web UI in Polish now sets `pl` once after the upgrade; the release notes and the configuration docs say so. Governs R2, R14.
- KD10. **The server side reads the same `global.language` key as the clients, and a client does not check that the server uses its language.** Every person-facing text that comes from the server side follows the language configured for the server deployment; in practice `narsor-server` writes them, and it re-renders the fixed texts that step runners store (KTD6). When a client and its server share one configuration file, both use one language. When they differ (for example a Polish TUI against a controller configured `en`), the client's own labels follow the client and the server texts follow the server; neither side warns. Not taken: a separate key for the server (`server.language`), because one machine would need two settings for one preference; a warning or a refusal on a mismatch, because it needs the protocol change that Q1 declined. Governs R10, R12.

### Requirements

**Setting and choice**

- R1. The language applies to all person-facing text that Narsor writes in `narsor-cli`, `narsor` and the browser UI of `narsor-web`, within the scope of KD1.
- R2. The configuration has one language setting with exactly two values, English and Polish, and the built-in default is English.
- R3. The language setting is read by every client and by the server from the same key and has an environment variable, like the other settings; `narsor-cli config show` shows its value and its source.
- R4. An unknown value in the file or in the environment variable stops the program with an error that names the setting and lists the allowed values.
- R5. No command-line flag chooses the language; `narsor-cli` and `narsor` have no `--lang` (KD4).

**What changes language**

- R6. In the CLI, every human-readable message, table header, status word, warning and error that Narsor writes is in the configured language, except the texts that R7 keeps English.
- R7. In the CLI, machine-readable output keeps its form whatever the language: JSON keys, enum values, exit codes and the layout that scripts parse; `--help` and parser errors stay English (KD5). Configuration errors and the `config show` table stay English too (KD5, Q4).
- R8. In the TUI and in the web UI, every label, menu entry, key description, help text, notification, placeholder, empty-state text and error message that Narsor writes is in the configured language.
- R9. Dates, times, plural forms of nouns and number formats follow the configured language in all three clients; the web page states its language to the browser.
- R10. Texts that the server writes for a person — action names and descriptions, refusal reasons, panel questions and labels, entry-limit and other step messages — are in the language configured for the server, for every client and in `--json` output too (KD3, KD10).
- R11. Text written by a person or an agent, and server texts stored before this change, are shown as stored (KD7).

**Completeness**

- R12. In either language, when the client and the server use the same language, a screen or command output that Narsor fully controls shows no text in the other language; the only exceptions are the texts of R11; the parser texts, configuration errors and the `config show` table of R7 (KD5, Q4); diagnostic details that the controller writes, which KD1 leaves as they are; and, pending Q5, the reasons that step runners write into problems, transitions and history (KTD6).
- R13. Every Narsor text that R7 does not keep English has both an English and a Polish version, and the test suite fails when one is missing.
- R14. The user documentation describes the setting, its environment variable, the default, that the server texts follow the server's setting (KD10), that a running local server must restart to change its language, and the change of default for current Polish readers.

### Key Flows

- F1. A Polish reader configures the language once
  - **Trigger:** the person upgrades Narsor and sees the TUI in English.
  - **Steps:** they add the language setting with the value `pl` to `~/.config/narsor/config.yaml`; they stop the local server (`narsor-cli daemon stop`; the next client command starts it again) and restart `narsor` and `narsor-web`.
  - **Outcome:** the TUI and the web UI are Polish, and the CLI writes Polish too, because all clients read the same setting. The local server reads the same file, so the action descriptions and refusal reasons are Polish too.
  - **Covered by:** R2, R3, R8, R9, R10, R14
- F2. A remote server in another language
  - **Trigger:** a person with the Polish setting connects the TUI to a controller whose deployment does not set the language.
  - **Outcome:** the TUI labels are Polish; the action descriptions and refusal reasons that come from the controller are English, the controller's default. The operator sets `pl` for the controller to make them Polish.
  - **Covered by:** R10, R12, KD10

### Acceptance Examples

- AE1. **Covers R2, R8.** Given no configuration file and no environment variable, when the person starts `narsor`, then every label of the task list and of the help window is English.
- AE2. **Covers R3, R5.** Given the file sets Polish and the environment variable sets English, when the person runs `narsor-cli task list`, then the client's own texts are English; `narsor-cli --lang pl task list` fails with a usage error, because the flag does not exist.
- AE3. **Covers R4.** Given the file sets the value `de`, when the person starts any client or the server, then it stops with an error that names the language setting and lists `en` and `pl`.
- AE4. **Covers R10.** Given a finished task and a server configured `pl`, when a person asks to refresh its environment from any client, then the refusal reason is Polish, whatever the language of that client.
- AE5. **Covers R7, R10.** Given the setting `pl` for both the client and the server, when a script runs `narsor-cli queue list --json`, then the keys and enum values are the same as with `en`, and only the person-facing text values are Polish.
- AE6. **Covers R11.** Given a workflow whose gate question is written in Polish, when an English client shows the gate, then the question stays Polish and the labels around it are English.

### Scope Boundaries

- Languages other than English and Polish; the setting accepts only these two values in this work.
- A language switch inside the TUI or the web page, and detection of the browser or terminal language (`LANG`).
- Translated `--help`, usage text, parser errors, configuration errors and the `config show` table (KD5, Q3, Q4).
- A `--lang` flag on `narsor-cli` or `narsor`, and any per-client or per-request language for server texts (KD3, KD4, Q1).
- Server and controller binaries' own console output and logs, agent prompts, texts that observers post to pull requests, and the documentation under `docs/` (KD1). The person-facing texts that the server sends to clients are in scope (R10).
- Translating workflow YAML, agent output or stored history (KD7).
- Considered and not built: detecting that the running local server uses another language than the client. Leaving it out lets F1 show English server texts until the restart that R14 documents; a person sees it at once and the fix is one command. Evidence that would change the call: people report the stale language after following the docs.
- Considered and not built: a fallback that keeps old binaries working with a shared file that sets `global.language`. All binaries ship and upgrade together (`dist/install.sh`), so an old binary that reads the new key is a partial upgrade, and its "unknown key" error names the key.

#### Deferred to Follow-Up Work

- Merging the two help models of the TUI (residual finding #174) before or after translation; this work translates both as they are.
- Translating `--help`, usage text, parser errors, configuration errors and the `config show` table (KD5).

### Dependencies / Assumptions

- The repository rule "write everything in English" (`AGENTS.md`) covers code, identifiers, comments and docs. The Polish half of each text pair is product content; U8 adds one line to `AGENTS.md` that says so.
- The language of server texts is a setting of the server deployment, not a value in each request; one server answers every client in one language (KD3, KD10). The client–server protocol does not change for this work.
- This plan replaces the earlier one-off language rules: `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md` (R12, A9) and `docs/brainstorms/2026-12-04-tui-contextual-help-window-requirements.md` (R14, R15). Those documents stay as history.

### Outstanding Questions

**Resolve Before Planning**

None. The questions asked on the pull request have answers:

- Q1. How does the language of a client reach the server for the texts of R10? **Answer: it does not.** The server writes its texts in its own configured language for every client (option 3), and `--lang` is dropped (KD3, KD4).
- Q2. What are the name and the values of the configuration key? **Answer: `global.language` with `en` and `pl`**, environment variable `NARSOR_GLOBAL__LANGUAGE` (option 1, KD2).
- Q3. Does this work translate `--help`, usage text and parser errors of `narsor-cli` and `narsor`? **Answer: no**, they stay English, and a later change can translate them (option 1, KD5).
- Q4. Do configuration errors and the `narsor-cli config show` table stay English? **Answer: yes**, like parser texts (option 1, KD5). R7 and R12 name them as exceptions, and U5 leaves them as they are.

**Open on the pull request (not blocking)**

- Q5. Do the reasons that step runners write stay as written? Runners write English reasons into output problems, manual transitions and workflow events (for example `entry limit reached (3/3)`, `Step 'review' chosen by <user>.`, `the agent did not give a usable output label even when asked again: …`), and clients show them in the answer panel and in history. Many of them embed agent, harness or conductor text. The plan proceeds on option 1: the server rebuilds the fixed instructions of pending inputs (KTD6), and the reasons stay as written, like controller-written details; R12 names them as an exception. Option 2: the server also recognises every reason template (about 15, several with free text inside) and rebuilds it. Option 3: runners get the language (a change to the credential-scrubbing allow-list and the Kubernetes admission policy). Only R12, KTD6 and U3 change with the answer.

**Answered during planning**

- How the texts of each client are stored and looked up, and how the web UI gets the language and its texts: KTD1, KTD3, KTD7.
- The wording of the texts: KTD2.
- How the setting reaches each server-side process: KTD6. The observer worker needs no language: it writes no person-facing text that a client shows (KD1).

### Sources / Research

- Configuration cascade and sections: `docs/user/configuration.md` (the layer table and the rule on unknown keys), `crates/narsor-shared/src/config/settings.rs` (`Section`, `SettingKey`, `LOG_LEVELS`), `crates/narsor-shared/src/config/file.rs` (`value_from_text`, `one_of`), `crates/narsor-shared/src/config/resolve.rs` (`Resolved::local_mode` as the text-to-enum accessor to copy).
- CLI global flags: `src/cli/mod.rs`; TUI flags: `src/bin/narsor.rs`; `--json` output: `docs/user/cli.md`.
- Server texts shown by clients: `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`, `crates/narsor-engine/src/orchestration/model.rs` (`environment_refresh_refusal`, `operator_command_refusal`), `crates/narsor-protocol/src/panel/`, `crates/narsor-protocol/src/controller/task/actions.rs`, `crates/narsor-protocol/src/controller/task/summary.rs` (`QueueReason::describe`), `crates/narsor-exec/src/engine/runner/step/run_loop.rs`.
- Web UI: static ES modules compiled into `narsor-web` with `include_dir!` (`crates/narsor-web/src/lib.rs`, `crates/narsor-web/ui/index.html`, `crates/narsor-web/ui/js/text.js`); Polish plural helpers in `src/tui/mod.rs` and `crates/narsor-web/ui/js/model.js`.
- Earlier one-off language rules: `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md` (R12, A9), `docs/brainstorms/2026-12-04-tui-contextual-help-window-requirements.md` (R14, R15).
- Server offer words are produced in `narsor-engine`, and the clients only draw them: `docs/solutions/design-patterns/tui-panel-actions-from-server-offer-2026-11-13.md`.
- Runner environment scrubbing is a security control: `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md` (KTD6).
- All integration test modules run in one process, so tests must not change process-wide state, and a new test file needs a `mod` line in `tests/integration/main.rs`: `docs/solutions/conventions/single-integration-test-crate-and-lean-target-2026-11-01.md` (KTD3, KTD8).

---

## Planning Contract

### Key Technical Decisions

- KTD1. **Texts live in code as English–Polish pairs, with no i18n crate (A8).** In Rust, a fixed text is a constant pair with two required fields (English, Polish), and a text with parameters is a function with an exhaustive `match` on the language. A missing translation is then a compile error, which meets R13 more strongly than a test. The pair type, the `Language` enum and the plural helper live in a new `narsor-protocol` module, because `narsor-protocol` is the lowest crate and its panel builder runs on the server (`panel::define`). Static tables such as `keymap::BINDINGS` keep `&'static str` and stay static. The web UI keeps its texts in two JSON dictionaries (KTD7). Not taken: `fluent` or `rust-i18n` (a missing key is found only at run time or by their own lint, and Polish plurals still need care); one central catalog per crate (the text loses the code context next to it).
- KTD2. **Existing wording is kept; only the missing half is written (A8).** A text that is Polish today keeps its Polish wording and gets an English one; a text that is English today keeps it and gets a Polish one. New wording reuses the terms the other half already uses (for example the view names `Taski`, `Historia`, `Automatyzacje`, `Repozytoria` in Polish, and `Tasks`, `History`, `Automations`, `Repositories` in English). Mixed texts such as `"show Taski"` are split into a clean English and a clean Polish text. Not taken: a terminology review of the Polish texts in this work (scope growth with no requirement behind it).
- KTD3. **A client sets its language once at start-up; the server passes its language explicitly (A9).** `narsor-cli` and `narsor` read `Resolved::language()` and store it in one process-wide value in the root library; client text code reads it through one accessor that first checks a per-thread override, the same pattern as `keymap::MODIFIERS_DISTINGUISHED`. Tests use the per-thread override and never set the process-wide value, because all integration tests run in one process. Client-side helpers in `narsor-protocol` (`panel::deliver`, `TaskActionSend::resolve`, `Event::description`) take the language as a parameter, because the crate has no process state. `narsor-server` gets the language through a builder on `ProtocolService` (like `with_max_concurrent_tasks`) and passes it down; one process may serve tests in both languages. Not taken: a language parameter through every client render and text function (about 1,700 call sites for one value per process); a process-wide value on the server (tests in one process need both languages).
- KTD4. **Every string that the server puts into a response for a person is in one of four classes (A10).**

  | Class | Texts | Rule |
  |---|---|---|
  | Server-translated | action offers (`tasks/actions.rs`), `action_unavailable` and `operator_command_refused` reasons (`orchestration/model.rs`), `environment_refresh_refusal`, `QueueReason::describe`, panel labels, descriptions and context (`panel::define` and its builder), the archived-storage reason, and the messages of every `ProtocolError` that a client flow can reach (task, chat, queue, repository, settings commands) | Written in the server language (KD3) |
  | Fixed wire text | panel field names that clients find by name, the `{{komentarz}}` placeholder, `EXHAUSTION_REASON_PREFIX`, `UNSPECIFIED_LOSS`, error codes, enum values | Never translated; clients show their own label (KTD5) |
  | Machine-facing English | `ProtocolError` messages of endpoints that only runners, controllers, observer workers or key rotation call | Stay English (KD1) |
  | Controller-written detail | details that the controller reports and the server stores, such as workload-loss and exhaustion details after the fixed prefix (`crates/narsor-controller-runtime/src/controller.rs`) | Shown as written (KD1, R12) |

  The inventory covers the whole server side, `crates/narsor-engine/src/` and the routes of `crates/narsor-server/src/api/`, and follows every code path that puts a `String` into a response DTO, not only the Polish literals. Not taken: keeping all `ProtocolError` messages English and mapping codes in clients (one code such as `operator_command_refused` carries many reasons, so a client cannot map it).
- KTD5. **Fixed wire keys keep their current values, and each client shows its own label for them (A11).** The panel field names `MESSAGE_FIELD`, `COMMENT_TO_AGENT`, `PATTERN_FIELD`, `EXTRA_VARIABLES_FIELD` and `COMMENT_FIELD` (`komentarz`) are both the label shown and the key that `deliver` uses (`crates/narsor-protocol/src/panel/`, `crates/narsor-web/ui/js/panel.js:9-13`). They keep their current Polish values on the wire, also in `--json`. A shared client function maps each known key to a label in the client language; the TUI, the CLI and the web UI use it at every place that shows a field name, including error messages that embed it. Workflow-defined field names are not mapped (KD7). Not taken: translating the names on the server (`deliver` then finds no value and sends an empty message with no error); renaming them to English keys (a client of the old version would break against a new server); an additive `label` field (a protocol change that KD3 rules out).
- KTD6. **Step runners get no language; the server re-renders the fixed texts that runners store (A12, A19).** Runners lose every `NARSOR_*` variable (`crates/narsor-controller/src/local/process.rs`, `is_controller_setting`) and Kubernetes runner Pods get no configuration file, with an admission policy that refuses new environment values. So `narsor-server`, which has the language, rebuilds these texts when it builds a view:
  - the entry-limit question and its field description, from `EntryLimitView` and the state id;
  - the `NO_REASON` sentinel `brak uzasadnienia` (`crates/narsor-protocol/src/display.rs`);
  - `STORAGE_DELETED_AT_ARCHIVE`, which archives store;
  - the timeout reason, whose current Polish template the server recognises and maps; the runner keeps writing it unchanged, because it is also agent input in step memory (KD1);
  - the English instructions of pending inputs that runners build from a fixed template (A19): the three output-problem instructions with the state id (`crates/narsor-exec/src/engine/runner/output/problem.rs`), the permission-decision instruction with the harness name (`crates/narsor-exec/src/engine/actions/session.rs`), and the two session-unavailable instructions (`crates/narsor-exec/src/engine/runner/human_input/delivery.rs`, `crates/narsor-exec/src/engine/runner/step/attempt.rs`). These templates move to `narsor-protocol` as one function per template that both the runner and the server use, so the server recognises exactly what the runner writes; the runner's stored text does not change.

  Pending Q5: the reasons that runners write into output problems, manual transitions and workflow events (`runner/step/run_loop.rs`, `runner/human_input/operations.rs`, `runner/output/`, `runner/lifecycle/`) stay as written, like controller-written details (KTD4), because many of them embed agent, harness or conductor text. An instruction that a conductor or an agent wrote (`runner/step/attempt.rs`, `decision.message`) is agent text (KD7).

  The mapping runs at both points that convert a pending input (`tasks/summary.rs` and `tasks/executions.rs`) and where the archived view is built. Stored literals from before the change map the same way. Not taken: forwarding `NARSOR_GLOBAL__LANGUAGE` to runners (it changes the credential-scrubbing allow-list and the Kubernetes admission policy, a security-reviewed surface, for a handful of fixed sentences).
- KTD7. **The web UI loads one JSON dictionary before its modules run (A13).** `crates/narsor-web/ui/i18n/en.json` and `pl.json` are embedded like the other UI files. `narsor-web` serves the dictionary of its configured language at one fixed address under `/ui/`, which the gateway serves without a token, so the sign-in page can use it. A new `ui/js/i18n.js` loads it with a top-level `await` and exports the lookup, the plural helper and the locale; modules that build text constants at load time keep working, because they evaluate after `i18n.js` resolves. `narsor-web` fills `index.html` at serve time (the `lang` attribute, the boot text and the `<noscript>` text) on both paths that serve it (`/ui/` and `/ui/index.html`; `/` and `/ui` only redirect); the strict content security policy rules out an inline script. Dates use `pl-PL` and `en-GB`, both with a 24-hour clock as today. Not taken: a JSON module import (`with { type: 'json' }`), which older supported browsers lack; one JS module per language (a Rust test would have to parse JavaScript to compare keys).
- KTD8. **Existing tests pin the language that their assertions use; new tests cover the other language (A14).** The test builders of the TUI and the server set the language explicitly: TUI tests that assert Polish set the per-thread override to Polish; server tests and the client test helpers `task_actions` and `task_panel` (`tests/integration/task_app_support/mod.rs`) take the language. Tests that assert today's mixed screens pin Polish, and their assertions on texts that are English today change to the new Polish half (for example the shortcut bar and the help title); this is the only change to existing assertions. Tests on a multi-thread runtime or in background tasks, which the per-thread override does not reach, assert English, the default. New tests: one English sweep per client that renders the main screens and fails on any Polish letter or known Polish word outside fixture data (R12), and Polish spot checks of each area. Not taken: rewriting about 600 Polish assertions into English (large churn that proves nothing new).
- KTD9. **CLI human lines are translated; confirmation prompts accept `y` and `yes` in both languages (A15).** Scripts read `--json` and exit codes (R7). A `[y/N]` prompt becomes `[t/N]` in Polish and accepts `y`, `yes`, `t` and `tak` in both languages, because scripts pipe `yes`. No script in the repository parses a human CLI line (checked with a search of `dist/`, `deploy/` and `examples/`).
- KTD10. **The language setting copies `global.log_level` (A16).** `SettingKey::Language` with key `global.language`, built-in `en`, a closed set `LANGUAGES`, validation with `one_of` in `value_from_text` (it trims and lowercases, so `PL` is accepted as `pl`, like other closed-set settings), and a typed accessor like `Resolved::local_mode()`. `config show` and the `init` template list it with no extra code beyond the `OPTIONAL_SETTINGS` entry. A local server that the client starts inherits the client's environment and reads the same file, so the value reaches it; a server that is already running keeps its language until restart (F1, A16).

### High-Level Technical Design

Where the language comes from and which texts follow which language:

```mermaid
flowchart TB
  CFG["global.language: env NARSOR_GLOBAL__LANGUAGE, then config file, then en"]
  CFG --> CLI["narsor-cli: process-wide client language"]
  CFG --> TUI["narsor (TUI): process-wide client language"]
  CFG --> WEB["narsor-web: serves en.json or pl.json and fills index.html"]
  CFG --> SRV["narsor-server: ProtocolService language"]
  SRV --> OFFERS["offers, refusals, panel labels, queue messages, person-facing errors"]
  RUN["step runners: no language"] --> STORED["stored fixed texts: entry-limit question, NO_REASON, timeout template, archived reason"]
  STORED --> SRV
  OFFERS --> CLI
  OFFERS --> TUI
  OFFERS --> PAGE["browser page"]
  WEB --> PAGE
  KEYS["fixed wire keys: panel field names, komentarz, exhaustion prefix"] --> LABELS["client-side labels in the client language"]
  LABELS --> CLI
  LABELS --> TUI
  LABELS --> PAGE
```

### Assumptions

- A16. The local server must restart to change its language; the docs say so (F1, R14), and nothing detects the mismatch. Old binaries that read a shared file with `global.language` stop with "unknown key"; all binaries upgrade together.
- A17. The TUI problem log (the `D` key, `src/tui/task_app/problems.rs`) stays English: it is a file for bug reports, not a screen. Conductor proposal texts that the runner writes (`crates/narsor-exec/src/conductor/response.rs`) are stored chat history (KD7). Text that `narsor-cli daemon stop` relays from the server's console is server console output (KD1).
- A19. The server also rebuilds the English instructions that runners write for pending inputs (output problem, permission decision, unavailable session), through templates shared in `narsor-protocol` (KTD6). Without it, a Polish answer panel shows these English sentences, against R12. Not taken: matching the runner's sentences by copied string patterns on the server (a later wording change in the runner silently stops the mapping); giving runners the language (KTD6).

### Sequencing

U1 first. U2 and U3 change the server; U4 builds the shared client pieces; U5 and U6 depend on U4, and U6 also on U2; U7 depends only on U1; U8 comes last. All units ship in one pull request.

---

## Implementation Units

### U1. Language type, text pair and the `global.language` setting

- **Goal:** every binary resolves `global.language`, and the clients store it for their text code.
- **Requirements:** R2, R3, R4, R5, R13; KD2, KD4, KD6; KTD1, KTD3, KTD10.
- **Dependencies:** none.
- **Files:**
  - `crates/narsor-protocol/src/i18n.rs` (new: `Language`, the text pair, the plural helper), `crates/narsor-protocol/src/lib.rs`
  - `crates/narsor-shared/src/config/settings.rs`, `crates/narsor-shared/src/config/file.rs`, `crates/narsor-shared/src/config/resolve.rs`
  - `src/language.rs` (new: process-wide client language and per-thread override), `src/client_lib.rs`, `src/main.rs`, `src/bin/narsor.rs`
  - `src/cli/init.rs` (`OPTIONAL_SETTINGS`)
  - Tests: `tests/integration/config_file.rs`, `tests/integration/config_resolve.rs`, `tests/integration/config_show.rs`, unit tests in `crates/narsor-protocol/src/i18n.rs`
- **Approach:**
  1. Add `Language { En, Pl }` with its config word, the text pair with a lookup by language, and a plural helper: English one/other, Polish one/few/many (the rule of the current `plural()` in `src/tui/mod.rs`).
  2. Add the setting as KTD10 describes and `Resolved::language()`.
  3. In `src/main.rs` and `src/bin/narsor.rs`, set the client language right after the configuration resolves and before any output that uses it.
- **Patterns to follow:** `global.log_level` (`LOG_LEVELS`, the `init` line and its tests); `controller.local.mode` with `Resolved::local_mode()`; `keymap::MODIFIERS_DISTINGUISHED` for the process value and the per-thread override.
- **Test scenarios:**
  - Covers AE3. The file sets `global.language: de`; resolution fails with a message that names `global.language` and lists `en, pl`.
  - Covers AE2. The file sets `pl` and `NARSOR_GLOBAL__LANGUAGE=en`; the resolved language is English with the environment as its source.
  - No file and no variable: English from the built-in source, and `config show` lists the row with `built-in`.
  - Polish plural helper: 1, 2, 5, 12, 22 and 25 give one, few, many, many, few and many.
  - `narsor-cli --lang pl task list` is a usage error (AE2).
- **Verification:** `config show` lists `global.language` for every binary; the `init` template test still parses the commented template in every scope.

### U2. Server texts in the server language

- **Goal:** every server-translated text of KTD4 follows the server language.
- **Requirements:** R10, R12; KD3, KD10; KTD3, KTD4, KTD5.
- **Dependencies:** U1.
- **Files:**
  - `crates/narsor-engine/src/controller_protocol/service.rs` (`with_language`), `crates/narsor-server/src/runtime.rs`
  - `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`, `.../tasks/summary.rs`, `.../tasks/panel.rs`, `.../tasks/mod.rs` (`task_actions`, `task_panel` take the language)
  - `crates/narsor-engine/src/orchestration/model.rs` (`environment_refresh_refusal`, `operator_command_refusal`), `crates/narsor-engine/src/controller_protocol/service/operator/commands.rs`
  - `crates/narsor-protocol/src/panel/` (`define` and its builder take the language; field names stay fixed), `crates/narsor-protocol/src/controller/task/summary.rs` (`QueueReason::describe`), `crates/narsor-protocol/src/controller/relay.rs` (`STORAGE_DELETED_AT_ARCHIVE` becomes a pair)
  - Person-facing `ProtocolError` sites under `crates/narsor-engine/src/` and in `crates/narsor-server/src/api/routes.rs` and `crates/narsor-server/src/api/routes/control.rs` (`registry_refusal`: one pair per `RegistryError` variant in place of its `Display` text, which stays unchanged in `narsor-exec`) (KTD4 inventory)
  - Tests: the test module of `tasks/actions.rs`, `crates/narsor-protocol/src/panel/tests.rs`, `tests/integration/orchestration.rs` (refusal table), `tests/integration/task_app_support/mod.rs`
- **Approach:**
  1. Add the language to `ProtocolService` with English as its default and wire it from `Resolved::language()` in `runtime.rs`.
  2. Pass the language into the free functions of `tasks/actions.rs` and into `panel::define`; turn each literal into a pair (KTD1, KTD2).
  3. Walk every `ProtocolError` site and classify it by KTD4; translate the person-facing ones, leave the machine-facing ones English.
  4. Keep the KTD5 keys unchanged; add a test that asserts their wire values.
- **Patterns to follow:** `with_max_concurrent_tasks` on `ProtocolService`; the existing pure-function shape of `tasks/actions.rs`.
- **Test scenarios:**
  - Covers AE4. A finished task and a service with Polish: the environment-refresh refusal is the current Polish sentence; with English, it is the English sentence.
  - A pausing task: the operator-command refusal is in the service language for both languages.
  - The panel of a gate built with English has English labels, and its message field keeps the name `Wiadomość dla agenta`.
  - Covers AE5. A queue summary serialized as JSON with Polish and with English has the same keys and enum values; only the message text differs.
  - A machine-facing error (an invalid runner snapshot) stays English with a Polish service.
  - A repository registered twice gives a Polish refusal with a Polish service and an English one with an English service.
- **Verification:** the existing server tests pass with the language pinned to Polish (KTD8); a search for Polish letters in `crates/narsor-engine/src` outside pair constants, tests and the KTD6 stored literals finds nothing.

### U3. Fixed texts that runners store, rebuilt on the server

- **Goal:** the stored fixed texts of KTD6 show in the server language, for new and old records.
- **Requirements:** R10, R11, R12; KD10; KTD6; A19; Q5.
- **Dependencies:** U2.
- **Files:**
  - `crates/narsor-engine/src/controller_protocol/service/tasks/summary.rs`, `crates/narsor-engine/src/controller_protocol/service/tasks/executions.rs`, `crates/narsor-engine/src/orchestration/model.rs` (archived view)
  - `crates/narsor-protocol/src/display.rs` (`NO_REASON` stays the stored literal; a pair holds the shown text)
  - A new module in `crates/narsor-protocol/src/` with the shared instruction templates of KTD6, and their callers in `crates/narsor-exec/src/engine/runner/output/problem.rs`, `crates/narsor-exec/src/engine/actions/session.rs`, `crates/narsor-exec/src/engine/runner/human_input/delivery.rs` and `crates/narsor-exec/src/engine/runner/step/attempt.rs`
  - Tests: the test modules of `tasks/summary.rs` and `tasks/executions.rs`, `crates/narsor-exec/src/engine/actions/` tests
- **Approach:**
  1. Add one server-side function that takes a stored text and the language and returns the text to show: it recognises the entry-limit continuation (rebuilt from `EntryLimitView` and the state id), the `NO_REASON` literal, the archived-storage literal, the timeout template and the shared instruction templates of KTD6; every other text passes through unchanged (KD7), and so do the runner-written reasons (pending Q5).
  2. Call it at both pending-input conversion points and where the archived view is built.
  3. Keep the stored data unchanged: the runner writes the same fields and texts as today, now through the shared templates.
- **Execution note:** start with a failing test that builds a summary from a pending input stored with today's Polish entry-limit text and expects the English question.
- **Test scenarios:**
  - A pending entry-limit input stored with the old Polish instruction shows the English question with the entry count and limit when the service is English.
  - A gate reason that is exactly `brak uzasadnienia` shows as the English placeholder; a real reason that contains these words stays unchanged.
  - A timeout reason in the runner's Polish template shows in the service language with the seconds kept.
  - The same pending input read through the executions endpoint shows the same text as through the summary.
  - An output-problem input that a runner stored with its English instruction shows the Polish instruction with the same state id when the service is Polish; an instruction that a conductor wrote stays as written.
- **Verification:** no runner code reads the language; the stored pending input of a new run still deserializes in the old shape.

### U4. Shared client texts and labels for fixed keys

- **Goal:** the text code that the CLI and the TUI share follows the client language, and fixed wire keys get client labels.
- **Requirements:** R6, R8, R9, R12, R13; KTD3, KTD5.
- **Dependencies:** U1.
- **Files:**
  - `crates/narsor-protocol/src/panel/` (`deliver` errors), `crates/narsor-protocol/src/controller/task/actions.rs` (`TaskActionSend::resolve` errors), `crates/narsor-protocol/src/event.rs` (`Event::description`), a field-label function next to the field-name constants
  - `src/cli/task_text.rs`, `src/cli/control_text.rs`, `src/cli/queue_text.rs`, `src/client/chat_entry_text.rs`, `src/client/task_usage_text.rs`, `src/client/usage_text.rs`, `src/client/state_rows.rs`
  - `src/tui/mod.rs` (`plural()` moves to the U1 helper)
  - Tests: `tests/integration/cli_*_text.rs` (stay English), new Polish spot checks next to them, unit tests in `crates/narsor-protocol/src/panel/tests.rs`
- **Approach:**
  1. Give the client-side `narsor-protocol` helpers a language parameter; their callers pass the client language.
  2. Add the label function for the KTD5 keys and use it at every display site of a field name.
  3. Turn the shared text functions into pairs; age words ("5 min ago" / "5 min temu") use the plural helper.
- **Test scenarios:**
  - The label of `Wiadomość dla agenta` is `Message to the agent` in English and the same text in Polish; an unknown field name passes through unchanged.
  - `deliver` with an empty required field returns an English error with the English label of the field.
  - The age of a reading of 3 minutes is `3 min ago` in English and `3 min temu` in Polish.
  - Event descriptions of a step start are in the client language.
- **Verification:** the existing English CLI text tests pass unchanged.

### U5. CLI output in the client language

- **Goal:** every human line of `narsor-cli` follows the client language.
- **Requirements:** R6, R7, R12; KD5; KTD9.
- **Dependencies:** U4.
- **Files:**
  - `src/cli/remote.rs`, `src/cli/commands/` (all command modules), `src/cli/init.rs`, `src/cli/connection_profile.rs`, `src/cli/daemon.rs` (its own lines only)
  - Tests: `tests/integration/cli_*.rs`, a new Polish CLI test file declared in `tests/integration/main.rs`
- **Approach:**
  1. Turn every human `println!`/`eprintln!` text into a pair; leave `--json`, `--help`, parser errors, configuration errors and `config show` English (KD5).
  2. Change the confirmation prompts as KTD9 describes.
- **Test scenarios:**
  - Covers AE5. `queue list --json` output keeps keys and enum values in Polish and English.
  - The `init` confirmation in Polish shows `[t/N]` and accepts `y`, `yes`, `t` and `tak`; an empty answer is no.
  - A task list in Polish has Polish headers and status words; in English, the current English output is unchanged.
- **Verification:** an English sweep of the main commands against a test server finds no Polish letter outside fixture data.

### U6. TUI in the client language

- **Goal:** every TUI text follows the client language.
- **Requirements:** R8, R9, R12, R13; KTD1, KTD2, KTD5, KTD8.
- **Dependencies:** U4; U2 for the repository refusal pairs.
- **Files:**
  - `src/tui/keymap.rs` (`BINDINGS`, scope names, `check_consistency`), `src/tui/` views, forms, notifications and help (about 1,000 literals; the largest areas are the keymap, the task-detail tabs, actions and forms, and the answer panel)
  - `src/tui/task_app/actions.rs` (`refusal_reason`, `failure_reason`), `src/tui/task_app/repositories.rs` (`field_of_refusal`), `src/tui/task_app/list.rs`, `src/tui/chooser.rs`
  - Tests: `tests/integration/tui_state.rs`, `tests/integration/tui_render.rs`, `tests/integration/tui_mouse.rs`, `tests/integration/tui_panel.rs`, `src/tui/stepped.rs`
- **Approach:**
  1. Pin Polish in the TUI test builders first, and move the assertions on today's English texts in mixed screens to their Polish half, so the tests keep passing while the texts move (KTD8).
  2. Turn the literals into pairs area by area; `keymap::check_consistency` also fails on an empty English or Polish text.
  3. `field_of_refusal` matches both language variants of the repository refusals that U2 turns into pairs, so a form error finds its field in either server language.
  4. The archived-storage message and other texts that the TUI shares with the server use the client language for the TUI's own words.
  5. Code that picks a style or a behaviour by comparing a shown text, such as `label_role` in `src/tui/task_app/list.rs` (the `nie wysłano` label is a problem), decides from the state that produced the text, so it works in both languages.
- **Test scenarios:**
  - Covers AE1. With no override, the task list and the help window render with English labels only.
  - Covers AE6. A gate whose question is written in Polish, shown in English: the question stays Polish, and the labels around it are English.
  - A repository registration refused with the server's Polish text marks the id field, as it does with the English text.
  - A help window in Polish shows the current Polish key descriptions.
  - A task that was not sent shows its label with the problem style in English and in Polish.
- **Verification:** the English sweep over the main views (task list, task detail tabs, answer panel, history, repositories, automations, help) finds no Polish letter or known Polish word outside fixture data.

### U7. Web UI in the configured language

- **Goal:** the browser page follows the language of `narsor-web`.
- **Requirements:** R8, R9, R12, R13; KD8; KTD5, KTD7.
- **Dependencies:** U1.
- **Files:**
  - `crates/narsor-web/ui/i18n/en.json`, `crates/narsor-web/ui/i18n/pl.json` (new), `crates/narsor-web/ui/js/i18n.js` (new)
  - `crates/narsor-web/src/lib.rs` (dictionary route, `index.html` filling), `crates/narsor-web/src/settings.rs`, `crates/narsor-web/src/gateway.rs`, `crates/narsor-web/src/main.rs`
  - `crates/narsor-web/ui/index.html`, `crates/narsor-web/ui/js/*.js` and `crates/narsor-web/ui/js/ui/*.js` (about 450 texts; the five `pl-PL` date calls)
  - Tests: a new Rust test in `crates/narsor-web` for dictionary parity, `tests/integration/web_ui.rs`, `crates/narsor-web/ui-tests/*.test.mjs`
- **Approach:**
  1. Carry the language from `WebSettings` into the routes; serve the dictionary and the filled `index.html` as KTD7 describes.
  2. Move texts into the dictionaries with KTD2's wording rule; plural entries hold the plural forms of each language.
  3. When `i18n.js` runs without a browser `document`, its top-level `await` reads `ui/i18n/<lang>.json` with `node:fs` instead of `fetch`, with `<lang>` from a test environment variable and Polish as its default, so load-time constants see the dictionary in the Node tests as in the browser.
- **Test scenarios:**
  - The two dictionaries have the same keys, the same placeholders per key, and the plural forms of their language; a key that only one file has fails the test.
  - Every key that a `t('…')` call in `ui/js` names exists in both dictionaries.
  - `GET /ui/` and `GET /ui/index.html` with Polish return `lang="pl"` and the Polish boot text; with English, `lang="en"`.
  - The dictionary address answers without a token.
- **Verification:** `tests/integration/web_ui.rs` checks the served dictionary instead of Polish strings inside `queues.js`; the Node tests pass where Node is installed.

### U8. Documentation and repository rules

- **Goal:** people and contributors know how to choose the language and how to add a text.
- **Requirements:** R14; KD9, KD10; A16.
- **Dependencies:** U1–U7.
- **Files:** `docs/user/configuration.md`, `docs/user/tui.md`, `docs/user/web.md`, `docs/user/cli.md`, `docs/operations/installation.md`, `AGENTS.md`
- **Approach:**
  1. Document the setting, its variable, the default, the server rule (KD10), the restart of the local server, and the change of default for Polish readers.
  2. In `AGENTS.md`, add that person-facing product texts have an English and a Polish version, and that the Polish half is the only Polish allowed in code.
- **Test expectation:** none -- documentation only.
- **Verification:** the configuration table lists `global.language` next to `global.log_level`.

---

## Verification Contract

| Gate | Command | Applies to |
|---|---|---|
| Build | `cargo build --workspace --bins` | all units |
| Tests (what CI runs) | `cargo test --workspace` | all units |
| Web UI tests (not in CI) | `node --test crates/narsor-web/ui-tests/*.mjs` | U7, when Node is installed |
| Manual smoke | run `narsor`, `narsor-cli task list` and `narsor-web` with `NARSOR_GLOBAL__LANGUAGE=pl` and without it, after `narsor-cli daemon stop` | U5–U7 |

The `#[ignore]`d process and cluster tests are not needed for this change.

---

## Definition of Done

- `cargo test --workspace` passes, including the English sweeps of U5 and U6 and the dictionary parity test of U7.
- Every Rust text that a person reads, except the texts that R7 keeps English, is a pair or an exhaustive `match` (R13); a search for Polish letters in `src/`, `crates/narsor-engine/src/` and `crates/narsor-web/ui/js/` outside pair constants, dictionaries, tests, the KTD5 fixed wire keys and the KTD6 stored literals finds nothing.
- The fixed wire keys of KTD5 have their current values.
- No runner code reads the language (KTD6).
- The docs of U8 are updated.
- No dead-end or experimental code from abandoned approaches remains in the diff.
