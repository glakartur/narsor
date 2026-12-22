# Terminal interface (TUI)

`narsor` is the full-screen terminal interface of Narsor, a `lazygit`-style
console over the control plane. For commands, see [the CLI reference](cli.md).

```bash
narsor                                    # the local server (started when none runs)
narsor --server https://control.example   # a remote server
```

For a remote server, see [Connect to a server](connecting.md). Before the
full screen opens, the TUI asks for the claim code of an instance without
an owner, as `auth login` does. When you do not own the instance, it prints
the reason and does not open (see
[Sign in and claim](connecting.md#sign-in-and-claim)).

## The screen

```text
narsor · local ● live ▾ Tasks     harness claude-code (config) · slots 2/3 · ? 1 · ! 1
╭▸ Tasks ──────────────────╮╭ Order API change ────────────────────────────────────────────╮
│  ●  NAR-14 Parser edit…  ││ Order API change · NAR-12                       implement v3 │
│     edit · 14m           ││ Jira NAR-12 ↗   PR !482 ↗   running · step 3/5 · 14m         │
│──────────────────────────││ Conversation  Progress  Events  Conductor  State  Info       │
││ ?  Order API change     ││───────────────────│   Read src/api.rs                        │
││    3m                   │││ ● review_api     │   Edit src/api.rs  +12 −3                │
│──────────────────────────││───────────────────│ │ assistant: I change the signature…     │
│  !  Database migrat…     ││╭ ? Waiting for you: approval · 3m ──────────────────────────╮│
│                          │││ the answer panel                                           ││
│                          ││╰────────────────────────────────────────────────────────────╯│
╰──────────────────────────╯╰──────────────────────────────────────────────────────────────╯
Esc menu  ? help                                claude 5h 1% ↻4h10m · 7d 90% ↻2d3h
```

- **Header:** the server and the connection state, the current view
  (`▾ Tasks`), the default agent harness, the slots in use, and counters of
  tasks that wait for you (`? 1`) or have a problem (`! 1`).
- **Panels:** the panel that receives the keys has a cyan frame and `▸`
  before its title.
- **Bar:** `? help` on the left (notifications show there too). On the right:
  the subscription limits of each harness (window, use, time to reset) and
  `mouse off [F5]` when the mouse is off.

Press `?` at any time to see the keys that work where you are.

## Views

| View | Key | Content |
|---|---|---|
| *Tasks* | `Alt+1` | The task list and the details of the selected task. |
| *History* | `Alt+2` | Archived tasks: outcome, dates, cost, steps. |
| *Automations* | `Alt+3` | The queues and their automations (read only). See [Automations and queues](automations.md#9-queue-views). |
| *Repositories* | `Alt+4` | The registered repositories. `a` adds, `d` removes. |

The **view menu** lists the views and also *Harness*, *Limit*, *Task image*,
*Help* and *Quit*. *Task image* is listed only when the TUI checks the task
image (see below). To open it, press `Esc` on the list of a view, `Alt+0`, or click the
view name in the header. `q` opens it on *Quit*; press `q` again to quit.

> **Note:** Some terminals use `Alt+digit` for their own functions. There, use
> `Esc` and the view menu.

## The task list

The list is the queue, in the order of the scheduler. A task moves only when
you press `+` (up) or `-` (down) on a queued task. Each task has three lines:
the state icon and the ticket, the title, and the current step with the time.

| Icon | State |
|---|---|
| `◷` | Queued. |
| `⊘` | Blocked: no controller holds the server's lease. |
| `⟳` | Starting. |
| `●` | Running. |
| `↺` | Lost; resumes automatically. |
| `?` | **Waits for you:** a question, an approval, a proposal. |
| `!` | **Has a problem:** a failed step, a failed start, an error. |
| `◑` | Pausing. |
| `‖` | Paused (stopped by hand). |
| `✓` | Done. |
| `▪` | Archived. |
| `↻` | Being sent (new task). |

`?` and `!` win over other states, so you always see them.

Useful keys: `Space` next task that waits, `/` filter, `z` hide finished
tasks, `N` new task, `.` actions, `Enter` open (or answer, when the task
waits).

## The task details

The header shows the title, the state and step, one row for each workspace
(repository, branch, changed lines, pull request link) and the cost:
`total $1.25 · ✨ $1.20 ↑120k ↓8k (👥 2 ↑40k ↓3k) · ⚡ $0.05 ↑9k ↓1k`
(`✨` agents, `👥` subagents, `⚡` conductor, `↑`/`↓` tokens in/out).

`[` / `]` change the tab:

| Tab | Content |
|---|---|
| *Conversation* | The agent's conversation, one step at a time. `←` / `→` choose the step. `f` follows the newest step. Subagent entries are in groups that you open with `Enter`. |
| *Progress* | The steps with their duration, cost and tokens. `v` adds model, effort and harness. `Enter` opens the conversation of a step; `Esc` goes back. |
| *Events* | The events of the task. |
| *Conductor* | The chat with the conductor and its decisions. `←` / `→` choose a chat, `Tab` writes, `u` undoes a decision. See [the conductor](conductor.md). |
| *State* | All values that the workflow sees now, as `path: value` rows. `Ctrl+R` reads them again. Same as `narsor-cli task state`. |
| *Info* | The inputs, observations, runner and controller. |

In the reading tabs: `Enter` expands an entry, `v` changes the view or shows
the raw entry, `Ctrl+V` shows the raw source of all, `f` follows new entries.

## Answer what waits for you

When a task waits, the answer panel opens at the bottom of the details. It is
the same for questions, `human` gates, approvals, permissions, failed steps
and conductor proposals.

- The first line names the forms on offer, for example `Answer  Chat  Action`.
  `PgDn` / `PgUp` change the form.
- `↓` / `↑` or `1`–`9` choose, `Enter` sends, `Ctrl+J` makes a new line.
- `Tab` or `Esc` folds the panel. Your drafts stay. `Shift+Delete` clears a
  field.
- For an agent question with options, choose an option and, if you want, add
  a note. To write freely, use *Chat*.

**Write to the agent** is the first choice of each panel. The server decides
what it does, and the description next to it tells you:

| The task | Your message |
|---|---|
| Asks a question | A message in the same agent session. |
| Asks for an approval or a permission | A refusal with your note (never an approval). |
| Is paused | The task resumes, and the agent gets your text. |
| Lost its workload, or its step failed | The task starts again and the agent continues the step with your text. *Resumes the step in the same agent session* means the agent keeps its session. *Note: the agent session cannot be resumed* means the step starts again in a new session, with your text as a note. |

## Actions

Press `.` to open the action panel. The server gives the list: it shows only
what you can do now. An action marked `! irreversible` asks for a
confirmation (`y` / `n`).

| Action | What it does | CLI |
|---|---|---|
| *Pause* | Waits for the step to end, then stops the task and frees its slot. | `task pause` |
| *Stop* `!` | Stops the work at once. The agent session stays. | — |
| *Release slot* | Stops a task that waits for you now, to free its slot. | `task pause` |
| *Choose exit* | Ends the current step with a declared exit of the workflow. | `task transition` |
| *Change step* | Moves a stopped task to any step. For an agent step, you can add a comment for the agent. | `task select-step` |
| *Start again* | Starts again a script step, an interrupted task, a failed provisioning or a waiting `human` gate. | `task start` |
| *Refresh environment* | Reads the published image, its secrets and host files, and the profile again for the next start. | `task refresh-env` |
| *Clone* | Opens the new-task form filled from this task. | — |
| *Archive* `!` | Deletes the workload and storage. The task goes to *History*. Only for a task in a terminal state. | `task archive` |
| *Open the link* | Opens a pull request in the browser (also `o`). | — |

A stopped task does not keep a slot and does not resume by itself. Continue it
with a message to the agent, *Start again*, *Choose exit* or *Change step*.

The rules of these actions (Pause and Stop, the comment of *Change step*,
the forced jump of the CLI, Clone) are in [Steer a task](tasks.md#steer-a-task).

## New task

Press `N`. Choose a workflow from the catalogue (or, on a local server, the
path of a workflow file), fill in the inputs, choose a repository and branch
for each workspace, then press `Enter`. The new task shows at the end of the
list as `↻ sending…` until the server lists it.

## Default harness and task limit

- **Harness** (view menu): choose the default agent harness of the
  installation, or go back to the one in the configuration. New tasks use it
  at once. Running tasks use it from their next agent action and the next
  call of the conductor.
- **Limit** (view menu): raise or lower the number of tasks that run at the
  same time. The change stays until the server restarts.

## The runtime images

At start the TUI publishes builds that wait for publication, then checks the
image of each [runtime](task-image.md) in the background (at most once per
`client.image.check_interval`). It needs `narsor-controller` next to
`narsor`, and a controller that runs images. A proposal shows as a
notification that names the image, and its item in the view menu gets a
marker.

*Runner image* and *Automation image* (view menu) each open a dialog with the
published image, the last check, the changes and the warnings, and these
choices:

| Choice | Shown when | What it does |
| --- | --- | --- |
| **Build** | a proposal waits and can be built | Builds, pushes when needed, and publishes. |
| **Publish new version** | a proposal waits that [needs no image build](task-image.md#changes-without-an-image-build), or the image is a ready one | Publishes the change. |
| **Skip these versions** | a proposal waits that has only new versions or a new base | Hides these values. Any other value shows the proposal again. |
| **Later** | always | Closes the dialog. The proposal stays. |
| **Check now** | always; first in the list when a set waits for your consent | Checks at once, whatever the interval says, and [accepts what catalog sets changed](task-image.md#changes-of-catalog-sets). |
| **Publish** | a build waits for publication | Sends the build to the server. |
| **Refresh environment** | *Runner image* only: stopped tasks use the older runtime | Refreshes the environment of each of these tasks. |

When a build would be refused, for example without Docker, the dialog gives
the reason and offers no **Build**. See
[The runtime images: check, build and publish](task-image.md).

## Connection

The header shows `● live`, `◌ retrying (12s)` or `✖ no connection`. The TUI
opens also without a connection and continues to try. Without a connection,
the data is grey with its age (`data from 40s ago`), and actions that change
state are blocked. Your drafts stay. The TUI also reads all data every
`tui.refresh_interval` (10 s by default; see
[Configuration](configuration.md#configuration)).

## Mouse

The wheel scrolls the panel under the pointer. A click selects; only `Enter`
runs an action. To select text, use `Shift`+drag, or press `F5` to turn the
mouse off. In `tmux`, set `set -g mouse on`.

## Colours

Yellow needs you, red is wrong or cannot be undone, green happens now, grey is
done, cyan is the focus. The TUI uses your terminal's theme. With `NO_COLOR`,
each state still has its icon.

## Problems and logs

- **Problem log:** press `D` to write the problems of the last 30 minutes
  (failed server calls, errors you saw) to a file in `$TMPDIR` or `/tmp`. The
  bar shows the path. Examine the file before you attach it to a ticket: it
  can contain task names and repository URLs.
- **Debug log:** with `RUST_LOG` set, the TUI writes its log to
  `{state}/narsor/narsor.log`.
