---
title: Prompt author header and complete Raw view - Plan
type: feat
date: 2027-01-01
topic: prompt-author-header
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Prompt author header and complete Raw view - Plan

## Goal Capsule

- **Objective:** A reader of a conversation sees at a glance who wrote each prompt the agent received — a person, Narsor or the conductor — in the TUI, the web UI and `narsor-cli`; and the Raw view shows every datum of a record, so a person can see why a renderer chose a role.
- **Means:** The prompt author (`PromptAuthor`) selects the header label through one shared label table in `narsor-protocol` (KTD1); each client only adds its own colour (KTD3, KTD6).
- **Product authority:** GitHub issue #317 (owner-written, with decisions). Other utterance headers (agent, harness, `UserMessage`) are not active scope.
- **Execution profile:** one pull request, units U1–U7 in dependency order. Standard depth.
- **Stop conditions:** stop and ask if a change would alter the wire shape of `ChatElement` or `ConversationEntryDto`, or the header of a non-prompt element.
- **Who finishes:** the implementing agent runs `cargo test --workspace` and the web Node tests, then hands back; committing and opening the PR follow the workflow.
- **Open blockers:** none.

---

## Product Contract

Product Contract unchanged.

### Problem Frame

Every `ChatElement::Prompt` renders as `USER` in the user colour, also for engine reprompts and conductor prompts. The header `USER · Narsor` contradicts itself. The data is already correct: the engine sets `author` on the prompt element. The Raw view shows only the raw line, which does not hold the author or the purpose.

### Requirements

**Prompt header**

- R1. The author of a prompt selects the header name: `User` → `USER`; `Engine`, `EngineUser`, `Unrecognized` and absent → `NARSOR`; `Conductor` → `CONDUCTOR`.
- R2. A prompt header shows one name, then the rest of the header as today (`<NAME> · sent · <time>`); it never shows `USER · Narsor` or `USER · Conductor`.
- R3. Each name has its own header colour in the TUI: user cyan (as today), conductor `CONDUCTOR_BROWN`, and a new Narsor colour distinct from user, agent and conductor.
- R4. With colours off in the TUI, the label alone identifies the author.
- R5. An `EngineUser` prompt shows as `NARSOR` in the Narsor colour and keeps a visible mark that the text embeds user content.
- R6. The rule lives in the shared TUI transcript rendering, so the Conversation tab and the Progress tab show the same result.
- R7. The mapping from author to label lives in one place in `crates/narsor-protocol/src/chat.rs`; the TUI, the web UI and the CLI take their labels from it (the web UI through the same values, not a divergent table).
- R8. The web UI shows the same labels and a header tone per author (user, Narsor, conductor) in `styles.css`.
- R9. `narsor-cli conversation` prefixes a Narsor prompt line with the same label, without colour.

**Raw view**

- R10. The Raw view of an entry shows the entry number, timestamp, source (`narsor` or harness), the subagent (id and name) when present, every classified element with all its fields (for a prompt: `kind`, `author`, `purpose`, `resumed_session`), and the raw line byte for byte as today.
- R11. An absent field shows as absent (for example `author: (none)`), never as a default.
- R12. R10–R11 apply to the whole-transcript raw mode and to the raw display of one entry, in the Conversation and Progress tabs, and to the raw display of the web UI.
- R13. The engine writes `author` and `purpose` into the raw line of a new Narsor prompt entry (`crates/narsor-exec/src/engine/actions/session.rs`).

**Docs and comments**

- R14. `docs/user/agents.md` describes the three header names and colours and the `EngineUser` mark, replacing the current paragraph about prompt authors.
- R15. The doc comment of `Styles::chat_header` names the conductor colour correctly (brown).

### Acceptance Examples

- AE1. An engine reprompt renders `NARSOR · sent · …` in the Narsor colour in both tabs.
- AE2. A conductor prompt renders `CONDUCTOR · sent · …` in the conductor colour.
- AE3. A person's answer renders `USER · sent · …` in cyan.
- AE4. A prompt element without `author` (old record) renders as `NARSOR`; its Raw view shows `author: (none)`.
- AE5. The Raw view of a prompt shows author, purpose, entry number, timestamp, source and all element fields.
- AE6. A new Narsor prompt entry's stored raw line contains `author` and `purpose`.
- AE7. The web UI and `narsor-cli` show the same labels for AE1–AE3.

### Scope Boundaries

- `ChatElement::UserMessage` keeps `USER · Operator`; a separate issue follows when a case is found.
- Other utterance headers (agent, harness, system) keep their current form.
- No new `--raw` flag or raw mode in `narsor-cli`: it has none today; its Narsor lines already print the raw line.
- No migration of old records; no wire-format change to `ChatElement` or `ConversationEntryDto` beyond the added raw-line keys (R13).
- The conductor chat (TUI *Conductor* tab) keeps its transcript and its raw view as they are; it does not use the agent-conversation adapter.

Considered and not built:

- A server-served label endpoint for the web UI. The web UI is static, embedded files; a mirror plus a Rust drift test (KTD6) closes the drift risk with no new route. Would change if the web UI started to fetch other display metadata from the server.
- Node UI tests in CI. `node --test crates/narsor-web/ui-tests/` is not part of `cargo test` (`docs/dev/building-and-testing.md`); the drift check is therefore a Rust test. Would change if CI adds Node.

#### Deferred to Follow-Up Work

- Rename the test `the_conductors_entries_are_magenta_and_the_operators_cyan` in `tests/integration/tui_render.rs`: its name says magenta, the colour is brown. Out of scope (test naming only).
- `UserMessage` header form (`USER · Operator`), when a case is found (issue #317).

### Key Decisions

- `EngineUser` is Narsor, with a mark (issue decision). Governs R1, R5.
- Absent and `Unrecognized` authors are Narsor (issue decision). Governs R1, R11.
- The web UI receives the shared labels from the same source as the Rust clients, and a test catches drift. Governs R7, R8. Mechanism: KTD6.

### Sources

- `src/tui/conversation.rs` `voice()`, `agent_transcript_entry`; `src/tui/transcript/entry.rs` `TranscriptPresentation::role_label`, `utterance_header`; `src/tui/transcript/state.rs` `raw_lines`, `lines_for`; `src/tui/style.rs` `chat_header`.
- `crates/narsor-web/ui/js/ui/tabs/conversation.js` (`AUTHOR`, `Entry` raw toggle); `crates/narsor-web/ui/js/model.js`; `crates/narsor-web/ui/styles.css`.
- `src/cli/commands/task_read.rs` `conversation_entry_lines`.
- Prior plans: `docs/plans/2026-10-04-1930-refactor-tui-unified-transcript-event-plan.md`, `docs/plans/2026-10-11-1723-feat-tui-transcript-views-plan.md`.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **One prompt-label table in `narsor-protocol`.** `crates/narsor-protocol/src/chat.rs` gets a small speaker type (user, Narsor, conductor) derived from `Option<PromptAuthor>`, with its upper-case label (`USER`, `NARSOR`, `CONDUCTOR`), a flag for "embeds user content" (true only for `EngineUser`), the mark text, and one function that returns the full header label for an `Option<PromptAuthor>`. `PromptAuthor::label()` (`Narsor`, `Narsor + user`, …) is removed; its two callers (TUI `voice()`, CLI `conversation_entry_lines`) move to the new table. Rationale: R7 names this file; removing the old label leaves one table, not two. Colour is not in the protocol (see `docs/solutions/design-patterns/tui-step-icon-mapping-lives-in-the-tui-not-the-protocol-2026-11-12.md`: display looks stay in the client; only the shared words are shared, like `narsor_protocol::display::provisioning_guidance`).
- KTD2. **The `EngineUser` mark is the suffix ` (user content)` on the name.** The header reads `NARSOR (user content) · sent · <time>`. It is one name plus a mark, so R2 holds; it needs no colour, so R4 holds; it does not look like a second author, unlike the old `Narsor + user`. Rejected: a separate body line (lost when the card is folded) and an icon (needs a legend, fails R4 in a plain terminal).
- KTD3. **Narsor colour in the TUI: bold ANSI magenta (`Color::Magenta`).** It is free in the conversation scale (user cyan, agent green, conductor indexed 130 brown, error red, system and technical dark grey), it is one of the 16 ANSI colours that `src/tui/style.rs` requires for text, and yellow is reserved for "needs you". A new `TranscriptPresentation::Narsor` variant carries it, with `role_label` `NARSOR`; without colour it is bold, like the other speaking roles.
- KTD4. **Prompt headers drop the speaker part.** For a prompt, the header is `<label> · <kind label> · <time>` with the label from KTD1. Every other element keeps `ROLE · speaker · kind · time` (scope boundary). The change is in `agent_transcript_entry` / `voice()` in `src/tui/conversation.rs`, which both tabs use (R6).
- KTD5. **The Raw view gets a record block built by the agent-conversation adapter.** `TranscriptEntry` gets an optional, shared (`Arc`) list of record lines. `src/tui/conversation.rs` builds it once per source entry and gives it to every card of that entry; `TranscriptState` shows it above `raw_display(raw)` in the global Raw mode and in the per-entry raw display. Entries without a record (the conductor chat) render as today. Record layout, one field per line:

  ```text
  entry: 3
  timestamp: 2027-01-01T21:52:07+00:00
  source: narsor
  subagent.id: (none)
  subagent.name: (none)
  element 1:
    kind: prompt
    text: "Fix the answer …"
    resumed_session: "s-1"
    purpose: "reprompt"
    author: (none)
  raw:
  {"event":"prompt",…}
  ```

  A present value is its JSON form (so an empty string and an absent field differ); an absent value is `(none)` (R11); `timestamp` is RFC 3339 UTC, as `narsor-cli` prints it; `source` is the wire value: `narsor`, or the harness stream `stdout` or `stderr` (the "harness" of R10). The lines go through the same terminal sanitising as other transcript text. This block is directional: exact spacing is the implementer's call, the field set and `(none)` are not.
- KTD6. **The web UI mirrors the labels and the field lists in `model.js`; a Rust test checks the mirror.** `crates/narsor-web/ui/js/model.js` exports the prompt-header function (author wire value → label, with the mark), the per-kind field lists and a `rawRecordLines(entry)` builder with the KTD5 layout. Because the server omits default-valued non-`Option` fields from the JSON, the mirror's field lists carry each field's serde default, and `rawRecordLines` fills a missing non-`Option` key with it, so the web Raw view matches the TUI (KTD7). A test in `crates/narsor-web/src/lib.rs` reads `model.js` with `include_str!` and fails when a protocol label, the mark, or a per-kind field list is missing from it. This follows the existing precedent `the_web_ui_explains_each_provisioning_cause_like_the_other_clients`. Rejected: serving labels from the server (new route and fetch for four constants, against the wire-change boundary).
- KTD7. **Element field lists live next to `ChatElement`.** `chat.rs` gets a function that returns, for one element, its wire `kind` and every field name with its value or absence, written as an exhaustive destructuring without `..`, so a new field fails to compile until it is listed. Only an `Option` field can be absent and print `(none)`; a non-`Option` field with a serde default (`Thinking.redacted`, `RunResult.is_error`, `ToolResult.truncated`, `AgentQuestion.options`, …) always prints its value (`false`, `""`, `[]`, `null`), because the deserialized struct cannot tell an omitted default from a written one. A companion constant lists the field names per kind for the web drift test (KTD6). `Unrecognized` has kind `unrecognized` and no fields.
- KTD8. **The engine writes `author` and `purpose` as their wire values in the raw prompt line.** In `open_conversation` (`crates/narsor-exec/src/engine/actions/session.rs`) the author already resolved for the element (`request.author.unwrap_or(Engine)`) is computed once and used for both the element and the raw JSON, so the two cannot disagree.

### High-Level Technical Design

```mermaid
flowchart TB
  P["narsor-protocol chat.rs<br/>prompt label table (KTD1)<br/>element field lists (KTD7)"]
  E["narsor-exec session.rs<br/>raw line + author, purpose (KTD8)"]
  T["src/tui/conversation.rs<br/>header (KTD4) + record block (KTD5)"]
  S["src/tui/transcript state.rs<br/>Raw mode and per-entry raw"]
  C["src/cli task_read.rs<br/>[LABEL] prefix"]
  W["narsor-web model.js mirror (KTD6)<br/>conversation.js, styles.css"]
  D["narsor-web lib.rs drift test"]
  E -->|stored entry| T
  P --> T
  P --> C
  T --> S
  P -.->|checked by| D
  D -.->|reads| W
```

### Assumptions

- **Narsor colour is ANSI magenta (KTD3).** Not taken: blue (already `Role::Link`), an indexed 256 colour (breaks the "16 ANSI colours for text" rule in `src/tui/style.rs`), yellow (reserved for attention).
- **`EngineUser` mark text is ` (user content)` (KTD2).** Not taken: `+ user` (reads as a second author, the defect this issue removes), an icon (fails R4).
- **The web UI gets the labels as a tested mirror in `model.js` (KTD6).** Not taken: a server field or route (wire change, out of scope) and Node tests as the guard (not in CI).
- **`source` in the Raw view is the wire value (`narsor`, `stdout`, `stderr`).** The scope says "narsor or harness"; `stdout` and `stderr` are the two harness streams and are more exact. Not taken: collapsing them to `harness` (loses which stream).
- **Values in the record block are JSON-encoded.** This keeps multi-line prompt text on one line and separates `""` from `(none)`. Not taken: raw multi-line values (ambiguous with the next field line).
- **The prompt `text` field is listed in full in the record block.** R10 says "all its fields". Not taken: truncating it (would hide a field the requirement lists); the transcript wraps long lines.
- **`narsor-cli` prints `[NARSOR]` also for a prompt without author.** Today it prints no label then. R1 makes absent mean Narsor, and R9 asks for the same label. Not taken: keeping the unlabeled line (drifts from the TUI and web UI).
- **The web prompt header keeps the purpose after the label** (`NARSOR · reprompt`), because it has no `sent`/time part today; the web entry meta already shows number and time. Only the author word changes (`You` → `USER`, `narsor` → `NARSOR`, `conductor ⚡` → `CONDUCTOR`). Not taken: restructuring the web header (not in scope).

### System-Wide Impact

- Three clients (TUI, web UI, CLI) change their visible prompt label together; the protocol table and the drift test keep them aligned.
- The raw prompt line gains two keys. Readers treat the raw line as diagnostic text: `narsor-cli` prints it whole, the conductor copies it into context files. No reader parses these keys, so old readers are unaffected, and old records simply lack them.
- `TranscriptPresentation` gains a variant; every exhaustive `match` on it (style, line rendering) must cover it. The compiler lists them.

### Risks

- Existing tests assert `USER · Narsor · sent · ` (`src/tui/conversation.rs` test `a_long_prompt_previews_five_lines_and_expands_the_rest_once`, `tests/integration/tui_conversation.rs` near line 363). They are expected to change to `NARSOR · sent · `; update them, do not delete them.
- The record block makes one raw card taller. Scrolling and selection in `TranscriptState` count visual lines through `lines_for`, so the block must go through the same path, not be drawn beside it.

---

## Implementation Units

### U1. Prompt label table and element field lists in the protocol

- **Goal:** one source for the prompt header label, the `EngineUser` mark and the per-kind element field lists.
- **Requirements:** R1, R5, R7, R11; KTD1, KTD2, KTD7.
- **Dependencies:** none.
- **Files:** `crates/narsor-protocol/src/chat.rs` (code and its `mod tests`).
- **Approach:**
  1. Add the speaker type and the label function (KTD1) and the mark constant (KTD2).
  2. Remove `PromptAuthor::label()`; callers move in U3 and U5.
  3. Add the element field function and the per-kind field-name constant (KTD7).
- **Patterns to follow:** `ToolResultStatus::label` and the `Unrecognized` handling in the same file.
- **Test scenarios** (`crates/narsor-protocol/src/chat.rs`, `mod tests`; catches a wrong mapping at the source, misses client rendering):
  - `every_prompt_author_maps_to_one_of_three_labels` — table-driven over `None`, `Engine`, `EngineUser`, `Unrecognized`, `Conductor`, `User`: labels are `NARSOR`, `NARSOR (user content)`, `NARSOR`, `CONDUCTOR`, `USER`; only `EngineUser` has the mark. Covers AE4 (absent → `NARSOR`).
  - `the_three_prompt_labels_differ_without_colour` — the speaker labels for user, Narsor and conductor are pairwise different and none contains another as a prefix.
  - `element_fields_list_every_field_and_mark_absent_ones` — a prompt with `author: None`, `resumed_session: Some("s-1")` gives kind `prompt`, fields `text`, `resumed_session`, `purpose`, `author` in that order, `author` absent, `purpose` `"step"`; one sample of every other variant gives the same field names as the per-kind constant.
- **Verification:** the protocol crate compiles with no `PromptAuthor::label` left; tests pass.

### U2. Author and purpose in the raw prompt line

- **Goal:** a new Narsor prompt entry carries `author` and `purpose` in its stored raw line.
- **Requirements:** R13; KTD8.
- **Dependencies:** none.
- **Files:** `crates/narsor-exec/src/engine/actions/session.rs`, `tests/integration/actions_agent.rs`.
- **Approach:** in `open_conversation`, resolve the author once, then write both keys, with their serde wire values, into the JSON next to `event`, `harness`, `resumed_session`, `prompt`; build the element from the same values.
- **Patterns to follow:** the existing reprompt integration test that reads each attempt's conversation (`conversations.read(...)` and `prompt_element`) in `tests/integration/actions_agent.rs`.
- **Test scenarios** (`tests/integration/actions_agent.rs`; the real executor path with the fake harness, catches a raw line built apart from the element):
  - Covers AE6. Extend the existing reprompt test (the one asserting `RepromptedBy::Engine` and the two attempts' purposes): the raw line of attempt 1 parses as JSON with `"author": "engine"` and `"purpose": "step"`; attempt 2 has `"author": "engine"` and `"purpose": "reprompt"`, and both equal the element's `author` and `purpose`.
- **Verification:** the test passes; `cli_conversation_text.rs` tests that use a hand-written raw line still pass.

### U3. TUI prompt header: one name, Narsor colour

- **Goal:** both tabs show `USER`, `NARSOR` (with the mark for `EngineUser`) or `CONDUCTOR` as the only name in a prompt header, each in its own colour.
- **Requirements:** R1–R6, R15; KTD3, KTD4.
- **Dependencies:** U1.
- **Files:** `src/tui/transcript/entry.rs`, `src/tui/style.rs`, `src/tui/conversation.rs` (and its `mod tests`), `tests/integration/tui_conversation.rs`, `tests/integration/tui_render.rs`.
- **Approach:**
  1. Add `TranscriptPresentation::Narsor` with role label `NARSOR`; cover it in `chat_header` (bold magenta; bold without colour) and `chat_body` (neutral).
  2. In `voice()` map the prompt speaker to `Operator`, `Narsor` or `Conductor`; build the prompt header per KTD4 with the KTD1 label.
  3. Fix the `chat_header` doc comment: conductor brown, Narsor magenta (R15); add Narsor to the module doc list of conversation kinds.
  4. Update the two existing assertions of `USER · Narsor · sent · ` to `NARSOR · sent · `.
- **Patterns to follow:** `the_conductors_entries_are_magenta_and_the_operators_cyan` and `without_colour_the_roles_are_told_apart_by_their_words` (`fg_of`, `row_of`, `screen`) in `tests/integration/tui_render.rs`; `conversation_tab(...)` and the Progress-tab setup (`set_tab(DetailTab::Progress)`) in the same file.
- **Test scenarios:**
  - `src/tui/conversation.rs` `mod tests`, `a_prompt_header_names_its_author_only` — table-driven over authors `Engine`, `EngineUser`, `Conductor`, `User`, `None`: header starts with `NARSOR · sent · `, `NARSOR (user content) · sent · `, `CONDUCTOR · sent · `, `USER · sent · `, `NARSOR · sent · `; no header contains `USER · Narsor` or `USER · Conductor`. Covers AE1–AE4 (text). Catches a wrong mapping in the shared adapter; misses colour.
  - `tests/integration/tui_render.rs`, `a_prompt_header_has_the_colour_of_its_author_in_both_tabs` — parameterized over the Conversation tab and the Progress tab, one attempt with an engine reprompt, a conductor prompt and a user prompt: `NARSOR` is bold `Color::Magenta`, `CONDUCTOR` is `Color::Indexed(130)`, `USER` is `Color::Cyan`, and `AGENT` stays green. Covers AE1, AE2, AE3. Catches a tab that bypasses the shared adapter or a style mix-up.
  - `tests/integration/tui_render.rs`, `without_colour_the_prompt_authors_differ_by_their_label` — same page with `Styles::new(true)`: the screen contains `NARSOR · sent`, `CONDUCTOR · sent`, `USER · sent`, and no cell of those headers has a foreground colour.
  - `src/tui/style.rs` has no own test for the new arm; the render tests above cover it.
- **Verification:** both tabs show the three labels in three colours; the old `USER · Narsor` text appears nowhere in `src`.

### U4. TUI Raw view: record block

- **Goal:** the whole-transcript Raw mode and the per-entry raw display show the entry metadata and every element field above the raw bytes, in both tabs.
- **Requirements:** R10–R12; KTD5, KTD7.
- **Dependencies:** U1.
- **Files:** `src/tui/transcript/entry.rs`, `src/tui/transcript/state.rs`, `src/tui/conversation.rs` (and its `mod tests`), `src/tui/transcript/tests.rs`.
- **Approach:**
  1. Add the optional shared record lines to `TranscriptEntry` with a builder method; default none.
  2. In `src/tui/conversation.rs`, build the record once per `ConversationEntryDto` (all its elements, via the U1 field function) and attach it to every card of the entry.
  3. In `TranscriptState::lines_for`, in both raw branches, emit the record lines (technical presentation) before `raw_display(&entry.raw)`. `raw_lines()` keeps the first card of a shared source line, which carries the whole-entry record, so each record shows once.
- **Patterns to follow:** `a_step_profile_entry_shows_the_request_the_clamp_and_the_rationale` and the `lines(entries, DisplayMode::Raw, false)` helper in `src/tui/conversation.rs` tests.
- **Test scenarios:**
  - `src/tui/conversation.rs` `mod tests`, `the_raw_view_of_an_old_prompt_shows_every_field_and_none_for_the_author` — entry 7 from source `narsor`, no subagent, one prompt with `author: None`, purpose `Step`, `resumed_session: Some("s-1")`: Raw-mode lines contain `entry: 7`, the RFC 3339 timestamp, `source: narsor`, `subagent.id: (none)`, `kind: prompt`, `purpose: "step"`, `resumed_session: "s-1"`, `author: (none)`, `raw:`, and the raw line text unchanged. Covers AE4, AE5.
  - `src/tui/conversation.rs` `mod tests`, `the_raw_view_of_a_subagent_entry_with_two_elements_lists_both_once` — a stdout entry from subagent `("call-1", "explore")` with a tool call and agent text: `subagent.id: "call-1"` and `subagent.name: "explore"` appear once, `element 1:` and `element 2:` appear once each, the raw bytes appear once. Catches a record repeated per element or lost in the fold.
  - `src/tui/transcript/tests.rs`, `the_selected_raw_entry_shows_its_record_and_an_entry_without_one_shows_raw_only` — toggling `toggle_selected_raw` on a card with a record shows the record then the raw text; a card without a record (conductor-style) shows only the raw text, as today.
- **Verification:** the Raw mode in Conversation and Progress shows the block (both tabs use the same adapter and state, so the adapter-level tests cover both); the conductor chat raw view is unchanged.

### U5. CLI prompt label

- **Goal:** `narsor-cli conversation` prefixes a Narsor prompt line with the shared label.
- **Requirements:** R9; KTD1.
- **Dependencies:** U1.
- **Files:** `src/cli/commands/task_read.rs`, `tests/integration/cli_conversation_text.rs`.
- **Approach:** in `conversation_entry_lines`, every `ChatElement::Prompt` of a Narsor entry prints `[<label>] <raw text>` with the KTD1 label, author present or not.
- **Test scenarios** (`tests/integration/cli_conversation_text.rs`):
  - `a_narsor_prompt_line_carries_the_label_of_its_author` — table-driven over `Engine`, `EngineUser`, `Conductor`, `User`, `None`: the line contains `[NARSOR]`, `[NARSOR (user content)]`, `[CONDUCTOR]`, `[USER]`, `[NARSOR]`; each label equals the protocol label for that author. Covers AE7 (CLI half).
  - Keep `a_narsor_entry_prints_its_own_text_once` passing (the raw text still appears once).
- **Verification:** tests pass; no ANSI escape in the output.

### U6. Web UI labels, tones and Raw view

- **Goal:** the web UI shows the same prompt labels with one header tone per author, and its raw display shows the record block.
- **Requirements:** R7, R8, R10–R12; KTD5, KTD6.
- **Dependencies:** U1 (the drift test reads the protocol table).
- **Files:** `crates/narsor-web/ui/js/model.js`, `crates/narsor-web/ui/js/ui/tabs/conversation.js`, `crates/narsor-web/ui/styles.css`, `crates/narsor-web/src/lib.rs` (`mod tests`), `crates/narsor-web/ui-tests/model.test.mjs`.
- **Approach:**
  1. In `model.js`, export the prompt label function (wire author → label with the mark; unknown or missing → `NARSOR`), a speaker tone key (`user`, `narsor`, `conductor`), the per-kind field lists, and `rawRecordLines(entry)` with the KTD5 layout (values via `JSON.stringify`, absent → `(none)`).
  2. In `conversation.js`, replace `AUTHOR` with the model function; give the prompt `msg-head` a tone class per speaker; in `Entry`, show `rawRecordLines(entry)` above the decoded raw text when raw is on.
  3. In `styles.css`, add three header tones (user, Narsor, conductor) for light and dark themes, using the existing custom-property pattern; all text stays text nodes (CSP, no `innerHTML`).
- **Patterns to follow:** `the_web_ui_explains_each_provisioning_cause_like_the_other_clients` in `crates/narsor-web/src/lib.rs`; `role-*` classes and `--*` variables in `styles.css`.
- **Test scenarios:**
  - `crates/narsor-web/src/lib.rs`, `the_web_ui_names_prompt_authors_like_the_other_clients` — for each author (and `None`) the protocol label and the mark text appear in `model.js`, and for each kind in the protocol field-name constant the JS field list appears in `model.js`. Fails when a label or field list drifts. Covers AE7 (web half). Catches drift in words; misses runtime JS behaviour.
  - `crates/narsor-web/ui-tests/model.test.mjs`, `a prompt header names its author like the TUI` — `engine`, `engine_user`, `conductor`, `user`, missing, `something_new` → `NARSOR`, `NARSOR (user content)`, `CONDUCTOR`, `USER`, `NARSOR`, `NARSOR`.
  - `crates/narsor-web/ui-tests/model.test.mjs`, `the raw record lists every field and none for an absent one` — an entry with a prompt without author gives lines with the entry number, timestamp, `source: narsor`, `subagent.id: (none)`, `kind: prompt`, `author: (none)`, `purpose: "step"`; a thinking element without a `redacted` key gives `redacted: false`, as the TUI does. Covers AE4, AE5 (web).
- **Verification:** `cargo test -p narsor-web` and `node --test crates/narsor-web/ui-tests/*.mjs` pass; the `embedded_interface_texts_are_english` test still passes.

### U7. Documentation

- **Goal:** the user docs describe the new headers, colours, mark and Raw view in one place each.
- **Requirements:** R14, R15 (comment done in U3).
- **Dependencies:** U3–U6.
- **Files:**
  - `docs/user/agents.md` — replace the paragraph "The conversation shows who wrote each prompt: Narsor, Narsor + user …" with the three names, their TUI colours (cyan, magenta, brown), the `(user content)` mark, and that an old prompt without author shows as `NARSOR`. This is the one owning place.
  - `docs/user/tui.md` — the reading-tabs line (`v` changes the view or shows the raw entry, `Ctrl+V` the raw source of all): say the raw view shows the entry number, time, source, subagent and element fields above the raw line; link to `agents.md` for prompt names. Add magenta (Narsor prompts) to the *Colours* section only if that section lists conversation colours after the edit; otherwise link.
  - `docs/user/cli.md` — `narsor-cli conversation`: a prompt line starts with `[USER]`, `[NARSOR]`, `[NARSOR (user content)]` or `[CONDUCTOR]` before its text; link to `agents.md` for the meaning of the mark.
  - `docs/user/web.md` — the *Conversation* bullet: prompt headers name the author; *raw* shows the entry fields and the raw line.
- **Approach:** follow `docs/dev/writing-docs.md` (one place per topic, update every old description); keep the `docs_links` test passing.
- **Test expectation:** none beyond the existing `docs_links` test -- documentation only.
- **Verification:** `grep -rn "Narsor + user" docs/user` finds nothing; `docs_links` passes.

---

## Verification Contract

| Gate | Command | Proves |
|---|---|---|
| Workspace tests | `cargo test --workspace` | U1–U5, the web drift test (U6), `docs_links` (U7) |
| Web rules | `node --test crates/narsor-web/ui-tests/*.mjs` | U6 JS behaviour (not in CI; run locally) |
| Build | `cargo build --workspace --bins` | binaries next to each other for integration tests |
| Lint | `cargo clippy --workspace --all-targets` and `cargo fmt --check` | crate conventions |

No `#[ignore]`d test is needed: the change touches no process lifecycle, real harness or cluster.

---

## Definition of Done

- Every acceptance example AE1–AE7 has a passing test named in U1–U6.
- No header in `src`, `crates` or `tests` contains `USER · Narsor` or `USER · Conductor`; `PromptAuthor::label` and the `Narsor + user` text are gone.
- The record block shows in the Raw mode and the per-entry raw display of the Conversation and Progress tabs and in the web raw display; the conductor chat raw view is unchanged.
- The four user docs in U7 are updated; `docs/user/agents.md` is the only place that explains the prompt names.
- `cargo test --workspace` and the web Node tests pass.
- No abandoned-attempt code, commented-out code or unused helpers remain in the diff.
