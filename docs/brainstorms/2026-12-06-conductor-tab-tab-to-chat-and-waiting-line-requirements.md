---
date: 2026-12-06
topic: conductor-tab-tab-to-chat-and-waiting-line
---

# Conductor tab: Tab into the chat box, one waiting line instead of the panel

## Summary

On the TUI *Conductor* tab, `Tab` opens the box for writing to the conductor
and leaves it, the same way `Tab` enters and leaves the answer panel on
*Progress* and *Conversation*. The `c` key goes away. The full answer panel
is not shown on this tab: when something waits for the operator, the tab
shows one collapsed line that says who waits and for what, and that the
answer is given on *Progress*.

---

## Problem Frame

The *Conductor* tab works differently from the other tabs of the task
details:

- The operator opens the chat box with `c`. On *Progress* and
  *Conversation*, `Tab` enters the panel where the operator writes, so the
  operator must remember a second way to start writing.
- The answer panel (an agent's question, an approval, a failed step, a
  conductor proposal) takes the bottom of the *Conductor* tab, as on the
  other tabs. It takes space from the chat, and inside the chat box `Tab`
  moves the focus into that panel, so two writing places compete on one tab.
- The collapsed panel shows only `[TAB] answer`. It does not say who waits
  or for what, so on the *Conductor* tab the operator cannot see why the
  task stopped without leaving the chat.

---

## Requirements

**Keys of the chat box**
- R1. On the *Conductor* tab, `Tab` (and `Shift+Tab`) in the tab content
  opens the chat box with the focus on it, when the conductor can be written
  to.
- R2. In the chat box, `Tab` (and `Shift+Tab`) leaves the box. The typed text
  stays as a draft, as it does today when the box is left with `Esc`.
- R3. `Esc` in the chat box also leaves it and keeps the text. `Esc` outside
  the box goes back to the task list, as today.
- R4. The `c` key no longer opens the chat box. The key line of the tab and
  the help (`?`) name `Tab` as the key to write.
- R5. `Enter` on the *Conductor* tab keeps its meaning: it expands or
  collapses the selected chat entry.
- R6. When the conductor cannot be written to (unavailable, loading, failed
  read), `Tab` does not open the box and says why, as `c` does today.

**The waiting line**
- R7. On the *Conductor* tab, the answer panel is never expanded and never
  takes the focus. In the chat box, `Tab` does not move the focus into the
  panel any more.
- R8. When the task waits for the operator, the tab shows one collapsed line
  in place of the panel. The line names who waits and for what:
  - an agent's question → the agent waits for your answer;
  - an agent's approval or permission request → the agent waits for your
    approval;
  - the entry limit of a step → the workflow waits for your decision on the
    entry limit;
  - a problem the step reported → the workflow waits for your reaction to a
    problem;
  - a failed step → the workflow waits for your reaction to a failed step;
  - a conductor proposal → the conductor waits for your decision on its
    proposal;
  - a failed provisioning → the task waits for you: provisioning failed;
  - a wait the client does not recognize, or whose content has not arrived →
    the task waits for you.
- R9. The line also shows the state (step) of the wait, its age, `n/m` when
  more than one thing waits, and that the answer is given on *Progress*.
- R10. When nothing waits for the operator, the tab shows no line, even when
  the server offers forms (a message to a working agent, the choice of an
  exit) or a draft is kept in the panel.
- R11. The line follows the waits as they change: it appears, changes text
  or goes away when the task's waits change, without a key press.

**Ways into the panel from the list**
- R12. `Enter` on the task list while the *Conductor* tab is selected opens
  the task's details on *Progress* when the task waits, and expands the
  panel there with the focus on it, as `Enter` does today on the other tabs.
  When nothing waits, `Enter` opens the details on *Conductor*.
- R13. `.` (choose the exit) while the *Conductor* tab is selected switches
  to *Progress* and opens the *Action* form there, as it does today on the
  other tabs.

---

## Acceptance Examples

- AE1. **Covers R1, R2, R4.** Given the *Conductor* tab with a ready
  conductor, when the operator presses `Tab`, the chat box opens with the
  focus; when the operator types "hi" and presses `Tab`, the box loses the
  focus and "hi" stays as a draft. `c` does nothing on the tab.
- AE2. **Covers R5.** Given a long chat entry is selected, when the operator
  presses `Enter`, the entry expands; it does not open the chat box.
- AE3. **Covers R7, R8, R9.** Given the agent of step `review` asked a
  question 2 minutes ago, when the operator opens the *Conductor* tab, the
  bottom of the tab shows one line like "The agent waits for your answer ·
  review · 2m · answer on Progress", and no part of the panel takes the
  focus with `Tab`.
- AE4. **Covers R10.** Given the agent works and the server offers only the
  message-to-agent form, the *Conductor* tab shows no waiting line.
- AE5. **Covers R12.** Given the *Conductor* tab is selected and the task
  waits for an answer, when the operator presses `Enter` on the task in the
  list, the details open on *Progress* with the panel expanded and focused.

---

## Success Criteria

- The operator starts and ends writing with the same key on *Conductor*,
  *Progress* and *Conversation*.
- On the *Conductor* tab, the operator sees why the task waits without
  leaving the chat, and the chat keeps the whole height of the tab when
  nothing waits.
- A planner can implement the change without inventing key behavior or the
  texts of the waiting line.

---

## Scope Boundaries

- No change to the keys of other tabs, or to the answer panel itself on
  *Progress* and *Conversation*.
- No answering of a wait on the *Conductor* tab.
- No status line for a working agent on the *Conductor* tab when nothing
  waits.
- No change to the web UI or the CLI.

---

## Key Decisions

- `Tab` is the writing key, `Enter` keeps expanding entries: this makes the
  *Conductor* tab consistent with *Progress* and *Conversation*, where `Tab`
  enters the writing panel and `Enter` expands an entry.
- The wait is answered only on another tab: `Tab` then has one meaning on
  *Conductor*, and the chat box and the answer panel do not compete for the
  focus. The cost is one tab switch for the operator.
- The line shows only real waits: a line for a working agent would repeat
  what the tab's status line and activity marker already show.
- `Enter` and `.` from the list switch to *Progress*: both mean "answer
  now", and the panel cannot open on *Conductor*.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R8][Technical] The exact English wording of each line, and
  whether the line keys on the wait kind of the task row or on the form kind
  the server offers when both are present.
- [Affects R4][Technical] Whether `Tab` gets its own key-map entry for the
  *Conductor* tab, so the help and the key line list it from the key map.
