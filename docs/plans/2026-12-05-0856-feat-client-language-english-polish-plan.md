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
- **Means:** One language setting in the configuration file (default English), a `--lang` flag on `narsor-cli`, and translated texts in all three clients and in the texts the server writes for them.
- **Product authority:** the request of 2026-12-05 (the language switch in the configuration file with English as the default, `--lang` on the CLI, the TUI and the web UI on the configured language). The run had no dialogue with the person. Each point the request did not settle is an assumption in Key Decisions, also posted as a resolved `[A<n>]` thread on the pull request. Q1 to Q3 are open threads on the pull request.
- **Open blockers:** Q1 (how the language of a client reaches the server), Q2 (the name and the values of the configuration key) and Q3 (whether `--help` is translated) wait for the person. Each one has a working assumption (KD3, KD2, KD5), so planning can start; an answer that differs changes only the requirements that the question names.

---

## Product Contract

### Summary

Narsor gets a language setting with two values, English and Polish, and English is the default. `narsor-cli` takes `--lang` to override it for one command. The TUI and the web UI show their texts in the configured language. The texts that the server writes for a person (action names and descriptions, refusal reasons, questions of the answer panel) follow the language of the client that asks for them.

### Problem Frame

Today the language of Narsor is a mix, and nobody chose it. Most TUI labels are Polish (`src/tui/keymap.rs`, 49 of 77 files under `src/tui` hold Polish text), some newer ones are English (the help bar, the notifications of new keys). The web UI is Polish (`<html lang="pl">`, dates formatted as `pl-PL`). The CLI writes English. The server writes Polish texts that the clients show as they are: the action offers (`Zmień krok`, the descriptions in `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`), refusal reasons (`zadanie jest zakończone` in `crates/narsor-engine/src/orchestration/model.rs`), the entry-limit question (`crates/narsor-exec/src/engine/runner/step/run_loop.rs`) and the answer panel labels (`crates/narsor-protocol/src/panel/`).

Earlier plans settled the language one change at a time ("text that this work adds is English", "the new section titles are in Polish"), so each screen can mix the two. A person who does not read Polish cannot use the TUI or the web UI, and a Polish reader gets English in the CLI and in parts of the TUI. There is no setting to choose.

### Key Decisions

- KD1. **"All frontends" means the three person-facing clients:** `narsor-cli` (with `narsor-cli tui`), `narsor` (the TUI) and `narsor-web` (the browser UI), plus the server texts that they show. Server and controller binaries, logs, agent prompts and texts that observers post to GitHub or GitLab stay as they are. Rationale: these are the places a person reads Narsor's own words; the rest is for operators or for agents. Not taken: translating agent prompts (it changes what agents do, not what a person reads). Governs R1, R12.
- KD2. **One setting `global.language` with the values `en` and `pl`, default `en`, in the `global` section** so that all clients read the same value from one file. It follows the existing per-setting cascade: flag, then the environment variable `NARSOR_GLOBAL__LANGUAGE`, then the file, then the built-in `en`. Working assumption for Q2. Not taken: one key per client section (`tui.language`, `web.language`, `cli.language`), because three keys for one preference let the clients disagree; full locale tags (`en-US`, `pl-PL`), because two languages need no regions. Governs R2, R3, R4.
- KD3. **A client sends its language with each request to the server, and the server writes its person-facing texts in that language; English when the request names none.** Working assumption for Q1. Not taken: the server sends message codes with parameters and every client renders them (a larger protocol change, and the web UI would need its own copy of every server text); the server uses its own configured language for every client (one language per server, so `--lang` could not change server texts). Governs R9, R10.
- KD4. **`--lang` is a global flag of `narsor-cli` only**, so it also applies to `narsor-cli tui`. The `narsor` binary follows the environment variable and the file. Rationale: the request names the CLI; the environment variable already gives a per-run override for `narsor`. Not taken: adding `--lang` to `narsor` too (a second public flag nobody asked for; cheap to add later). Governs R5.
- KD5. **`--help`, usage text and argument errors of the command-line parser stay English in this work.** Working assumption for Q3. Rationale: they are written before the configuration is read, and they cover every flag and command of two binaries. Not taken: translating them now (a large share of the work for text that developers and operators mostly read). Governs R7.
- KD6. **An unknown language value is an error that names the setting and the allowed values**, like other invalid settings. For `--lang` it is a usage error. Not taken: a silent fallback to English, which hides a typo such as `lang: PL-pl`. Governs R4.
- KD7. **Text that a person or an agent wrote is shown as written:** workflow YAML (state names, descriptions, option labels, gate questions), agent output, chat messages, task parameters and texts the server already stored before the change. Only Narsor's own words change language. Not taken: re-translating stored history (Narsor cannot translate free text, and stored records keep no message codes). Governs R11.
- KD8. **The web UI uses the language of the `narsor-web` process that serves it**, not a choice in the browser. Rationale: the request says the web UI follows the configuration. Not taken: reading the browser's language, or a language switch in the page (both deferred). Governs R8.
- KD9. **English becomes the default even where the UI is Polish today.** The request asks for English as the default. A person who reads the TUI or the web UI in Polish now sets `pl` once after the upgrade; the release notes and the configuration docs say so. Governs R2, R14.

### Requirements

**Setting and choice**

- R1. The language applies to all person-facing text that Narsor writes in `narsor-cli`, `narsor`, `narsor-cli tui` and the browser UI of `narsor-web`, within the scope of KD1.
- R2. The configuration has one language setting with exactly two values, English and Polish, and the built-in default is English.
- R3. The language setting is read by every client from the same file and has an environment variable, like the other settings; `narsor-cli config show` shows its value and its source.
- R4. An unknown value in the file, in the environment variable or in `--lang` stops the program with an error that names the setting and lists the allowed values.
- R5. `narsor-cli --lang <en|pl>` uses that language for one run and wins over the environment variable and the file.

**What changes language**

- R6. In the CLI, every human-readable message, table header, status word, warning and error that Narsor writes is in the chosen language.
- R7. In the CLI, machine-readable output keeps its form whatever the language: JSON keys, enum values, exit codes and the layout that scripts parse; `--help` and parser errors stay English (KD5).
- R8. In the TUI and in the web UI, every label, menu entry, key description, help text, notification, placeholder, empty-state text and error message that Narsor writes is in the configured language.
- R9. Dates, times, plural forms of nouns and number formats follow the chosen language in all three clients; the web page states its language to the browser.
- R10. Texts that the server writes for a person — action names and descriptions, refusal reasons, panel questions and labels, entry-limit and other step messages — reach each client in that client's language, and in `--json` output too.
- R11. Text written by a person or an agent, and server texts stored before this change, are shown as stored (KD7).

**Completeness**

- R12. In either language, a screen or command output that Narsor fully controls shows no text in the other language; the only exceptions are the texts of R11 and the parser texts of R7.
- R13. Every Narsor text has both an English and a Polish version, and the test suite fails when one is missing.
- R14. The user documentation describes the setting, its environment variable, `--lang`, the default and the change of default for current Polish readers.

### Key Flows

- F1. A Polish reader configures the language once
  - **Trigger:** the person upgrades Narsor and sees the TUI in English.
  - **Steps:** they add the language setting with the value `pl` to `~/.config/narsor/config.yaml`; they restart `narsor` and `narsor-web`.
  - **Outcome:** the TUI and the web UI are Polish, and the CLI writes Polish too, because all clients read the same setting.
  - **Covered by:** R2, R3, R8, R9
- F2. One CLI command in another language
  - **Trigger:** a person with the Polish setting runs `narsor-cli --lang en task show <id>` to paste the output in an English issue.
  - **Outcome:** the output is English, including the action descriptions that come from the server; the next command without `--lang` is Polish again.
  - **Covered by:** R5, R6, R10

### Acceptance Examples

- AE1. **Covers R2, R8.** Given no configuration file and no environment variable, when the person starts `narsor`, then every label of the task list and of the help window is English.
- AE2. **Covers R3, R5.** Given the file sets Polish and the environment variable sets English, when the person runs `narsor-cli task list`, then the output is English; with `--lang pl` added, it is Polish.
- AE3. **Covers R4.** Given the file sets the value `de`, when the person starts any client, then it stops with an error that names the language setting and lists `en` and `pl`; given `--lang de`, `narsor-cli` exits with a usage error.
- AE4. **Covers R10.** Given a finished task and an English client, when the person asks to refresh its environment, then the refusal reason is English; a Polish client sees the Polish reason for the same task at the same time.
- AE5. **Covers R7, R10.** Given `--lang pl`, when a script runs `narsor-cli queue list --json`, then the keys and enum values are the same as with `--lang en`, and only the person-facing text values are Polish.
- AE6. **Covers R11.** Given a workflow whose gate question is written in Polish, when an English client shows the gate, then the question stays Polish and the labels around it are English.

### Scope Boundaries

- Languages other than English and Polish; the setting accepts only these two values in this work.
- A language switch inside the TUI or the web page, and detection of the browser or terminal language (`LANG`).
- Translated `--help`, usage text and parser errors (KD5, Q3).
- A `--lang` flag on `narsor` (KD4).
- Server and controller binaries' own output and logs, agent prompts, texts that observers post to pull requests, and the documentation under `docs/` (KD1).
- Translating workflow YAML, agent output or stored history (KD7).

### Dependencies / Assumptions

- The repository rule "write everything in English" (`AGENTS.md`) covers code, identifiers, comments and docs. The Polish texts of the product are product content and stay allowed; planning decides whether `AGENTS.md` should say so.
- Planning keeps the language a per-request value on the server, not a server setting, so one server can answer an English and a Polish client at the same time (KD3).

### Outstanding Questions

**Resolve Before Planning** (asked on the pull request; planning may start on the working assumption)

- Q1. How does the language of a client reach the server for the texts of R10? Recommended: each request names the language, and the server answers in it (KD3). Other options: message codes with parameters rendered by each client; the server's own configured language for every client.
- Q2. What are the name and the values of the configuration key? Recommended: `global.language` with `en` and `pl`, environment variable `NARSOR_GLOBAL__LANGUAGE` (KD2). Other options: `global.lang`; one key per client section; locale tags `en-US` and `pl-PL`.
- Q3. Does this work translate `--help`, usage text and parser errors of `narsor-cli` and `narsor`? Recommended: no, they stay English and a later change can translate them (KD5). Other option: translate them now, so `--lang pl --help` is Polish.

**Deferred to Planning**

- How the texts of each client are stored and looked up, and how the web UI gets the language and its texts from `narsor-web`.
- The English wording of the texts that are Polish today, and the Polish wording of those that are English today.
- Whether the observer and controller binaries need the setting at all, given KD1.

### Sources / Research

- Configuration cascade and sections: `docs/user/configuration.md` (the layer table and the warning on unknown keys), `crates/narsor-shared/src/config/settings.rs` (`Section`, `SettingKey`).
- CLI global flags: `src/cli/mod.rs`; TUI flags: `src/bin/narsor.rs`; `--json` output: `docs/user/cli.md`.
- Server texts shown by clients: `crates/narsor-engine/src/controller_protocol/service/tasks/actions.rs`, `crates/narsor-engine/src/orchestration/model.rs` (`environment_refresh_refusal`), `crates/narsor-protocol/src/panel/`, `crates/narsor-protocol/src/controller/task/actions.rs`, `crates/narsor-exec/src/engine/runner/step/run_loop.rs`.
- Web UI: static ES modules compiled into `narsor-web` (`crates/narsor-web/src/lib.rs`, `crates/narsor-web/ui/index.html`, `crates/narsor-web/ui/js/text.js`); Polish plural helpers in `src/tui/mod.rs` and `crates/narsor-web/ui/js/model.js`.
- Earlier one-off language rules: `docs/plans/2026-11-28-2158-feat-tui-task-list-keys-and-help-plan.md` (R12, A9), `docs/brainstorms/2026-12-04-tui-contextual-help-window-requirements.md` (R14, R15).
