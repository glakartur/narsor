---
title: Multi-Chat Conductor - Plan
type: feat
date: 2026-11-28
topic: multi-chat-conductor
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Multi-Chat Conductor - Plan

## Goal Capsule

- **Objective:** An operator can hold several separate conversations with the conductor of one task and return to any of them later, with the conductor remembering that conversation. While an agent works, the operator sees that it works.
- **Means:** Chat threads stored in `ConductorStore`, and `--resume` of the conductor's harness session to continue a thread (option A of `docs/bugs/NARSOR-1124-001.md`, decision 1; chosen by the person).
- **Product authority:** The task request and `docs/bugs/NARSOR-1124-001.md`. Decision 2 of that document (chat cost in task cost) is not in this work.
- **Open blockers:** None. Assumptions are in Key Decisions and the Planning Contract.
- **Execution profile:** One PR; code. Each unit leaves `cargo test --workspace` green. Product Contract preservation: unchanged in meaning; the deferred-to-planning questions are now resolved by KTDs.
- **Stop conditions:** Stop and ask if the real harness CLI cannot resume a conductor session (KTD3), or if `chat.jsonl` cannot take a thread id without breaking older readers (KTD1).

## Product Contract

### Summary

The *Dyrygent* tab gets a list of chats above the history. The first (left) item creates a new chat. Each chat is a thread stored with the task; the conductor continues a thread by resuming its harness session. The TUI also gets four related changes: no top line above the chat list, padding in pop-up windows, and a processing indicator in the *Rozmowa* and *Dyrygent* tabs.

### Problem Frame

Today the conductor chat is one stream (`ConductorStore::append_chat` in `crates/narsor-exec/src/conductor/store.rs`). Every conductor call is one-shot: it builds a new snapshot and sets `resume_session: None` (`crates/narsor-exec/src/conductor/invoke.rs`). Topics mix in one history, and the conductor has no memory of earlier turns except what the snapshot carries. In the *Rozmowa* tab the "follows" label sits in the top rule, far from the text it concerns, and nothing shows that an agent is still working.

### Key Decisions

- **Threads live in `ConductorStore`; the harness session resumes a thread.** Governs R1, R2, R5. (session-settled: user-directed — chosen over threads only in the UI with history in each snapshot: the person chose option A, which keeps a thread across clients and gives the conductor real memory.)
- **A resumed turn still gets a fresh task snapshot.** Governs R5. The task changes between turns; a resumed session alone would answer from old state. Assumption, safest option.
- **Old chat entries move into one main thread.** Governs R3. No history is lost or rewritten; entries with no thread id belong to it.
- **Non-chat conductor work stays one-shot** (gate summaries, titles, proposals). Governs R6. Their chat entries appear in the main thread. Assumption, safest option: it keeps their behavior as it is.
- **If a resume fails, the turn runs as a fresh call with the thread history in the snapshot.** Governs R5. The operator loses no answer. Option not taken: show the error and stop — worse for the operator.
- **Scope covers protocol, TUI, web, and CLI**, as listed in the ticket. The TUI-only changes (R9–R13) do not touch web. Assumption: the ticket's list of surfaces is the scope.

### Requirements

**Chat threads**

- R1. A task has any number of chat threads; each has an id, a title, and a creation time. An operator creates a thread, lists them, and sends a message to a chosen one.
- R2. The history of a thread is read and appended per thread; a message and its answer always land in the same thread.
- R3. Chat entries written before this change appear in a main thread, unchanged and in order. A task with no chat gets a main thread on first use.
- R4. The title of a new thread is the start of its first message, cut to a short fixed length. An operator may rename it later only if planning finds it cheap; it is not required.

**Continuing a thread**

- R5. The conductor stores the harness session id of each thread and resumes it for the next chat turn of that thread; when there is no session or the resume fails, the turn runs fresh with the thread history in the snapshot (Key Decisions).
- R6. Gate summaries, titles, and proposals do not use thread sessions and do not break them.
- R7. A thread continues after a restart of the server.

**Surfaces**

- R8. The API in `narsor-protocol` takes an optional thread id on chat calls and returns threads; a call with no thread id acts on the main thread, so existing clients keep working.
- R9. The *Dyrygent* tab shows the chat list above the history; the first item on the left creates a new chat; the selected chat shows its history. The web UI and the CLI expose the same: list, create, send to, and read a thread.

**TUI changes**

- R10. In the *Dyrygent* tab and in the *Rozmowa* tab, the line above the list (chat list, step list) is removed and the list moves up one row. The *Rozmowa* strip keeps its blank-free layout: list row, then rule.
- R11. Every pop-up window of the TUI (for example the confirmation to send text to the chat) keeps one space between its text and the frame, left and right.
- R12. Below the text of the *Rozmowa* tab a one-row processing indicator shows that the agent works, in motion, or that it does not, standing still. It is green or amber in both states.
- R13. The indicator in R12 also shows the follow state that the top bar showed: when following, a word that says so; when not following, the key `f` and a word that says how to turn following on. The follow label leaves the top bar.
- R14. Below the chat in the *Dyrygent* tab the same indicator shows while the conductor processes a message; it disappears when the processing ends. It carries no follow state.

### Key Flows

- F1. New chat and continue
  - **Trigger:** The operator selects the first item of the chat list and sends a message.
  - **Steps:** A thread is created; the conductor answers and its session id is stored; later the operator selects the thread and sends again; the conductor resumes the session.
  - **Covered by:** R1, R2, R5, R7, R9

### Acceptance Examples

- AE1. **Covers R3.** Given a task with 12 old chat entries, when the operator opens the *Dyrygent* tab after the update, then one main thread lists all 12 in order and no other thread exists.
- AE2. **Covers R5.** Given a thread with a stored session id that the harness no longer accepts, when the operator sends a message, then the operator gets an answer from a fresh call and the thread keeps its history.
- AE3. **Covers R12, R13.** Given an agent working and following off, when the operator looks under the text, then a moving green or amber marker shows with `f` and the words that turn following on.
- AE4. **Covers R14.** Given the conductor answered, when processing ends, then the indicator under the chat is gone.
- AE5. **Covers R11.** Given the send confirmation is open, then a space separates its text from the frame on both sides, also in the narrowest supported terminal.

### Scope Boundaries

**Deferred for later**

- Chat cost in task cost (decision 2 of `docs/bugs/NARSOR-1124-001.md`), including subagents in the counter.
- Delete, archive, or search of threads.
- An unread mark on a thread.
- Resume for non-chat conductor work.
- The warning log for prompts over 96 KiB proposed in the bug document.

**Outside this work**

- Changing how the conductor decides, proposes, or acts.

### Outstanding Questions

**Resolved in planning**

- Harness adapters: `claude-code` resumes; the others take the fresh-with-history path until verified (KTD3).
- Storage and migration: a thread index file and an optional thread id on each chat entry (KTD1).
- "Agent works" marker: the running step in *Rozmowa*, the pending invocation in *Dyrygent* (KTD6).
- Glyph of the standing state and the words of R13: set in U6 (KTD6), in Polish, ASD-STE100 style, as the tab's other words.
- The main thread is first after "new chat" (KTD2).
- An unread mark for a gate summary in the main thread: not built; added to Deferred for later.

### Dependencies / Assumptions

- The harness CLI supports `--resume` for the conductor's session in the real runtime; the fake harness of the tests does not prove this. Verify on a host with the real CLI.
- A "pop-up" is every window drawn over the screen: `src/tui/form/confirm.rs`, `src/tui/chooser.rs`, `src/tui/keymap.rs`, `src/tui/task_app/actions.rs`, `src/tui/task_app/new_task/layout.rs`.
- "The line above the chat list" in *Rozmowa* is the top rule of the step strip (`render_step_strip`, `STEP_STRIP_ROWS` 3 to 2), which also carried the follow label.

### Sources / Research

- `docs/bugs/NARSOR-1124-001.md` — decision 1 and the options.
- `crates/narsor-exec/src/conductor/store.rs`, `invoke.rs`, `chat.rs` — chat stream and one-shot invocation.
- `src/tui/task_app/tabs/conductor.rs`, `conversation.rs` — the two tabs; `src/tui/spinner.rs` — the one loading marker; `src/tui/style.rs` — `Role::Live` (green), `Role::Attention` (yellow).

---

## Planning Contract

### Key Technical Decisions

- KTD1. **Thread storage: `threads.json` plus an optional `thread_id` on `ChatEntry`.** `ConductorStore` gets a `threads.json` (atomic write, versioned like `state.json`) holding the thread list: id, title, `created_at`, and `session_id`. `ChatEntry` gets `#[serde(default)] thread_id: Option<String>`. An entry with no `thread_id` belongs to the main thread, so `chat.jsonl` needs no rewrite (R3, R7, R8). The main thread has the fixed id `main` and exists from first read. Not taken: one `chat.jsonl` per thread — it forces a migration of old history and breaks the global `sequence` that `read_chat_after` and the TUI poll use.
- KTD2. **Sequence stays global; reads filter by thread.** `read_chat_thread(thread_id, after)` filters the one stream. The list shows "new chat", then the main thread, then the other threads by last activity.
- KTD3. **`claude-code` resumes; other adapters run fresh with history.** `AgentRequest.resume_session` exists, `claude_code.rs` builds `--resume`, and the harness run returns a `session_id`. The invoker sets `resume_session` only for a `ReplyToChat` request with a stored session id on a harness in a new `RESUMABLE_HARNESSES` const (starts with `claude-code`). Other harnesses, and any failed resume, take the history path (R5, AE2). The claude CLI ties a session to the working directory, so the working directory of a thread must stay the same between turns; verify on a host with the real CLI.
- KTD4. **A resumed turn gets a fresh snapshot; a fresh turn also gets the thread history.** `SnapshotInput` adds the earlier entries of the thread only on the fresh path. A resumed session already holds the turns it answered, so a resumed turn gets only the thread entries the session has not seen: those written since the operator message the last answer replied to (gate decisions, proposals, executed or undone decisions, error turns), without the answers the session gave itself.
- KTD5. **Only `ReplyToChat` uses thread sessions.** Gate summaries, titles, and proposals keep `resume_session: None`, write to the main thread, and never change a stored session id (R6).
- KTD6. **One shared activity row.** `src/tui/spinner.rs` gets a standing frame; a new row widget draws it in `Role::Live` or `Role::Attention` in both states. *Rozmowa* is "works" when the selected conversation's step runs; *Dyrygent* is "works" when the conductor view shows a pending invocation or `awaits_answer()`. The follow label moves from `render_step_strip` into the *Rozmowa* row (R12–R14).
- KTD7. **API is additive.** The operator command `ConductorChat` gets `thread_id: Option<String>` and `new_thread: bool` (a new thread may take a client-chosen id); the chat read (`ConductorReadQuery`) gets a `thread` query parameter; `ConductorView.threads` lists the threads. No `thread_id` means `main` (R8). There are no separate list or create routes, and `ChatMessageRequest` does not change, because no route reads it. A client uses thread fields only when `ConductorView.threads` is not empty, because an older runner drops them without an error. Not taken: a new API version — no existing shape changes.
- KTD8. **A failed resume is retried once without `resume_session`.** The stored `session_id` is replaced when the retry answers.

### Assumptions

- A thread title is the first 40 characters of its first message; rename is not built (R4).
- A message to an unknown thread is rejected with an error; it does not create the thread.
- The fake harness can report a `session_id` and reject `--resume`; if not, U2 extends `tests/fixtures/harness/fake_harness.sh`.

### System-Wide Impact

- `narsor-protocol` types serve server, TUI, web, and CLI: one additive change with four consumers (U4, U5, U8).
- `ConductorView` in `crates/narsor-protocol/src/controller/conductor.rs` gains the thread list; older clients ignore it.

---

## Implementation Units

| U-ID | Title | Files | Depends on |
|---|---|---|---|
| U1 | Thread storage and migration | `conductor/store.rs` | none |
| U2 | Session resume in the invoker | `conductor/invoke.rs`, `actor.rs`, `snapshot.rs` | U1 |
| U3 | Thread-aware operator commands | `narsor-engine` commands, `narsor-exec/src/api` | U1 |
| U4 | Protocol and client types | `narsor-protocol`, `narsor-api-client`, `src/client_lib.rs` | U3 |
| U5 | TUI chat list in *Dyrygent* | `tabs/conductor.rs` | U4 |
| U6 | Activity row and strip change | `spinner.rs`, `conversation.rs`, `conductor.rs` | U5 |
| U7 | Pop-up padding | `form/confirm.rs`, `chooser.rs`, `keymap.rs`, `task_app/actions.rs`, `new_task/layout.rs` | none |
| U8 | Web UI and CLI | `conductor.js`, `src/cli/remote.rs` | U4 |

### U1. Thread storage and migration

- **Goal:** Threads, titles, and session ids persist; old history is the main thread.
- **Requirements:** R1, R2, R3, R4, R7
- **Files:** `crates/narsor-exec/src/conductor/store.rs`; test `tests/integration/conductor_store.rs`
- **Approach:** KTD1, KTD2. Add a thread type with `load_threads`, `create_thread`, `read_chat_thread`, `set_thread_session`. Follow the atomic-write and version check of `load_state` and `save_state`.
- **Test scenarios:**
  - Covers AE1. A store with 12 old entries and no `threads.json` lists one main thread with all 12 in order.
  - A created thread and a saved session id survive a new `ConductorStore` over the same directory (R7).
  - Entries of two threads read back apart; the global sequence is unchanged.
- **Verification:** `cargo test --test integration conductor_store`.

### U2. Session resume in the invoker

- **Goal:** A chat turn resumes its thread's session; a failure falls back to history.
- **Requirements:** R5, R6, R7
- **Files:** `crates/narsor-exec/src/conductor/invoke.rs`, `actor.rs`, `snapshot.rs`, `chat.rs`; `tests/integration/conductor_invoke.rs`, `tests/fixtures/harness/fake_harness.sh`
- **Approach:** KTD3–KTD5, KTD8. `Invocation` carries the thread id; the answer carries the harness `session_id`; `finish` stores it. `QueuedRequest::for_chat` takes the thread id from the entry.
- **Test scenarios:**
  - Covers F1. The second message to a thread passes `--resume <id>` from the first answer.
  - Covers AE2. The harness rejects the resume; the operator still gets an answer and the thread keeps its entries.
  - A gate summary between two chat turns leaves the stored session id unchanged.
  - A harness outside `RESUMABLE_HARNESSES` gets no `resume_session`, and its snapshot holds the thread history.
- **Verification:** `env -u ORCHESTRATOR_ACTION_ID cargo test --test integration conductor_invoke`.

### U3. Thread-aware operator commands

- **Goal:** Send, read, list, and create work per thread.
- **Requirements:** R1, R2, R8
- **Files:** `crates/narsor-engine/src/controller_protocol/service/operator/commands.rs`, `crates/narsor-engine/src/orchestration/operator_commands.rs`, `crates/narsor-exec/src/api/mod.rs`, `crates/narsor-exec/src/api/dto.rs`, `crates/narsor-exec/src/conductor/view.rs`; `tests/integration/conductor_chat.rs`
- **Approach:** KTD7. No thread id maps to `main`. Keep the existing message length check.
- **Test scenarios:**
  - A message with no thread id lands in the main thread; with an id, in that thread, with its answer in the same thread (R2).
  - A message to an unknown thread is rejected.
- **Verification:** `cargo test --test integration conductor_chat`.

### U4. Protocol and client types

- **Goal:** Wire types and clients carry thread data.
- **Requirements:** R8
- **Files:** `crates/narsor-protocol/src/api.rs`, `crates/narsor-protocol/src/controller/conductor.rs`, `crates/narsor-api-client/src/lib.rs`, `src/client_lib.rs`
- **Approach:** Additive fields with `#[serde(default)]`; follow the wire-name test `chat_entry_types_keep_their_wire_names` in `api.rs`.
- **Test scenarios:** A request body with no `thread_id` still parses; a `ChatEntryDto` from an older server parses with no thread.
- **Verification:** `cargo test -p narsor-protocol`.

### U5. TUI chat list in *Dyrygent*

- **Goal:** The tab shows the chat list above the history; the first item creates a chat.
- **Requirements:** R9, R10 (*Dyrygent* part)
- **Files:** `src/tui/task_app/tabs/conductor.rs`, `src/tui/chat.rs`, `src/tui/keymap.rs`; `tests/integration/tui_conversation.rs`
- **Approach:** Draw the list as the step strip is drawn (`render_step_strip`): one row of items, no top rule, "nowy czat" first on the left. Selection state lives in `Conductor`. A send goes to the selected thread; a send on "nowy czat" creates the thread (R4).
- **Test scenarios:**
  - Covers F1. Selecting "nowy czat" and sending creates a thread and selects it.
  - Switching threads shows each thread's own history.
  - The list has no top rule row (R10).
- **Verification:** `cargo test --test integration tui_conversation`.

### U6. Activity row and strip change

- **Goal:** The indicator and the strip change of R10 to R14.
- **Requirements:** R10, R12, R13, R14
- **Files:** `src/tui/spinner.rs`, `src/tui/task_app/tabs/conversation.rs` (`render_step_strip`; `STEP_STRIP_ROWS` 3 to 2), `src/tui/task_app/tabs/conductor.rs`, `src/tui/style.rs`
- **Approach:** KTD6. The follow words leave the top rule and enter the row; the top rule is removed and the steps move up. The *Dyrygent* row has no follow state and is absent when idle.
- **Test scenarios:**
  - Covers AE3. Step running and following off: the row shows a moving glyph, `f`, and the words that turn following on.
  - Covers AE4. After the conductor answers, the *Dyrygent* row is gone.
  - Agent not working: the glyph stands still and is green or amber.
  - The strip has two rows and the top bar has no follow label.
- **Verification:** `cargo test --test integration tui_conversation`; run the TUI once to check the layout.

### U7. Pop-up padding

- **Goal:** Every pop-up has one space between text and frame, left and right.
- **Requirements:** R11
- **Files:** `src/tui/form/confirm.rs`, `src/tui/chooser.rs`, `src/tui/keymap.rs`, `src/tui/task_app/actions.rs`, `src/tui/task_app/new_task/layout.rs`
- **Approach:** One shared block helper with one column of horizontal padding, used by every pop-up. Widths such as the 44 columns of `confirm.rs` grow only where the text needs it and still fit the narrowest terminal.
- **Test scenarios:** Covers AE5. A table-driven test renders each pop-up in the narrowest terminal and finds a blank column inside both frame sides.
- **Verification:** `cargo test --workspace`.

### U8. Web UI and CLI

- **Goal:** Web and CLI list, create, send to, and read a thread.
- **Requirements:** R9
- **Files:** `crates/narsor-web/ui/js/ui/tabs/conductor.js`, `src/cli/remote.rs`, `src/cli/task_text.rs`
- **Approach:** CLI: a `--thread` option on the chat send and read commands, and a thread list command. Web: a thread selector above the chat that sends `thread_id`.
- **Test scenarios:** A CLI send with `--thread` reaches that thread; a send without it reaches `main`.
- **Verification:** `cargo test --workspace`.

---

## Verification Contract

| Gate | Command | When |
|---|---|---|
| All tests | `cargo test --workspace` (CI adds `--locked`) | Before the work is reported done |
| Conductor invoke tests | `env -u ORCHESTRATOR_ACTION_ID cargo test --test integration conductor_invoke` | U2; the variable is set inside a narsor action |
| Real resume | Manual, on a host with the real `claude` CLI: two messages to one thread; the second shows memory of the first | Before merge; the fake harness does not prove it |

## Definition of Done

- R1–R14 and AE1–AE5 each have a passing test or the manual resume check.
- `cargo test --workspace` passes.
- An old task with chat history shows one main thread with the same entries.
- Abandoned-attempt code is removed from the diff.
- The pages of `docs/user/` that describe the *Dyrygent* tab and the conductor CLI commands mention threads.

## Risks & Dependencies

- Real `claude --resume` with `--print`, `--json-schema`, and the read-only sandbox is not proved by the fake harness (KTD3); the manual gate covers it.
- A session tied to the working directory breaks if the scratch directory of an isolated run changes between turns (KTD3).
- The history fallback makes prompts larger; prompts above 96 KiB go through stdin (`docs/bugs/NARSOR-1124-001.md`), and U2 keeps the snapshot budget.
