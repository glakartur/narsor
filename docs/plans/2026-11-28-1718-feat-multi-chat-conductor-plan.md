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
- **Open blockers:** None. Assumptions are in Key Decisions and Outstanding Questions.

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
- Resume for non-chat conductor work.
- The warning log for prompts over 96 KiB proposed in the bug document.

**Outside this work**

- Changing how the conductor decides, proposes, or acts.

### Outstanding Questions

**Deferred to Planning**

- Which harness adapters support resume of a conductor session; those that do not always use the fresh-with-history path (R5).
- Where the thread list and session ids are stored: a new file in the `ConductorStore` directory or a field on chat entries, and the migration for R3.
- What marks "agent works" in the *Rozmowa* tab (step status or events) and in the *Dyrygent* tab (the pending command).
- The glyph of the standing state, and the exact words of R13 (Polish, ASD-STE100 style, as the tab's other words).
- Where the main thread appears in the list (first after "new chat" is the assumption).
- Which unread thread gets a mark when a gate summary lands in the main thread.

### Dependencies / Assumptions

- The harness CLI supports `--resume` for the conductor's session in the real runtime; the fake harness of the tests does not prove this. Verify on a host with the real CLI.
- A "pop-up" is every window drawn over the screen: `src/tui/form/confirm.rs`, `src/tui/chooser.rs`, `src/tui/keymap.rs`, `src/tui/task_app/actions.rs`, `src/tui/task_app/new_task/layout.rs`.
- "The line above the chat list" in *Rozmowa* is the top rule of the step strip (`render_step_strip`, `STEP_STRIP_ROWS` 3 to 2), which also carried the follow label.

### Sources / Research

- `docs/bugs/NARSOR-1124-001.md` — decision 1 and the options.
- `crates/narsor-exec/src/conductor/store.rs`, `invoke.rs`, `chat.rs` — chat stream and one-shot invocation.
- `src/tui/task_app/tabs/conductor.rs`, `conversation.rs` — the two tabs; `src/tui/spinner.rs` — the one loading marker; `src/tui/style.rs` — `Role::Live` (green), `Role::Attention` (yellow).
