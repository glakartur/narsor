# Terminal interface (TUI)

`narsor` is the full-screen terminal interface of Narsor, a `lazygit`-style
console over the control plane. For commands, see [the CLI reference](cli.md).

```bash
narsor                                    # the local server (started when none runs)
narsor --server https://control.example   # a remote server
```

For a remote server, see [Connect to a server](connecting.md). Without a
login, the TUI opens and shows the [sign-in window](#sign-in).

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
| *Automations* | `Alt+3` | The queues and their automations (read only); `Enter` on an automation shows its errors with their output. See [Automations and queues](automations.md#9-queue-views). |
| *Repositories* | `Alt+4` | The repositories of the approved catalogue. `a` adds one to your catalogue folder, `d` deletes one from it; then [approve the catalogue](#the-catalogue). On a computer without the folder the view is read only. |
| *Catalogue* | `Alt+5` | What of your catalogue folder waits for an approval, and the approval. See [The catalogue](#the-catalogue). Listed only when the TUI has a catalogue client. |
| *Egress* | `Alt+6` | The egress filter of your tasks on Kubernetes: the state, your own entries, the entries of the catalog sets and the blocked attempts. `a` adds an own entry, `d` deletes the selected one (after a confirmation), `o` turns the filter on or off (not while the platform administrator requires it). Set entries are read only. See [Task egress](kubernetes.md#task-egress). |

The **view menu** lists the views and also *Harness*, *Limit*,
*Help* and *Quit*. To open it, press `Esc` on the list of a view, `Alt+0`, or click the
view name in the header. `q` opens it on *Quit*; press `q` again to quit.
While an [approval](#the-catalogue) runs, the TUI asks before it quits.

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
| *Info* | The inputs, observations, runner and controller. *Blocked egress* lists what the egress filter of the task blocked. |

In *History*, only *Progress* and *Info* are shown. *Progress* is a list of
the steps across the full width of the tab, with no panel for the selected
step, so the error text of a failed step is not shown. Choose a step with
`j` / `k`, `g` / `G` or a click on its row. A step does not open: its
conversation is gone with the storage.

In the reading tabs: `Enter` expands an entry, `v` changes the view or shows
the raw entry, `Ctrl+V` shows the raw source of all, `f` follows new entries.

The raw view (`v` on one entry, `Ctrl+V` for all) lists, above the raw line,
the entry number, the timestamp, the source, the subagent (`id` and `name`)
and each element with all its fields. A prompt shows `kind`, `text`,
`resumed_session`, `purpose` and `author`. A missing field shows as `(none)`.
A card that joins several entries (a tool call and its result, a run of
hooks) shows only their raw lines; `Ctrl+V` shows the list of each entry.
The web UI shows the same list with *raw* on an entry.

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

**Write to the agent** is the first choice of the answer panel. A failed
provisioning is different: no agent runs yet, so its panel shows only the
actions the server offers (see
[Failed provisioning](tasks.md#failed-provisioning)). The server decides what
your message does, and the description next to it tells you:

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
| *Stop* `!` | Stops the work at once. The agent session stays. Cancels an exit that a gate did not take yet. | — |
| *Continue* | Resumes a paused task whose gate has an exit that waits. | `task resume` |
| *Release slot* | Stops a task that waits for you now, to free its slot. | `task pause` |
| *Choose exit* | Ends the current step with a declared exit of the workflow. | `task transition` |
| *Change step* | Moves a stopped task to any step. A task whose step failed while its runner waits is stopped first. For an agent step, you can add a comment for the agent. | `task select-step` |
| *Start again* | Starts again a script step, an interrupted task, a failed provisioning (it also assembles the environment again; see [Failed provisioning](tasks.md#failed-provisioning)), a `human` gate that waits or is stopped, or a failed step whose runner waits (no new workload). | `task start` (an interrupted task, a failed provisioning) or `task restart-step` (a script step, a gate) |
| *Refresh environment* | Reads the approved image, its secrets and the profile again for the next start. A task whose step failed while its runner waits is stopped first. | `task refresh-env` |
| *Clone* | Opens the new-task form filled from this task. | — |
| *Archive* `!` | Deletes the workload and storage. The task goes to *History*. Only for a task in a terminal state, or one that never started (no execution). A stuck task is archived with `task archive --force`; *History* shows ` (forced)` in its outcome. | `task archive` |
| *Open the link* | Opens a pull request in the browser (also `o`). | — |

A stopped task does not keep a slot and does not resume by itself. Continue it
with a message to the agent, *Start again*, *Choose exit* or *Change step*.

The actions for a failed step whose runner waits are in [A failed step](tasks.md#a-failed-step). The rules of these actions (Pause and Stop, the comment of *Change step*,
the forced jump of the CLI, Clone) are in [Steer a task](tasks.md#steer-a-task).

## New task

Press `N`. Choose a workflow from the catalogue (or, on a local server, the
path of a workflow file), fill in the inputs, choose a repository and branch
for each workspace, then press `Enter`. The new task shows at the end of the
list as `↻ sending…` until the server lists it.

The task uses the approved catalogue. When your catalogue folder has changes
without an approval, a note above the fields says so.

## Default harness and task limit

- **Harness** (view menu): choose the default agent harness of the
  installation, or go back to the one in the configuration. New tasks use it
  at once. Running tasks use it from their next agent action and the next
  call of the conductor.
- **Limit** (view menu): raise or lower the number of tasks that run at the
  same time. The change stays until the server restarts.

## The catalogue

*Catalogue* (`Alt+5`, or the view menu) shows what of your catalogue folder waits for an
approval, and approves it. It does the same as
[`narsor-cli catalog`](cli.md#catalog). The instance uses nothing of the
folder before you approve it.

The view has three panels:

```mermaid
flowchart LR
    sets["Sets<br/>local, then each set"] -- "Enter" --> actions["Actions<br/>only that set"]
    sets -- "Tab" --> details["Details<br/>configuration and state"]
    details -- "Tab" --> actions
    actions -- "Esc" --> sets
    class sets,details narsor
    class actions focal
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
```

| Panel | Shows |
| --- | --- |
| *Sets* | `local` (your folder), then each set of `catalog-sets.yaml`. A set that is approved but no longer registered is listed too. Each row has one mark (table below). |
| *Details* | The selected source alone (below). With the focus on *Actions* and an approval that runs or has a report: its step, its output and its result. |
| *Actions* | The entries of the table below. An entry that changes something asks first (`y` / `n`), under the complete text that the question is about. |

| Mark | Meaning |
| --- | --- |
| `conflict` | An item changed here and on another computer. |
| `needs attention` | A consent, a secret or a registration problem waits. |
| `new version` | A new commit or a changed item waits for an approval. |
| `up to date` | Nothing waits. |

A row shows the first mark that applies, in this order.

*Details* of a set show the repository, the ref, the set file, the names of
the credentials and of the fetch secret, and the local-file mappings. *Details*
of `local` show the folder and the address. Both show the approved commit, the
new commit or the changed items, the conflicts, the secrets that need a value,
the missing consents, the problems, and the time of the last check of that
source. They name secrets and never show a value.

| Key | Where | What it does |
| --- | --- | --- |
| `Tab` / `Shift+Tab` | every panel | Moves the focus: *Sets*, *Details*, *Actions*. |
| `↓` / `↑` | *Sets* | Selects a source. |
| `Enter` | *Sets* | Limits *Actions* to the selected source and moves the focus there. |
| `↓` / `↑`, `PgDn` / `PgUp`, `Home` / `End` | *Details* | Scrolls the text. |
| `Esc` | *Details* | Back to *Sets*. |
| `N` | *Sets*, *Details*, *Actions* | Opens the [set editor](#the-set-editor) for a new set. |
| `E` | *Sets*, *Details*, *Actions* | Opens the set editor for the selected set. |
| `Esc` | *Actions* | Shows every action again; without a limit, back to *Sets*. |

After `Enter` on a set, the title is `Actions · <set>` and the panel has only
the actions of that set, in this order: its own entries, **Approve** *set*
and **Check** *set* **for new versions**. **Approve** *set* approves only that
source; the other sources keep their approved version. It leaves out the new
versions of the tools of each runtime whose image stays. A runtime that gets
a new image because of the set takes the new versions, as *Images* shows.
Conflicts and a newer base block it as for a whole approval. **Check** *set*
**for new versions** fetches only that set; for `local` it reads only the
versions of the tools and the base images.

| Entry | Shown when | What it does |
| --- | --- | --- |
| **Accept the new address** | the instance has another address than before | Nothing else is offered before you accept it. |
| **Send the finished version** / **Discard the finished version** | an approved version was built and not sent | Sends it without a build, or forgets it. To decide later, leave the view. |
| **Download the approved catalogue** / **Create an example** | your folder is missing or empty | Fills the folder. Change the example, then approve it. |
| **Resolve** *item* | an item changed here and on another computer | Shows the three texts and closes the conflict. Edit your file before that. |
| **Merge the newer version** | another computer approved a newer version | Writes its changes into your folder. Your own changes stay. |
| **Approve** / **Approve** *set* | something changed | Shows everything that changes, asks once, builds the images, and activates the version. *Approve* *set* takes only that source. |
| **Consent:** … | a catalog set or a script waits for you | Shows the repository or the complete scripts, and asks. See [Consent](cli.md#consent). |
| `[x]` *source*, `[x]` new versions for *runtime* | always, for each source | Takes the part into the approval, or leaves it out. |
| **Skip these versions for** *runtime* | the tools have new versions | Hides exactly these versions. |
| **Check for new versions** / **Check** *set* **for new versions** | you have a folder | Fetches the catalog sets (or only that set) and reads the versions of the tools. |
| **Restore the previous version** | there is a previous version | Shows the differences, and asks. Your folder does not change. |

- An open question closes only when the content that it shows changes. The
  bar gives the reason.
- One approval runs at a time, in the background. The view shows the
  output and **Cancel the approval**, until the version is sent. *Details*
  show the step and the output while *Actions* has the focus.
- When you switch to another view, a running approval continues. The view
  shows the same state when you open it again.
- Every difference marks removed lines with `-` on a red background and
  added lines with `+` on a green background. Lines without a change have no
  background.
- *Details* list the slots of the set components under `Local files:` (see
  [Local files of a set component](catalogue.md#local-files-of-a-set-component)).
- When you quit during an approval, the TUI asks first. A build then stops,
  and nothing is sent.
- At start, the bar tells you what waits: for example, a folder with changes
  that are not approved. The item in the view menu gets a `!`. The new-task
  form shows the note about the folder too.
- At start, the TUI also checks for new versions when the last check is older
  than `client.image.check_interval`. This check never asks, and it activates
  nothing.

> **Note:** Git cannot ask for a password, a passphrase or a host key in the
> TUI. When the problems of a check say that git needs an answer, run
> `narsor-cli catalog check` in a terminal.

### The set editor

`N` opens an editor for a new set. `E` opens the selected set. On `local` and
on a set that is no longer registered, `E` shows the reason and opens nothing.
The editor takes the view and has three parts in one list: the repository and
the set file, the linked files and the secrets. **Read the set file** fetches
the repository with your git access, after the same consent as *Check*. **Save
the set** closes the list. `Esc` closes the question, then the editor, and
writes nothing.

| Row | What you do |
| --- | --- |
| Set | Give the prefix (a new set only), the address, the ref, the set file and the credentials. |
| Linked file | Give a local path for a slot, or none. |
| Secret | Shows `has a value` or `no value`. `Enter` on its field sends a value that you type in a masked field (`•`). The field is empty after it is stored. |

The parts, the rules and the refusals are in
[Add or change a set with the set editor](catalogue.md#add-or-change-a-set-with-the-set-editor).
After the save, *Actions* is limited to the set and offers **Check** and
**Approve**.

## Connection

The header shows `● live`, `◌ retrying (12s)` or `✖ no connection`. The TUI
opens also without a connection and continues to try. Without a connection,
the data is grey with its age (`data from 40s ago`), and actions that change
state are blocked. Your drafts stay. The TUI also reads all data every
`tui.refresh_interval` (10 s by default; see
[Configuration](configuration.md#configuration)).

When the server does not accept your login, the header names the cause
instead of `no connection`:

| Header | Cause | What to do |
| --- | --- | --- |
| `not signed in: login missing` | There is no stored login for the server. | Sign in in the window that opens. |
| `not signed in: login expired or revoked` | The refresh of the login failed. | Sign in in the window that opens. |
| `not signed in: token rejected` | The server rejects the token of the stored login. | Press `L` to sign in again. |
| `not signed in: token rejected (NARSOR_TOKEN)` | The server rejects the token that the source gives. The source is `NARSOR_TOKEN`, `--token-file/NARSOR_TOKEN_FILE` or `--token-command/NARSOR_TOKEN_COMMAND`. | Change the token at that source and start `narsor` again. The TUI offers no sign-in. |
| `no owner yet: claim code needed` | You are signed in, and the instance has no owner. | Enter the claim code. |
| `not the owner of this instance` | You are signed in, and someone else owns the instance. | Sign in again as the owner, or quit. |

Actions that change state are blocked while the header says `not signed in`.

## Sign in

```mermaid
flowchart LR
    open["login missing, expired<br/>or revoked"] --> win["sign-in window<br/>Enter"]
    win --> flow{"flow"}
    flow -- "browser" --> b["address as text;<br/>the opener is called"]
    flow -- "SSH, no display,<br/>device endpoint" --> d["device address<br/>and code"]
    flow -- "gateway login" --> g["address and<br/>code field"]
    b --> own{"the instance"}
    d --> own
    g --> own
    own -- "yours" --> live(["● live"])
    own -- "no owner" --> claim["claim code field"] --> live
    own -- "someone else's" --> no["you do not own<br/>this instance"]
    class win,b,d,g,claim narsor
    class live focal
    class open,no ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

The window opens by itself once when the login is missing, expired or
revoked. The view, the forms and your drafts stay under it. The window does
the flows of [`narsor-cli auth login`](cli.md#auth-login-and-auth-logout)
with the login configuration that the server publishes. The TUI chooses the
flow with the rules of the CLI: the device code on an SSH session without a
display, the browser otherwise.

| Flow | The window shows | Keys |
| --- | --- | --- |
| Browser | `Open this address in a browser to sign in:` and the address. The TUI also asks the browser opener (`xdg-open` or `open`) to open it. | `d` uses a device code, when the identity provider offers it. |
| Device code | The device address and the code. | `Esc` closes. |
| Gateway login | The address and the field `Code from the page:`. | Type the code, then `Enter`. `d` switches to a device code, when offered. |
| Claim | `Claim code:` (hidden). Shown when the instance has no owner. | `Enter` claims. `Esc` skips. |
| You do not own it | `You do not own this instance.` and the reason. | `Enter` signs in again, `q` quits. |

| Key | Action |
| --- | --- |
| `Enter` | Start the sign-in, try again after an error, or send the code. |
| `Esc` | Close the window. The header stays `not signed in`, and the bar offers `L`. |
| `L` | Open the window again. |
| `q` | Quit (when no field takes text). |

The sign-in stops after 300 seconds. A timeout or an error shows its cause;
`Enter` tries again. After the sign-in the TUI connects without a restart,
and the blocked actions work.

A server that publishes no login configuration shows
`<server> publishes no login configuration. Run narsor-cli auth login --issuer <issuer> --client-id <client> …`.
Run that command in a terminal (see [`auth login`](cli.md#auth-login-and-auth-logout)),
then press `Enter` to check again. The TUI takes no login options. For the
claim and the owner rules, see
[Sign in and claim](connecting.md#sign-in-and-claim).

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
