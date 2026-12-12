# Terminal interface (TUI)

Reference for `narsor`, the full-screen terminal interface: panels, keys, forms and the conversation view. Operator commands live in [the CLI reference](cli.md).

## TUI (`narsor`)

The full-screen terminal interface: a `lazygit`-shaped console over the
control plane (`/control/v1`). There is one mode. The server is the one the
configuration names: the local server of `--root` (started when none runs),
or a remote control plane with `--server` /
`NARSOR_SERVER` and a token (see [Connect to a server](connecting.md)).
Run `narsor --server https://control.example` to open the TUI against a remote
server. The TUI opens even when the server cannot be reached and keeps
trying; without a connection the data is greyed with its age, and actions
that change state are blocked with the reason. Use `narsor-cli --server https://control.example ...` for CLI commands.

```text
narsor · local ● live ▾ Tasks     harness claude-code (config) · slots 2/3 · ? 1 · ! 1
╭▸ Tasks ──────────────────╮╭ Zmiana API zamówień ─────────────────────────────────────────╮
│  ●  NAR-14 Edycja pars…  ││ Zmiana API zamówień · NAR-12                    implement v3 │
│     edit · 14m           ││ Jira NAR-12 ↗   PR !482 ↗   running · step 3/5 · 14m         │
│──────────────────────────││ Conversation  Progress  Events  Conductor  State  Info       │
││ ?  Zmiana API zamówień  ││───────────────────│   Read src/api.rs                        │
││    3m                   │││ ● review_api     │   Edit src/api.rs  +12 −3                │
│──────────────────────────││───────────────────│ │ assistant: Zmieniam sygnaturę…         │
│  !  Migracja bazy dany…  ││╭ ? Waiting for you: approval · 3m ──────────────────────────╮│
│                          │││ the answer panel                                           ││
│                          ││╰────────────────────────────────────────────────────────────╯│
│                          ││                                                              │
╰──────────────────────────╯╰──────────────────────────────────────────────────────────────╯
Esc menu  ? help                                claude 5h 1% ↻4h10m · 7d 90% ↻2d3h
```

**The screen.** There is no frame around the screen: the first row is the
header — the connection and its state on the left, then the name of the
view shown (`▾ Tasks`, see *Views and the view menu* below); on the right the
installation's default agent harness (`harness claude-code (config)`
when it comes from the configuration, `harness opencode` when the operator
chose it, `harness ?` before the first read), the slots and the counters of
what waits. The last row is the bar. On its left it shows `? help`, and on the
root list of a view `Esc menu` before it: every other key is in the help under
`?` (below). While the view menu is open, the bar shows the keys of the menu. A notification takes the place of
that hint, `?` included, on the left of the bar while it is visible, and
`? help` returns when the notification ends. Where `?` is text you type (a form,
a field of the answer panel) the left of the bar is empty, and a notification
shows there too. On its right the bar shows the mouse-off mark and the
subscription limits the runners last reported for each harness
(`claude 5h 1% ↻4h10m · 7d 90% ↻2d3h`: window, use, time to reset; a warning
in the attention colour, a rejection in the problem colour, with `!` before the
window when colours are off). The TUI reads them every 15 s. The notification
never gives way: the right side gets the room it leaves, less one column.
Next to a notification the limits show only whole harnesses, from the first,
and nothing when the first does not fit. Without a notification, when the
limits do not fit, the last harness goes first, then the end is cut with `…`,
and the `? help` hint gives way to them. Every panel between them has a
frame of its own with rounded corners: in the focus colour (cyan, with a bold
title and a `▸` before it) on the panel that has the keys, grey on the others —
so the active panel reads without colour too. The details frame is named after
the task and keeps the focus look while the keys are in the answer panel. New task, history and
repositories use the same frames.

**Views and the view menu.** The TUI has four main views: *Tasks* (the task list and the details of the
selected task), *History* (the archived tasks), *Automations* (the queues
and their automations) and *Repositories* (the registered repositories).
*Repositories* and *Automations* take the whole screen between the header and
the bar; there is no task list beside them. Each view keeps its state — the
selection, the open level, the tab, the scroll — while another view is shown, and
gives it back when you come back to it.

The header names the view shown, `▾ Tasks`. The **view menu** drops down
under that name:

```text
narsor · local ● live ▾ Tasks
                      ╭ Menu ─────────────────╮
                      │ ▸ Tasks         Alt+1 │
                      │   History       Alt+2 │
                      │   Automations   Alt+3 │
                      │   Repositories  Alt+4 │
                      │ ───────────────────── │
                      │   Harness             │
                      │   Limit               │
                      │   Help                │
                      │   Quit                │
                      ╰───────────────────────╯
```

The menu lists the four views, a separator, then *Harness* (the default
harness), *Limit* (the task limit), *Help* (the help of the view below) and
*Quit* (quit). These open it:

- `Esc` on the root list of a view: the task list, the history's list, the
  list of the queues, the list of repositories. Deeper, `Esc` goes back one
  level (from the details or a tab to the list, from one queue to the list of
  the queues), so `Esc` pressed again and again always reaches the menu.
- `Alt+0` from anywhere outside a text field.
- `q` outside a text field: it opens the menu on *Quit*. A second `q`, or
  `Enter`, quits; `Esc` closes the menu and you stay. While an answer panel
  keeps a draft that was not sent, the menu ends with a warning line under
  *Quit*: `The unsent draft will be lost.`
- A click on the view name in the header (see *Mouse* below).

In the menu, `↓` / `↑` move, `Enter` chooses (the current view only closes the
menu), `Esc` closes it and changes nothing, `q` goes to *Quit* and on
*Quit* quits. While the menu is open it takes every key; the view below it
keeps refreshing.

`Alt+1` … `Alt+4` open *Tasks*, *History*, *Automations* and *Repositories*
directly, also from the menu. Some terminals take `Alt+digit` for themselves
(the tabs of GNOME Terminal and Konsole, and `tmux` with some
configurations, and the same can happen to `Alt+0`); there, use `Esc` on the
root list and the menu, which always works.

**The list** is the queue: tasks stand in the order of the scheduler (`rank`),
are never grouped or sorted by state, and change place only by an explicit
action (`+` / `-` on the list, in the details or in the task context menu; the CLI's `narsor-cli task move`). A resume,
an answer or a comment does not move a task. A row takes three
lines and has one icon column that says the state of the task:

| Icon | State |
|---|---|
| `○` | new (reserved, no task shows it yet) |
| `◷` | queued |
| `⊘` | blocked: no controller holds the server's lease |
| `⟳` | starting |
| `●` | running |
| `↺` | lost, resumed automatically |
| `?` | waits for your reaction: a question, an approval, a conductor proposal |
| `!` | has a problem: a failed step, a failed start, an error |
| `◑` | pausing |
| `‖` | stopped by hand |
| `✓` | finished |
| `▪` | archived |
| `·` | a state this version does not know |
| `↻` | being sent (the new-task form) |

The icon is worked out on the client from the fields the server sends. When
several states fit, the first of these wins: archived, problem, reaction,
blocked, finished, pausing, starting, resuming, stopped, queued, running. So a
problem or a question shows even on a task that is blocked or running. `?` and
`!` are the loud ones: bold, in colour, and the title of the row is bold too,
so they read without colour. The counters in the header (`? n`, `! n`) and
`Space` count and stop on the same icons. The header of the details says the
state of the icon in a word (`⊘ blocked`, `↺ resuming`), so the word teaches
the icon.

The first line of a row holds the icon and the task's ticket (an `id:` prefix
when there is none). The second is the title (the task id when there is none).
The third is the current step of a running task, then the
time in the current state; `not sent` uses it
too. On a narrow list the step is cut first and the time stays. The third line
of a finished, archived, failed or stopped task is empty or only the time. The
rows stack directly, so the list scrolls by whole tasks. The selection is a bracket,
never a fill: a thin rule across the whole width of the list in a row of its
own directly above the task, another directly below it and a bar beside both
its lines, so the row keeps its own colours. Only the selected task has the
rules, so moving the selection shifts its neighbours by a row. The bracket is
always thin: cyan where the keys are, grey elsewhere (bold and dim without
colour). The history, the steps on *Progress* and every list of choices (the
menu, the answer panel, the new task, the repositories) mark their selection
the same way; a conversation and *Events* keep only the bar. `z` hides
finished and archived tasks as a filter; *Archive* in the action panel
(`.`) archives one. The selection follows
the task, not the row, through every refresh. Activity time advances on redraw;
tasks without a known start time and finished tasks show no time.
`/` filters by ticket, title or full id without
changing server order; state changes and refreshes likewise keep rows in place,
and only an explicit queue move reorders them. `Esc` cancels filter editing.

**The details** show the header and six tabs. The header has a fixed layout that
the workflow does not change. The title is on the top edge of the frame; when
the edge has to cut it, the header's first row says it in full. Then come the
status row (`● running · step 3 implement · code-review v3 · 14m`) and one row
for each workspace of the workflow: its name, the repository, the branch
(`branch → base branch`; one name while the work is on the base branch), the
changed lines `+N −M` against the base branch and the pull request (`PR #42 ↗`,
a link in terminals that support them; `—` when there is none). A narrow
terminal cuts the rows in this order: the base branch, the changed lines, the
branch, the repository; the workspace name and the pull request stay. Once a
harness reported any usage, a last row shows it: `total $1.25 · ✨ $1.20 ↑120k
↓8k (👥 2 ↑40k ↓3k) · ⚡ $0.05 ↑9k ↓1k`, where `✨` is the agents, `👥` their
subagents, `⚡` the conductor, `↑` the tokens in and `↓` the tokens out; a
part nobody reported is left out. The tabs are *Conversation* (the agent's conversation, one step at a time; the
details open on it; the step strip right under the tab rule picks the step,
and an activity row under the text says whether the agent of the selected
step works and whether the tab follows the newest step: `⠋ agent works ·
tracking`, or `f turn tracking on` in amber when it does not follow; the glyph
moves while the agent works and stands still when it does not; one blank row separates it from the text), *Progress* (the steps and the selected one; each step's first row is its glyph
(`✓` done, `✗` failed or interrupted, `●` running, `?` waiting for a decision),
its name, when it started and how long it ran; the axis never spells the status
out. The steps show only this first row by default; `v` on the steps (in the
history too) adds the second row with the model, effort and harness, and `v`
again hides it. The choice holds until you quit the TUI. Once a harness reported usage, the row also shows the step's cost (and, when
the conductor decided in it, its own cost as `cond. $…`) and its tokens `↑in ↓out`,
with the subagents' count and tokens after them (`3× ↑40k ↓3k`, or `3× ↕45k` when
the harness gave only their sum), in columns aligned across the steps; a second
row, only for a step that has them, gives its model, effort and harness. The
selected step has a bracket, no fill. On a narrow axis the name is cut first, then
the duration goes, then the start time. The columns stand three spaces apart. The step list may take up to 75% of a
tab at least 100 columns wide (70% of a narrower one), and a step that reported nothing leaves those fields empty),
*Events*, *Conductor* (the conductor's
chat and decisions; its status line names the harness the conductor runs on;
a one-row chat list right under the tab rule shows *new chat* first, then
*main* (the main thread) and the other threads, and `←` / `→` move along
it — choose *new chat* and send to start a thread, choose a thread to read
and write in it, see [the conductor](conductor.md); while the conductor works,
the row `the conductor works` sits under the chat and is gone once it answered),
*State* (the execution state, see below) and *Info* (the sealed inputs, the observations with their age, the runner and
the controller). `[` / `]` switch the tabs. *Progress* of a task has the same
activity row as *Conversation* in its last row, across the whole tab, under one blank row; it
reports the follow of the steps. The history's *Progress* has no such row. *Progress* has two levels of
focus: the steps, where the details open, and the conversation of the selected
step. `Enter` on a step that has a conversation to show goes into it
(a running step from its first entry on), and there `↓` / `↑` pick an entry
and the keys of *Conversation* work; `Esc` goes back to the same step. While
the keys are in a step's conversation the timeline does not move by itself,
even when following the current step; going back catches up. *Progress* and
*Conversation* draw the conversation with the same code: a step's conversation is
the whole one narrowed to that entry into the step, so the workflow choices
(`WORKFLOW CHOICE`) made in the step show in both, and the one-line parts (the
headers and the choices) are clipped with `…` in a narrow window while the text
wraps.

**The history's details** (the *History* view, `Alt+2`) show what the archive kept. The header is the
one of an active task, with the total cost. *Progress* shows one row per step
(harness, model, effort, tokens, subagents, cost and conductor cost). The history
has two tabs, *Progress* and *Info*: the step conversations, the events, the
conductor and the state went away with the storage, so their tabs are not
shown. Pick a step with `↓` / `↑` and `Home` / `End`; the list scrolls
to keep it in view, and each entry keeps its step. The steps cannot be opened,
and nothing is followed. The right side shows the facts of the step; nothing is drawn for a
conversation. When the read of the run fails, *Progress* shows why; select the
entry again to read it again.

**The history's list** is wider than the list of tasks (half of the screen, and
the details keep at least 48 columns) and shows one archived task per line, newest first,
in columns: ticket (empty when the task has none), name, workflow, outcome, start date,
end date and cost. The outcome is the status the workflow gives the terminal state the
task reached (`completed`, `failed`, `cancelled`), or `stopped`, `error` or `in <state>`
for a task archived without reaching one; tasks archived before the server recorded
outcomes show `unknown`. Dates are in local time, as `2026-11-10 09:00`. The start
date is the time the task was created. The end date is the end of the last step
of the run; when the archive kept no steps, the time of the archive. The cost
is the same one the header of the details shows, added up by the server; `—`
means that nothing reported a cost, which is not `$0.00`. When the list is too
narrow for the row, the columns drop in this order: the split of the cost
(agents, conductor, subagents), the tokens, the start date, the workflow, the outcome. The
ticket, the name and the end date stay; the name is cut with `…` as the last
resort. The header of the details always shows the whole split of the cost, on
more lines when it does not fit on one.

**The *State* tab** shows every value the workflow sees now, as one sorted list
of `path: value` rows: the context (`context:variables:NAME`,
`context:artifacts:NAME:location`, …), the local values of each step
(`locals:STEP:NAME`) and the conductor's state (`conductor:…`). A string shows
as its text; other values show as JSON. The tab reads the state when you open
it and when you press `Ctrl+R`, never in the background, and shows the time of
the read. A value with more than one line, or a row wider than the tab, shows
its first line clipped (`›`); a value that fits has `·`. The movement keys of
the conversation move the cursor from row to row; `Enter` unfolds the row
(`⌄`, every line, wrapped) and folds it again. Inside an unfolded value taller
than the screen, the movement keys first scroll it, and go to the next row
only at its first or last line. Unfolded rows stay unfolded after `Ctrl+R`.
When the state cannot be read, the tab says why; while a stopped task's
read-only runner starts, it asks again by itself. The same list prints with
`narsor-cli task state TASK_ID` (`--json` for the state unflattened).

In the conversation, the entries of one subagent form **one collapsed group**,
placed at the subagent's first entry even when main-agent entries come between
its lines. The header reads `▸ <name> · N entries[ · errors: F]` (`▾` when open;
the name is cut with `…`, the counts never are; two subagents with the same name,
or with no name, get an order number). `Enter` opens it; the members are
indented and each expands on its own. A failed or denied tool call inside the
group shows in the header as `errors: F`, so it is visible while the group is
closed. The header shows no run state: the stream has no reliable end signal for
a background subagent. An entry from a harness that does not mark subagents looks
as before. `narsor-cli` prints a subagent's lines with `↳ [name]` and a two-space
indent. A task that has not started says so and where it stands in
the queue. When a running task cannot follow the default harness — its
control plane says it cannot run for the task, or the binary is not on the runner's `PATH` — one
line under the header says so (`opencode unavailable here — claude-code
stays`) and *Info* gives the full reason in the runner's section. It is
information, not a problem: no list mark, no attention count.

**The task limit** (view menu → *Limit*, from every view) opens a list with two
entries: raise the limit by 1, or lower it by 1. The first line shows the
daemon's figures: the limit, slots held, the excess and tasks waiting to stop.
A higher limit starts waiting tasks at once; a lower one stops new starts and
asks running tasks to stop at a safe point (only as many as the excess), and
they return to the queue. The change lasts until the daemon restarts.

**The default harness** (view menu → *Harness*, from every view) opens a
list: first `default from the config (<name>)`, which removes the operator's
choice, then the harnesses the daemon supports; the one in force is marked
`●`. `Enter` sends the choice and the header shows `harness <new>…` until the
answer; a refusal comes back as a notification with its cause, the old value
kept. The choice is the installation's, not the task's: new tasks take it, and
tasks already running take it from their next agent action and the
conductor's next invocation (see [`AgentAction`](agents.md#agentaction--running-an-ai-agent)).

**What waits for you** is one panel at the bottom of the details, whatever the
kind of waiting: a question or a `human` gate, an approval, a problem, a failed
step (with the conductor's diagnosis and proposals, or the raw error), a
proposal of the conductor's, a failed provisioning. Every choice is a list with
a description of its effect next to it; `↓` / `↑` move between the choices
and their fields, `Enter` sends (or goes to the first required field), `Tab`
gives the keys back to the details, `Esc` folds the panel and keeps what was typed.
Action 0, `Write to the agent`, is the first choice of every panel: type a
message and send it. The panel keeps the text when the send fails and empties
the field when it succeeds.

You can also write to the agent after the task's workload was lost or its step
failed: when the task is paused or in error with an interrupted runner, in
error with an unknown runner, or in error after a failed step. With an
interrupted or unknown runner, the step must still be able to go on: a task
whose execution waits for an event or has ended does not offer the comment.
The task starts
again, and the agent goes on with the step in the same session, with your text
and the context of the step. The description of the action says which of two
things happens:

- *Resumes the step in the same agent session*: the agent continues its session.
- *Note: the agent session cannot be resumed*: there is no session to continue
  (for example, the harness stopped before it reported one). The step starts
  again in a new session, and the agent gets your text as a note.

If the harness refuses the session when the task starts again, the step starts
in a new session with your text as a note. You do not have to confirm it.

When the server offers forms for the task (`TaskSummary.panel`), the panel
shows one form at a time — an answer, the free conversation with the agent, an
action of the workflow, a permission, the entry limit. The first line names
each kind on offer, in the server's order (`Answer  Chat  Action`), and marks
the one shown in bold, like the open tab of the details. When the names do not
fit, only the shown one stays. `PageDown` shows the next kind and `PageUp` the
previous one, round, also from a field; with one kind they do nothing.
The server says which form opens first and when there is none (the agent is at
work). It also says what each form of a wait asks — its entries, their fields,
how the chosen entry becomes the answer and what the notification says after it
(`narsor_protocol::panel`); the panel only shows that and sends the answer
back. Each form keeps its own draft. The conversation is a text box that grows
to half the height of the details; `Ctrl+J` makes a new line, `Enter` asks
before it sends.

`Tab` and `Esc` both leave such a panel and fold it to one line,
`[TAB] answer`; the drafts of every form stay. `Tab` on the details brings
the panel back on the form shown last, and a new waiting unfolds it. In a
confirmation, `Esc` only closes the confirmation.

The *Conductor* tab has no answer panel. When the task waits for you, the tab
shows one line in its place that says who waits and for what (for example
`? The agent waits for your answer · review · 2m · answer on Progress`), with
`n/m` when more than one thing waits. You answer on *Progress*: `Enter` on the
list, or *Choose exit* in the action menu, opens *Progress* with the panel.
When nothing waits, the tab shows no line, even when the server offers a
message to the agent.

`Shift+Delete` throws a reply draft away: in a text field of the panel (the
message to the agent, a waiting's text field) it empties that field and only
that field, and on *Draft without a wait* it removes the drafts listed there.
The bar says `draft cleared`. `Esc` never removes a draft. The terminal must
report `Shift` with `Delete`; if it does not, the key is a plain `Delete` and
removes one character. The same key clears the text box of the conductor on
*Conductor*.

**An agent question with options.** Each option is a choice of its own, and
one `note` field under them goes with the option highlighted when you send;
the note stays when you move the highlight and may be empty. To write freely
instead of picking an option, switch to `Chat`. The agent's question shows
whole when it takes 5 lines or fewer. A longer one shows its first 5 lines
and `› N more lines`; `↑` on the first option goes to the question (`>`
marks it), `Enter` there shows all of it and `Enter` again folds it. An
unfolded question that does not fit scrolls with `↑` / `↓` and `PgUp` /
`PgDn`; `↓` on its last line goes back to the first option. Text typed on the
question, where no option is highlighted, is refused with a notice that points
to `Chat`. Every other form of the panel (an answer, a permission, an entry
limit, the choice of an output) folds, takes the cursor and scrolls its
question the same way; the whole context of the wait, with the reason, is the
question. The panel has no scroll keys of its own and takes only the rows
its content needs.
`Space` on the list jumps to the next task that waits, `[` / `]` move between
several waitings of one task. The header counts them (`? 1 · ! 1`).

**The action panel** (`.`) is the one place for everything that can be done to the selected
task. The actions have no shortcut of their own. The panel opens in the place
of the conversation's form, at the bottom of the details (on every tab), and
the keys go back where they were when it closes.

The server gives the list. It holds only what can be done now: nothing is
greyed out. The server also gives the name of each action, what it does, its
risk and whether it opens a further list. The server checks the same rule when
the command arrives: when the task changed in the meantime, the bar shows the
reason and the list is read again. When the server gives no list, the panel
says "Brak danych z serwera" and shows no action. An empty list says that no
action is available.

Each action goes through the same steps; the heading shows the path and the
step (`Actions › Change step · step 2 of 3`):

1. **Choose** the action. An action with further choices (*Change step*)
   opens them in the same panel. *Choose exit* closes the menu and opens
   the answer panel of the task on its *Action* form, with the declared exits
   of the step; an exit is chosen there and sent after a confirmation. While
   the agent works, the form stays until you leave the panel or send an exit.
2. **Fill in** what it needs, when it needs something (a comment for the
   agent). This step is left out when there is
   nothing to fill in.
3. **Confirm**: the panel shows the name, what the action does, what you typed
   and `! nieodwracalne` for an action that cannot be undone. `Enter` sends.

**The comment of a chosen step.** In *Change step*, an `agent` or `profile`
step has a field for a comment. The comment goes to the end of the prompt of
the first agent attempt of that step, under "Operator recovery note:". It
does not stay for later runs of the step. The task starts from the chosen
step: the step it stopped at does not run first. When the step cannot take
the comment, the command is refused, no step starts, and the bar shows the
reason. `narsor-cli task select-step` does the same.

**A gate that watches a queue.** While a `human` gate waits, the action
panel offers *Start again*: the gate closes the current wait and asks
again in a new episode. When the gate watches a queue, the queue's exit
scripts (`out`) run first, then its entry scripts (`in`). A runner of an
older version refuses it, and the bar shows the refusal. When an entry
script of the queue failed after its last retry, the gate step shows the
status `failure` on *Progress*; you can still answer the gate or restart
it. Each attempt of an entry or exit script is an event of the step on
*Progress*, not a new step. See
[Automations and queues](observers.md#4-entry-and-exit-scripts).

`Esc` goes back one step or one level and keeps what you typed; on the first
level it closes the panel. A refresh of the list does not close the panel and
does not clear a field. When the chosen action is no longer available, the bar
says so and the panel goes back one level, to its first entry. The keys you
typed for the action that is gone do nothing there: `Enter`, the digits, `o`
and `+` / `-` wait until you press `↓` / `↑` or `Esc`.
*Open link* (the last entry, under a line that sets it apart from the
server's actions, when the task has a pull request) opens a submenu with one
entry per workspace that has a pull request address, such as `[code] PR #24`.
Choosing one opens it in the browser at once, without a confirmation; `Esc`
goes back to the actions. `o` opens the panel straight on this submenu.

*Pause* waits for the work to end its step, then the task stops at a safe point
and gives its slot back. *Stop* cuts the work at once; the task ends stopped
too (never "interrupted", which is only what the system sets when a workload is
lost), the agent's session stays, and a script starts its step from the
beginning. A stopped task does not keep a slot, and it does not resume by
itself. It goes on by a comment (agent), *Start again* (script step),
*Choose exit* (a declared exit of its step) or *Change step*. When there is no free slot, it waits in the queue first.

| Key | Action | The CLI it stands for |
|---|---|---|
| `+` / `-` (the list, the task details, the task context menu) | move in the queue: `+` one place up (the task runs earlier), `-` one place down; the only way to change the order of the queue; only a queued task moves, otherwise the bar says why; not an entry of the panel | `narsor-cli task move` |
| the panel: *Pause* | pause: the work ends its step | `narsor-cli task pause` |
| the panel: *Stop* (`! nieodwracalne`) | stop: the work is cut at once | — |
| the panel: *Zwolnij slot* | a task that waits for you: stop it now, not after the wait time | `narsor-cli task pause` |
| the panel: *Choose exit* | end the current step with a declared exit of the workflow, while the task runs or is stopped (a stopped task resumes and the exit is taken before any step runs); it opens the answer panel on its *Action* form and has no forced jump | `narsor-cli task transition` |
| the panel: *Change step* | force the task to any step of the workflow, a finished workflow too; only for a stopped task; for an agent step you may add a comment | — |
| the panel: *Start again* | start again the script step of a stopped task, an interrupted task or a failed provisioning | `narsor-cli task start` |
| the panel: *Archive* (`! nieodwracalne`) | archive; only when the run reached a terminal state of its workflow (move a stuck task there with *Choose exit* or *Change step* first) | `narsor-cli task archive` |
| the panel: *Clone* | open the new-task form filled from the task (ticket, title, inputs, the repositories you choose), for any task, archived too; the new task uses the current catalogue version of the workflow, and the form says when it differs and what it did not copy; refused with the reason when the workflow is no longer in the catalogue | — |
| `o` (task details, task context menu) | open a pull request link of a workspace in the browser; the list has no `o` | — |
| the answer panel: *Write to the agent* | write to the agent, in one step; the list has no `c`: the server picks what it does by the way the task is stopped — a question: a message in the same session; an approval or a permission: a refusal with your note, never an approval; a stop: the note goes to the agent and the task resumes. A text that was not sent stays as a draft of the task | — |
| `Tab` (*Conductor*) | write to the conductor | `narsor-cli task conductor chat` |
| `Ctrl+R` (*State*) | read the execution state again | `narsor-cli task state` |
| the panel | confirm / reject a proposal, restart a failed step with a note | `narsor-cli task conductor confirm` / `reject`, `narsor-cli task restart-step` |
| `N` | new task (a catalogue workflow, or the path of a definition); each workspace the workflow leaves open has a repository field and a branch field, preselected with the repository's default branch, with the branches of the remote as suggestions (you can always type another one) | `narsor-cli task create <workflow> [--repository WORKSPACE=ID] [--branch WORKSPACE=BRANCH]`, `narsor-cli task create --file <path>`; the catalogue is `narsor-cli task workflows`, the check of a file `narsor-cli task validate <path>` |
| the panel | answer what waits: fields, `artifacts`, `variables`, label, comment | `narsor-cli task input <task> --field … --artifact … --variable … [--waiting-id ID]` |
| `Space` | the next task that waits | `narsor-cli task show` ends with `Next       waiting: <task>` |
| `f` | follow: turns on the follow of *Progress* and *Conversation* of the selected running task and stays on the list, with the details on the same tab; a task with no running step changes nothing and the bar says so | — |
| *History* (`Alt+2`, view menu) | history: archived tasks | `narsor-cli task list --archived` |
| *Repositories* (`Alt+4`, view menu) | repositories: `a` registers, `d` removes (`!`) | `narsor-cli task repo list` / `add` / `remove` (`narsor-cli repo …` is the same set of commands at the top level) |
| view menu → *Harness* | the installation's default agent harness: choose one, or go back to the configured one | `narsor-cli harness default set <harness>` / `reset` (`narsor-cli harness default` shows it) |
| view menu → *Limit* | the limit of tasks processed at once: one more or one less, until the daemon restarts (then `server.max_concurrent_tasks` applies again) | `server.max_concurrent_tasks` in the configuration |
| *Automations* (`Alt+3`, view menu) | automations (the queues, read-only): the queues of the catalogue with their number of entries, a mark on a queue that does not run, and the catalogue files that cannot be used; in a queue its automations (description, scripts, state, runs, errors) and the tasks that wait on it. A task with a queue entry has one mark on its row. See [Automations and queues](observers.md#9-queue-views) | `narsor-cli queue list` / `show`; to change a queue or an automation, change its catalogue file |
| the header | what the connection offers | `narsor-cli task capabilities` |

**A forced jump** (`narsor-cli task transition --override --reason`, while the
task runs) leaves the declared exits of the step and goes to any other state.
The TUI and the web client do not offer it: to jump to any step, stop the task
and use *Change step*. It always needs a reason, and the reason is saved in the
audit trail. A stopped task has no forced jump: the server refuses an override
for it (`override_not_allowed`). A workflow in the unified shape (`schema: v2` with `choices` as a map) allows
it from every state that is not terminal. A workflow in the older shape honors the
field `allow_manual_override` of the state: without it the jump is refused, and the
message says that the older shape needs that field. Choosing one of the declared
exits never needs the field. A forced jump does not apply the `set` of a choice.

The CLI of the remote-aware commands has a machine form too: `narsor-cli task list
--json` and `narsor-cli task show <task> --json` print the task summaries of the
control plane as JSON (text an agent or a runner wrote is cleaned of what a
terminal would act on). A workflow file and a file validation belong to the
local daemon: any other server refuses them with the reason `narsor-cli task
capabilities` gives, and a repository is registered there by a remote git URL
only. The old executions of the history come from the task records, on every
server and for every controller.

`N` opens the catalogue of workflows (built-in, user and root ones, with the
source of each and what a copy overrides) with the inputs of the highlighted
one as the form: the declared `type` decides what a value is (`boolean` is a
choice, `integer` is checked, `text` is a large field) and a missing required input
is reported next to the field. The last entry takes the path of a definition
you are writing — validated first, every violation listed, as
`narsor-cli validate` does — which only a local server accepts. A new task is a
row at the end of the list (`↻ sending…`) until the server lists it; one
whose answer was lost is sent again with the same id, and `r` in the task details
sends one that did not arrive (on every tab except *Conversation*, where `r` shows the
raw source of an entry).

**Connection.** The interface opens even when the server cannot be reached
(`connecting to … ◌`) and goes on trying. The header shows the state of the stream
(`● live`, `◌ retrying (12s)`, `✖ no connection`); without a connection the
data is greyed and marked with its age (`stan sprzed 40s`), actions that change
state are blocked with the reason, and drafts and forms stay. The stream always
resumes from the last event applied. Events of a task patch its row at once, the
rest is read again after a short delay, and every `tui.refresh_interval` (10 s
by default, `none` turns it off; see [Configuration](configuration.md#configuration)). A runner
report that changes no state, question or attention does not start a read, so the
current step of a task refreshes every `tui.refresh_interval`. A read
never changes the selection, the focus, the tab, the cursors, the following of
the current step or a draft.

**Keys.** One key map serves the handling and the help under `?`, and one key
means one thing in a context: every action has one key, with no aliases, so
what help lists is all that works. Movement is the arrows, `Home` / `End` and
`PgUp` / `PgDn` only; there are no `j` / `k` / `g` / `G`. The bar shows
`? help` (and `Esc menu` on the root list of a view). The help is a
window in the middle of the screen, sized to what it lists, with the
interface visible around it. It lists only the keys that act where the focus
is and on the tab that is shown: a key that the focused place takes is not
listed again with the meaning it has under it, and the keys of the *Conductor*
and *State* tabs are listed only on those tabs. The upper part ("here") has two
sections named after the place, for example *Progress — navigation* (moving,
scrolling, tabs, views, leaving and picking) and *Progress — actions* (what
changes the task or opens a tool); opposite keys share a row (`↑/↓`, `[/]`,
`+/-`, `PgUp/PgDn`, `Home/End`, `←/→`). The lower part, under the
*everywhere* line, has the global keys as short `key label` pairs; it is absent
where you type (a form) and in the view menu. A section with no key is not
shown. When the help is taller than the screen it takes the whole height and
scrolls with `↑` / `↓` and `PgUp` / `PgDn`; `▲ more` and `▼ more` on its
frame say there is more above or below. Any other key closes it (`q` closes it
and opens the view menu on *Quit*). A capital letter is the key with
`Shift`.

| Where | Keys |
|---|---|
| Everywhere (not while you type in a field) | `?` help, `q` quit (opens the view menu on *Quit*; `q` again or `Enter` quits, `Esc` stays), `Alt+0` view menu, `Alt+1` … `Alt+4` *Tasks*, *History*, *Automations*, *Repositories*, `D` dump logs: write the problem log to a file, `F5` mouse on / off |
| View menu | `↓` / `↑` move, `Enter` choose, `Esc` close, `q` go to *Quit* (on *Quit*: quit), `Alt+1` … `Alt+4` views |
| List (*Tasks*) | `Esc` view menu, `↓` / `↑` / `Home` / `End`, `/` filter, `f` follow, `Space` next waiting, `Enter` open task, `.` task context menu, `N` new task, `z` finished tasks, `+` / `-` move in the queue (the list has no `o`, `c`, `r`, `m` or `Tab`) |
| Details | `[` / `]` tabs, `Tab` content ↔ panel, `.` action panel, `+` / `-` move in the queue, `o` open a link, `r` send a new task again (the history's details: `[` / `]`, `Tab`); then by where the keys are: |
| — *Progress*, the steps | `Esc` list, `↓` / `↑` `Home` / `End` pick a step, `Enter` the step's conversation, `f` follow the current step, `v` one row or full rows per step |
| — *Progress* in the history | `Esc` list, `↓` / `↑` `Home` / `End` pick a step, `v` one row or full rows per step (the steps of an archived run cannot be opened or followed) |
| — *Progress*, a step's conversation | `Esc` back to the steps, `↓` / `↑` `PgUp` / `PgDn` pick and scroll, `Home` / `End` start / end, `Enter` expand an entry (a subagent's group `▸` / `▾` too), `v` next view (rendered → chronology → raw), `r` raw source of the entry |
| — *Conversation* | `Esc` list, `←` / `→` newer / older step on the step strip, `↓` / `↑` `PgUp` / `PgDn` `Home` / `End` scroll, `Enter` expand an entry, `v` next view, `r` raw source of the entry, `Ctrl+V` raw all, `f` follow the newest step |
| — *Conductor* | `←` / `→` previous / next chat on the chat list (the first one is *new chat*), `Tab` / `Shift+Tab` write in the chosen chat and leave the text box with the text kept (`Esc` leaves it too, `Shift+Delete` in the text box clears it), `u` undo the selected decision, `m` load more entries, `Esc` list, `↓` / `↑` `PgUp` / `PgDn` `Home` / `End` scroll, `Enter` expand an entry, `v` raw entry, `Ctrl+V` raw all, `f` to the end and follow |
| — *Events*, *State*, *Info* | `Esc` list, `↓` / `↑` `PgUp` / `PgDn` `Home` / `End` scroll, `Enter` expand an entry, `v` raw entry, `Ctrl+V` raw all, `f` to the end and follow, `Ctrl+R` read the state again (*State*) |
| Panel | `↓` / `↑` actions and fields, `Tab` back to the details, `Enter` send, `Ctrl+J` new line (also `Shift+Enter` / `Alt+Enter` where the terminal reports modifiers), `Shift+Delete` clear the text field (or the drafts of *Draft without a wait*), `Esc` fold (with the server's forms: next form), `1`–`9` choose, `PgDn` / `PgUp` next / previous kind of reply, `[` / `]` previous / next waiting (not with the server's forms) |
| Menu (the action panel) | `↓` / `↑`, `1`–`9`, `Enter`, `Esc`, `+` / `-` move in the queue, `o` open a link |
| Confirmation | `y` confirm, `n` / `Esc` take it back |
| Forms | `↓` / `↑` fields, `←` / `→` options or cursor, `Tab` the neighbouring panel, `Enter` send, `Ctrl+J` new line, `Esc` back (from a new-task field to the list, then close; what was typed stays) |
| *History* | `Esc` view menu, `↓` / `↑` / `Home` / `End`, `Enter` the details of the entry, `Tab` list ↔ details, `[` / `]` tabs |
| *Automations* | the list of the queues: `Esc` view menu, `↓` / `↑`, `1`–`9` pick, `Enter` open the queue, `PgUp` / `PgDn` scroll the description; one queue: `Esc` back to the list of the queues, `↓` / `↑`, `1`–`9` pick an automation, `PgUp` / `PgDn` scroll the entries |
| *Repositories* | `Esc` view menu, `↓` / `↑`, `1`–`9` pick, `a` add, `d` remove (`!`), `PgUp` / `PgDn` scroll the description |

**Mouse.** The mouse adds a way in; every action still has its key. While the
TUI runs, the terminal reports the mouse buttons and the wheel (not pointer
moves or drags).

- **Wheel.** It acts on the panel under the pointer and does not move the
  focus. Over a list (the tasks, the history, the steps on *Progress*, the
  action panel and the other windows with a list, the answer panel, the
  new-task form, *Repositories*, the queues) one notch moves the selection by
  one item and stops at the first and the last one. Over text (*Conversation*, a
  step's conversation, *Events* and its event detail, *Conductor*, *State*,
  *Info*) one notch scrolls three lines, with the same limits as the keys of
  that window; in a conversation it stops following the end, as
  `PgUp` / `PgDn` do.
- **Left click.** It gives the panel under the pointer the focus. On a list
  item it also selects the item, as `↓` / `↑` would: a clicked task opens its
  details. On *Progress* a click on a step puts the keys on the steps and
  selects that step; a click on the selected step's side goes into its
  conversation, as `Enter` does, and selects the entry under the pointer
  (when the step has no conversation yet, the keys stay on the steps). In
  *Conversation* and *Conductor* a click selects the entry under the pointer. A click
  on the answer panel gives it the keys and highlights the option under the
  pointer. A click never runs, chooses or sends anything: `Enter` does that.
  A click on the header (except the view name), the shortcut bar, a frame or
  empty space changes only the focus, or nothing.
- **View menu.** A click on the view name in the header (`▾ Tasks`) opens the
  view menu, and a second click closes it. A click on an item of the menu
  chooses it, as `Enter` on it does. A click anywhere else closes the menu,
  and nothing under it reacts; the wheel does nothing while the menu is open.
- **Windows.** While a window (the action panel, a list, a confirmation) or a
  form that has the keys is open, only what is inside it reacts. While you type
  the list filter or have the help open, the mouse does nothing (a click on
  the view name does not open the menu either). On the "terminal too small"
  screen the mouse does nothing.
- **Selecting text.** While the TUI has the mouse, most terminals still
  select text with `Shift`+drag (`Option`+drag or `Fn`+drag on macOS). `F5`
  switches the mouse off, so a plain drag selects text, and `F5` again switches
  it back on. While the mouse is off the bar shows `mouse off [F5]`, and the
  help says which state is on. `F5` does not switch the mouse while you type
  in a field. The mouse is on every time the TUI starts.
- **tmux.** Inside `tmux` the mouse reaches the TUI only with
  `set -g mouse on`. A terminal that does not report the mouse leaves the keys,
  which do everything the mouse does.

Colour means something: yellow what needs you, red what is wrong or cannot be
undone, green what happens now, grey what is done or unavailable, cyan focus.
Only the 16 ANSI colours are used, so the interface follows the terminal's
theme; with `NO_COLOR` set it uses bold, dim and reverse only, and every state
is still told by its icon and its word.

**Logging.** `tui` takes over the alternate screen, so a log line on stderr
would be written over the panels. With `RUST_LOG` set, the interface's logs are
appended to `{state}/narsor/narsor.log` instead (`{state}` is the state root, `server.state`; the
interface's own directory is `narsor/`);
with `RUST_LOG` unset no subscriber is installed at all and the records are
dropped. Either way nothing
reaches the terminal while the interface is up. Every other subcommand keeps
logging to stderr.

**Problem log.** Independently of `narsor.log` and of `RUST_LOG`, the
interface keeps a log of its problems in memory for the last 30 minutes:
every call to the server that failed (the screen or tab and the task, the
method and path, the kind of error, the full cause the client saw — for
example a request timeout or a refused connection — and how long the call
took) and every error or warning it showed you. Entries older than 30 minutes
are dropped. Nothing is written to disk until you press `D`: the interface
then writes the log to a new file in the system temporary directory
(`$TMPDIR`, else `/tmp`), named `narsor-problems-<date>-<time>-<pid>.txt` and
readable by you only, and shows its full path on the bar. The file starts with
the narsor version, the server URL (without credentials or query) and the
request timeout; an empty log still gives a file that says no problem was
recorded. When the file cannot be written, the bar says why and the log stays
as it was. The file can contain task names and repository URLs: check it
before you attach it to a ticket. The interface does not remove old files.
